// =============================================================================
// SinoCode Core - 长程任务使命追踪 (Mission System)
// =============================================================================

// - 持久化保存会话的整体目标（objective）和长程意图（long_horizon_intent）
// - 追踪长任务的状态机：Active / Paused / Blocked
// - 定期保存进度摘要（MissionCheckpoint），支持中断后续跑
// - 自动注入系统提醒，让模型记得整体目标
//
// 解决的问题：
//   Agent 在长任务中容易"忘记目标"，陷入局部优化或偏离方向。
//   checkpoint 是文件级快照，mission 是目标级追踪，两者互补。
//   本模块提供跨会话的长程目标持久化和续跑机制。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use tracing::{debug, info};

/// 进程级全局注册表：session_id -> Mission
static REGISTRY: Mutex<Option<HashMap<String, Mission>>> = Mutex::new(None);

fn ensure_init() {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if reg.is_none() {
        *reg = Some(HashMap::new());
    }
}

/// 使命状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum MissionStatus {
    /// 活跃中：任务正在执行
    #[default]
    Active,
    /// 暂停：用户或系统暂停了任务
    Paused,
    /// 阻塞：遇到障碍无法继续
    Blocked,
    /// 已完成
    Completed,
    /// 已取消
    Cancelled,
}

impl std::fmt::Display for MissionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => write!(f, "活跃"),
            Self::Paused => write!(f, "暂停"),
            Self::Blocked => write!(f, "阻塞"),
            Self::Completed => write!(f, "已完成"),
            Self::Cancelled => write!(f, "已取消"),
        }
    }
}

/// 使命检查点
///
/// 在执行过程中定期保存进度摘要，支持中断后续跑。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionCheckpoint {
    /// 检查点序号
    pub seq: u64,
    /// 进度摘要（人类可读）
    pub summary: String,
    /// 已完成的步骤数
    pub completed_steps: usize,
    /// 总步骤数（如已知）
    pub total_steps: Option<usize>,
    /// 时间戳（RFC3339）
    pub timestamp: String,
    /// 距使命开始的毫秒数
    pub elapsed_ms: u64,
}

/// 使命
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mission {
    /// 关联的会话 ID
    pub session_id: String,
    /// 任务目标（用户原始请求的摘要）
    pub objective: String,
    /// 长程意图（任务的整体方向和约束）
    pub long_horizon_intent: String,
    /// 当前状态
    pub status: MissionStatus,
    /// 创建时间（RFC3339）
    pub created_at: String,
    /// 最后更新时间（RFC3339）
    pub updated_at: String,
    /// 检查点列表
    pub checkpoints: Vec<MissionCheckpoint>,
    /// 下一个检查点序号
    pub next_checkpoint_seq: u64,
    /// 阻塞原因（status=Blocked 时）
    pub block_reason: Option<String>,
    /// 自定义标签
    pub tags: Vec<String>,
}

impl Mission {
    /// 创建新使命
    fn new(session_id: impl Into<String>, objective: impl Into<String>) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            session_id: session_id.into(),
            objective: objective.into(),
            long_horizon_intent: String::new(),
            status: MissionStatus::Active,
            created_at: now.clone(),
            updated_at: now,
            checkpoints: Vec::new(),
            next_checkpoint_seq: 1,
            block_reason: None,
            tags: Vec::new(),
        }
    }
}

/// 创建新使命
///
/// 如果该 session 已有使命，会被覆盖。
pub fn create(session_id: &str, objective: impl Into<String>) -> Mission {
    ensure_init();
    let mission = Mission::new(session_id, objective);
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    reg.insert(session_id.to_string(), mission.clone());
    info!(
        "使命已创建: session={}, objective={}",
        session_id, mission.objective
    );
    mission
}

