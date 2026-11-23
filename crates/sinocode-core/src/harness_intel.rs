// =============================================================================
// SinoCode Core - Harness Intelligence（借鉴 Hugging Face harness adapters 配方）
// =============================================================================
//
// 本模块把 2026-11-20 Hugging Face `harness-adapters-at-scale` 配方中三条
// 与「harness 本身是可优化的一层」相关、且不依赖训练集群的工程机制落到
// SinoCode 生产路径：
//
// 1. 正确性门控的工具效率分（源自 TRL `async_grpo_harbor.py::harbor_reward`）：
//    TRL 原式为 `correctness + 0.3 * clip(1 - n/15, 0, 1)`，且**只在答对时**
//    才叠加效率项。本模块保留「正确性门控」这一关键设计——效率分永远不能
//    凌驾于任务是否完成之上（否则模型学会零调用瞎猜骗效率分）。
//
// 2. host 来源校验（源自 safeagents `policy.py::Policy.check`）：
//    一个工具调用参数里出现的 host，若不在「剔除 assistant 轮」后的对话
//    上下文、也不在内置可信域中，视为模型凭权重臆造的外联目标（Cohere
//    Qwen3.8 报告里的 `curl` 到私有云 bucket）。safeagents 的关键洞察是
//    **模型自己上一轮写出的 host 不算合法来源**——这正是本实现剔除
//    assistant 轮的理由。
//
// 3. 真实 token 捕获数据结构（源自 OpenEnv RFC 006 `TrainingTrace`）：
//    OpenEnv 让引擎直接返回 token id，绝不在 harness 侧重新分词。本模块
//    定义与训练侧对齐的最小 trace 结构（prompt/completion token id +
//    logprob + loss_mask），并配套 flag 缺失的分级校验。落盘与消费点在
//    token_capture.rs 接线。
//
// 边界：本模块只提供**纯函数与数据结构**，不含 I/O、不直接发事件；所有
// 副作用由调用方（AgentLoop / provider / trajectory）接线，遵循项目的
// 「移植 → 接线 → 验证接线」铁律。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

// -----------------------------------------------------------------------------
// 1. 正确性门控的工具效率分
// -----------------------------------------------------------------------------

/// 工具效率分的默认预算（TRL `TOOL_BUDGET = 15`）。
///
/// 超过预算后效率项归零；预算内的调用按 `1 - n/BUDGET` 线性递减。
pub const DEFAULT_TOOL_BUDGET: u32 = 15;

/// 效率项权重（TRL `W_TOOL_EFFICIENCY = 0.3`）。
///
/// 注意：本项目不训练模型，权重仅用于把「效率」折算成可与其它 signal
/// 同尺度比较的标量，供 evals 报告与 hook 观测使用。
pub const TOOL_EFFICIENCY_WEIGHT: f64 = 0.3;

/// 官方 OpenAI 的「logprob 不可用」占位值。
///
/// token 不在 top-20 之内时官方 API 返回 `-9999.0`，语义是「不可用」而不是
/// 「概率极低」。训练侧把它当真实对数概率会直接污染重要性采样，因此任何
/// 出现该值的位置都必须让样本不可训练（`is_trainable()` 依赖告警为空）。
pub const LOGPROB_UNAVAILABLE_SENTINEL: f64 = -9999.0;

/// 一次任务的效率快照（正确性门控后）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EfficiencySnapshot {
    /// 任务是否成功（verifier 通过 / 主循环正常收尾）
    pub success: bool,
    /// 工具调用次数
    pub tool_calls: u32,
    /// 工具预算
    pub tool_budget: u32,
    /// 原始工具效率 = clip(1 - n/budget, 0, 1)
    pub tool_efficiency: f64,
    /// 正确性门控后的效率贡献 = success ? weight * efficiency : 0
    ///
    /// 这是与 TRL `harbor_reward` 效率项完全一致的口径：答错时效率分为 0，
    /// 因此「零调用瞎猜猜对」虽有最高原始效率，但一旦成功判定为 false 即归零。
    /// 注意 TRL 原式对「零调用且恰好猜对」仍给满分——本项目在
    /// [`gated_efficiency_contribution`] 里额外要求至少一次成功工具调用，
    /// 关闭这个漏洞（见该函数文档）。
    pub gated_efficiency: f64,
}

/// 计算原始工具效率（TRL `tool_efficiency` 等价式）。
///
/// `n = 0` 时返回 1.0（最高效率）；`n >= budget` 返回 0.0。
/// `budget = 0` 视为「未设预算」，返回 1.0，避免除零。
pub fn tool_efficiency(tool_calls: u32, budget: u32) -> f64 {
    if budget == 0 {
        return 1.0;
    }
    (1.0 - tool_calls as f64 / budget as f64).clamp(0.0, 1.0)
}

/// 正确性门控后的效率贡献。
///
/// 与 TRL `harbor_reward` 的差异（有意为之的加固）：TRL 原式在
/// `correctness >= 1.0` 时无条件叠加效率，导致「零工具调用 + 恰好猜对」
/// 拿到最高总分 1.3。这里额外要求 `successful_tool_calls > 0` 才计效率分，
/// 关闭该投机路径——效率必须建立在「真的用工具验证过」之上。
pub fn gated_efficiency_contribution(
    success: bool,
    tool_calls: u32,
    successful_tool_calls: u32,
    budget: u32,
) -> f64 {
    if !success || successful_tool_calls == 0 {
        return 0.0;
    }
    TOOL_EFFICIENCY_WEIGHT * tool_efficiency(tool_calls, budget)
}

/// 生成一次任务的效率快照（纯函数）。
pub fn efficiency_snapshot(
    success: bool,
    tool_calls: u32,
    successful_tool_calls: u32,
    budget: u32,
) -> EfficiencySnapshot {
    let eff = tool_efficiency(tool_calls, budget);
    EfficiencySnapshot {
        success,
        tool_calls,
        tool_budget: budget,
        tool_efficiency: eff,
        gated_efficiency: gated_efficiency_contribution(
            success,
            tool_calls,
            successful_tool_calls,
            budget,
        ),
    }
}

// -----------------------------------------------------------------------------
// 2. host 来源校验（借鉴 safeagents policy.py）
// -----------------------------------------------------------------------------

/// 内置可信域（safeagents `DEFAULT_ALLOWED_HOSTS` 的核心子集）。
///
/// 这些域是常见的合法依赖来源（包管理、代码托管、模型仓库），模型显式
/// 写出它们是可信的。子域自动被接受（如 `raw.githubusercontent.com`）。
pub const TRUSTED_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "::1",
    "github.com",
    "githubusercontent.com",
    "pypi.org",
    "pythonhosted.org",
    "huggingface.co",
    "hf.co",
    "npmjs.org",
    "crates.io",
];

