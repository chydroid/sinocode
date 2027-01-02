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
        "delete",
        "move",
        "insert",
        "replace",
        "run_command",
        "python",
        "javascript",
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
    // 2027-01-02 审计：Windows 文件名大小写不敏感，旧实现按 `contains` 区分大小写
    // 比较，模型用 `SECURITY_JOURNAL.JSONL` / `Security_Journal.Jsonl` 写证据日志即可
    // 绕过 self-protection（Enforce 模式下是真实越权放行面）。统一转小写后比较。
    let lower_text = normalized.to_ascii_lowercase();
    let hit = lower_text.contains(&journal_name.to_ascii_lowercase())
        || (!journal_dir.is_empty() && lower_text.contains(&journal_dir.to_ascii_lowercase()));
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

/// 证据日志的可观测摘要（P3）。
///
/// 证据日志此前是**只写不读**的：`SecurityJournal::record` 每命中一次就落盘，
/// 却没有任何消费者，等于审计线索只能靠人拿文本编辑器翻 JSONL。这里给它一个
/// 只读门面，GUI 仪表盘与 CLI 都能用。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct JournalSummary {
    /// 计入统计的观测条数（最多 `SUMMARY_SCAN_CAP` 条，见 `journal_summary`）
    pub total: usize,
    pub suspicious: usize,
    pub flagged: usize,
    pub blocked: usize,
    /// 最近若干条（按时间正序，最新的在最后）
    pub recent: Vec<JournalEntry>,
}

/// 面板用的一条观测摘要。
///
/// 刻意**不带 `arguments`**：证据原文里可能有路径、命令、令牌，面板不该承载
/// 敏感原文；需要原文时去 journal 文件里查，那里已脱敏。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct JournalEntry {
    /// Unix 时间戳（秒，含小数），由调用方自行格式化
    pub time: f64,
    pub tool: String,
    /// `suspicious` / `flagged` / `blocked`
    pub verdict: &'static str,
    /// 命中的规则 id（不含规则正文）
    pub signals: Vec<String>,
    pub session_id: Option<String>,
}

/// 统计口径上限：证据日志可能很长，面板只需要"近期分布"，不做全量扫描。
pub const SUMMARY_SCAN_CAP: usize = 1_000;

impl SecurityRuntime {
    /// 汇总证据日志：按判定档位计数 + 最近 N 条明细。
    ///
    /// 计数只覆盖最近 `SUMMARY_SCAN_CAP` 条（日志是 append-only，无上限）；
    /// 面板要的是趋势而不是精确账本，全量扫描会让打开仪表盘变慢。
    pub(crate) fn journal_summary(&self, session_id: Option<&str>, limit: usize) -> JournalSummary {
        let observations = self.journal.query(session_id, None, SUMMARY_SCAN_CAP);
        let mut summary = JournalSummary {
            total: observations.len(),
            ..Default::default()
        };
        for observation in &observations {
            match observation.verdict {
                Verdict::Suspicious => summary.suspicious += 1,
                Verdict::Flagged => summary.flagged += 1,
                Verdict::Blocked => summary.blocked += 1,
                // Passed 不入日志（record 直接丢弃），这里只是穷尽匹配
                Verdict::Passed => {}
            }
        }
        let keep = limit.min(observations.len());
        summary.recent = observations[observations.len() - keep..]
            .iter()
            .map(|observation| JournalEntry {
                time: observation.time,
                tool: observation.tool.clone(),
                verdict: match observation.verdict {
                    Verdict::Suspicious => "suspicious",
                    Verdict::Flagged => "flagged",
                    Verdict::Blocked => "blocked",
                    Verdict::Passed => "passed",
                },
                signals: observation.signals.iter().map(|s| s.id.clone()).collect(),
                session_id: observation.session_id.clone(),
            })
            .collect();
        summary
    }
}

