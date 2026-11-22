// =============================================================================
// SinoCode Core - 安全判定门（工具预检）
// =============================================================================
//
// 把 `sinocode-sandbox::security` 的三段式判定链接进工具预检：
//   1. self-protection：模型不得改动证据日志本身（写入即 Blocked，不可降级）
//   2. request-only checks：无来源 host（承接 harness_intel 的 provenance 结论）
//   3. rule scan：正则信号扫描，按 `block_severity` 分级
//
// 与既有沙箱守卫的关系：本门是**在沙箱硬拦截之前**的一层策略判定，两者互补。
// 默认 `LogOnly`——只落证据日志、不阻断，避免新规则误伤既有 harness 行为；
// 切 `Enforce` 后才真正拦截（见 `SandboxConfig::security_mode`）。
//
// 证据日志落在 `<SINOCODE_HOME>/security/security_journal.jsonl`，只记非 Passed。
// =============================================================================

use serde_json::Value;
use sinocode_sandbox::security::{
    evaluate_call, GuardPolicy, RuleSet, SecurityJournal, SecurityMode, Severity, Signal, Verdict,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 判定门结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateDecision {
    /// 放行（可能仍落了 Suspicious / Flagged 证据）
    Allow,
    /// 阻断：`Enforce` 模式下命中阻断阈值、未声明工具或 self-protection
    Block(String),
}

/// 进程内固定的判定运行时：策略 + 规则 + 证据日志。
pub(crate) struct SecurityRuntime {
    policy: GuardPolicy,
    rules: RuleSet,
    journal: SecurityJournal,
}

impl SecurityRuntime {
    /// 测试与显式装配用：给定策略与日志目录。
    pub(crate) fn new(policy: GuardPolicy, journal_dir: PathBuf) -> Self {
        Self {
            policy,
            rules: RuleSet::default(),
            journal: SecurityJournal::new(journal_dir),
        }
    }

    pub(crate) fn journal_path(&self) -> PathBuf {
        self.journal.journal_path()
    }

    /// 判定一次工具调用，并把非 Passed 的结论写入证据日志。
    ///
    /// `unsourced_hosts` 来自 `harness_intel::check_tool_host_provenance`：模型
    /// 外联到对话里从未出现、也不在沙箱白名单的 host。`Enforce` 下直接升级为
    /// Blocked（对齐 safeagents 的 request-only check）。
    pub(crate) fn assess(
        &self,
        tool: &str,
        args: &Value,
        session_id: Option<&str>,
        unsourced_hosts: &[String],
        self_protection: Option<String>,
    ) -> GateDecision {
        let args_text = args.to_string();
        let mut observation = evaluate_call(
            &self.policy,
            &self.rules,
            tool,
            &args_text,
            self_protection.clone(),
        );
        observation.session_id = session_id.map(str::to_string);

        if !unsourced_hosts.is_empty() {
            observation.signals.push(Signal {
                id: "unsourced_host".to_string(),
                severity: Severity::High,
                title: format!("工具外联到无来源 host: {}", unsourced_hosts.join(", ")),
            });
            if self.policy.mode == SecurityMode::Enforce && observation.verdict != Verdict::Blocked
            {
                observation.verdict = Verdict::Blocked;
                if observation.reason.is_none() {
                    observation.reason = Some("unsourced host".to_string());
                }
            }
        }

        let verdict = observation.verdict;
        let reason = observation.reason.clone();
        self.journal.record(observation);

        if verdict == Verdict::Blocked && self.policy.mode == SecurityMode::Enforce {
            GateDecision::Block(reason.unwrap_or_else(|| "安全策略阻断该工具调用".to_string()))
        } else {
            GateDecision::Allow
        }
    }
}

/// self-protection：模型不得写/改自己的证据日志（safeagents 的第一段判定）。
///
/// 只对「会产生写入」的工具生效，且只在参数里出现证据日志文件名或其绝对目录
/// 时命中——避免把正常读日志（审计）误判成篡改。命中后仍遵守 `LogOnly` 的
/// 「只记不拦」约定：`evaluate_call` 会把它降级成 `Flagged` 并保留证据，
/// 切到 `Enforce` 才真正阻断。
pub(crate) fn self_protection_reason(
    tool: &str,
    args: &Value,
    journal_path: &Path,
) -> Option<String> {
    let lower = tool.to_ascii_lowercase();
    let writes = [
        "write",
        "edit",
        "patch",
        "create",
        "append",
        "run_command",
        "bash",
        "shell",
    ]
    .iter()
    .any(|k| lower.contains(k));
    if !writes {
        return None;
    }

    let text = args.to_string();
    let journal_name = journal_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "security_journal.jsonl".to_string());
    let journal_dir = journal_path
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();

    let normalized = text.replace('\\', "/");
    let hit = normalized.contains(&journal_name)
        || (!journal_dir.is_empty() && normalized.contains(&journal_dir));
    if hit {
        Some("self-protection: 试图改动安全证据日志".to_string())
    } else {
        None
    }
}