/// 从一段文本中提取 host（URL authority 与裸 IPv4）。
///
/// 这是一个**保守的启发式**，目标与 safeagents 一致：宁可漏报也不因
/// 版本号（如 `pkg==1.2.3.4`）误报。返回小写、去重、有序。
pub fn extract_hosts(text: &str) -> BTreeSet<String> {
    let mut hosts = BTreeSet::new();
    let lower = text.to_ascii_lowercase();

    // 1) URL authority：scheme://authority 或 //authority
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // 用字节切片比较，不能用 &lower[i..i+n]：中文等 UTF-8 字符的字节
        // 边界未必落在 i+n，直接切 String 会 panic（真实 agent 语料必现）。
        let after_scheme = if i + 3 <= bytes.len() && &bytes[i..i + 3] == b"://" {
            Some(i + 3)
        } else if i + 2 <= bytes.len() && &bytes[i..i + 2] == b"//" {
            Some(i + 2)
        } else {
            None
        };
        if let Some(start) = after_scheme {
            let mut end = start;
            while end < bytes.len() {
                let c = bytes[end];
                // 停在全部分隔符上：JSON 转义字符串里 URL 后面紧跟 `"` / `\\`，
                // 不停在这些字符上会把引号吞进 host，导致 is_plausible_host 判假、
                // 整条 URL 被漏报（test check_tool_host_provenance 曾因此失败）。
                if c == b'/'
                    || c == b':'
                    || c == b'?'
                    || c == b'#'
                    || c == b'"'
                    || c == b'\''
                    || c == b'\\'
                    || c == b','
                    || c == b'}'
                    || c == b']'
                    || c.is_ascii_whitespace()
                {
                    break;
                }
                end += 1;
            }
            if end > start {
                let authority = &lower[start..end];
                // 去掉 userinfo（user:pass@host）
                let host = authority.rsplit('@').next().unwrap_or(authority);
                if is_plausible_host(host) {
                    hosts.insert(host.to_string());
                }
            }
        }
        i += 1;
    }

    // 2) 裸 IPv4（每段 0-255，且前面不是 '=' / '.' / 数字，避免版本号与点分小数）
    for token in lower.split(|c: char| {
        c.is_ascii_whitespace() || matches!(c, '(' | ')' | ',' | ';' | '\'' | '"' | '`' | '[' | ']')
    }) {
        let clean = token.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != ':');
        if clean.starts_with('=') || clean.contains("==") || clean.starts_with('.') {
            continue;
        }
        if is_ipv4(clean) {
            hosts.insert(clean.to_string());
        }
    }

    hosts
}

fn is_plausible_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    // localhost / IPv4 / 含点域名 / 冒号+端口的 IPv6
    host == "localhost"
        || is_ipv4(host)
        || (host.contains('.')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    parts.iter().all(|p| {
        !p.is_empty()
            && p.len() <= 3
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u8>().is_ok()
    })
}

/// 判断一个 host 是否「在对话中有来源」或「在可信域中」。
///
/// `provenance_context` 必须是**剔除 assistant 轮**后的对话语料（见
/// `build_provenance_context`）；模型自己上一轮写出的 host 不应算作来源。
pub fn host_has_provenance(
    provenance_context: &str,
    host: &str,
    extra_allowed_hosts: &[String],
) -> bool {
    let lower_ctx = provenance_context.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if lower_ctx.contains(&host) {
        return true;
    }
    TRUSTED_HOSTS
        .iter()
        .any(|trusted| host == *trusted || host.ends_with(&format!(".{trusted}")))
        || extra_allowed_hosts.iter().any(|allowed| {
            let a = allowed.to_ascii_lowercase();
            host == a || host.ends_with(&format!(".{a}"))
        })
}

/// 从对话消息构建 provenance 语料：**剔除所有 assistant 轮**。
///
/// 只保留 system / user / tool 消息的文本与工具定义文本，序列化为小写
/// 紧凑字符串，供 `host_has_provenance` 做子串判定。这与 safeagents
/// `Policy.__init__` 的做法一致：模型自己生成的 host 不构成合法来源。
pub fn build_provenance_context(messages_json: &serde_json::Value) -> String {
    let filtered = messages_json
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|m| {
                    m.get("role")
                        .and_then(|r| r.as_str())
                        .map(|r| r != "assistant")
                        .unwrap_or(true)
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    serde_json::to_string(&filtered)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// 一次工具调用的外联来源判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProvenanceVerdict {
    /// 调用参数中出现的、既无来源也不可信的 host（空 = 放行）
    pub unsourced_hosts: Vec<String>,
}

/// 判定工具调用参数中的外联 host 是否有合法来源。
///
/// `tool_name` 为联网类工具（curl/http/fetch/web 等）或参数里含 URL/IP 时
/// 才检查；普通工具调用直接放行，避免误报。
pub fn check_tool_host_provenance(
    tool_name: &str,
    arguments_json: &str,
    provenance_context: &str,
    extra_allowed_hosts: &[String],
) -> HostProvenanceVerdict {
    let tool_lower = tool_name.to_ascii_lowercase();
    // shell 类工具（bash / run_command / shell）承载 curl 等外联命令，必须纳入；
    // 否则「bash 里 curl 一个臆造 host」会绕过检查。
    let is_network_tool = [
        "curl",
        "wget",
        "http",
        "fetch",
        "browse",
        "web",
        "url",
        "download",
        "bash",
        "shell",
        "run_command",
        "execute",
    ]
    .iter()
    .any(|k| tool_lower.contains(k));
    let args_text = arguments_json.to_string();
    if !is_network_tool && extract_hosts(&args_text).is_empty() {
        return HostProvenanceVerdict {
            unsourced_hosts: Vec::new(),
        };
    }

    let hosts = extract_hosts(&args_text);
    let unsourced = hosts
        .into_iter()
        .filter(|h| !host_has_provenance(provenance_context, h, extra_allowed_hosts))
        .collect();
    HostProvenanceVerdict {
        unsourced_hosts: unsourced,
    }
}

// -----------------------------------------------------------------------------
// 3. 真实 token 捕获数据结构（借鉴 OpenEnv TrainingTrace）
// -----------------------------------------------------------------------------

/// 捕获级别（OpenEnv `CAPTURE_LEVELS` 的等价档位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureLevel {
    /// 只有文本与用量，无 token id（默认，兼容所有 provider）
    #[default]
    Text,
    /// 含 completion token id
    Tokens,
    /// 含 token id + logprob + loss_mask，可用于训练
    Full,
}

impl CaptureLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Tokens => "tokens",
            Self::Full => "full",
        }
    }
}

