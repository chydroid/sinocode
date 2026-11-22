// =============================================================================
// sinocode-evals - 训练轨迹导出与脱敏
// =============================================================================
// 把 evals 报告与 full trace 侧车文件关联起来，导出 TRL/OpenEnv 可消费的
// JSONL。默认脱敏；reward=None 原样保留（unscored 不是 0 分）。
// =============================================================================

use crate::metrics::EvalReport;
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub out_dir: PathBuf,
    /// 默认 true；关闭仅在明确知情时允许。
    pub redact: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("training-traces"),
            redact: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub files: usize,
    pub turns: usize,
    pub redactions: usize,
    pub unscored: usize,
    pub skipped_invalid: usize,
}

fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn redaction_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}",
            r"(?i)(?:C:\\Users\\|/home/|/Users/)[A-Za-z0-9._-]+",
            r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
            r"(?i)\bBearer\s+[A-Za-z0-9._\-]+",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// 收集需要脱敏的字面量（密钥扫描 + 通用 PII 正则）。
///
/// 注意：必须对**反序列化后的字符串**扫描，而不是整段 JSON 文本——JSON 会把
/// Windows 路径的 `\` 转义成 `\\`，`C:\Users\alice` 这类模式在整段文本上匹配
/// 不到，脱敏就会漏掉用户名。对象 key 一并扫描（模型可能把密钥写进键名）。
pub fn collect_redactions(value: &Value) -> Vec<String> {
    let mut found = BTreeSet::new();
    collect_into(value, &mut found);
    found.into_iter().collect()
}

fn collect_into(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => collect_text(s, found),
        Value::Array(items) => {
            for item in items {
                collect_into(item, found);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                collect_text(key, found);
                collect_into(item, found);
            }
        }
        Value::Number(n) => collect_text(&n.to_string(), found),
        _ => {}
    }
}

fn collect_text(text: &str, found: &mut BTreeSet<String>) {
    for f in sinocode_core::secrets_scan::scan_text(text) {
        if !f.matched_text.is_empty() {
            found.insert(f.matched_text);
        }
    }
    for re in redaction_patterns() {
        for m in re.find_iter(text) {
            found.insert(m.as_str().to_string());
        }
    }
}

