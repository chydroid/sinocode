//! 持久化格式指纹门禁。
//!
//! 每个持久化根类型构造一份**确定性样本**（固定时间戳/路径/id），序列化后的
//! 字节形状取 SHA-256，与仓库内清单 `docs/persistence-schema.json` 比对。
//! 字段增删、`serde` 属性漂移（例如把 `skip_serializing_if` 去掉）都会让指纹变化，
//! 从而在普通 `cargo test` 里失败，而不是等到线上旧文件解析失败才暴露。
//!
//! 变更流程：
//! 1. 确认这是**有意的**格式变更，并递增对应类型的 `schema_version` 常量
//!    （无版本常量的类型——调度任务表——只更新清单）；
//! 2. 用显式开关刷新清单：
//!    `SINOCODE_UPDATE_PERSISTENCE_FINGERPRINTS=1 cargo test -p sinocode-core --test persistence_fingerprint`
//! 3. 在 PR/提交里单独 review 清单 diff（形状变化必须能在 diff 里看见）。
//!
//! 普通测试运行**绝不**改写清单：没有开关时只比对。

use serde_json::json;
use sha2::{Digest, Sha256};
use sinocode_core::agent::AgentState;
use sinocode_core::harness_intel::{TrainingTrace, TrainingTurn, TRAINING_TRACE_SCHEMA_VERSION};
use sinocode_core::scheduler::{DeliveryOutcome, DeliveryReceipt, ScheduleMode, ScheduledTask};
use sinocode_core::session::{SessionSnapshot, SessionStatus};
use sinocode_core::session_store::{SessionData, SESSION_JSONL_VERSION};
use sinocode_core::trajectory::{TrajectoryEvent, TrajectoryRecord, TRAJECTORY_SCHEMA_VERSION};
use sinocode_core::usage_accounting::{DailyUsageRecord, USAGE_SCHEMA_VERSION};
use sinocode_models::types::{ChatMessage, MessageContent};
use std::path::PathBuf;

const UPDATE_ENV: &str = "SINOCODE_UPDATE_PERSISTENCE_FINGERPRINTS";

/// 一条待比对的样本：清单 id + 版本常量（无版本为 None）+ 规范化 JSON。
struct Sample {
    id: &'static str,
    schema_version: Option<i64>,
    canonical_json: String,
}

fn fixed_time() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .expect("固定时间戳必须可解析")
        .with_timezone(&chrono::Utc)
}

fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

fn canonical<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("样本必须可序列化")
}

/// 会话持久化根类型（`SessionData`，会话 JSON 文件）。
///
/// 覆盖：消息稳定 id 注入钩子（`serialize_messages_with_ids`）、
/// `skip_serializing_if` 空集合省略（snapshots/task_events/entry_tree）。
fn session_data_sample() -> Sample {
    let mut data = SessionData::empty("sess-fingerprint");
    data.title = Some("fingerprint sample".to_string());
    data.created_at = fixed_time();
    data.updated_at = fixed_time();
    data.status = SessionStatus::Completed;
    data.messages = vec![ChatMessage {
        role: "user".to_string(),
        content: MessageContent::Text("hello fingerprint".to_string()),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: Some(1_767_225_600),
        id: Some("msg-0001".to_string()),
    }];
    // 快照走同一 `messages` 稳定 id 注入钩子：锁住空集合的形状。
    data.snapshots = vec![SessionSnapshot {
        id: serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"")
            .expect("固定快照 UUID 必须可解析"),
        created_at: fixed_time(),
        agent_state: AgentState::Idle,
        context_summary: "checkpoint".to_string(),
        user_messages: Vec::new(),
        last_user_input: None,
        messages: Vec::new(),
    }];
    Sample {
        id: "session_data",
        schema_version: Some(i64::from(SESSION_JSONL_VERSION)),
        canonical_json: canonical(&data),
    }
}

