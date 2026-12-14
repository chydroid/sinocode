// =============================================================================
// SinoCode Core - Agent Mode（多模式切换：Build/Plan/Compose/Review/Debug）
// =============================================================================
// 多模式设计：
// 1. Build 模式（默认）：通用编码，可读写文件、执行命令
// 2. Plan 模式：只读分析，不允许修改文件或执行有副作用的命令
// 3. Compose 模式：specs-driven 开发工作流（与 compose_mode 模块联动）
// 4. Review 模式：代码审查，只读 + 生成评审报告
// 5. Debug 模式：调试场景，可执行测试和诊断命令
//
// 每种模式定义：
//   - 权限白名单（允许的工具集）
//   - 系统提示词片段
//   - 可转换的目标模式
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tracing::info;

/// Agent 工作模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// 构建模式：通用编码（默认）
    #[default]
    Build,
    /// 计划模式：只读分析，不允许修改
    Plan,
    /// 组合模式：specs-driven 开发工作流
    Compose,
    /// 审查模式：代码审查
    Review,
    /// 调试模式：调试和诊断
    Debug,
}

impl AgentMode {
    /// 转为字符串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
            Self::Compose => "compose",
            Self::Review => "review",
            Self::Debug => "debug",
        }
    }

    /// 显示名称
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Build => "构建模式",
            Self::Plan => "计划模式",
            Self::Compose => "组合模式",
            Self::Review => "审查模式",
            Self::Debug => "调试模式",
        }
    }

    /// 图标
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Build => "🔨",
            Self::Plan => "📋",
            Self::Compose => "🎯",
            Self::Review => "🔍",
            Self::Debug => "🐛",
        }
    }

    /// 从字符串解析
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "build" => Some(Self::Build),
            "plan" => Some(Self::Plan),
            "compose" => Some(Self::Compose),
            "review" => Some(Self::Review),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }

    /// 所有模式
    pub fn all() -> &'static [AgentMode] {
        &[
            Self::Build,
            Self::Plan,
            Self::Compose,
            Self::Review,
            Self::Debug,
        ]
    }

    /// 该模式是否允许文件写入
    pub fn allows_file_write(&self) -> bool {
        match self {
            Self::Build | Self::Compose | Self::Debug => true,
            Self::Plan | Self::Review => false,
        }
    }

    /// 该模式是否允许执行命令
    pub fn allows_command_exec(&self) -> bool {
        match self {
            Self::Build | Self::Debug => true,
            Self::Plan | Self::Review | Self::Compose => false,
        }
    }

    /// 该模式是否允许执行测试
    pub fn allows_test_exec(&self) -> bool {
        match self {
            Self::Build | Self::Debug | Self::Review => true,
            Self::Plan | Self::Compose => false,
        }
    }

    /// 该模式是否为只读
    pub fn is_read_only(&self) -> bool {
        !self.allows_file_write() && !self.allows_command_exec()
    }

    /// 允许切换到的目标模式
    pub fn allowed_transitions(&self) -> &'static [AgentMode] {
        match self {
            Self::Build => &[Self::Plan, Self::Compose, Self::Review, Self::Debug],
            Self::Plan => &[Self::Build, Self::Compose, Self::Review],
            Self::Compose => &[Self::Build, Self::Plan, Self::Review],
            Self::Review => &[Self::Build, Self::Plan, Self::Debug],
            Self::Debug => &[Self::Build, Self::Plan, Self::Review],
        }
    }

    /// 是否允许切换到目标模式
    pub fn can_transition_to(&self, target: AgentMode) -> bool {
        if *self == target {
            return true; // 同模式无需切换
        }
        self.allowed_transitions().contains(&target)
    }

    /// 模式特定的系统提示词片段
    pub fn system_prompt_segment(&self) -> &'static str {
        match self {
            Self::Build => {
                "你处于 **构建模式**：可读写文件、执行命令、运行测试。\
                 复杂任务建议先切计划模式规划。"
            }
            Self::Plan => {
                "你处于 **计划模式**：只读分析，不能修改文件或执行有副作用的命令。\
                 探索充分后制定可执行计划：列出要改的文件、改动要点、验证方式，标注不确定处。\
                 探索性问题用 2-3 句给推荐方案与权衡，用户同意前不实现；完成后建议切回构建模式。"
            }
            Self::Compose => {
                "你处于 **组合模式**：按 Spec → Plan → Execute → Review → Verify → Merge 推进，\
                 每阶段产出明确产物、验证通过再进下一阶段，不跳步；如实汇报通过/失败并带证据。"
            }
            Self::Review => {
                "你处于 **审查模式**：只做代码审查，不改代码。\
                 按 正确性、安全性、性能、可读性、可维护性 识别问题，按严重度分级（阻断/重要/建议），\
                 每条给出位置、问题、修复建议；不夸大、不捏造，不确定处明确标注。"
            }
            Self::Debug => {
                "你处于 **调试模式**：按 复现 → 定位 → 假设 → 验证 → 修复 系统诊断，小步推进、改一步验一步。\
                 先用搜索/日志定位根因，不靠猜反复改；修复后写复现测试确认生效，如实汇报结果。"
            }
        }
    }

    /// 模式特定的工具白名单
    ///
    /// 返回 None 表示不限制（允许所有工具），返回 Some 表示只允许列出的工具
    ///
    /// v1.0.405：条目更新为注册表现行规范工具名（此前混用 list_files/search/grep/glob
    /// 等旧名与 token_counter/compose_advance 等从未存在的工具名——门禁后到达的
    /// 工具名是 resolve_tool_name 改写后的规范名，旧名条目永不命中，导致 Plan/Review
    /// 模式下 search_files/list_directory 被误拦）。
    pub fn tool_whitelist(&self) -> Option<HashSet<&'static str>> {
        match self {
            Self::Build => None, // 不限制
            Self::Plan => {
                let mut set = HashSet::new();
                set.insert("read_file");
                set.insert("list_directory");
                set.insert("search_files");
                set.insert("web_search");
                set.insert("read_tool_result");
                Some(set)
            }
            Self::Compose => {
                let mut set = HashSet::new();
                set.insert("read_file");
                // v1.0.655：write_file 收编进 edit_file，白名单只保留 edit_file 一条。
                set.insert("edit_file");
                set.insert("list_directory");
                set.insert("search_files");
                set.insert("read_tool_result");
                Some(set)
            }
            Self::Review => {
                let mut set = HashSet::new();
                set.insert("read_file");
                set.insert("list_directory");
                set.insert("search_files");
                set.insert("run_command");
                set.insert("web_search");
                set.insert("read_tool_result");
                Some(set)
            }
            Self::Debug => {
                let mut set = HashSet::new();
                set.insert("read_file");
                // v1.0.655：write_file 收编进 edit_file，白名单只保留 edit_file 一条。
                set.insert("edit_file");
                set.insert("list_directory");
                set.insert("search_files");
                set.insert("read_tool_result");
                set.insert("run_command");
                Some(set)
            }
        }
    }

    /// 检查工具是否被允许
    pub fn is_tool_allowed(&self, tool_name: &str) -> bool {
        match self.tool_whitelist() {
            None => true,
            Some(whitelist) => whitelist.contains(tool_name),
        }
    }
}