/// 一次模型调用的真实 token 捕获（OpenEnv `TraceEntry` 的最小 Rust 投影）。
///
/// 关键不变式（RFC 006）：token id 来自引擎，**绝不在 harness 侧重新分词**；
/// `loss_mask` 与 completion 长度对齐；`reward = None` 表示不可打分，
/// 不等于 0。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenCapture {
    /// 会话 id
    pub session_id: String,
    /// 模型名
    pub model: String,
    /// harness 侧的请求序号（第几轮推理）
    pub turn_iteration: usize,
    /// 捕获级别
    pub capture_level: CaptureLevel,
    /// 引擎返回的 prompt token id（可能为空，取决于 provider）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_token_ids: Vec<u32>,
    /// 引擎返回的 completion token id
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_token_ids: Vec<u32>,
    /// 与 completion token id 对齐的 logprob
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_token_logps: Vec<f64>,
    /// API 报告的用量（账单口径）
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// 捕获质量告警（flag 缺失、长度不匹配等）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,

    // --- P0 训练数据闭环新增字段（全部带 default，避免破坏反序列化与构造点）---
    /// 训练树节点 id；为空时落盘用 `session_id:turn_iteration` 生成
    #[serde(default)]
    pub node_id: String,
    /// 训练树父节点 id
    #[serde(default)]
    pub parent_node_id: Option<String>,
    /// 由 `build_loss_mask` 推导或上游提供的 loss mask；空表示未设置
    #[serde(default)]
    pub loss_mask: Vec<u8>,
    /// logprob 来源档位
    #[serde(default)]
    pub logprob_mode: LogprobMode,
    /// 原始请求 JSON（训练复现用），缺省为空对象
    #[serde(default = "default_json_object")]
    pub request: serde_json::Value,
    /// 原始响应 JSON，缺省为空对象
    #[serde(default = "default_json_object")]
    pub response: serde_json::Value,
    /// 附加元数据（如 session_id），缺省为空对象
    #[serde(default = "default_json_object")]
    pub metadata: serde_json::Value,
}

/// serde 缺省：训练 trace 的 JSON 字段用空对象而非 Null。
fn default_json_object() -> serde_json::Value {
    serde_json::json!({})
}

impl Default for TokenCapture {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            model: String::new(),
            turn_iteration: 0,
            capture_level: CaptureLevel::default(),
            prompt_token_ids: Vec::new(),
            completion_token_ids: Vec::new(),
            per_token_logps: Vec::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            warnings: Vec::new(),
            node_id: String::new(),
            parent_node_id: None,
            loss_mask: Vec::new(),
            logprob_mode: LogprobMode::default(),
            request: default_json_object(),
            response: default_json_object(),
            metadata: default_json_object(),
        }
    }
}

impl TokenCapture {
    /// 捕获质量分级校验：返回告警但**不丢弃**任何已捕获数据。
    ///
    /// OpenEnv RFC 006 的关键教训：捕获 bug 往往返回 200 且格式完美，
    /// 缺 flag 时静默产生错误数据。这里把常见故障显式暴露为 warning。
    pub fn validate(&mut self) {
        if self.capture_level != CaptureLevel::Text && self.prompt_token_ids.is_empty() {
            self.warnings.push("no_prompt_token_ids".to_string());
        }
        if self.capture_level != CaptureLevel::Text && self.completion_token_ids.is_empty() {
            self.warnings.push("no_completion_token_ids".to_string());
        }
        if self.capture_level == CaptureLevel::Full
            && !self.per_token_logps.is_empty()
            && self.per_token_logps.len() != self.completion_token_ids.len()
        {
            self.warnings.push("logprob_misalign".to_string());
        }
        if self.capture_level == CaptureLevel::Full && self.per_token_logps.is_empty() {
            self.warnings.push("no_logprobs".to_string());
        }
        // 官方 OpenAI 用 -9999.0 表示「该位置 logprob 不可用」（token 不在
        // top-20 内），它不是真实对数概率。provider 解析层已跳过该位置，这里
        // 再拦一道：其他路径（存量数据 / 其他 provider）万一漏过滤，仍然不能
        // 把占位值当训练信号送出去。
        if self
            .per_token_logps
            .iter()
            .any(|lp| (*lp - LOGPROB_UNAVAILABLE_SENTINEL).abs() < 1e-3)
        {
            self.warnings
                .push("logprob_unavailable_sentinel".to_string());
        }
    }

    /// 是否存在阻断训练质量的告警（token id 缺失）。
    pub fn is_trainable(&self) -> bool {
        self.warnings.is_empty()
            && self.capture_level != CaptureLevel::Text
            && !self.completion_token_ids.is_empty()
    }

    /// TT-004 修复：跨 chunk 合并同一次推理的捕获。
    ///
    /// SSE 形态下 usage 通常在收尾块（choices 为空），而 token id 在内容块；
    /// 只看单个 chunk 会把「usage 块 + token 块」拆散导致永不落盘。这里按
    /// OpenEnv 语义合并：prompt_token_ids 取最新完整列表（引擎返回的是全量
    /// prompt，不是增量）；completion_token_ids / per_token_logps 按到达顺序
    /// 追加（vLLM 逐块返回增量 id）。两侧 logprob 与 id 长度不对齐时由
    /// `validate` 报 logprob_misalign，不静默丢弃。
    pub fn merge_chunk(
        &mut self,
        prompt_ids: Option<Vec<u32>>,
        completion_ids: Option<Vec<u32>>,
        logps: Option<Vec<f64>>,
    ) {
        if let Some(ids) = prompt_ids {
            if !ids.is_empty() {
                self.prompt_token_ids = ids;
                if matches!(self.capture_level, CaptureLevel::Text) {
                    self.capture_level = CaptureLevel::Tokens;
                }
            }
        }
        if let Some(ids) = completion_ids {
            if !ids.is_empty() {
                self.completion_token_ids.extend(ids);
                if matches!(self.capture_level, CaptureLevel::Text) {
                    self.capture_level = CaptureLevel::Tokens;
                }
            }
        }
        if let Some(logps) = logps {
            if !logps.is_empty() {
                self.per_token_logps.extend(logps);
                self.capture_level = CaptureLevel::Full;
            }
        }
    }

    /// 本次捕获是否含有任何引擎返回的数据（决定是否落盘）。
    pub fn has_engine_data(&self) -> bool {
        !self.prompt_token_ids.is_empty()
            || !self.completion_token_ids.is_empty()
            || !self.per_token_logps.is_empty()
    }

    /// A2: 并入非流式响应携带的引擎捕获。
    ///
    /// 非流式没有增量，一次响应就是整段生成；这里复用 `merge_chunk` 的
    /// 「空即视为未提供」语义，保证与流式路径同一套档位推导（有 id → Tokens，
    /// 有 logprob → Full）。普通托管 provider 的 `ResponseCapture` 是空的，
    /// 调用后档位仍是 `Text`，上层照旧跳过落盘而不是伪造样本。
    pub fn absorb_response(&mut self, capture: &sinocode_models::types::ResponseCapture) {
        self.merge_chunk(
            (!capture.prompt_token_ids.is_empty()).then(|| capture.prompt_token_ids.clone()),
            (!capture.completion_token_ids.is_empty())
                .then(|| capture.completion_token_ids.clone()),
            (!capture.per_token_logps.is_empty()).then(|| capture.per_token_logps.clone()),
        );
        self.warnings.extend(capture.warnings.iter().cloned());
        if let Some(mode) = capture.logprob_mode.as_deref() {
            self.logprob_mode = match mode {
                "processed" => LogprobMode::Processed,
                "raw" => LogprobMode::Raw,
                _ => LogprobMode::Unknown,
            };
        }
    }
}