/// 递归替换字符串中的敏感字面量（含对象 key），返回替换次数。
pub fn scrub_value(value: &mut Value, redactions: &[String]) -> usize {
    let mut count = 0usize;
    match value {
        Value::String(s) => {
            for item in redactions {
                if !item.is_empty() && s.contains(item) {
                    count += s.matches(item).count();
                    *s = s.replace(item, "[REDACTED]");
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                count += scrub_value(item, redactions);
            }
        }
        Value::Object(map) => {
            // 逐项取出再写回：键名命中时改名，避免密钥藏在 key 里漏出。
            for (key, mut item) in std::mem::take(map) {
                count += scrub_value(&mut item, redactions);
                let mut new_key = key;
                for pattern in redactions {
                    if !pattern.is_empty() && new_key.contains(pattern.as_str()) {
                        count += new_key.matches(pattern.as_str()).count();
                        new_key = new_key.replace(pattern.as_str(), "[REDACTED]");
                    }
                }
                map.insert(new_key, item);
            }
        }
        _ => {}
    }
    count
}

/// 二次扫描：确认导出内容不含已知敏感字面量。
pub fn assert_no_residual_secrets(value: &Value, redactions: &[String]) -> Result<()> {
    let serialized = serde_json::to_string(value)?;
    if let Some(item) = redactions
        .iter()
        .find(|item| !item.is_empty() && serialized.contains(item.as_str()))
    {
        anyhow::bail!("脱敏后仍残留敏感字面量: {}", item);
    }
    Ok(())
}

fn tighten_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// 导出报告中所有存在 full trace 的 case。
pub fn export_training_traces(
    report: &EvalReport,
    options: &ExportOptions,
) -> Result<ExportSummary> {
    fs::create_dir_all(&options.out_dir)
        .with_context(|| format!("创建导出目录失败: {}", options.out_dir.display()))?;
    let mut summary = ExportSummary::default();

    for outcome in &report.cases {
        let mut turns = match sinocode_core::trace::read_session(&outcome.case_id) {
            Ok(turns) => turns,
            Err(e) => {
                tracing::debug!(case = %outcome.case_id, "无 full trace，跳过: {e}");
                continue;
            }
        };
        if turns.is_empty() {
            continue;
        }
        if outcome.score.is_none() {
            summary.unscored += 1;
        }

        let mut lines = Vec::with_capacity(turns.len());
        for turn in turns.drain(..) {
            if let Err(e) = sinocode_core::harness_intel::validate_training_turn(&turn) {
                tracing::warn!(case = %outcome.case_id, "跳过非法训练样本: {e}");
                summary.skipped_invalid += 1;
                continue;
            }
            let mut value = serde_json::to_value(&turn)?;
            // reward 镜像：None 必须保留为 JSON null，不可写成 0。
            value["reward"] = match outcome.score {
                Some(score) => Value::from(score),
                None => Value::Null,
            };
            // GRPO 组内优势（E2）：只在该组产生了有效信号时写入；丢弃的组保持
            // 字段缺失，下游据此排除而不是当成"优势 0"。
            if outcome.advantage.is_some() || outcome.group_id.is_some() {
                if !value.get("metadata").is_some_and(Value::is_object) {
                    value["metadata"] = serde_json::json!({});
                }
                if let Some(advantage) = outcome.advantage {
                    value["metadata"]["advantage"] = Value::from(advantage);
                }
                if let Some(group_id) = &outcome.group_id {
                    value["metadata"]["group_id"] = Value::from(group_id.as_str());
                }
            }
            if options.redact {
                let redactions = collect_redactions(&value);
                summary.redactions += scrub_value(&mut value, &redactions);
                assert_no_residual_secrets(&value, &redactions)?;
            }
            lines.push(serde_json::to_string(&value)?);
        }
        if lines.is_empty() {
            continue;
        }
        let stem = safe_name(&outcome.case_id);
        let path = options.out_dir.join(format!("{stem}.training_trace.jsonl"));
        fs::write(&path, format!("{}\n", lines.join("\n")))
            .with_context(|| format!("写出失败: {}", path.display()))?;
        tighten_permissions(&path);

        // 版本与来源元信息单独落一份：JSONL 每行是纯 `TrainingTurn`（下游 TRL /
        // OpenEnv 直接消费），不能混入非样本行；schema 版本因此放在旁路 meta 里，
        // 避免下游拿到一批「不知道是哪版结构」的样本。
        let meta = serde_json::json!({
            "schema_version": sinocode_core::harness_intel::TRAINING_TRACE_SCHEMA_VERSION,
            "case_id": outcome.case_id,
            "score": outcome.score,
            "advantage": outcome.advantage,
            "group_id": outcome.group_id,
            "turns": lines.len(),
            "redacted": options.redact,
            "exported_at": now_unix_seconds(),
        });
        let meta_path = options
            .out_dir
            .join(format!("{stem}.training_trace.meta.json"));
        fs::write(&meta_path, serde_json::to_string_pretty(&meta)?)
            .with_context(|| format!("写出元信息失败: {}", meta_path.display()))?;

        summary.files += 1;
        summary.turns += lines.len();
    }
    Ok(summary)
}

fn now_unix_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CaseOutcome, EvalMetrics};
    use crate::transcript::Transcript;

    /// `SINOCODE_HOME` 是进程级全局量，涉及它的用例必须串行。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn sample_report(case_id: &str, score: Option<f64>) -> EvalReport {
        EvalReport::from_outcomes(vec![CaseOutcome {
            case_id: case_id.to_string(),
            description: "样例".to_string(),
            success: score.is_some_and(|s| s >= 1.0),
            metrics: EvalMetrics::default(),
            score,
            advantage: None,
            group_id: None,
            checks: Vec::new(),
            error: None,
            transcript: Transcript::default(),
        }])
    }

    fn sample_turn(case_id: &str, prompt: &str) -> sinocode_core::harness_intel::TrainingTurn {
        sinocode_core::harness_intel::TrainingTurn {
            node_id: format!("{case_id}:0"),
            parent_node_id: None,
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![4, 5],
            per_token_logps: vec![-0.5, -0.25],
            loss_mask: vec![0, 0, 0, 1, 1],
            reward: None,
            request: serde_json::json!({ "messages": [{ "content": prompt }] }),
            response: serde_json::json!({ "content": "ok" }),
            metadata: serde_json::json!({ "session_id": case_id }),
        }
    }

    #[test]
    fn scrub_value_replaces_secrets_and_pii() {
        // 密钥扫描的 sk- 模式要求 40+ 位，用真实长度的假 key 才命中。
        let fake_key = "sk-abcdefghijklmnopqrstuvwxyz0123456789ABCDEF";
        let mut value = serde_json::json!({
            "prompt": format!("key {fake_key} email a@b.com home C:\\Users\\alice")
        });
        let redactions = collect_redactions(&value);
        assert!(redactions.iter().any(|s| s.contains(fake_key)));
        let n = scrub_value(&mut value, &redactions);
        assert!(n > 0);
        assert_no_residual_secrets(&value, &redactions).unwrap();
        let text = value["prompt"].as_str().unwrap();
        assert!(!text.contains(fake_key));
        assert!(!text.contains("a@b.com"));
        assert!(!text.contains("alice"));
    }

    #[test]
    fn export_writes_redacted_jsonl_and_keeps_unscored_reward_null() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let old_home = std::env::var("SINOCODE_HOME").ok();
        std::env::set_var("SINOCODE_HOME", home.path());
        sinocode_core::trace::reset_writers();

        let result = (|| -> Result<()> {
            sinocode_core::trace::record_training_turn(&sample_turn(
                "case-export",
                "contact alice@example.com",
            ));

            let out_dir = home.path().join("out");
            let summary = export_training_traces(
                &sample_report("case-export", None),
                &ExportOptions {
                    out_dir: out_dir.clone(),
                    redact: true,
                },
            )?;

            assert_eq!(summary.files, 1);
            assert_eq!(summary.turns, 1);
            assert_eq!(summary.unscored, 1);
            assert_eq!(summary.skipped_invalid, 0);
            assert!(summary.redactions > 0);

            let jsonl = std::fs::read_to_string(out_dir.join("case-export.training_trace.jsonl"))?;
            let line = jsonl.lines().next().expect("应写出一行");
            let value: Value = serde_json::from_str(line)?;
            // 未评分必须是 null，不能被 coerce 成 0。
            assert!(value["reward"].is_null());
            assert!(!line.contains("alice@example.com"));
            assert!(line.contains("[REDACTED]"));

            let meta: Value = serde_json::from_str(&std::fs::read_to_string(
                out_dir.join("case-export.training_trace.meta.json"),
            )?)?;
            assert_eq!(
                meta["schema_version"].as_u64().unwrap() as u32,
                sinocode_core::harness_intel::TRAINING_TRACE_SCHEMA_VERSION
            );
            assert!(meta["score"].is_null());
            Ok(())
        })();

        sinocode_core::trace::reset_writers();
        match old_home {
            Some(v) => std::env::set_var("SINOCODE_HOME", v),
            None => std::env::remove_var("SINOCODE_HOME"),
        }
        result.unwrap();
    }

    #[test]
    fn export_skips_case_without_trace() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let old_home = std::env::var("SINOCODE_HOME").ok();
        std::env::set_var("SINOCODE_HOME", home.path());
        sinocode_core::trace::reset_writers();

        let out_dir = home.path().join("out");
        let summary = export_training_traces(
            &sample_report("case-missing", Some(1.0)),
            &ExportOptions {
                out_dir,
                redact: true,
            },
        );

        match old_home {
            Some(v) => std::env::set_var("SINOCODE_HOME", v),
            None => std::env::remove_var("SINOCODE_HOME"),
        }
        let summary = summary.unwrap();
        assert_eq!(summary.files, 0);
        assert_eq!(summary.turns, 0);
    }
}