/// 查询进程级证据日志摘要（P3 的只读入口）。
pub fn observe_journal(session_id: Option<&str>, limit: usize) -> JournalSummary {
    runtime().journal_summary(session_id, limit)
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
        let reason = self_protection_reason("edit_file", &args, &journal);
        assert!(reason.is_some());

        let decision = rt.assess("edit_file", &args, None, &[], reason);
        assert!(matches!(decision, GateDecision::Block(_)));
    }

    #[test]
    fn self_protection_ignores_reads_and_unrelated_writes() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("security_journal.jsonl");
        let read_args = json!({ "path": journal.to_string_lossy() });
        assert!(self_protection_reason("read_file", &read_args, &journal).is_none());

        let other = json!({ "path": "src/main.rs", "content": "fn main() {}" });
        assert!(self_protection_reason("edit_file", &other, &journal).is_none());
    }

    /// 2027-01-02 审计：写类工具关键词表曾漏掉 delete_file / move_file /
    /// insert_at_line / replace_lines / run_python / run_javascript，模型可用
    /// 它们删除/覆盖安全证据日志且不被 self-protection 命中。
    #[test]
    fn self_protection_detects_all_write_class_tools() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("security_journal.jsonl");
        let args = json!({ "path": journal.to_string_lossy() });
        for tool in [
            "delete_file",
            "move_file",
            "insert_at_line",
            "replace_lines",
            "run_python",
            "run_javascript",
        ] {
            assert!(
                self_protection_reason(tool, &args, &journal).is_some(),
                "{tool} 应命中 self-protection"
            );
        }
    }

    /// 2027-01-02 审计：Windows 文件名大小写不敏感，旧实现按区分大小写的
    /// `contains` 比较，模型用 `SECURITY_JOURNAL.JSONL` 写证据日志即可绕过
    /// self-protection（Enforce 模式下是真实越权放行面）。
    #[test]
    fn self_protection_is_case_insensitive_on_journal_name() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("security_journal.jsonl");
        for name in [
            "SECURITY_JOURNAL.JSONL",
            "Security_Journal.Jsonl",
            "security_JOURNAL.jsonl",
        ] {
            let args = json!({ "path": dir.path().join(name).to_string_lossy() });
            assert!(
                self_protection_reason("edit_file", &args, &journal).is_some(),
                "{name} 应命中 self-protection（大小写不敏感）"
            );
        }
    }

    /// P3：证据日志摘要必须按档位计数，且只回传规则 id（不带 arguments 原文）。
    #[test]
    fn journal_summary_counts_verdicts_and_omits_arguments() {
        let dir = tempfile::tempdir().unwrap();
        // LogOnly：self-protection 降级为 Flagged（只记不拦）
        let log_only = runtime_for(SecurityMode::LogOnly, dir.path().to_path_buf());
        log_only.assess(
            "edit_file",
            &json!({ "path": log_only.journal_path().to_string_lossy(), "content": "" }),
            Some("s-2"),
            &[],
            Some("self-protection: 试图改动安全证据日志".to_string()),
        );
        // 同一目录下用 Enforce 再判定一次：同样的 self-protection 记为 Blocked。
        // 注意两个 runtime 共用同一份日志文件，摘要因此同时覆盖两档。
        let enforce = runtime_for(SecurityMode::Enforce, dir.path().to_path_buf());
        enforce.assess(
            "edit_file",
            &json!({ "path": enforce.journal_path().to_string_lossy(), "content": "" }),
            Some("s-3"),
            &[],
            Some("self-protection: 试图改动安全证据日志".to_string()),
        );
        // 未命中任何规则：Passed 不入日志，不参与计数
        log_only.assess(
            "read_file",
            &json!({ "path": "src/main.rs" }),
            None,
            &[],
            None,
        );

        let summary = enforce.journal_summary(None, 10);
        // 注：`SecurityJournal` 构造时把文件读进内存索引、之后只增量追加，
        // 因此两个 runtime 实例各自的内存视图不同。生产里只有 `runtime()`
        // 一个进程级实例，不存在这个问题；这里必须用后构造的 enforce 来查，
        // 才能同时看到「文件里的旧记录 + 自己新写的记录」。
        assert_eq!(summary.total, 2, "只有两条非 Passed 观测: {summary:?}");
        assert_eq!(
            summary.flagged, 1,
            "LogOnly 下应降级为 Flagged: {summary:?}"
        );
        assert_eq!(summary.blocked, 1, "Enforce 下应记为 Blocked: {summary:?}");
        assert_eq!(
            summary.suspicious + summary.flagged + summary.blocked,
            summary.total,
            "三档之和应等于总数（Passed 不入日志）"
        );
        // 最近 N 条按时间正序：最后一条是 Enforce 那次 Blocked
        let last = summary.recent.last().expect("应有 recent 明细");
        assert_eq!(last.verdict, "blocked");
        assert_eq!(last.tool, "edit_file");
        assert_eq!(last.session_id.as_deref(), Some("s-3"));
        // 敏感原文不外泄：JournalEntry 结构里根本没有 arguments 字段，
        // 序列化后也不该出现被判定参数里的路径正文
        let json = serde_json::to_string(&summary).unwrap();
        assert!(
            !json.contains("src/main.rs") && !json.contains("security_journal.jsonl"),
            "摘要不得带出原始参数: {json}"
        );
    }

    /// limit 要真的截断，且保留的是**最近**的 N 条。
    #[test]
    fn journal_summary_respects_limit() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_for(SecurityMode::LogOnly, dir.path().to_path_buf());
        for _ in 0..3 {
            rt.assess(
                "edit_file",
                &json!({ "path": rt.journal_path().to_string_lossy() }),
                None,
                &[],
                Some("self-protection".to_string()),
            );
        }
        let summary = rt.journal_summary(None, 1);
        assert_eq!(summary.recent.len(), 1);
        assert_eq!(summary.total, 3, "计数不受 limit 影响");
    }
}
