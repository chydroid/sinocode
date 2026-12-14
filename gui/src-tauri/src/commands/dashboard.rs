// =============================================================================
// Tauri Commands - 仪表盘
// =============================================================================

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sinocode_core::agent::AgentStreamEvent;

use crate::dto::{
    ActivityRecord, CostEstimate, DashboardStats, ModelUsageEntry, TaskInfo, TokenUsageStats,
    ToolUsageEntry, UsageAccountingStats,
};
use crate::state::DashboardSessionCache;
use crate::AppState;

/// 获取仪表盘统计
///
/// 返回前端 Dashboard 组件期望的数据结构，包括 Token 使用统计、任务进度、
/// 成本估算和最近活动。Token/成本从会话持久化的事件流中累计，按 today/week/month
/// 与模型维度分组。
#[tauri::command]
pub(crate) async fn get_dashboard_stats(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<DashboardStats, String> {
    let mut sessions = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;
    // 0 条消息的空壳会话（旧版 TUI/CLI 启动期预落盘遗留）没有内容可展示，
    // 不进任务卡片与最近活动，避免出现「空任务 + 怪名字」。
    sessions.retain(|s| s.message_count > 0);

    let now = chrono::Utc::now();
    let today_start = now.date_naive();
    let _week_start = today_start - chrono::Duration::days(6);
    let _month_start = today_start - chrono::Duration::days(29);

    let mut today_input: u64 = 0;
    let mut today_output: u64 = 0;
    let mut today_cache_read: u64 = 0;
    let mut week_input: u64 = 0;
    let mut week_output: u64 = 0;
    let mut week_cache_read: u64 = 0;
    let mut month_input: u64 = 0;
    let mut month_output: u64 = 0;
    let mut month_cache_read: u64 = 0;
    let mut today_cost: f64 = 0.0;
    let mut week_cost: f64 = 0.0;
    let mut month_cost: f64 = 0.0;
    let mut today_models: HashMap<String, u64> = HashMap::new();
    let mut week_models: HashMap<String, u64> = HashMap::new();
    let mut month_models: HashMap<String, u64> = HashMap::new();
    let mut session_token_map: HashMap<String, (u64, u64)> = HashMap::new();
    // 真实工具调用统计与活动记录（来自会话事件）
    let mut tool_usage_map: HashMap<String, u64> = HashMap::new();
    let mut tool_activities: Vec<(String, String, chrono::DateTime<chrono::Utc>)> = Vec::new();
    // 平均推理响应时间：累积所有推理时长（毫秒）与次数
    let mut response_total_ms: f64 = 0.0;
    let mut response_count: u64 = 0;
    // 输出速度（TPS）：有完整推理时长（start/complete）时的输出 token 合计
    let mut response_output_tokens: u64 = 0;

    // ── v1.0.310: session 级增量缓存 ──
    {
        let cache_map = state.dashboard_session_cache.clone();
        let mut cache_guard = cache_map.lock().await;

        // ── Load persisted cache from disk (survive app restart) ──
        if cache_guard.is_empty() {
            if let Some(app_dir) = dirs_next::data_local_dir().or_else(dirs_next::home_dir) {
                let cache_path = app_dir.join("sinocode").join("dashboard_cache.json");
                // G5: 同步磁盘读移入 spawn_blocking（cache_path 先 clone 成 owned）；
                // JoinError 按读取失败处理，保持缓存为空
                let read_path = cache_path.clone();
                if let Ok(Ok(json)) =
                    tokio::task::spawn_blocking(move || std::fs::read_to_string(&read_path)).await
                {
                    if let Ok(loaded) =
                        serde_json::from_str::<HashMap<String, DashboardSessionCache>>(&json)
                    {
                        *cache_guard = loaded;
                    }
                }
            }
        }

        let current_ids: HashSet<&String> = sessions.iter().map(|m| &m.id).collect();

        // 仅当确有 session 需要重算/新增时才落盘，避免每次打开都同步写 1MB+ 文件
        let mut cache_dirty = false;

        for meta in &sessions {
            let cache_hit = cache_guard
                .get(&meta.id)
                .map(|cc| cc.updated_at == meta.updated_at)
                .unwrap_or(false);

            let sc: DashboardSessionCache = if cache_hit {
                cache_guard[&meta.id].clone()
            } else {
                cache_dirty = true;
                let mut fresh = DashboardSessionCache {
                    updated_at: meta.updated_at,
                    ..Default::default()
                };
                match state.session_store.load(&meta.id).await {
                    Ok(data) => {
                        let mut input: u64 = 0;
                        let mut output: u64 = 0;
                        let mut pending_start: Option<chrono::DateTime<chrono::Utc>> = None;
                        if let Some(events) = &data.events {
                            for event in events {
                                if let AgentStreamEvent::InferenceComplete {
                                    prompt_tokens,
                                    completion_tokens,
                                    created_at,
                                    ..
                                } = event
                                {
                                    let p = (*prompt_tokens).unwrap_or(0) as u64;
                                    let cc = (*completion_tokens).unwrap_or(0) as u64;
                                    input += p;
                                    output += cc;
                                    if let Some(ts) = created_at {
                                        if let Some(start) = pending_start.take() {
                                            let dur_ms =
                                                (*ts - start).num_milliseconds().max(0) as f64;
                                            fresh.response_total_ms += dur_ms;
                                            fresh.response_count += 1;
                                            // TPS 口径：与响应时长同源（同一批有完整
                                            // start/complete 的推理），累加其输出 token
                                            fresh.response_output_tokens += cc;
                                        }
                                    }
                                } else if let AgentStreamEvent::InferenceStart {
                                    created_at, ..
                                } = event
                                {
                                    pending_start = *created_at;
                                } else if let AgentStreamEvent::ToolCallStarted {
                                    tool_name, ..
                                } = event
                                {
                                    *fresh.tool_usage.entry(tool_name.clone()).or_insert(0) += 1;
                                    fresh.tool_activities.push((
                                        meta.id.clone(),
                                        tool_name.clone(),
                                        meta.updated_at,
                                    ));
                                }
                            }
                        }
                        if input == 0 && output == 0 {
                            if let Some(ls) = &data.agent_loop_state {
                                input = ls.total_input_tokens;
                                output = ls.total_output_tokens;
                            }
                        }
                        fresh.tokens = (input, output);
                    }
                    Err(e) => tracing::warn!("Dashboard load session {} failed: {}", meta.id, e),
                }
                cache_guard.insert(meta.id.clone(), fresh.clone());
                fresh
            };

            session_token_map.insert(meta.id.clone(), sc.tokens);
            for (name, cnt) in &sc.tool_usage {
                *tool_usage_map.entry(name.clone()).or_insert(0) += cnt;
            }
            tool_activities.extend(sc.tool_activities.iter().cloned());
            response_total_ms += sc.response_total_ms;
            response_count += sc.response_count;
            response_output_tokens += sc.response_output_tokens;
        }
        cache_guard.retain(|id, _| current_ids.contains(id));

        // ── Persist cache to disk (survive app restart) ──
        // 有变化才写盘：省去每次打开时同步写 1MB+ JSON 的开销
        if cache_dirty {
            if let Some(app_dir) = dirs_next::data_local_dir().or_else(dirs_next::home_dir) {
                let cache_path = app_dir.join("sinocode").join("dashboard_cache.json");
                // G5: 建目录与写盘移入 spawn_blocking（路径/JSON 均为 owned）；
                // 原本就是 best-effort（let _），JoinError 同样忽略
                if let Ok(json) = serde_json::to_string(&*cache_guard) {
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Some(parent) = cache_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let _ = std::fs::write(&cache_path, json);
                    })
                    .await;
                }
            }
        }
    }

    // ── 今日/本周/本月 Token 统计：以权威用量账本为准 ──
    // 会话事件流不一定完整持久化每条推理的 token 明细（曾导致"今日=0"）。
    // usage_accounting 的每日 JSONL 账本逐条记录每次推理（agent.rs 每次推理写入），
    // 是权威数据源。此处统一按日期聚合今日/本周/本月的 输入/输出/缓存命中/按模型/成本，
    // 并复位会话循环中的事件派生值，避免双重计数。账本为空时才回退到会话事件结果。
    let rollups = sinocode_core::usage_accounting::query_all();
    if !rollups.is_empty() {
        today_input = 0;
        today_output = 0;
        today_cache_read = 0;
        week_input = 0;
        week_output = 0;
        week_cache_read = 0;
        month_input = 0;
        month_output = 0;
        month_cache_read = 0;
        today_cost = 0.0;
        week_cost = 0.0;
        month_cost = 0.0;
        today_models = HashMap::new();
        week_models = HashMap::new();
        month_models = HashMap::new();
        let now_l = chrono::Local::now();
        let today_str = now_l.format("%Y-%m-%d").to_string();
        let week_start = now_l.date_naive() - chrono::Duration::days(6);
        let month_start = now_l.date_naive() - chrono::Duration::days(29);
        for r in &rollups {
            let input = r.prompt.max(r.cache_hit.saturating_add(r.cache_miss));
            let output = r.completion;
            let cr = r.cache_hit;
            if r.day == today_str {
                today_input += input;
                today_output += output;
                today_cache_read += cr;
                today_cost += r.cost_usd;
                *today_models.entry(r.model.clone()).or_insert(0) += input + output;
            }
            if let Ok(d) = chrono::NaiveDate::parse_from_str(&r.day, "%Y-%m-%d") {
                if d >= week_start {
                    week_input += input;
                    week_output += output;
                    week_cache_read += cr;
                    week_cost += r.cost_usd;
                    *week_models.entry(r.model.clone()).or_insert(0) += input + output;
                }
                if d >= month_start {
                    month_input += input;
                    month_output += output;
                    month_cache_read += cr;
                    month_cost += r.cost_usd;
                    *month_models.entry(r.model.clone()).or_insert(0) += input + output;
                }
            }
        }
    }

    // 从会话历史派生任务列表（每个会话映射为一个任务）。
    // 注意：session_store.list() 已按 updated_at 降序（最新在前），
    // 故此处直接 take(20) 取最近会话；原先 `iter().rev().take(20)` 会
    // 反转为最早会话并取 20 条最早记录，一旦会话数超过 20，
    // 新任务/最近活动永远进不了列表 → "任务进度不更新"。
    let tasks: Vec<TaskInfo> = sessions
        .iter()
        .take(20)
        .map(|s| {
            let (input, output) = session_token_map.get(&s.id).copied().unwrap_or((0, 0));
            TaskInfo {
                id: s.id.clone(),
                description: s
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("会话 {}", &s.id[..s.id.len().min(8)])),
                status: match format!("{:?}", s.status).as_str() {
                    "Completed" => "completed".to_string(),
                    "Error" => "failed".to_string(),
                    _ => "active".to_string(),
                },
                tokens_used: input + output,
                created_at: s.created_at.to_rfc3339(),
            }
        })
        .collect();

    // 从会话历史派生真实最近活动：会话对话 + 工具调用，按时间倒序取前 20 条
    let mut recent_activities: Vec<ActivityRecord> = sessions
        .iter()
        .rev()
        .map(|s| {
            let (input, output) = session_token_map.get(&s.id).copied().unwrap_or((0, 0));
            ActivityRecord {
                id: format!("session-{}", s.id),
                action: "对话".to_string(),
                target: s
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("会话 {}", &s.id[..s.id.len().min(8)])),
                timestamp: s.updated_at.to_rfc3339(),
                tokens_used: input + output,
            }
        })
        .collect();
    // 追加真实的工具调用活动
    recent_activities.extend(
        tool_activities
            .into_iter()
            .map(|(sid, name, ts)| ActivityRecord {
                id: format!("tool-{}-{}", sid, name),
                action: "工具调用".to_string(),
                target: name,
                timestamp: ts.to_rfc3339(),
                tokens_used: 0,
            }),
    );
    recent_activities.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    recent_activities.truncate(20);

    // 真实工具使用统计（按调用次数倒序）
    let mut tool_usage: Vec<ToolUsageEntry> = tool_usage_map
        .into_iter()
        .map(|(name, count)| ToolUsageEntry { name, count })
        .collect();
    tool_usage.sort_by_key(|b| std::cmp::Reverse(b.count));

    Ok(DashboardStats {
        token_usage: TokenUsageStats {
            today: today_input + today_output,
            week: week_input + week_output,
            month: month_input + month_output,
            today_input,
            today_output,
            today_cache_read,
            week_input,
            week_output,
            week_cache_read,
            month_input,
            month_output,
            month_cache_read,
            today_models,
            week_models,
            month_models,
        },
        tasks,
        cost: CostEstimate {
            today: today_cost,
            week: week_cost,
            month: month_cost,
            budget: None,
            currency: "CNY".to_string(),
        },
        recent_activities,
        tool_usage,
        avg_response_ms: if response_count > 0 {
            Some(response_total_ms / response_count as f64)
        } else {
            None
        },
        tps: if response_total_ms > 0.0 && response_output_tokens > 0 {
            Some(response_output_tokens as f64 / (response_total_ms / 1000.0))
        } else {
            None
        },
    })
}