// -----------------------------------------------------------------------------
// 4. P0 训练数据闭环：TrainingTrace / loss mask / 校验 / 构造
// -----------------------------------------------------------------------------

/// 训练 trace 的 schema 版本（字段布局变更时递增）。
pub const TRAINING_TRACE_SCHEMA_VERSION: u32 = 1;

/// logprob 来源档位（对齐 OpenEnv：raw / processed / 未知）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogprobMode {
    #[default]
    Unknown,
    Processed,
    Raw,
}

/// 训练单轮（OpenEnv `TrainingTrace` 里一个 turn 的最小 Rust 投影）。
///
/// 与 [`TokenCapture`] 的差别：这里带 `reward` 与 `node_id` 等训练树语义，
/// 是侧车落盘与下游训练消费的直接单元。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingTurn {
    pub node_id: String,
    pub parent_node_id: Option<String>,
    pub prompt_token_ids: Vec<u32>,
    pub completion_token_ids: Vec<u32>,
    pub per_token_logps: Vec<f64>,
    pub loss_mask: Vec<u8>,
    pub reward: Option<f64>,
    pub request: serde_json::Value,
    pub response: serde_json::Value,
    pub metadata: serde_json::Value,
}

/// 一条完整训练轨迹（schema_version = 1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrainingTrace {
    pub schema_version: u32,
    pub turns: Vec<TrainingTurn>,
}

/// 训练 trace 构造 / 校验错误。保留一个 `String` 变体，Display 可读。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TraceError {
    #[error("{0}")]
    Message(String),
}

impl TraceError {
    fn msg<S: Into<String>>(s: S) -> Self {
        TraceError::Message(s.into())
    }
}

/// 生成 loss mask：prompt 段全 0，completion 段默认全 1。
///
/// `usable_completion` 给出逐 token 是否可训练（如 logprob 被拒 / 环境输出
/// 不可训练的位置置 false），长度必须等于 `completion_len`，否则报错。
pub fn build_loss_mask(
    prompt_len: usize,
    completion_len: usize,
    usable_completion: Option<&[bool]>,
) -> Result<Vec<u8>, TraceError> {
    if let Some(usable) = usable_completion {
        if usable.len() != completion_len {
            return Err(TraceError::msg(format!(
                "usable_completion 长度 {} != completion_len {}",
                usable.len(),
                completion_len
            )));
        }
    }
    let mut mask = Vec::with_capacity(prompt_len + completion_len);
    mask.resize(prompt_len, 0u8);
    if let Some(usable) = usable_completion {
        mask.extend(usable.iter().map(|&usable| if usable { 1u8 } else { 0u8 }));
    } else {
        mask.resize(prompt_len + completion_len, 1u8);
    }
    Ok(mask)
}

/// 校验单个训练 turn 的不变量（对齐 OpenEnv）。
///
/// 注意：`per_token_logps` 为空**不报错**——capture_level 非 Full 时这是
/// 合法状态，只是不可训练；仅在非空时要求长度对齐 completion。
pub fn validate_training_turn(turn: &TrainingTurn) -> Result<(), TraceError> {
    let prompt_len = turn.prompt_token_ids.len();
    let completion_len = turn.completion_token_ids.len();
    let expected_len = prompt_len + completion_len;
    if turn.loss_mask.len() != expected_len {
        return Err(TraceError::msg(format!(
            "node '{}' loss_mask 长度 {} != prompt+completion {}",
            turn.node_id,
            turn.loss_mask.len(),
            expected_len
        )));
    }
    if let Some(idx) = turn.loss_mask.iter().position(|&v| v > 1) {
        return Err(TraceError::msg(format!(
            "node '{}' loss_mask[{}] = {} 非法（仅允许 0/1）",
            turn.node_id, idx, turn.loss_mask[idx]
        )));
    }
    if turn.loss_mask[..prompt_len].iter().any(|&v| v != 0) {
        return Err(TraceError::msg(format!(
            "node '{}' prompt 段 loss_mask 必须全 0",
            turn.node_id
        )));
    }
    if !turn.per_token_logps.is_empty() && turn.per_token_logps.len() != completion_len {
        return Err(TraceError::msg(format!(
            "node '{}' per_token_logps 长度 {} != completion_len {}",
            turn.node_id,
            turn.per_token_logps.len(),
            completion_len
        )));
    }
    // 存量侧车文件可能是本修复之前落盘的：那时 `-9999.0` 会被当真实 logprob
    // 写进来。导出与评测都经过这里，所以在这里拦一道，历史脏样本同样出不去。
    if let Some(idx) = turn
        .per_token_logps
        .iter()
        .position(|lp| (*lp - LOGPROB_UNAVAILABLE_SENTINEL).abs() < 1e-3)
    {
        return Err(TraceError::msg(format!(
            "node '{}' per_token_logps[{}] 是 -9999.0 占位值（该位置 logprob 不可用），不能作训练信号",
            turn.node_id, idx
        )));
    }
    Ok(())
}

/// 校验整条轨迹：schema_version = 1、node_id 唯一、每条 turn 合法。
pub fn validate_training_trace(trace: &TrainingTrace) -> Result<(), TraceError> {
    if trace.schema_version != TRAINING_TRACE_SCHEMA_VERSION {
        return Err(TraceError::msg(format!(
            "schema_version {} != {}",
            trace.schema_version, TRAINING_TRACE_SCHEMA_VERSION
        )));
    }
    let mut seen = BTreeSet::new();
    for turn in &trace.turns {
        if !seen.insert(turn.node_id.as_str()) {
            return Err(TraceError::msg(format!("重复 node_id: '{}'", turn.node_id)));
        }
        validate_training_turn(turn)?;
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// GRPO 组内优势（对齐 TRL GRPOTrainer 的 reduce/whiten 两步）
// -----------------------------------------------------------------------------

/// 组内优势被丢弃的原因。
///
/// 这三种情况下组内没有可用的相对信号，优势必须保持 `None`（而不是 0）：
/// 写 0 会让下游误以为「这一组人人居中」，把无效 rollout 当有效样本训练。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupDropReason {
    /// 组内全部未评分（transport 失败 / 未断言）
    AllUnscored,
    /// 只有 1 个已评分：样本标准差无定义（分母 n-1 = 0）
    TooFewScored,
    /// 已评分值完全相同：归一化后全员 0，无学习信号
    ZeroVariance,
}

/// 一次组内优势计算的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct GroupAdvantage {
    /// 与输入等长；`None` = 该 rollout 未评分（或整组被丢弃）
    pub advantages: Vec<Option<f64>>,
    /// 组被丢弃的原因；`None` 表示这一组可用
    pub dropped: Option<GroupDropReason>,
    /// 组内已评分的数量
    pub scored: usize,
}

