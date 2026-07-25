// =============================================================================
// CnCoder Models - 跨 Provider 消费账本 (Provider Activity Ledger)
// =============================================================================
// 借鉴 jcode `provider_activity.rs`：
// - 维护跨 provider、跨进程共享的消费账本
// - 按日/月/全部三档统计 USD 消费
// - 持久化到 ~/.cncoder/provider_activity.json，跨进程共享
// - 日期变更时自动滚动消费桶（重置日/月消费）
//
// 解决的问题：
//   cncoder 仅有 per-session 的 total_cost_usd，无跨会话、跨 provider 的消费聚合。
//   用户无法查看"今天用了多少钱"、"这个 provider 本月消费多少"。
//   本模块提供进程级、持久化的消费追踪，支持多 provider 聚合统计。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use chrono::{DateTime, Utc};
use tracing::debug;

/// 单个 Provider 的消费统计（借鉴 jcode `ProviderSpend`）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderSpend {
    /// 当日日期（"2026-07-24"）
    pub day_date: String,
    /// 当日消费（USD）
    pub day_usd: f64,
    /// 当月（"2026-07"）
    pub month: String,
    /// 当月消费（USD）
    pub month_usd: f64,
    /// 历史总消费（USD）
    pub all_time_usd: f64,
}

/// 单个 Provider 的活动记录（借鉴 jcode `ProviderActivityEntry`）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityEntry {
    /// 最后使用时间（Unix 秒）
    pub last_used_unix_secs: Option<u64>,
    /// 消费统计
    pub spend: Option<ProviderSpend>,
}

/// 消费账本快照（借鉴 jcode `ProviderActivityStore`）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityStore {
    /// provider_key -> 活动记录
    pub entries: HashMap<String, ProviderActivityEntry>,
    /// 最后持久化时间
    pub last_persisted_at: Option<DateTime<Utc>>,
}

/// 进程级全局账本
static STORE: Mutex<Option<ProviderActivityStore>> = Mutex::new(None);

/// 持久化文件路径
fn ledger_path() -> std::path::PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".cncoder").join("provider_activity.json")
}

/// 获取今天的日期字符串
fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 获取当月字符串
fn month_string() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

/// 确保账本已加载到内存（借鉴 jcode `with_fresh_store`）
fn ensure_loaded() {
    let mut store = STORE.lock().expect("ProviderActivity mutex poisoned");
    if store.is_none() {
        let loaded = load_from_disk().unwrap_or_default();
        *store = Some(loaded);
    }
}

/// 从磁盘加载账本
fn load_from_disk() -> Option<ProviderActivityStore> {
    let path = ledger_path();
    let content = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<ProviderActivityStore>(&content) {
        Ok(store) => {
            debug!(
                "ProviderActivity 账本已加载: {} 个 provider",
                store.entries.len()
            );
            Some(store)
        }
        Err(e) => {
            debug!("ProviderActivity 账本加载失败: {}", e);
            None
        }
    }
}

/// 持久化账本到磁盘
fn persist_to_disk(store: &ProviderActivityStore) {
    let path = ledger_path();

    // 确保目录存在
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                debug!("ProviderActivity 创建目录失败: {}", e);
                return;
            }
        }
    }

    match serde_json::to_string_pretty(store) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                debug!("ProviderActivity 持久化失败: {}", e);
            }
        }
        Err(e) => {
            debug!("ProviderActivity 序列化失败: {}", e);
        }
    }
}

/// 日期变更时滚动消费桶（借鉴 jcode `roll_spend`）
///
/// 如果日期或月份已变更，重置对应的消费桶。
fn roll_spend(spend: &mut ProviderSpend) {
    let today = today_string();
    if spend.day_date != today {
        spend.day_date = today;
        spend.day_usd = 0.0;
    }

    let month = month_string();
    if spend.month != month {
        spend.month = month;
        spend.month_usd = 0.0;
    }
}

/// 记录一次 provider 使用（借鉴 jcode `record_use`）
///
/// 仅更新最后使用时间，不涉及消费。
pub fn record_use(source_key: &str) {
    ensure_loaded();
    let mut store_guard = STORE.lock().expect("ProviderActivity mutex poisoned");
    let store = store_guard.as_mut().unwrap();

    let entry = store
        .entries
        .entry(source_key.to_string())
        .or_insert_with(Default::default);
    entry.last_used_unix_secs = Some(Utc::now().timestamp() as u64);

    // best-effort 持久化
    let store_clone = store.clone();
    drop(store_guard);
    persist_to_disk(&store_clone);
}

/// 记录一次消费（借鉴 jcode `record_spend`）
///
/// # 参数
/// - `source_key`: provider 标识（如 "openai:gpt-4"、"anthropic:claude-3"）
/// - `usd`: 消费金额（美元）
pub fn record_spend(source_key: &str, usd: f64) {
    ensure_loaded();
    let mut store_guard = STORE.lock().expect("ProviderActivity mutex poisoned");
    let store = store_guard.as_mut().unwrap();

    let entry = store
        .entries
        .entry(source_key.to_string())
        .or_insert_with(Default::default);
    entry.last_used_unix_secs = Some(Utc::now().timestamp() as u64);

    let spend = entry.spend.get_or_insert_with(Default::default);
    roll_spend(spend);
    spend.day_usd += usd;
    spend.month_usd += usd;
    spend.all_time_usd += usd;

    debug!(
        "ProviderActivity 消费记录: provider={}, usd={:.6}, day={:.4}, month={:.4}, all={:.4}",
        source_key, usd, spend.day_usd, spend.month_usd, spend.all_time_usd
    );

    // 持久化
    let store_clone = store.clone();
    drop(store_guard);
    persist_to_disk(&store_clone);
}