/// 获取用量核算（持久账本 `usage_accounting`）
///
/// 读取权威每日用量 JSONL 对应的聚合投影，返回今日/本月/总计的 token 与成本、
/// 缓存命中/未命中输入，以及按模型维度的用量清单。作为仪表盘上"用量核算"
/// 区块的数据来源，与 `get_dashboard_stats`（会话派生统计）互补。
#[tauri::command]
pub(crate) fn get_dashboard_usage() -> Result<UsageAccountingStats, String> {
    let t = sinocode_core::usage_accounting::totals();
    let all = sinocode_core::usage_accounting::query_all();

    let mut by_model: HashMap<String, ModelUsageEntry> = HashMap::new();
    for r in &all {
        let e = by_model
            .entry(r.model.clone())
            .or_insert_with(|| ModelUsageEntry {
                model: r.model.clone(),
                provider: r.provider.clone(),
                prompt: 0,
                completion: 0,
                cost_usd: 0.0,
            });
        e.prompt += r.prompt;
        e.completion += r.completion;
        e.cost_usd += r.cost_usd;
    }
    let mut by_model_vec: Vec<ModelUsageEntry> = by_model.into_values().collect();
    by_model_vec.sort_by_key(|b| std::cmp::Reverse(b.prompt + b.completion));

    Ok(UsageAccountingStats {
        today_input: t.today_input,
        today_output: t.today_output,
        today_cost: t.today_cost,
        month_date: t.month_date,
        month_input: t.month_input,
        month_output: t.month_output,
        month_cost: t.month_cost,
        all_input: t.all_input,
        all_output: t.all_output,
        all_cost: t.all_cost,
        cache_hit: all.iter().map(|r| r.cache_hit).sum(),
        cache_miss: all.iter().map(|r| r.cache_miss).sum(),
        by_model: by_model_vec,
    })
}

/// 获取安全证据日志摘要（P3：把只写不读的 journal 变成可见能力）
///
/// 证据日志此前只有 `record`、没有消费者：命中规则后落盘的 JSONL 只能靠人
/// 手动翻。这里给仪表盘一个只读入口，按判定档位（suspicious/flagged/blocked）
/// 返回计数与最近若干条明细。
///
/// 刻意**不回传 `arguments` 原文**：证据原文可能含路径、命令、令牌，面板不该
/// 承载；需要原文时去 `security_journal.jsonl`（已脱敏）里查。
#[tauri::command]
pub(crate) fn get_security_summary(
    session_id: Option<String>,
    limit: Option<usize>,
) -> Result<sinocode_core::agent::JournalSummary, String> {
    // limit 只影响 recent 明细条数，不影响计数
    Ok(sinocode_core::agent::observe_journal(
        session_id.as_deref(),
        limit.unwrap_or(20),
    ))
}