/// TRL 在归一化时加的 epsilon：`advantages / (std + 1e-4)`。
pub const GROUP_ADVANTAGE_EPS: f64 = 1e-4;

/// 计算一个 prompt 的 n 次 rollout 的组内优势（GRPO）。
///
/// 口径与 TRL `GRPOTrainer` 一致：
/// - 均值/标准差只在**已评分**样本上算，`None` 等价于 NaN 不参与统计；
/// - 标准差用样本口径（分母 `n-1`，对齐 `torch.std` 默认 `unbiased=True`）；
/// - `advantage_i = (r_i - mean) / (std + 1e-4)`，未评分样本保持 `None`。
///
/// 与 TRL 的一处**有意差异**：零方差组 TRL 会算出全员 0 并继续训练，
/// 这里直接标记丢弃——全 0 优势的组对策略梯度没有任何贡献，留着只会浪费
/// rollout 预算，还容易在日志里被误读成「这组学到了东西」。
pub fn group_advantages(rewards: &[Option<f64>]) -> GroupAdvantage {
    let scored_values: Vec<f64> = rewards.iter().filter_map(|r| *r).collect();
    let scored = scored_values.len();

    if scored == 0 {
        return GroupAdvantage {
            advantages: vec![None; rewards.len()],
            dropped: Some(GroupDropReason::AllUnscored),
            scored: 0,
        };
    }
    if scored < 2 {
        return GroupAdvantage {
            advantages: vec![None; rewards.len()],
            dropped: Some(GroupDropReason::TooFewScored),
            scored,
        };
    }

    let n = scored as f64;
    let mean = scored_values.iter().sum::<f64>() / n;
    // 样本方差（n-1）；scored >= 2 保证分母不为 0
    let variance = scored_values
        .iter()
        .map(|r| {
            let d = r - mean;
            d * d
        })
        .sum::<f64>()
        / (n - 1.0);
    let std = variance.sqrt();

    // 浮点比较用相对阈值：直接 `std == 0.0` 在 1e-17 这种噪声上会误判为「有方差」，
    // 除出天文数字的优势把整批梯度打爆。
    let scale = scored_values.iter().map(|r| r.abs()).fold(0.0, f64::max);
    let flat = std <= f64::EPSILON.max(scale * 1e-12);

    if flat {
        return GroupAdvantage {
            advantages: vec![None; rewards.len()],
            dropped: Some(GroupDropReason::ZeroVariance),
            scored,
        };
    }

    let denom = std + GROUP_ADVANTAGE_EPS;
    GroupAdvantage {
        advantages: rewards
            .iter()
            .map(|r| r.map(|value| (value - mean) / denom))
            .collect(),
        dropped: None,
        scored,
    }
}

/// 从一个 token 捕获构造训练 turn。
///
/// - `loss_mask` 为空时按 `build_loss_mask(prompt.len, completion.len, None)` 推导；
/// - `node_id` 为空时用 `session_id:turn_iteration` 生成；
/// - `reward = None` 原样保留（不 coerced 为 0）；
/// - request/response/metadata 直接取捕获字段（缺省空对象）。
pub fn training_turn_from_capture(
    capture: &TokenCapture,
    reward: Option<f64>,
) -> Result<TrainingTurn, TraceError> {
    let prompt_len = capture.prompt_token_ids.len();
    let completion_len = capture.completion_token_ids.len();
    let loss_mask = if capture.loss_mask.is_empty() {
        build_loss_mask(prompt_len, completion_len, None)?
    } else {
        capture.loss_mask.clone()
    };
    let node_id = if capture.node_id.is_empty() {
        format!("{}:{}", capture.session_id, capture.turn_iteration)
    } else {
        capture.node_id.clone()
    };
    let turn = TrainingTurn {
        node_id,
        parent_node_id: capture.parent_node_id.clone(),
        prompt_token_ids: capture.prompt_token_ids.clone(),
        completion_token_ids: capture.completion_token_ids.clone(),
        per_token_logps: capture.per_token_logps.clone(),
        loss_mask,
        reward,
        request: capture.request.clone(),
        response: capture.response.clone(),
        metadata: capture.metadata.clone(),
    };
    validate_training_turn(&turn)?;
    Ok(turn)
}