/// 开始（或切换到）一个新任务。
///
/// 与 [`create`] 的区别：同一会话已有 Mission 时，不复用旧的目标，而是把
/// objective 更新为本次用户请求，并清空上一个任务的检查点/长程意图/阻塞原因。
///
/// 为什么必须更新目标：旧实现只在会话的**首个** `run` 里创建 Mission，
/// 之后每轮都继续注入首轮 objective。多轮会话中首轮任务早已完成，模型却被
/// 逐轮提醒"当前任务目标是……"，于是反复输出
/// "使命提醒指向旧的旧任务（早已完成），当前实际工作是……"，无法专注新任务。
/// Mission 的语义应是"当前任务"，而不是"会话首个任务"。
pub fn start_task(session_id: &str, objective: impl Into<String>) -> Mission {
    ensure_init();
    let objective = objective.into().trim().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    if let Some(mission) = reg.get_mut(session_id) {
        if mission.objective.trim() != objective {
            mission.objective = objective;
            mission.long_horizon_intent.clear();
            mission.checkpoints.clear();
            mission.next_checkpoint_seq = 1;
            mission.tags.clear();
            mission.block_reason = None;
        }
        mission.status = MissionStatus::Active;
        mission.updated_at = now;
        debug!(
            "使命目标已更新为当前任务: session={}, objective={}",
            session_id, mission.objective
        );
        return mission.clone();
    }

    let mission = Mission::new(session_id, objective);
    reg.insert(session_id.to_string(), mission.clone());
    info!(
        "使命已创建: session={}, objective={}",
        session_id, mission.objective
    );
    mission
}

/// 续做同一任务时确保使命回到活跃状态。
///
/// 用户回复"继续"时目标应保持不变（由 `start_task` 之外的路径保留检查点），
/// 但若使命此前被标记为 Completed/Paused/Blocked，需要重新激活，否则
/// `active_system_reminder` 不会注入，长任务续跑时模型会丢失目标。
pub fn ensure_active(session_id: &str) -> bool {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    if let Some(mission) = reg.get_mut(session_id) {
        if mission.status == MissionStatus::Active {
            return false;
        }
        mission.status = MissionStatus::Active;
        mission.block_reason = None;
        mission.updated_at = chrono::Utc::now().to_rfc3339();
        debug!("使命已重新激活: session={}", session_id);
        true
    } else {
        false
    }
}

/// 设置长程意图
pub fn set_long_horizon_intent(session_id: &str, intent: impl Into<String>) -> bool {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    if let Some(mission) = reg.get_mut(session_id) {
        mission.long_horizon_intent = intent.into();
        mission.updated_at = chrono::Utc::now().to_rfc3339();
        true
    } else {
        false
    }
}

/// 添加检查点
pub fn add_checkpoint(
    session_id: &str,
    summary: impl Into<String>,
    completed_steps: usize,
    total_steps: Option<usize>,
) -> Option<MissionCheckpoint> {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    let mission = reg.get_mut(session_id)?;

    let created_at = chrono::DateTime::parse_from_rfc3339(&mission.created_at).ok();
    let elapsed_ms = created_at
        .map(|t| {
            let now = chrono::Utc::now();
            (now.signed_duration_since(t.with_timezone(&chrono::Utc)))
                .num_milliseconds()
                .max(0) as u64
        })
        .unwrap_or(0);

    let checkpoint = MissionCheckpoint {
        seq: mission.next_checkpoint_seq,
        summary: summary.into(),
        completed_steps,
        total_steps,
        timestamp: chrono::Utc::now().to_rfc3339(),
        elapsed_ms,
    };
    mission.next_checkpoint_seq += 1;
    mission.checkpoints.push(checkpoint.clone());
    mission.updated_at = chrono::Utc::now().to_rfc3339();
    debug!(
        "使命检查点已添加: session={}, seq={}, summary={}",
        session_id, checkpoint.seq, checkpoint.summary
    );
    Some(checkpoint)
}

/// 更新状态（转换）
pub fn set_status(session_id: &str, status: MissionStatus) -> bool {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    if let Some(mission) = reg.get_mut(session_id) {
        let old = mission.status;
        mission.status = status;
        mission.updated_at = chrono::Utc::now().to_rfc3339();
        if status != MissionStatus::Blocked {
            mission.block_reason = None;
        }
        info!(
            "使命状态变更: session={}, {} -> {}",
            session_id, old, status
        );
        // R10-DEEP-015: 发布 MissionStatusChanged 事件到 EventBus
        // （此前 publish_mission_status_changed 从未被调用，事件孤岛）
        crate::event_bus::publish_mission_status_changed(
            session_id,
            &format!("{:?}", old),
            &format!("{:?}", status),
        );
        true
    } else {
        false
    }
}

/// 设置阻塞原因
pub fn set_blocked(session_id: &str, reason: impl Into<String>) -> bool {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    if let Some(mission) = reg.get_mut(session_id) {
        // R10-DEEP-015: 捕获 old 状态用于事件发布
        let old = mission.status;
        mission.status = MissionStatus::Blocked;
        mission.block_reason = Some(reason.into());
        mission.updated_at = chrono::Utc::now().to_rfc3339();
        crate::event_bus::publish_mission_status_changed(
            session_id,
            &format!("{:?}", old),
            &format!("{:?}", MissionStatus::Blocked),
        );
        true
    } else {
        false
    }
}

