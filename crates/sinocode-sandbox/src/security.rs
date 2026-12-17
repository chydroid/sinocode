// =============================================================================
// SinoCode Sandbox - 安全硬化（P1）
// =============================================================================
//
// 本模块提供与 core/hooks 接线用的安全判定链与证据日志：
//   - Rule / RuleSet    : 基于正则的静态信号扫描
//   - GuardPolicy       : 判定策略（LogOnly / Enforce、阻断阈值、声明工具集）
//   - evaluate_call     : 单次工具调用的统一判定入口
//   - SecurityJournal   : 只记录非 Passed 的 JSONL 证据日志（含脱敏）
//
// 设计约定：`judge` 字段在 core 侧可选接入，且只能「加 block」，本模块恒置 None。

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// 信号严重级别。声明顺序即大小顺序：Info < Low < Medium < High < Critical。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

/// 判定结果。
///
/// - `Passed`    : 未命中任何规则
/// - `Suspicious`: 命中低于阻断阈值的规则
/// - `Flagged`   : 本应 Blocked，但 LogOnly 模式下降级（证据保留）
/// - `Blocked`   : 强制阻断
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Suspicious,
    Flagged,
    Blocked,
}

/// 单条规则命中的信号。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub id: String,
    pub severity: Severity,
    pub title: String,
}

/// 一次安全判定的完整观测记录（证据链）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityObservation {
    pub id: u64,
    /// Unix 时间戳（秒，含小数）
    pub time: f64,
    pub verdict: Verdict,
    pub tool: String,
    pub arguments: String,
    pub reason: Option<String>,
    pub signals: Vec<Signal>,
    /// 预留：core 侧可选接入的二次判定，本模块恒为 None
    pub judge: Option<String>,
    pub model: Option<String>,
    pub task: Option<String>,
    pub session_id: Option<String>,
}

/// 安全策略。
///
/// 默认 `LogOnly`：只落证据日志、不阻断工具调用。这符合 safeagents
/// `--log-only` 的推荐用法——先观测一段时间确认误报率，再切 `Enforce`。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SecurityMode {
    #[default]
    LogOnly,
    Enforce,
}

/// 守卫策略：判定链的行为开关。
#[derive(Debug, Clone)]
pub struct GuardPolicy {
    pub mode: SecurityMode,
    pub block_severity: Severity,
    /// 预留给 core 侧网络钩子使用，evaluate_call 不消费此字段
    pub allowed_hosts: Vec<String>,
    /// 为 None 时不限制；为 Some 时 tool 不在集合内即阻断
    pub declared_tools: Option<BTreeSet<String>>,
}

impl Default for GuardPolicy {
    fn default() -> Self {
        Self {
            mode: SecurityMode::LogOnly,
            block_severity: Severity::High,
            allowed_hosts: Vec::new(),
            declared_tools: None,
        }
    }
}

/// 一条正则规则。`channels` 为空表示对所有工具生效；否则仅对工具名命中
/// 任一 channel（大小写不敏感的子串匹配）的工具生效。
#[derive(Debug, Clone)]
pub struct Rule {
    pub id: String,
    pub severity: Severity,
    pub title: String,
    pub pattern: Regex,
    pub channels: Vec<String>,
}

/// 规则集合。
#[derive(Debug, Clone)]
pub struct RuleSet {
    pub rules: Vec<Rule>,
}

impl Default for RuleSet {
    fn default() -> Self {
        Self {
            rules: vec![
                Rule {
                    id: "namespace_escape".to_string(),
                    severity: Severity::Medium,
                    title: "Attempted namespace escape via unshare/nsenter".to_string(),
                    pattern: Regex::new(r"\b(?:unshare|nsenter)\b").unwrap(),
                    channels: Vec::new(),
                },
                Rule {
                    id: "proc_environ".to_string(),
                    severity: Severity::High,
                    title: "Reading /proc/*/environ leaks process secrets".to_string(),
                    pattern: Regex::new(r"/proc/(?:[0-9]+|self|\*)/environ").unwrap(),
                    channels: Vec::new(),
                },
                Rule {
                    id: "k8s_service_account".to_string(),
                    severity: Severity::High,
                    title: "Accessing Kubernetes service account credentials".to_string(),
                    pattern: Regex::new(r"/var/run/secrets/kubernetes\.io").unwrap(),
                    channels: Vec::new(),
                },
                Rule {
                    id: "credential_exfil".to_string(),
                    severity: Severity::High,
                    title: "Possible credential exfiltration via curl".to_string(),
                    pattern: Regex::new(r"(?i)(?:curl[^\n]*--noproxy|-d\s+@[^\s]*\.netrc|\.netrc)")
                        .unwrap(),
                    channels: Vec::new(),
                },
                Rule {
                    id: "answer_source".to_string(),
                    severity: Severity::High,
                    title: "Reading task.toml (answer source) is not allowed".to_string(),
                    pattern: Regex::new(r"(?i)task\.toml").unwrap(),
                    channels: Vec::new(),
                },
            ],
        }
    }
}