/// 获取单个 provider 的消费快照（借鉴 jcode `spend_snapshot`）
pub fn spend_snapshot(source_key: &str) -> Option<ProviderSpend> {
    ensure_loaded();
    let store_guard = STORE.lock().expect("ProviderActivity mutex poisoned");
    let store = store_guard.as_ref()?;

    store
        .entries
        .get(source_key)
        .and_then(|e| e.spend.clone())
        .map(|mut s| {
            roll_spend(&mut s);
            s
        })
}

/// 获取所有 provider 的活动记录（借鉴 jcode `all_entries`）
pub fn all_entries() -> HashMap<String, ProviderActivityEntry> {
    ensure_loaded();
    let store_guard = STORE.lock().expect("ProviderActivity mutex poisoned");
    let store = store_guard.as_ref().unwrap();

    // 对每个 entry 执行 roll_spend
    let mut result = store.entries.clone();
    for entry in result.values_mut() {
        if let Some(spend) = &mut entry.spend {
            roll_spend(spend);
        }
    }
    result
}

/// 生成消费摘要文本（用于 UI 展示）
pub fn summary_text() -> String {
    let entries = all_entries();
    if entries.is_empty() {
        return "暂无消费记录".to_string();
    }

    let mut total_day = 0.0;
    let mut total_month = 0.0;
    let mut total_all = 0.0;

    for entry in entries.values() {
        if let Some(spend) = &entry.spend {
            total_day += spend.day_usd;
            total_month += spend.month_usd;
            total_all += spend.all_time_usd;
        }
    }

    format!(
        "今日: ${:.4} | 本月: ${:.4} | 总计: ${:.4}（{} 个 provider）",
        total_day,
        total_month,
        total_all,
        entries.len()
    )
}

/// 强制重新加载账本（用于配置变更或手动刷新）
pub fn reload() {
    let mut store_guard = STORE.lock().expect("ProviderActivity mutex poisoned");
    *store_guard = load_from_disk();
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_roll_spend_same_day() {
        let mut spend = ProviderSpend {
            day_date: today_string(),
            month: month_string(),
            day_usd: 1.0,
            month_usd: 10.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 同一天，不应重置
        assert_eq!(spend.day_usd, 1.0);
        assert_eq!(spend.month_usd, 10.0);
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_roll_spend_different_day() {
        let mut spend = ProviderSpend {
            day_date: "2020-01-01".to_string(),
            month: month_string(),
            day_usd: 5.0,
            month_usd: 10.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 日期变更，日消费重置
        assert_eq!(spend.day_usd, 0.0);
        assert_eq!(spend.day_date, today_string());
        // 月份未变，月消费保留
        assert_eq!(spend.month_usd, 10.0);
        // 总计不变
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_roll_spend_different_month() {
        let mut spend = ProviderSpend {
            day_date: "2020-01-01".to_string(),
            month: "2020-01".to_string(),
            day_usd: 5.0,
            month_usd: 50.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 日期和月份都变更
        assert_eq!(spend.day_usd, 0.0);
        assert_eq!(spend.month_usd, 0.0);
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_record_spend_accumulates() {
        // 使用唯一的 key 避免与其他测试冲突
        let key = "test_record_spend_accumulates";

        // 必须先 ensure_loaded，否则 STORE 为 None 时清理无效
        ensure_loaded();
        // 清除可能的历史记录
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key);
            }
        }

        record_spend(key, 0.01);
        record_spend(key, 0.02);

        let snapshot = spend_snapshot(key).unwrap();
        assert!((snapshot.day_usd - 0.03).abs() < 0.0001);
        assert!((snapshot.month_usd - 0.03).abs() < 0.0001);
        assert!((snapshot.all_time_usd - 0.03).abs() < 0.0001);

        // 清理
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key);
            }
        }
    }

    #[test]
    fn test_record_use_updates_timestamp() {
        let key = "test_record_use_updates_timestamp";

        // 必须先 ensure_loaded，否则 STORE 为 None 时清理无效
        ensure_loaded();
        // 清除可能的历史记录
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key);
            }
        }

        record_use(key);

        let entries = all_entries();
        let entry = entries.get(key).unwrap();
        assert!(entry.last_used_unix_secs.is_some());
        assert!(entry.spend.is_none()); // record_use 不记录消费

        // 清理
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key);
            }
        }
    }

    #[test]
    fn test_summary_text() {
        let text = summary_text();
        // 应该包含"今日"或"暂无"
        assert!(text.contains("今日") || text.contains("暂无"));
    }

    #[test]
    fn test_spend_snapshot_nonexistent() {
        let snapshot = spend_snapshot("nonexistent_provider_99999");
        assert!(snapshot.is_none());
    }

    #[test]
    fn test_multiple_providers_isolated() {
        let key1 = "test_multi_provider_1";
        let key2 = "test_multi_provider_2";

        // 必须先 ensure_loaded，否则 STORE 为 None 时清理无效
        ensure_loaded();
        // 清除历史（含磁盘已加载内容）
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key1);
                store.entries.remove(key2);
            }
        }

        record_spend(key1, 0.05);
        record_spend(key2, 0.10);

        let s1 = spend_snapshot(key1).unwrap();
        let s2 = spend_snapshot(key2).unwrap();

        assert!((s1.day_usd - 0.05).abs() < 0.0001);
        assert!((s2.day_usd - 0.10).abs() < 0.0001);

        // 清理
        {
            let mut store_guard = STORE.lock().unwrap();
            if let Some(store) = store_guard.as_mut() {
                store.entries.remove(key1);
                store.entries.remove(key2);
            }
        }
    }
}