/// 添加标签
pub fn add_tag(session_id: &str, tag: impl Into<String>) -> bool {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();
    if let Some(mission) = reg.get_mut(session_id) {
        let tag = tag.into();
        if !mission.tags.contains(&tag) {
            mission.tags.push(tag);
            mission.updated_at = chrono::Utc::now().to_rfc3339();
        }
        true
    } else {
        false
    }
}

/// 获取使命快照
pub fn get(session_id: &str) -> Option<Mission> {
    ensure_init();
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.as_ref()?.get(session_id).cloned()
}

/// 生成系统提醒
///
/// 当使命活跃时，生成系统提醒让模型记得整体目标。
/// 建议在长任务的迭代中定期注入。
pub fn active_system_reminder(session_id: &str) -> Option<String> {
    let mission = get(session_id)?;
    if mission.status != MissionStatus::Active {
        return None;
    }
    // 措辞刻意强调"当前/本轮"，并把目标限定为随用户最新指令更新的目标：
    // 旧文案「[使命提醒] 当前任务目标」会让模型把它理解成贯穿整个会话的长期
    // 使命，一旦目标陈旧就会反复纠结"这是旧任务"。现目标由 `start_task` 每轮
    // 同步为用户最新请求，不再出现首轮任务残留。
    let mut reminder = format!(
        "\n\n[当前任务提醒] 本轮要完成的任务目标（以用户最新指令为准）: {}\n状态: {}",
        mission.objective, mission.status
    );
    if !mission.long_horizon_intent.is_empty() {
        reminder.push_str(&format!("\n长程意图: {}", mission.long_horizon_intent));
    }
    if let Some(last_cp) = mission.checkpoints.last() {
        reminder.push_str(&format!(
            "\n最近进度: {}（已完成 {} 步）",
            last_cp.summary, last_cp.completed_steps
        ));
    }
    if let Some(reason) = &mission.block_reason {
        reminder.push_str(&format!("\n阻塞原因: {}", reason));
    }
    reminder.push_str("\n请确保操作服务于整体目标。");
    Some(reminder)
}

/// 生成续跑提示
///
/// 中断后恢复时，生成续跑提示让模型快速回到状态。
pub fn continuation_prompt(session_id: &str) -> Option<String> {
    let mission = get(session_id)?;
    let mut prompt = "# 任务续跑\n\n".to_string();
    prompt.push_str(&format!("**目标**: {}\n", mission.objective));
    if !mission.long_horizon_intent.is_empty() {
        prompt.push_str(&format!("**长程意图**: {}\n", mission.long_horizon_intent));
    }
    prompt.push_str(&format!("**状态**: {}\n", mission.status));

    if !mission.checkpoints.is_empty() {
        prompt.push_str("\n## 历史检查点\n");
        for cp in &mission.checkpoints {
            prompt.push_str(&format!(
                "- #{}: {}（{} 步）\n",
                cp.seq, cp.summary, cp.completed_steps
            ));
        }
    }

    if let Some(reason) = &mission.block_reason {
        prompt.push_str(&format!("\n**阻塞原因**: {}\n", reason));
    }

    prompt.push_str("\n请基于以上信息继续执行；若之前被阻塞，请尝试其他方案。");
    Some(prompt)
}

/// 生成使命摘要报告
pub fn summary_report(session_id: &str) -> String {
    match get(session_id) {
        None => "使命未创建".to_string(),
        Some(mission) => {
            let mut output = "=== 使命摘要 ===\n".to_string();
            output.push_str(&format!("目标: {}\n", mission.objective));
            output.push_str(&format!("状态: {}\n", mission.status));
            if !mission.long_horizon_intent.is_empty() {
                output.push_str(&format!("长程意图: {}\n", mission.long_horizon_intent));
            }
            output.push_str(&format!("检查点数: {}\n", mission.checkpoints.len()));
            if let Some(last) = mission.checkpoints.last() {
                output.push_str(&format!("最近检查点: {}\n", last.summary));
            }
            if let Some(reason) = &mission.block_reason {
                output.push_str(&format!("阻塞原因: {}\n", reason));
            }
            if !mission.tags.is_empty() {
                output.push_str(&format!("标签: {}\n", mission.tags.join(", ")));
            }
            output
        }
    }
}