/// 轨迹 JSONL 记录：外壳（schema_version/seq/ts）+ 每个事件变体的 tagged 形状。
fn trajectory_sample() -> Sample {
    let mk = |seq: u64, event: TrajectoryEvent| TrajectoryRecord {
        schema_version: TRAJECTORY_SCHEMA_VERSION,
        seq,
        ts: 1_767_225_600_000,
        event,
    };
    let records = vec![
        mk(
            1,
            TrajectoryEvent::RunStart {
                session_id: "sess-fingerprint".to_string(),
                model: "deepseek-chat".to_string(),
                task: "fingerprint".to_string(),
            },
        ),
        mk(
            2,
            TrajectoryEvent::ModelUsage {
                provider: "deepseek".to_string(),
                model: "deepseek-chat".to_string(),
                prompt: 10,
                completion: 5,
                cache_hit: 4,
                cache_miss: 6,
                cost_usd: 0.001,
            },
        ),
        mk(
            3,
            TrajectoryEvent::TokenCapture {
                model: "deepseek-chat".to_string(),
                turn_iteration: 1,
                capture_level: "full".to_string(),
                prompt_token_count: 3,
                completion_token_count: 2,
                prompt_tokens: 3,
                completion_tokens: 2,
                warnings: vec!["sample".to_string()],
            },
        ),
        mk(
            4,
            TrajectoryEvent::ToolCall {
                name: "read_file".to_string(),
                duration_ms: 12,
                success: false,
                error: "not found".to_string(),
            },
        ),
        mk(5, TrajectoryEvent::TurnComplete { no_content: false }),
        mk(
            6,
            TrajectoryEvent::RunEnd {
                reason: "completed".to_string(),
            },
        ),
    ];
    Sample {
        id: "trajectory_record",
        schema_version: Some(i64::from(TRAJECTORY_SCHEMA_VERSION)),
        canonical_json: canonical(&records),
    }
}

/// 训练轨迹（侧车落盘）。
fn training_trace_sample() -> Sample {
    let trace = TrainingTrace {
        schema_version: TRAINING_TRACE_SCHEMA_VERSION,
        turns: vec![TrainingTurn {
            node_id: "node-1".to_string(),
            parent_node_id: None,
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![4, 5],
            per_token_logps: vec![-0.1, -0.2],
            loss_mask: vec![0, 0, 0, 1, 1],
            reward: Some(1.0),
            request: json!({ "temperature": 0.0, "stream": false }),
            response: json!({ "finish_reason": "stop" }),
            metadata: json!({ "source": "fingerprint" }),
        }],
    };
    Sample {
        id: "training_trace",
        schema_version: Some(i64::from(TRAINING_TRACE_SCHEMA_VERSION)),
        canonical_json: canonical(&trace),
    }
}

/// 用量账本：权威 JSONL 行 + 投影 schema 版本常量。
fn usage_accounting_sample() -> Sample {
    let record = DailyUsageRecord {
        ts: 1_767_225_600_000,
        source: "__cli__".to_string(),
        model: "deepseek-chat".to_string(),
        provider: "deepseek".to_string(),
        prompt: 10,
        completion: 5,
        cache_hit: 4,
        cache_miss: 6,
        total: 15,
        requests: 1,
        turn: true,
        cost_usd: 0.001,
        cache_reported: Some(true),
    };
    Sample {
        id: "usage_daily_record",
        schema_version: Some(i64::from(USAGE_SCHEMA_VERSION)),
        canonical_json: canonical(&record),
    }
}

fn scheduled_task_plain() -> ScheduledTask {
    ScheduledTask {
        id: "interval_1".to_string(),
        name: "fingerprint".to_string(),
        schedule: ScheduleMode::Interval {
            seconds: 60,
            description: "1m".to_string(),
        },
        command: "/status".to_string(),
        args: None,
        enabled: true,
        last_run: None,
        next_run: Some("2026-01-01T00:01:00Z".to_string()),
        run_count: 0,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        new_session: false,
        channel: None,
        last_delivery: None,
        delivery_history: Vec::new(),
    }
}