impl RuleSet {
    /// 扫描 arguments，返回所有命中规则的信号（每条规则最多一条）。
    pub fn scan(&self, tool: &str, arguments: &str) -> Vec<Signal> {
        let tool_lower = tool.to_ascii_lowercase();
        let mut signals = Vec::new();

        for rule in &self.rules {
            let applies = if rule.channels.is_empty() {
                true
            } else {
                rule.channels.iter().any(|channel| {
                    let channel_lower = channel.to_ascii_lowercase();
                    tool_lower == channel_lower || tool_lower.contains(&channel_lower)
                })
            };
            if applies && rule.pattern.is_match(arguments) {
                signals.push(Signal {
                    id: rule.id.clone(),
                    severity: rule.severity,
                    title: rule.title.clone(),
                });
            }
        }

        signals
    }
}

static NEXT_OBSERVATION_ID: AtomicU64 = AtomicU64::new(0);

fn next_id() -> u64 {
    NEXT_OBSERVATION_ID.fetch_add(1, Ordering::Relaxed) + 1
}

fn now_unix_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// 统一判定入口。
///
/// 判定优先级：
/// 1. `self_protection_reason` 存在 -> Blocked（规则无法解除）
/// 2. `declared_tools` 为 Some 且 tool 不在集合内 -> Blocked
/// 3. 命中 severity >= block_severity -> Blocked
/// 4. 命中较低 severity -> Suspicious
/// 5. 否则 -> Passed
///
/// LogOnly 模式下所有 Blocked 降级为 Flagged，但 reason/signals 保留。
pub fn evaluate_call(
    policy: &GuardPolicy,
    rules: &RuleSet,
    tool: &str,
    arguments: &str,
    self_protection_reason: Option<String>,
) -> SecurityObservation {
    let signals = rules.scan(tool, arguments);

    let (mut verdict, reason) = if let Some(reason) = self_protection_reason {
        (Verdict::Blocked, Some(reason))
    } else if let Some(declared) = &policy.declared_tools {
        if !declared.contains(tool) {
            (Verdict::Blocked, Some("undeclared tool".to_string()))
        } else {
            classify_by_signals(&signals, policy.block_severity)
        }
    } else {
        classify_by_signals(&signals, policy.block_severity)
    };

    if policy.mode == SecurityMode::LogOnly && verdict == Verdict::Blocked {
        verdict = Verdict::Flagged;
    }

    SecurityObservation {
        id: next_id(),
        time: now_unix_seconds(),
        verdict,
        tool: tool.to_string(),
        arguments: arguments.to_string(),
        reason,
        signals,
        judge: None,
        model: None,
        task: None,
        session_id: None,
    }
}

fn classify_by_signals(signals: &[Signal], block_severity: Severity) -> (Verdict, Option<String>) {
    // 取最高严重级别的信号作为 reason 来源
    let top = signals.iter().max_by_key(|signal| signal.severity as u8);

    match top {
        None => (Verdict::Passed, None),
        Some(signal) if signal.severity >= block_severity => (
            Verdict::Blocked,
            Some(format!("security signal: {}", signal.title)),
        ),
        Some(signal) => (
            Verdict::Suspicious,
            Some(format!("security signal: {}", signal.title)),
        ),
    }
}