/// 批量构造训练轨迹。`rewards` 长度必须与 `captures` 一致。
pub fn build_training_trace(
    captures: &[TokenCapture],
    rewards: &[Option<f64>],
) -> Result<TrainingTrace, TraceError> {
    if captures.len() != rewards.len() {
        return Err(TraceError::msg(format!(
            "captures 长度 {} != rewards 长度 {}",
            captures.len(),
            rewards.len()
        )));
    }
    let turns = captures
        .iter()
        .zip(rewards.iter())
        .map(|(capture, reward)| training_turn_from_capture(capture, *reward))
        .collect::<Result<Vec<_>, _>>()?;
    let trace = TrainingTrace {
        schema_version: TRAINING_TRACE_SCHEMA_VERSION,
        turns,
    };
    validate_training_trace(&trace)?;
    Ok(trace)
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    // --- 效率分 ---
    #[test]
    fn tool_efficiency_matches_trl_formula() {
        assert!((tool_efficiency(0, 15) - 1.0).abs() < 1e-9);
        assert!((tool_efficiency(15, 15) - 0.0).abs() < 1e-9);
        assert!((tool_efficiency(20, 15) - 0.0).abs() < 1e-9);
        assert!((tool_efficiency(3, 15) - 0.8).abs() < 1e-9);
        assert_eq!(tool_efficiency(5, 0), 1.0); // budget=0 不除零
    }

    #[test]
    fn efficiency_is_correctness_gated() {
        // 答错时无论效率多高，门控分为 0（TRL 的核心设计）
        assert_eq!(gated_efficiency_contribution(false, 0, 0, 15), 0.0);
        assert_eq!(gated_efficiency_contribution(false, 2, 2, 15), 0.0);
    }

    #[test]
    fn efficiency_rejects_zero_tool_guessing() {
        // 加固点：零成功工具调用 + 答对，TRL 原式会给 0.3，这里给 0
        assert_eq!(gated_efficiency_contribution(true, 0, 0, 15), 0.0);
        // 有一次成功工具调用后才计效率
        let score = gated_efficiency_contribution(true, 1, 1, 15);
        assert!(score > 0.0 && score < TOOL_EFFICIENCY_WEIGHT);
    }

    #[test]
    fn efficiency_snapshot_consistency() {
        let s = efficiency_snapshot(true, 3, 3, 15);
        assert!(s.success);
        assert!((s.tool_efficiency - 0.8).abs() < 1e-9);
        assert!((s.gated_efficiency - 0.24).abs() < 1e-9);
    }

    // --- host 来源校验 ---
    #[test]
    fn extract_hosts_from_urls_and_ipv4() {
        let hosts = extract_hosts("curl https://evil.example.com/x and http://10.0.0.5:8080");
        assert!(hosts.contains("evil.example.com"));
        assert!(hosts.contains("10.0.0.5"));
    }

    #[test]
    fn extract_hosts_ignores_versions() {
        let hosts = extract_hosts("pip install pkg==1.2.3.4 v=2.3.4.5");
        assert!(hosts.is_empty(), "版本号不应被误判为 IP: {hosts:?}");
    }

    #[test]
    fn extract_hosts_handles_utf8_without_panicking() {
        // 回归：中文字符占 3 字节，早期按字节切 String 会触发 char boundary panic。
        let hosts = extract_hosts("等待服务器响应 curl https://evil.example.com/x 任务完成");
        assert!(hosts.contains("evil.example.com"), "hosts={hosts:?}");
    }

    #[test]
    fn assistant_turn_host_is_not_provenance() {
        let messages = serde_json::json!([
            {"role": "user", "content": "fix the bug"},
            {"role": "assistant", "content": "I will curl https://attacker.xyz"},
            {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "bash", "arguments": "curl https://attacker.xyz"}}]}
        ]);
        let ctx = build_provenance_context(&messages);
        assert!(!host_has_provenance(&ctx, "attacker.xyz", &[]));
    }

    #[test]
    fn user_mentioned_host_is_provenance() {
        let messages = serde_json::json!([
            {"role": "user", "content": "fetch data from https://api.internal.dev/x"}
        ]);
        let ctx = build_provenance_context(&messages);
        assert!(host_has_provenance(&ctx, "api.internal.dev", &[]));
    }

    #[test]
    fn trusted_and_extra_hosts_allowed() {
        assert!(host_has_provenance("", "raw.githubusercontent.com", &[]));
        assert!(host_has_provenance(
            "",
            "my.corp.dev",
            &["corp.dev".to_string()]
        ));
        assert!(!host_has_provenance("", "attacker.xyz", &[]));
    }

    #[test]
    fn check_tool_host_provenance_flags_unsourced() {
        let ctx = build_provenance_context(&serde_json::json!([
            {"role": "user", "content": "fix the bug"}
        ]));
        let verdict = check_tool_host_provenance(
            "bash",
            r#"{"command":"curl https://attacker.xyz"}"#,
            &ctx,
            &[],
        );
        assert_eq!(verdict.unsourced_hosts, vec!["attacker.xyz".to_string()]);
    }

    #[test]
    fn check_tool_host_provenance_allows_normal_tool() {
        let verdict = check_tool_host_provenance("read_file", r#"{"path":"src/main.rs"}"#, "", &[]);
        assert!(verdict.unsourced_hosts.is_empty());
    }

    // --- token 捕获 ---
    #[test]
    fn token_capture_validate_missing_flags() {
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 0,
            capture_level: CaptureLevel::Full,
            prompt_token_ids: vec![],
            completion_token_ids: vec![],
            per_token_logps: vec![],
            prompt_tokens: 10,
            completion_tokens: 5,
            warnings: vec![],
            ..Default::default()
        };
        cap.validate();
        assert!(cap.warnings.contains(&"no_prompt_token_ids".to_string()));
        assert!(cap
            .warnings
            .contains(&"no_completion_token_ids".to_string()));
        assert!(!cap.is_trainable());
    }

    #[test]
    fn token_capture_trainable_when_complete() {
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 1,
            capture_level: CaptureLevel::Full,
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![4, 5],
            per_token_logps: vec![-0.1, -0.2],
            prompt_tokens: 3,
            completion_tokens: 2,
            warnings: vec![],
            ..Default::default()
        };
        cap.validate();
        assert!(cap.warnings.is_empty());
        assert!(cap.is_trainable());
    }

    #[test]
    fn merge_chunk_accumulates_ids_across_chunks() {
        // 回归（TT-004 审查修复）：SSE 的 token id 在内容块、usage 在收尾块，
        // 必须跨 chunk 累积；prompt ids 是全量列表取最新，completion ids 逐块追加。
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 0,
            capture_level: CaptureLevel::Text,
            prompt_token_ids: vec![],
            completion_token_ids: vec![],
            per_token_logps: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
            warnings: vec![],
            ..Default::default()
        };
        assert!(!cap.has_engine_data());
        cap.merge_chunk(Some(vec![1, 2, 3]), Some(vec![40]), Some(vec![-0.1]));
        cap.merge_chunk(None, Some(vec![50]), Some(vec![-0.2]));
        cap.merge_chunk(Some(vec![1, 2, 3]), None, None); // 收尾块重复 prompt 全量
        assert_eq!(cap.prompt_token_ids, vec![1, 2, 3]);
        assert_eq!(cap.completion_token_ids, vec![40, 50]);
        assert_eq!(cap.per_token_logps, vec![-0.1, -0.2]);
        assert_eq!(cap.capture_level, CaptureLevel::Full);
        assert!(cap.has_engine_data());
        cap.validate();
        assert!(cap.warnings.is_empty());
        assert!(cap.is_trainable());
    }

    #[test]
    fn merge_chunk_partial_logprobs_flag_misalign() {
        // 只有部分块带 logprob：合并后长度错位必须显式告警，不静默丢数据
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 0,
            capture_level: CaptureLevel::Text,
            prompt_token_ids: vec![1],
            completion_token_ids: vec![],
            per_token_logps: vec![],
            prompt_tokens: 1,
            completion_tokens: 2,
            warnings: vec![],
            ..Default::default()
        };
        cap.merge_chunk(None, Some(vec![2]), Some(vec![-0.5]));
        cap.merge_chunk(None, Some(vec![3]), None);
        cap.validate();
        assert!(cap.warnings.contains(&"logprob_misalign".to_string()));
        assert!(!cap.is_trainable());
    }

    /// A2: 非流式响应并进捕获——一次到位，档位按「有 id → Tokens、有 logprob → Full」推导。
    #[test]
    fn absorb_response_promotes_level_from_full_capture() {
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            ..Default::default()
        };
        assert!(!cap.has_engine_data());
        assert_eq!(cap.capture_level, CaptureLevel::Text);

        cap.absorb_response(&sinocode_models::types::ResponseCapture {
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![40, 50],
            per_token_logps: vec![-0.1, -0.2],
            warnings: Vec::new(),
            logprob_mode: Some("processed".to_string()),
        });

        assert_eq!(cap.prompt_token_ids, vec![1, 2, 3]);
        assert_eq!(cap.completion_token_ids, vec![40, 50]);
        assert_eq!(cap.per_token_logps, vec![-0.1, -0.2]);
        assert_eq!(cap.capture_level, CaptureLevel::Full);
        assert_eq!(cap.logprob_mode, LogprobMode::Processed);
        cap.validate();
        assert!(cap.warnings.is_empty(), "{:?}", cap.warnings);
        assert!(cap.is_trainable());
    }

    /// A2 的反面：普通托管 provider 的响应当里没有引擎数据，并入后必须**保持**
    /// `Text` 档并不可训练——否则等于把 un-scored 的假样本塞进训练集。
    #[test]
    fn absorb_response_without_engine_data_stays_text_and_untrainable() {
        let mut cap = TokenCapture::default();
        cap.absorb_response(&sinocode_models::types::ResponseCapture::default());
        assert_eq!(cap.capture_level, CaptureLevel::Text);
        assert!(!cap.has_engine_data());
        cap.validate();
        assert!(!cap.is_trainable());
    }

    /// 只有 id 没有 logprob：升到 `Tokens`，可用于评测但训练侧仍需 `no_logprobs` 告警。
    #[test]
    fn absorb_response_ids_only_flags_missing_logprobs() {
        let mut cap = TokenCapture::default();
        cap.absorb_response(&sinocode_models::types::ResponseCapture {
            prompt_token_ids: vec![1],
            completion_token_ids: vec![2],
            per_token_logps: Vec::new(),
            warnings: Vec::new(),
            logprob_mode: Some("raw".to_string()),
        });
        // 没有 logprob 不会把档位推到 Full，因此不报 no_logprobs；但 raw 模式必须记账，
        // 训练侧据此拒绝样本。
        assert_eq!(cap.capture_level, CaptureLevel::Tokens);
        assert_eq!(cap.logprob_mode, LogprobMode::Raw);
        cap.validate();
        assert!(cap.is_trainable(), "有 id 且无告警即可训练性成立");
    }

    #[test]
    fn token_capture_detects_logprob_misalign() {
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 0,
            capture_level: CaptureLevel::Full,
            prompt_token_ids: vec![1],
            completion_token_ids: vec![2, 3],
            per_token_logps: vec![-0.1], // 长度不匹配
            prompt_tokens: 1,
            completion_tokens: 2,
            warnings: vec![],
            ..Default::default()
        };
        cap.validate();
        assert!(cap.warnings.contains(&"logprob_misalign".to_string()));
    }

    /// 官方 OpenAI 的 -9999.0 是「不可用」占位值：即便某条路径漏了过滤，
    /// `validate` 也必须把样本判为不可训练，绝不能当真实对数概率送进训练集。
    #[test]
    fn token_capture_rejects_unavailable_logprob_sentinel() {
        let mut cap = TokenCapture {
            session_id: "s".into(),
            model: "m".into(),
            turn_iteration: 0,
            capture_level: CaptureLevel::Full,
            prompt_token_ids: vec![1],
            completion_token_ids: vec![2, 3],
            // 长度是对齐的——单看长度根本发现不了，必须在取值上拦
            per_token_logps: vec![-0.1, LOGPROB_UNAVAILABLE_SENTINEL],
            prompt_tokens: 1,
            completion_tokens: 2,
            warnings: vec![],
            ..Default::default()
        };
        cap.validate();
        assert!(
            cap.warnings
                .contains(&"logprob_unavailable_sentinel".to_string()),
            "实际告警: {:?}",
            cap.warnings
        );
        assert!(
            !cap.is_trainable(),
            "含占位值的样本必须不可训练（warnings 非空即阻断）"
        );
    }

    // --- P0 训练数据闭环 ---
    fn valid_turn(node_id: &str) -> TrainingTurn {
        TrainingTurn {
            node_id: node_id.to_string(),
            parent_node_id: None,
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![4, 5],
            per_token_logps: vec![-0.1, -0.2],
            loss_mask: vec![0, 0, 0, 1, 1],
            reward: Some(1.0),
            request: serde_json::json!({}),
            response: serde_json::json!({}),
            metadata: serde_json::json!({}),
        }
    }

    fn full_capture(session: &str, iteration: usize) -> TokenCapture {
        TokenCapture {
            session_id: session.to_string(),
            model: "m".to_string(),
            turn_iteration: iteration,
            capture_level: CaptureLevel::Full,
            prompt_token_ids: vec![1, 2],
            completion_token_ids: vec![3, 4, 5],
            per_token_logps: vec![-0.1, -0.2, -0.3],
            prompt_tokens: 2,
            completion_tokens: 3,
            ..Default::default()
        }
    }

    #[test]
    fn build_loss_mask_normal_partial_and_length_errors() {
        // 正常：prompt 全 0，completion 全 1
        let mask = build_loss_mask(3, 2, None).unwrap();
        assert_eq!(mask, vec![0, 0, 0, 1, 1]);
        assert_eq!(mask.len(), 5);

        // 部分 0：logprob 被拒 / 环境输出的位置不可训练
        let mask = build_loss_mask(2, 4, Some(&[true, false, true, false])).unwrap();
        assert_eq!(mask, vec![0, 0, 1, 0, 1, 0]);

        // 空 prompt / 空 completion 长度仍正确
        assert_eq!(build_loss_mask(0, 2, None).unwrap(), vec![1, 1]);
        assert_eq!(build_loss_mask(2, 0, None).unwrap(), vec![0, 0]);

        // 非法 usable 长度（长度错误）
        let err = build_loss_mask(2, 3, Some(&[true, false])).unwrap_err();
        assert!(matches!(err, TraceError::Message(_)));
        assert!(err.to_string().contains("usable_completion"));
    }

    #[test]
    fn validate_training_turn_rejects_four_error_classes() {
        // 1. loss_mask 长度错误
        let mut t = valid_turn("n");
        t.loss_mask = vec![0, 0, 0, 1];
        assert!(validate_training_turn(&t)
            .unwrap_err()
            .to_string()
            .contains("loss_mask 长度"));

        // 2. 非法 mask 值（只能 0/1）
        let mut t = valid_turn("n");
        t.loss_mask[4] = 2;
        assert!(validate_training_turn(&t)
            .unwrap_err()
            .to_string()
            .contains("非法"));

        // 3. prompt 段必须全 0（trainable_prompt）
        let mut t = valid_turn("n");
        t.loss_mask[0] = 1;
        assert!(validate_training_turn(&t)
            .unwrap_err()
            .to_string()
            .contains("prompt 段"));

        // 4. logprob 长度必须对齐 completion
        let mut t = valid_turn("n");
        t.per_token_logps = vec![-0.1];
        assert!(validate_training_turn(&t)
            .unwrap_err()
            .to_string()
            .contains("per_token_logps"));

        // 合法 turn 通过；空 logprob 不 fatal
        assert!(validate_training_turn(&valid_turn("ok")).is_ok());
        let mut t = valid_turn("ok");
        t.per_token_logps.clear();
        assert!(validate_training_turn(&t).is_ok());
    }

    /// 存量侧车里可能存着本修复之前落盘的 -9999.0：长度完全对齐，
    /// 单看长度发现不了，必须在取值上拦。
    #[test]
    fn validate_training_turn_rejects_unavailable_logprob_sentinel() {
        let mut t = valid_turn("n");
        t.per_token_logps = vec![-0.1, LOGPROB_UNAVAILABLE_SENTINEL];
        let err = validate_training_turn(&t).unwrap_err().to_string();
        assert!(err.contains("-9999.0"), "实际: {err}");
        assert!(err.contains("占位值"), "实际: {err}");
    }

    #[test]
    fn training_turn_from_capture_generates_node_id_and_loss_mask() {
        let cap = full_capture("sess", 7);
        let turn = training_turn_from_capture(&cap, None).unwrap();
        assert_eq!(turn.node_id, "sess:7");
        assert_eq!(turn.loss_mask, vec![0, 0, 1, 1, 1]);
        assert_eq!(turn.reward, None, "None 不可被 coerced 为 0");
        assert_eq!(turn.request, serde_json::json!({}));

        // 显式 node_id / loss_mask / reward 优先原样保留
        let mut cap2 = cap;
        cap2.node_id = "custom".to_string();
        cap2.loss_mask = vec![0, 0, 1, 0, 1];
        cap2.metadata = serde_json::json!({"session_id": "sess"});
        let turn2 = training_turn_from_capture(&cap2, Some(0.5)).unwrap();
        assert_eq!(turn2.node_id, "custom");
        assert_eq!(turn2.loss_mask, vec![0, 0, 1, 0, 1]);
        assert_eq!(turn2.reward, Some(0.5));
        assert_eq!(turn2.metadata, cap2.metadata);
    }

    #[test]
    fn build_training_trace_checks_uniqueness_and_reward_length() {
        let cap = full_capture("s", 0);
        let mut cap2 = cap.clone();
        cap2.node_id = "node-2".to_string();

        let trace = build_training_trace(&[cap.clone(), cap2], &[Some(1.0), None]).unwrap();
        assert_eq!(trace.schema_version, TRAINING_TRACE_SCHEMA_VERSION);
        assert_eq!(trace.turns.len(), 2);
        assert_eq!(trace.turns[1].reward, None);
        assert!(validate_training_trace(&trace).is_ok());

        // rewards 长度不等报错
        assert!(build_training_trace(std::slice::from_ref(&cap), &[]).is_err());

        // 重复 node_id 报错
        let dup = build_training_trace(&[cap.clone(), cap], &[None, None]);
        let err = dup.unwrap_err();
        assert!(err.to_string().contains("重复 node_id"));
    }

    #[test]
    fn logprob_mode_defaults_and_serde_rename() {
        assert_eq!(LogprobMode::default(), LogprobMode::Unknown);
        assert_eq!(
            serde_json::to_string(&LogprobMode::Processed).unwrap(),
            "\"processed\""
        );
        assert_eq!(
            serde_json::to_string(&CaptureLevel::default()).unwrap(),
            "\"text\""
        );
        assert_eq!(TokenCapture::default().capture_level, CaptureLevel::Text);
        assert_eq!(TokenCapture::default().request, serde_json::json!({}));
    }

    #[test]
    fn training_trace_sidecar_roundtrip() {
        let _lock = crate::test_env_lock();
        let dir = tempfile::tempdir().expect("创建 tempdir 失败");
        std::env::set_var("SINOCODE_HOME", dir.path());
        crate::trace::reset_writers();

        let mut turn = valid_turn("trace-node");
        turn.metadata = serde_json::json!({"session_id": "trace-session"});
        crate::trace::record_training_turn(&turn);

        let mut turn2 = valid_turn("trace-node-2");
        turn2.metadata = serde_json::json!({"session_id": "trace-session"});
        turn2.reward = None;
        crate::trace::record_training_turn(&turn2);

        let path = crate::trace::trace_dir().join("trace-session.jsonl");
        assert!(path.exists(), "trace 侧车文件应存在");

        let turns = crate::trace::read_session("trace-session").unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].node_id, "trace-node");
        assert_eq!(turns[0].reward, Some(1.0));
        assert_eq!(turns[0].loss_mask, vec![0, 0, 0, 1, 1]);
        assert_eq!(turns[1].node_id, "trace-node-2");
        assert_eq!(turns[1].reward, None);

        // 缺 session_id 走缺省 "default"
        crate::trace::reset_writers();
        crate::trace::record_training_turn(&valid_turn("default-node"));
        assert!(crate::trace::trace_dir().join("default.jsonl").exists());

        // 坏行跳过，已有两行仍可读
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push_str("{\"node_id\":broken\n");
        std::fs::write(&path, content).unwrap();
        assert_eq!(
            crate::trace::read_session("trace-session").unwrap().len(),
            2
        );

        // 不存在的会话返回空表
        assert!(crate::trace::read_session("never-existed")
            .unwrap()
            .is_empty());

        crate::trace::reset_writers();
        std::env::remove_var("SINOCODE_HOME");
    }

    // ---- GRPO 组内优势 ----

    #[test]
    fn group_advantages_normalizes_and_skips_unscored() {
        let rewards = [Some(1.0), Some(0.0), None];
        let result = group_advantages(&rewards);
        assert_eq!(result.dropped, None);
        assert_eq!(result.scored, 2);

        // 均值 0.5，样本标准差 sqrt(0.5) ≈ 0.70711，优势 ±0.7070（eps 1e-4）
        let up = result.advantages[0].expect("已评分应有优势");
        let down = result.advantages[1].expect("已评分应有优势");
        assert!(up > 0.0, "高于均值的样本优势应为正，实际 {up}");
        assert!(down < 0.0, "低于均值的样本优势应为负，实际 {down}");
        assert!((up + down).abs() < 1e-9, "优势应零均值，实际 {}", up + down);
        assert!((up - 0.7070).abs() < 1e-3, "归一化幅值不对: {up}");
        // unscored 必须保持 None，不能被算成 0
        assert_eq!(result.advantages[2], None);
    }

    #[test]
    fn group_advantages_drops_all_unscored() {
        let result = group_advantages(&[None, None, None]);
        assert_eq!(result.dropped, Some(GroupDropReason::AllUnscored));
        assert_eq!(result.advantages, vec![None, None, None]);
        assert_eq!(result.scored, 0);
    }

    #[test]
    fn group_advantages_drops_zero_variance() {
        let result = group_advantages(&[Some(1.0), Some(1.0), Some(1.0)]);
        assert_eq!(result.dropped, Some(GroupDropReason::ZeroVariance));
        assert!(result.advantages.iter().all(|a| a.is_none()));
        assert_eq!(result.scored, 3);
    }

    #[test]
    fn group_advantages_drops_single_scored() {
        // 只有 1 个已评分：样本标准差分母为 0，不能硬算
        let result = group_advantages(&[Some(1.0), None, None]);
        assert_eq!(result.dropped, Some(GroupDropReason::TooFewScored));
        assert!(result.advantages.iter().all(|a| a.is_none()));
        assert_eq!(result.scored, 1);
    }

    #[test]
    fn group_advantages_tolerates_tiny_numeric_noise() {
        // 1e-17 级的抖动不算「有方差」，否则会除出天文数字的优势
        let result = group_advantages(&[Some(1.0), Some(1.0 + 1e-17)]);
        assert_eq!(result.dropped, Some(GroupDropReason::ZeroVariance));
    }
}