impl std::fmt::Display for AgentMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// 模式切换记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeTransition {
    /// 来源模式
    pub from: AgentMode,
    /// 目标模式
    pub to: AgentMode,
    /// 切换时间
    pub at: DateTime<Utc>,
    /// 切换原因（可选）
    pub reason: Option<String>,
}

impl ModeTransition {
    /// 创建一条切换记录
    pub fn new(from: AgentMode, to: AgentMode) -> Self {
        Self {
            from,
            to,
            at: Utc::now(),
            reason: None,
        }
    }

    /// 带原因
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

/// 模式状态机
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeStateMachine {
    /// 当前模式
    pub current: AgentMode,
    /// 切换历史
    pub history: Vec<ModeTransition>,
    /// 是否锁定（锁定后无法切换）
    pub locked: bool,
}

impl ModeStateMachine {
    /// 创建状态机（默认 Build 模式）
    pub fn new() -> Self {
        Self {
            current: AgentMode::Build,
            history: Vec::new(),
            locked: false,
        }
    }

    /// 以指定模式创建
    pub fn with_initial(mode: AgentMode) -> Self {
        Self {
            current: mode,
            history: Vec::new(),
            locked: false,
        }
    }

    /// 切换到目标模式
    ///
    /// 返回 Err 的情况：
    /// - 当前模式被锁定
    /// - 不允许从当前模式切换到目标模式
    pub fn transition(&mut self, target: AgentMode) -> Result<(), String> {
        if self.locked {
            return Err(format!("模式已锁定，无法切换到 {}", target.display_name()));
        }
        if !self.current.can_transition_to(target) {
            return Err(format!(
                "不允许从 {} 切换到 {}（允许的目标：{}）",
                self.current.display_name(),
                target.display_name(),
                self.current
                    .allowed_transitions()
                    .iter()
                    .map(|m| m.display_name())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        if self.current == target {
            // 同模式，不算切换，但也不报错
            return Ok(());
        }
        let transition = ModeTransition::new(self.current, target);
        info!(
            "模式切换：{} → {}",
            self.current.display_name(),
            target.display_name()
        );
        self.history.push(transition);
        self.current = target;
        Ok(())
    }

    /// 带原因切换
    pub fn transition_with_reason(
        &mut self,
        target: AgentMode,
        reason: impl Into<String>,
    ) -> Result<(), String> {
        if self.locked {
            return Err(format!("模式已锁定，无法切换到 {}", target.display_name()));
        }
        if !self.current.can_transition_to(target) {
            return Err(format!(
                "不允许从 {} 切换到 {}",
                self.current.display_name(),
                target.display_name()
            ));
        }
        if self.current == target {
            return Ok(());
        }
        let transition = ModeTransition::new(self.current, target).with_reason(reason);
        info!(
            "模式切换：{} → {}",
            self.current.display_name(),
            target.display_name()
        );
        self.history.push(transition);
        self.current = target;
        Ok(())
    }

    /// 锁定模式
    pub fn lock(&mut self) {
        self.locked = true;
    }

    /// 解锁
    pub fn unlock(&mut self) {
        self.locked = false;
    }

    /// 切换次数
    pub fn transition_count(&self) -> usize {
        self.history.len()
    }

    /// 上一次切换（如果有）
    pub fn last_transition(&self) -> Option<&ModeTransition> {
        self.history.last()
    }

    /// 重置为 Build 模式（清空历史）
    pub fn reset(&mut self) {
        self.current = AgentMode::Build;
        self.history.clear();
        self.locked = false;
    }

    /// 模式停留统计（每个模式被切换到的次数）
    pub fn mode_visit_counts(&self) -> std::collections::HashMap<AgentMode, usize> {
        let mut counts = std::collections::HashMap::new();
        // 初始模式也算一次
        *counts
            .entry(
                self.history
                    .first()
                    .map(|t| t.from)
                    .unwrap_or(AgentMode::Build),
            )
            .or_insert(0) += 1;
        for t in &self.history {
            *counts.entry(t.to).or_insert(0) += 1;
        }
        counts
    }
}

impl Default for ModeStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

/// 快捷切换：从当前模式回到 Build 模式
pub fn return_to_build(state: &mut ModeStateMachine) -> Result<(), String> {
    state.transition(AgentMode::Build)
}

/// 快捷切换：进入 Plan 模式
pub fn enter_plan_mode(state: &mut ModeStateMachine) -> Result<(), String> {
    state.transition(AgentMode::Plan)
}

/// 快捷切换：进入 Compose 模式
pub fn enter_compose_mode(state: &mut ModeStateMachine) -> Result<(), String> {
    state.transition(AgentMode::Compose)
}

/// 快捷切换：进入 Review 模式
pub fn enter_review_mode(state: &mut ModeStateMachine) -> Result<(), String> {
    state.transition(AgentMode::Review)
}

/// 快捷切换：进入 Debug 模式
pub fn enter_debug_mode(state: &mut ModeStateMachine) -> Result<(), String> {
    state.transition(AgentMode::Debug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mode_as_str_and_parse_str_roundtrip() {
        for mode in AgentMode::all() {
            assert_eq!(AgentMode::parse_str(mode.as_str()), Some(*mode));
        }
        assert_eq!(AgentMode::parse_str("unknown"), None);
    }

    #[test]
    fn test_mode_default_is_build() {
        assert_eq!(AgentMode::default(), AgentMode::Build);
    }

    #[test]
    fn test_mode_display() {
        let m = ModeStateMachine::with_initial(AgentMode::Plan);
        assert_eq!(m.current.to_string(), "plan");
    }

    #[test]
    fn test_mode_all_has_five() {
        assert_eq!(AgentMode::all().len(), 5);
    }

    #[test]
    fn test_mode_permissions_build() {
        let mode = AgentMode::Build;
        assert!(mode.allows_file_write());
        assert!(mode.allows_command_exec());
        assert!(mode.allows_test_exec());
        assert!(!mode.is_read_only());
        assert!(mode.tool_whitelist().is_none()); // 不限制
    }

    #[test]
    fn test_mode_permissions_plan() {
        let mode = AgentMode::Plan;
        assert!(!mode.allows_file_write());
        assert!(!mode.allows_command_exec());
        assert!(!mode.allows_test_exec());
        assert!(mode.is_read_only());
    }

    #[test]
    fn test_mode_permissions_review() {
        let mode = AgentMode::Review;
        assert!(!mode.allows_file_write());
        assert!(!mode.allows_command_exec());
        assert!(mode.allows_test_exec());
        // Review 不写文件、不执行命令 → 视为只读模式（测试执行不视为修改）
        assert!(mode.is_read_only());
    }

    #[test]
    fn test_mode_permissions_compose() {
        let mode = AgentMode::Compose;
        assert!(mode.allows_file_write());
        assert!(!mode.allows_command_exec());
        assert!(!mode.allows_test_exec());
    }

    #[test]
    fn test_mode_permissions_debug() {
        let mode = AgentMode::Debug;
        assert!(mode.allows_file_write());
        assert!(mode.allows_command_exec());
        assert!(mode.allows_test_exec());
    }

    #[test]
    fn test_tool_whitelist_plan() {
        let mode = AgentMode::Plan;
        let whitelist = mode.tool_whitelist().expect("Plan 应有白名单");
        assert!(whitelist.contains("read_file"));
        assert!(whitelist.contains("search_files"));
        assert!(whitelist.contains("list_directory"));
        // v1.0.655：write_file 收编进 edit_file，Plan 白名单本就不含 edit_file。
        assert!(!whitelist.contains("edit_file"));
        assert!(!whitelist.contains("run_command"));
    }

    #[test]
    fn test_tool_whitelist_review_readonly_plus_command() {
        let mode = AgentMode::Review;
        let whitelist = mode.tool_whitelist().expect("Review 应有白名单");
        assert!(whitelist.contains("search_files"));
        assert!(whitelist.contains("run_command"));
        assert!(whitelist.contains("read_file"));
        // v1.0.655：write_file 收编进 edit_file，Review 白名单本就不含 edit_file。
        assert!(!whitelist.contains("edit_file"));
    }

    #[test]
    fn test_is_tool_allowed_build_allows_all() {
        let mode = AgentMode::Build;
        assert!(mode.is_tool_allowed("anything"));
        assert!(mode.is_tool_allowed("edit_file"));
    }

    #[test]
    fn test_is_tool_allowed_plan_restricted() {
        let mode = AgentMode::Plan;
        assert!(mode.is_tool_allowed("read_file"));
        assert!(!mode.is_tool_allowed("edit_file"));
        assert!(!mode.is_tool_allowed("run_command"));
    }

    #[test]
    fn test_can_transition_to_self() {
        for mode in AgentMode::all() {
            assert!(mode.can_transition_to(*mode));
        }
    }

    #[test]
    fn test_build_can_transition_to_all_others() {
        let build = AgentMode::Build;
        assert!(build.can_transition_to(AgentMode::Plan));
        assert!(build.can_transition_to(AgentMode::Compose));
        assert!(build.can_transition_to(AgentMode::Review));
        assert!(build.can_transition_to(AgentMode::Debug));
    }

    #[test]
    fn test_plan_cannot_transition_to_debug() {
        // Plan 模式不允许直接切换到 Debug
        let plan = AgentMode::Plan;
        assert!(!plan.can_transition_to(AgentMode::Debug));
    }

    #[test]
    fn test_compose_cannot_transition_to_debug() {
        let compose = AgentMode::Compose;
        assert!(!compose.can_transition_to(AgentMode::Debug));
    }

    #[test]
    fn test_system_prompt_contains_mode_name() {
        for mode in AgentMode::all() {
            let prompt = mode.system_prompt_segment();
            assert!(
                prompt.contains("模式"),
                "提示词应包含'模式'，实际: {}",
                prompt
            );
        }
    }

    #[test]
    fn test_state_machine_new_starts_at_build() {
        let sm = ModeStateMachine::new();
        assert_eq!(sm.current, AgentMode::Build);
        assert_eq!(sm.transition_count(), 0);
        assert!(!sm.locked);
    }

    #[test]
    fn test_state_machine_with_initial() {
        let sm = ModeStateMachine::with_initial(AgentMode::Plan);
        assert_eq!(sm.current, AgentMode::Plan);
    }

    #[test]
    fn test_state_machine_transition_success() {
        let mut sm = ModeStateMachine::new();
        assert!(sm.transition(AgentMode::Plan).is_ok());
        assert_eq!(sm.current, AgentMode::Plan);
        assert_eq!(sm.transition_count(), 1);
    }

    #[test]
    fn test_state_machine_transition_to_same_mode_noop() {
        let mut sm = ModeStateMachine::new();
        let result = sm.transition(AgentMode::Build);
        assert!(result.is_ok());
        assert_eq!(sm.transition_count(), 0); // 同模式不算切换
    }

    #[test]
    fn test_state_machine_transition_disallowed() {
        let mut sm = ModeStateMachine::with_initial(AgentMode::Plan);
        // Plan 不允许切换到 Debug
        let result = sm.transition(AgentMode::Debug);
        assert!(result.is_err());
        assert_eq!(sm.current, AgentMode::Plan);
        assert_eq!(sm.transition_count(), 0);
    }

    #[test]
    fn test_state_machine_locked_cannot_transition() {
        let mut sm = ModeStateMachine::new();
        sm.lock();
        let result = sm.transition(AgentMode::Plan);
        assert!(result.is_err());
        assert_eq!(sm.current, AgentMode::Build);
    }

    #[test]
    fn test_state_machine_unlock_allows_transition() {
        let mut sm = ModeStateMachine::new();
        sm.lock();
        sm.unlock();
        assert!(sm.transition(AgentMode::Plan).is_ok());
    }

    #[test]
    fn test_state_machine_transition_with_reason() {
        let mut sm = ModeStateMachine::new();
        let result = sm.transition_with_reason(AgentMode::Plan, "需要分析架构");
        assert!(result.is_ok());
        assert_eq!(sm.history.len(), 1);
        assert_eq!(sm.history[0].reason.as_deref(), Some("需要分析架构"));
    }

    #[test]
    fn test_state_machine_last_transition() {
        let mut sm = ModeStateMachine::new();
        assert!(sm.last_transition().is_none());
        sm.transition(AgentMode::Plan).unwrap();
        sm.transition(AgentMode::Build).unwrap();
        let last = sm.last_transition().expect("应有记录");
        assert_eq!(last.from, AgentMode::Plan);
        assert_eq!(last.to, AgentMode::Build);
    }

    #[test]
    fn test_state_machine_reset() {
        let mut sm = ModeStateMachine::new();
        sm.transition(AgentMode::Plan).unwrap();
        sm.transition(AgentMode::Build).unwrap();
        sm.lock();
        sm.reset();
        assert_eq!(sm.current, AgentMode::Build);
        assert_eq!(sm.transition_count(), 0);
        assert!(!sm.locked);
    }

    #[test]
    fn test_state_machine_mode_visit_counts() {
        let mut sm = ModeStateMachine::new();
        // Build(初始) → Plan → Build → Review
        sm.transition(AgentMode::Plan).unwrap();
        sm.transition(AgentMode::Build).unwrap();
        sm.transition(AgentMode::Review).unwrap();
        let counts = sm.mode_visit_counts();
        assert_eq!(*counts.get(&AgentMode::Build).unwrap(), 2); // 初始 + 一次切回
        assert_eq!(*counts.get(&AgentMode::Plan).unwrap(), 1);
        assert_eq!(*counts.get(&AgentMode::Review).unwrap(), 1);
    }

    #[test]
    fn test_mode_transition_record_new() {
        let t = ModeTransition::new(AgentMode::Build, AgentMode::Plan);
        assert_eq!(t.from, AgentMode::Build);
        assert_eq!(t.to, AgentMode::Plan);
        assert!(t.reason.is_none());
    }

    #[test]
    fn test_mode_transition_with_reason() {
        let t = ModeTransition::new(AgentMode::Build, AgentMode::Plan).with_reason("开始规划");
        assert_eq!(t.reason.as_deref(), Some("开始规划"));
    }

    #[test]
    fn test_return_to_build_helper() {
        let mut sm = ModeStateMachine::with_initial(AgentMode::Plan);
        assert!(return_to_build(&mut sm).is_ok());
        assert_eq!(sm.current, AgentMode::Build);
    }

    #[test]
    fn test_enter_plan_mode_helper() {
        let mut sm = ModeStateMachine::new();
        assert!(enter_plan_mode(&mut sm).is_ok());
        assert_eq!(sm.current, AgentMode::Plan);
    }

    #[test]
    fn test_enter_compose_mode_helper() {
        let mut sm = ModeStateMachine::new();
        assert!(enter_compose_mode(&mut sm).is_ok());
        assert_eq!(sm.current, AgentMode::Compose);
    }

    #[test]
    fn test_enter_review_mode_helper() {
        let mut sm = ModeStateMachine::new();
        assert!(enter_review_mode(&mut sm).is_ok());
        assert_eq!(sm.current, AgentMode::Review);
    }

    #[test]
    fn test_enter_debug_mode_helper() {
        let mut sm = ModeStateMachine::new();
        assert!(enter_debug_mode(&mut sm).is_ok());
        assert_eq!(sm.current, AgentMode::Debug);
    }

    #[test]
    fn test_full_workflow_build_plan_compose_build() {
        let mut sm = ModeStateMachine::new();
        // Build → Plan → Compose → Build
        assert!(sm.transition(AgentMode::Plan).is_ok());
        assert!(sm.transition(AgentMode::Compose).is_ok());
        assert!(sm.transition(AgentMode::Build).is_ok());
        assert_eq!(sm.transition_count(), 3);
        assert_eq!(sm.current, AgentMode::Build);
    }

    #[test]
    fn test_compose_to_debug_blocked() {
        let mut sm = ModeStateMachine::with_initial(AgentMode::Compose);
        assert!(sm.transition(AgentMode::Debug).is_err());
        // 但 Compose → Build → Debug 是可行的
        assert!(sm.transition(AgentMode::Build).is_ok());
        assert!(sm.transition(AgentMode::Debug).is_ok());
    }

    #[test]
    fn test_icon_not_empty() {
        for mode in AgentMode::all() {
            assert!(!mode.icon().is_empty());
        }
    }

    #[test]
    fn test_display_name_chinese() {
        for mode in AgentMode::all() {
            let name = mode.display_name();
            assert!(name.contains("模式"), "显示名应包含'模式'，实际: {}", name);
        }
    }
}