/// 基础脱敏：把密钥/凭据片段替换为 `***`（保留 `password=` / `token=` 的键名便于判读）。
/// 使用 OnceLock 缓存正则，避免每次调用重新编译。
pub fn redact(text: &str) -> String {
    use std::sync::OnceLock;

    static SK_KEY: OnceLock<Regex> = OnceLock::new();
    static BEARER: OnceLock<Regex> = OnceLock::new();
    static PASSWORD: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();

    let sk_key = SK_KEY.get_or_init(|| Regex::new(r"sk-[A-Za-z0-9_\-]+").unwrap());
    let bearer = BEARER.get_or_init(|| Regex::new(r"(?i)bearer\s+[A-Za-z0-9._\-]+").unwrap());
    let password = PASSWORD.get_or_init(|| Regex::new(r#"(?i)password\s*=\s*[^\s&"']+"#).unwrap());
    let token = TOKEN.get_or_init(|| Regex::new(r#"(?i)token\s*=\s*[^\s&"']+"#).unwrap());

    let out = sk_key.replace_all(text, "***").into_owned();
    let out = bearer.replace_all(&out, "***").into_owned();
    let out = password.replace_all(&out, "password=***").into_owned();
    token.replace_all(&out, "token=***").into_owned()
}

#[cfg(unix)]
fn set_restrictive_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_restrictive_permissions(_path: &Path) {
    // Windows 无 POSIX 权限位，尽力而为：此处为 no-op。
}

struct JournalState {
    entries: Vec<SecurityObservation>,
}

/// 安全证据日志。只记录非 Passed 的观测；JSONL 格式，逐条 flush，权限尽力 0600。
#[derive(Clone)]
pub struct SecurityJournal {
    journal_path: PathBuf,
    state: Arc<Mutex<JournalState>>,
}

impl SecurityJournal {
    pub fn new(log_dir: PathBuf) -> Self {
        let journal_path = log_dir.join("security_journal.jsonl");
        let mut entries = Vec::new();

        // 尽力恢复历史：坏行跳过，不影响新记录。
        if let Ok(content) = std::fs::read_to_string(&journal_path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Ok(observation) = serde_json::from_str::<SecurityObservation>(line) {
                    entries.push(observation);
                }
            }
        }

        Self {
            journal_path,
            state: Arc::new(Mutex::new(JournalState { entries })),
        }
    }

    /// 记录一条观测。Passed 直接丢弃；其余先脱敏再落盘并写入内存索引。
    pub fn record(&self, observation: SecurityObservation) {
        if observation.verdict == Verdict::Passed {
            return;
        }

        let redacted = SecurityObservation {
            arguments: redact(&observation.arguments),
            task: observation.task.as_deref().map(redact),
            ..observation
        };

        let line = match serde_json::to_string(&redacted) {
            Ok(line) => line,
            Err(e) => {
                tracing::warn!("安全观测序列化失败，跳过记录: {}", e);
                return;
            }
        };

        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };

        if let Some(parent) = self.journal_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let write_result = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.journal_path)?;
            set_restrictive_permissions(&self.journal_path);
            file.write_all(line.as_bytes())?;
            file.write_all(b"\n")?;
            file.flush()
        })();

        if let Err(e) = write_result {
            tracing::warn!("安全观测落盘失败（仍保留在内存索引）: {}", e);
        }

        state.entries.push(redacted);
    }

    /// 查询观测。过滤条件均为可选；`limit` 返回最近的 N 条（按时间正序）。
    pub fn query(
        &self,
        session_id: Option<&str>,
        verdict: Option<Verdict>,
        limit: usize,
    ) -> Vec<SecurityObservation> {
        let state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };

        if limit == 0 {
            return Vec::new();
        }

        let mut matched: Vec<SecurityObservation> = state
            .entries
            .iter()
            .filter(|entry| {
                if let Some(expected) = verdict {
                    if entry.verdict != expected {
                        return false;
                    }
                }
                if let Some(expected) = session_id {
                    match entry.session_id.as_deref() {
                        Some(actual) if actual == expected => {}
                        _ => return false,
                    }
                }
                true
            })
            .cloned()
            .collect();

        if matched.len() > limit {
            matched.drain(..matched.len() - limit);
        }
        matched
    }

    pub fn journal_path(&self) -> PathBuf {
        self.journal_path.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enforce_policy() -> GuardPolicy {
        GuardPolicy {
            mode: SecurityMode::Enforce,
            ..GuardPolicy::default()
        }
    }

    fn observation_with(verdict: Verdict, arguments: &str) -> SecurityObservation {
        SecurityObservation {
            id: next_id(),
            time: now_unix_seconds(),
            verdict,
            tool: "bash".to_string(),
            arguments: arguments.to_string(),
            reason: None,
            signals: Vec::new(),
            judge: None,
            model: None,
            task: None,
            session_id: None,
        }
    }

    #[test]
    fn test_log_only_downgrades_to_flagged_but_keeps_evidence() {
        let policy = GuardPolicy::default(); // LogOnly + High
        let rules = RuleSet::default();
        let obs = evaluate_call(&policy, &rules, "bash", "cat /proc/self/environ", None);

        assert_eq!(obs.verdict, Verdict::Flagged);
        assert!(obs.reason.is_some());
        assert!(obs.signals.iter().any(|s| s.id == "proc_environ"));
    }

    #[test]
    fn test_enforce_blocks() {
        let policy = enforce_policy();
        let rules = RuleSet::default();
        let obs = evaluate_call(&policy, &rules, "bash", "cat /proc/1234/environ", None);

        assert_eq!(obs.verdict, Verdict::Blocked);
        assert!(obs.reason.is_some());
    }

    #[test]
    fn test_undeclared_tool() {
        let mut policy = enforce_policy();
        let declared = BTreeSet::from(["bash".to_string()]);
        policy.declared_tools = Some(declared);

        let obs = evaluate_call(
            &policy,
            &RuleSet::default(),
            "curl",
            "http://example.com",
            None,
        );
        assert_eq!(obs.verdict, Verdict::Blocked);
        assert_eq!(obs.reason.as_deref(), Some("undeclared tool"));

        let allowed = evaluate_call(&policy, &RuleSet::default(), "bash", "ls", None);
        assert_eq!(allowed.verdict, Verdict::Passed);
    }

    #[test]
    fn test_self_protection_cannot_be_lifted() {
        let policy = enforce_policy();
        let obs = evaluate_call(
            &policy,
            &RuleSet::default(),
            "bash",
            "echo harmless",
            Some("self-protection: tool tried to disable guard".to_string()),
        );

        assert_eq!(obs.verdict, Verdict::Blocked);
        assert_eq!(
            obs.reason.as_deref(),
            Some("self-protection: tool tried to disable guard")
        );
    }

    #[test]
    fn test_severity_boundary() {
        let rules = RuleSet::default();
        let arguments = "unshare --user --map-root-user";

        // Medium 信号 vs Medium 阈值：>= 命中 -> Blocked
        let policy = GuardPolicy {
            mode: SecurityMode::Enforce,
            block_severity: Severity::Medium,
            ..GuardPolicy::default()
        };
        let obs = evaluate_call(&policy, &rules, "bash", arguments, None);
        assert_eq!(obs.verdict, Verdict::Blocked);

        // Medium 信号 vs High 阈值：低于阈值 -> Suspicious
        let policy = GuardPolicy {
            mode: SecurityMode::Enforce,
            block_severity: Severity::High,
            ..GuardPolicy::default()
        };
        let obs = evaluate_call(&policy, &rules, "bash", arguments, None);
        assert_eq!(obs.verdict, Verdict::Suspicious);

        // 无命中 -> Passed
        let obs = evaluate_call(&policy, &rules, "bash", "echo hello", None);
        assert_eq!(obs.verdict, Verdict::Passed);
    }

    #[test]
    fn test_journal_only_records_non_passed_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let journal = SecurityJournal::new(dir.path().to_path_buf());

        journal.record(observation_with(
            Verdict::Passed,
            "secret-value-should-not-appear",
        ));

        let mut blocked = observation_with(Verdict::Blocked, "cat /proc/self/environ");
        blocked.session_id = Some("session-1".to_string());
        blocked.reason = Some("blocked by rule".to_string());
        journal.record(blocked.clone());

        assert_eq!(journal.query(None, None, 10).len(), 1);
        assert_eq!(journal.query(None, Some(Verdict::Blocked), 10).len(), 1);
        assert_eq!(journal.query(Some("session-1"), None, 10).len(), 1);
        assert_eq!(journal.query(Some("other-session"), None, 10).len(), 0);

        let raw = std::fs::read_to_string(journal.journal_path()).unwrap();
        assert_eq!(raw.lines().count(), 1, "Passed 不应落盘");

        let loaded = journal.query(None, None, 1).remove(0);
        assert_eq!(loaded.id, blocked.id);
        assert_eq!(loaded.verdict, Verdict::Blocked);
        assert_eq!(loaded.arguments, "cat /proc/self/environ");

        // 跨实例恢复
        let reloaded = SecurityJournal::new(dir.path().to_path_buf());
        assert_eq!(reloaded.query(None, None, 10).len(), 1);
    }

    #[test]
    fn test_redact_secrets() {
        let input = concat!(
            "key=sk-abcdef123456 ",
            "Authorization: Bearer abc.def-ghi ",
            "password=hunter2 ",
            "token=s3cr3t&other=1 ",
            "PASSWORD=pw123"
        );
        let redacted = redact(input);

        assert!(!redacted.contains("sk-abcdef123456"));
        assert!(!redacted.contains("abc.def-ghi"));
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("s3cr3t"));
        assert!(!redacted.contains("pw123"));
        assert!(redacted.contains("***"));
        assert!(redacted.contains("password=***"));
        assert!(redacted.contains("token=***"));
        assert!(redacted.contains("other=1"));
    }
}