/// 获取所有活跃使命的 session_id
pub fn active_sessions() -> Vec<String> {
    ensure_init();
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.as_ref()
        .map(|reg| {
            reg.iter()
                .filter_map(|(sid, m)| {
                    if m.status == MissionStatus::Active {
                        Some(sid.clone())
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 清理会话的使命（会话结束时调用）
pub fn forget(session_id: &str) {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reg) = reg.as_mut() {
        if reg.remove(session_id).is_some() {
            debug!("使命已清理: session={}", session_id);
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_and_get() {
        let sid = "test_mission_create";
        forget(sid);

        let mission = create(sid, "实现用户登录功能");
        assert_eq!(mission.objective, "实现用户登录功能");
        assert_eq!(mission.status, MissionStatus::Active);

        let got = get(sid).unwrap();
        assert_eq!(got.objective, "实现用户登录功能");
        forget(sid);
    }

    #[test]
    fn test_set_long_horizon_intent() {
        let sid = "test_mission_intent";
        forget(sid);

        create(sid, "优化性能");
        assert!(set_long_horizon_intent(sid, "降低 P99 延迟到 100ms 以下"));

        let mission = get(sid).unwrap();
        assert_eq!(mission.long_horizon_intent, "降低 P99 延迟到 100ms 以下");
        forget(sid);
    }

    #[test]
    fn test_add_checkpoint() {
        let sid = "test_mission_checkpoint";
        forget(sid);

        create(sid, "重构代码");
        let cp1 = add_checkpoint(sid, "完成模块A重构", 1, Some(3)).unwrap();
        assert_eq!(cp1.seq, 1);
        assert_eq!(cp1.completed_steps, 1);

        let cp2 = add_checkpoint(sid, "完成模块B重构", 2, Some(3)).unwrap();
        assert_eq!(cp2.seq, 2);

        let mission = get(sid).unwrap();
        assert_eq!(mission.checkpoints.len(), 2);
        assert_eq!(mission.next_checkpoint_seq, 3);
        forget(sid);
    }

    #[test]
    fn test_status_transitions() {
        let sid = "test_mission_status";
        forget(sid);

        create(sid, "测试状态转换");
        assert!(set_status(sid, MissionStatus::Paused));
        assert_eq!(get(sid).unwrap().status, MissionStatus::Paused);

        assert!(set_status(sid, MissionStatus::Active));
        assert_eq!(get(sid).unwrap().status, MissionStatus::Active);

        assert!(set_blocked(sid, "等待 API 文档"));
        let mission = get(sid).unwrap();
        assert_eq!(mission.status, MissionStatus::Blocked);
        assert_eq!(mission.block_reason, Some("等待 API 文档".to_string()));

        // 解除阻塞
        set_status(sid, MissionStatus::Active);
        let mission = get(sid).unwrap();
        assert_eq!(mission.status, MissionStatus::Active);
        assert!(mission.block_reason.is_none());
        forget(sid);
    }

    #[test]
    fn test_add_tag() {
        let sid = "test_mission_tag";
        forget(sid);

        create(sid, "测试标签");
        assert!(add_tag(sid, "前端"));
        assert!(add_tag(sid, "紧急"));
        // 重复标签不重复添加
        assert!(add_tag(sid, "前端"));

        let mission = get(sid).unwrap();
        assert_eq!(mission.tags.len(), 2);
        assert!(mission.tags.contains(&"前端".to_string()));
        assert!(mission.tags.contains(&"紧急".to_string()));
        forget(sid);
    }

    #[test]
    fn test_active_system_reminder() {
        let sid = "test_mission_reminder";
        forget(sid);

        create(sid, "实现用户管理");
        set_long_horizon_intent(sid, "支持 CRUD + 权限控制");
        add_checkpoint(sid, "完成 User 模型", 1, Some(4));

        let reminder = active_system_reminder(sid).unwrap();
        assert!(reminder.contains("实现用户管理"));
        assert!(reminder.contains("CRUD + 权限控制"));
        assert!(reminder.contains("完成 User 模型"));
        forget(sid);
    }

    /// 回归：同一会话进入新任务时，Mission 目标必须被替换，不能继续提醒首轮任务。
    #[test]
    fn test_start_task_replaces_stale_objective() {
        let sid = "test_mission_start_task";
        forget(sid);

        create(sid, "首轮任务：修复登录页");
        set_long_horizon_intent(sid, "首轮长程意图");
        add_checkpoint(sid, "首轮进度", 1, Some(3));
        set_status(sid, MissionStatus::Completed);

        start_task(sid, "新任务：打包发布 CLI");

        let mission = get(sid).unwrap();
        assert_eq!(mission.objective, "新任务：打包发布 CLI");
        assert_eq!(mission.status, MissionStatus::Active);
        assert!(mission.long_horizon_intent.is_empty());
        assert!(mission.checkpoints.is_empty());
        assert_eq!(mission.next_checkpoint_seq, 1);

        let reminder = active_system_reminder(sid).unwrap();
        assert!(reminder.contains("新任务：打包发布 CLI"));
        assert!(!reminder.contains("首轮任务：修复登录页"));
        assert!(!reminder.contains("首轮长程意图"));
        forget(sid);
    }

    #[test]
    fn test_start_task_same_objective_keeps_checkpoints() {
        let sid = "test_mission_start_task_same";
        forget(sid);

        create(sid, "同一个任务");
        add_checkpoint(sid, "已完成一半", 1, Some(2));

        start_task(sid, "同一个任务");
        let mission = get(sid).unwrap();
        assert_eq!(mission.objective, "同一个任务");
        assert_eq!(mission.checkpoints.len(), 1);
        forget(sid);
    }

    #[test]
    fn test_ensure_active_reactivates_completed_mission() {
        let sid = "test_mission_ensure_active";
        forget(sid);

        create(sid, "长任务");
        set_status(sid, MissionStatus::Completed);
        assert!(active_system_reminder(sid).is_none());

        assert!(ensure_active(sid));
        assert_eq!(get(sid).unwrap().status, MissionStatus::Active);
        assert!(active_system_reminder(sid).is_some());
        // 已活跃时无需重复写入
        assert!(!ensure_active(sid));
        forget(sid);
    }

    #[test]
    fn test_reminder_paused_returns_none() {
        let sid = "test_mission_paused";
        forget(sid);

        create(sid, "暂停的任务");
        set_status(sid, MissionStatus::Paused);
        assert!(active_system_reminder(sid).is_none());
        forget(sid);
    }

    #[test]
    fn test_continuation_prompt() {
        let sid = "test_mission_continue";
        forget(sid);

        create(sid, "数据库迁移");
        set_long_horizon_intent(sid, "从 MySQL 迁移到 PostgreSQL");
        add_checkpoint(sid, "导出 MySQL schema", 1, Some(5));
        add_checkpoint(sid, "转换 schema 语法", 2, Some(5));
        set_blocked(sid, "外键约束转换报错");

        let prompt = continuation_prompt(sid).unwrap();
        assert!(prompt.contains("数据库迁移"));
        assert!(prompt.contains("PostgreSQL"));
        assert!(prompt.contains("导出 MySQL schema"));
        assert!(prompt.contains("外键约束转换报错"));
        forget(sid);
    }

    #[test]
    fn test_summary_report() {
        let sid = "test_mission_summary";
        forget(sid);

        create(sid, "生成报告测试");
        add_checkpoint(sid, "步骤1", 1, Some(2));
        add_tag(sid, "测试");

        let report = summary_report(sid);
        assert!(report.contains("生成报告测试"));
        assert!(report.contains("步骤1"));
        assert!(report.contains("测试"));
        forget(sid);
    }

    #[test]
    fn test_active_sessions() {
        let sid1 = "test_mission_active_1";
        let sid2 = "test_mission_active_2";
        let sid3 = "test_mission_active_3";
        forget(sid1);
        forget(sid2);
        forget(sid3);

        create(sid1, "任务1");
        create(sid2, "任务2");
        create(sid3, "任务3");
        set_status(sid3, MissionStatus::Completed);

        let active = active_sessions();
        assert!(active.contains(&sid1.to_string()));
        assert!(active.contains(&sid2.to_string()));
        assert!(!active.contains(&sid3.to_string()));
        forget(sid1);
        forget(sid2);
        forget(sid3);
    }

    #[test]
    fn test_get_nonexistent() {
        forget("test_mission_nonexistent");
        assert!(get("test_mission_nonexistent").is_none());
    }

    #[test]
    fn test_summary_report_nonexistent() {
        let report = summary_report("test_mission_nonexistent_2");
        assert!(report.contains("使命未创建"));
    }
}
