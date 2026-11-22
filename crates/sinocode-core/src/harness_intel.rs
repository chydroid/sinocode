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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureLevel {
    /// 只有文本与用量，无 token id（默认，兼容所有 provider）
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
        };
        cap.merge_chunk(None, Some(vec![2]), Some(vec![-0.5]));
        cap.merge_chunk(None, Some(vec![3]), None);
        cap.validate();
        assert!(cap.warnings.contains(&"logprob_misalign".to_string()));
        assert!(!cap.is_trainable());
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
        };
        cap.validate();
        assert!(cap.warnings.contains(&"logprob_misalign".to_string()));
    }
}