/// 调度任务表：无回执样本（必须**不写出** `last_delivery` / `delivery_history` 键）
/// 与有回执样本（锁住回执字段形状）。
fn scheduled_task_samples() -> Vec<Sample> {
    let plain = scheduled_task_plain();
    let plain_json = canonical(&plain);
    // 显式固化 #9 的兼容语义：没有回执时新键不得出现。
    for key in ["last_delivery", "delivery_history"] {
        assert!(
            !plain_json.contains(&format!("\"{key}\"")),
            "无回执的 ScheduledTask 不得序列化出 `{key}`（skip_serializing_if 被移除？\
             旧版本宿主读到的字节形状会变）"
        );
    }

    let mut with_receipt = scheduled_task_plain();
    with_receipt.last_delivery = Some(DeliveryReceipt {
        at: "2026-01-01T00:01:00Z".to_string(),
        outcome: DeliveryOutcome::Delivered,
        detail: None,
    });
    with_receipt.delivery_history = vec![DeliveryReceipt {
        at: "2026-01-01T00:01:00Z".to_string(),
        outcome: DeliveryOutcome::Busy,
        detail: Some("session busy".to_string()),
    }];
    vec![
        Sample {
            id: "scheduled_task_plain",
            schema_version: None,
            canonical_json: plain_json,
        },
        Sample {
            id: "scheduled_task_with_receipt",
            schema_version: None,
            canonical_json: canonical(&with_receipt),
        },
    ]
}

fn all_samples() -> Vec<Sample> {
    let mut samples = vec![
        session_data_sample(),
        trajectory_sample(),
        training_trace_sample(),
        usage_accounting_sample(),
    ];
    samples.extend(scheduled_task_samples());
    samples
}

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/persistence-schema.json")
}

fn load_manifest() -> serde_json::Value {
    let path = manifest_path();
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "缺少持久化指纹清单 {}（{}）。先创建清单骨架，再以 \
             {UPDATE_ENV}=1 运行本测试生成指纹。",
            path.display(),
            e
        )
    });
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("清单 {} 不是合法 JSON：{e}", path.display()))
}

#[test]
fn persistence_fingerprints_match_manifest() {
    let mut manifest = load_manifest();
    let update = std::env::var(UPDATE_ENV).ok().as_deref() == Some("1");
    let entries = manifest
        .get_mut("entries")
        .and_then(|v| v.as_array_mut())
        .expect("清单必须含 `entries` 数组");

    let mut failures = Vec::new();
    for sample in all_samples() {
        let actual = sha256_hex(&sample.canonical_json);
        let entry = entries
            .iter_mut()
            .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(sample.id))
            .unwrap_or_else(|| {
                panic!(
                    "清单缺少条目 `{}`。新增持久化根类型时必须同时登记：\
                     path / schema_version 常量位置 / 样本指纹。",
                    sample.id
                )
            });

        if let Some(version) = sample.schema_version {
            let recorded = entry
                .get("schema_version")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(|| panic!("条目 `{}` 缺少 schema_version", sample.id));
            if recorded != version {
                failures.push(format!(
                    "{}: 清单记录 schema_version={recorded}，代码常量={version}",
                    sample.id
                ));
            }
        }

        let recorded = entry
            .get("sha256")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if recorded != actual {
            if update {
                entry["sha256"] = serde_json::Value::String(actual.clone());
            } else {
                failures.push(format!(
                    "{}: 指纹不匹配\n  清单 {recorded}\n  实际 {actual}\n  规范化样本 {}",
                    sample.id, sample.canonical_json
                ));
            }
        }
    }

    if update {
        let mut text = serde_json::to_string_pretty(&manifest).expect("清单必须可序列化");
        text.push('\n');
        std::fs::write(manifest_path(), text).expect("清单写入失败");
        eprintln!(
            "已按 {UPDATE_ENV}=1 刷新持久化指纹清单：{}",
            manifest_path().display()
        );
        return;
    }

    assert!(
        failures.is_empty(),
        "持久化格式指纹不匹配（{} 项）：\n{}\n\n\
         若这是有意的字段形状变更：递增对应类型的 schema_version，并执行\n\
         {}={} cargo test -p sinocode-core --test persistence_fingerprint\n\
         刷新清单，review diff 后一并提交。普通测试运行不会改写清单。",
        failures.len(),
        failures.join("\n\n"),
        UPDATE_ENV,
        1
    );
}

/// 版本常量必须与清单一致：只递增常量、忘了刷新清单，同样要失败。
#[test]
fn persistence_schema_versions_are_nonzero() {
    const { assert!(SESSION_JSONL_VERSION >= 1) };
    const { assert!(TRAJECTORY_SCHEMA_VERSION >= 1) };
    const { assert!(TRAINING_TRACE_SCHEMA_VERSION >= 1) };
    const { assert!(USAGE_SCHEMA_VERSION >= 1) };
}