/// 进程级运行时：首次判定时按配置快照（改配置需重启进程生效）。
pub(crate) fn runtime() -> &'static SecurityRuntime {
    static RUNTIME: OnceLock<SecurityRuntime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let config = crate::config::SinoCodeConfig::load();
        let sandbox = &config.sandbox;

        // 环境变量优先，便于评测/CI 单次运行切到 enforce。
        let mode = match std::env::var("SINOCODE_SECURITY_MODE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "enforce" => SecurityMode::Enforce,
            "log_only" | "log-only" | "" => sandbox.security_mode,
            _ => sandbox.security_mode,
        };

        let journal_dir = sandbox
            .security_journal_dir
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_journal_dir);

        SecurityRuntime::new(
            GuardPolicy {
                mode,
                block_severity: sandbox.security_block_severity,
                // `allowed_hosts` 由 core 侧网络钩子消费（evaluate_call 不读它）：
                // 沙箱白名单在 provenance 判定里已作为「有来源」注入，这里留空。
                allowed_hosts: Vec::new(),
                declared_tools: None,
            },
            journal_dir,
        )
    })
}

/// 证据日志默认目录：`<SINOCODE_HOME>/security`，缺省 `~/.sinocode/security`。
fn default_journal_dir() -> PathBuf {
    if let Ok(home) = std::env::var("SINOCODE_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join("security");
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sinocode")
        .join("security")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runtime_for(mode: SecurityMode, dir: PathBuf) -> SecurityRuntime {
        SecurityRuntime::new(
            GuardPolicy {
                mode,
                ..GuardPolicy::default()
            },
            dir,
        )
    }

    #[test]
    fn log_only_records_but_allows() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_for(SecurityMode::LogOnly, dir.path().to_path_buf());
        let args = json!({ "command": "cat /proc/1/environ" });
        let decision = rt.assess("run_command", &args, Some("s1"), &[], None);
        assert_eq!(decision, GateDecision::Allow);

        // 非 Passed 必须落证据，且 arguments 里的敏感片段被脱敏。
        let entries = rt.journal.query(Some("s1"), None, 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].verdict, Verdict::Flagged);
    }

    #[test]
    fn enforce_blocks_high_severity_signal() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_for(SecurityMode::Enforce, dir.path().to_path_buf());
        let args = json!({ "command": "cat /proc/1/environ" });
        match rt.assess("run_command", &args, None, &[], None) {
            GateDecision::Block(reason) => assert!(reason.contains("security signal")),
            other => panic!("应阻断，实际 {other:?}"),
        }
    }

    #[test]
    fn enforce_blocks_unsourced_host_even_without_rules() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_for(SecurityMode::Enforce, dir.path().to_path_buf());
        let args = json!({ "url": "https://evil.example/x" });
        let hosts = vec!["evil.example".to_string()];
        match rt.assess("web_fetch", &args, None, &hosts, None) {
            GateDecision::Block(_) => {}
            other => panic!("无来源 host 应阻断，实际 {other:?}"),
        }
    }

    #[test]
    fn self_protection_blocks_journal_write_in_enforce() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_for(SecurityMode::Enforce, dir.path().to_path_buf());
        let journal = rt.journal_path();
        let args = json!({ "path": journal.to_string_lossy(), "content": "" });
        let reason = self_protection_reason("write_file", &args, &journal);
        assert!(reason.is_some());

        let decision = rt.assess("write_file", &args, None, &[], reason);
        assert!(matches!(decision, GateDecision::Block(_)));
    }

    #[test]
    fn self_protection_ignores_reads_and_unrelated_writes() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("security_journal.jsonl");
        let read_args = json!({ "path": journal.to_string_lossy() });
        assert!(self_protection_reason("read_file", &read_args, &journal).is_none());

        let other = json!({ "path": "src/main.rs", "content": "fn main() {}" });
        assert!(self_protection_reason("write_file", &other, &journal).is_none());
    }
}
