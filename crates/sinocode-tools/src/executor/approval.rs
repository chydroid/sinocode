// =============================================================================
// SinoCode Tools - 工具执行器：审批准入与授权落地
// =============================================================================
// 「这个工具要不要问用户」与「用户批准之后怎么放行」两条规则都归属执行器：
// core AgentLoop、行式 REPL、TUI、GUI 共用同一份判定，避免前端各自猜门槛，
// 也避免批准语义在多个界面里写出第二套。

use super::*;
use crate::types::PermissionDecision;
use std::collections::HashSet;

/// 「仅本次」授权的回滚守卫
///
/// drop 时把工具名从 `runtime_overrides` 移除。必须可撤销：否则批准一次
/// `run_command` 之后该名字长期留在集合里，后续所有调用都跳过审批——
/// 这是「授权一次＝永久放行」的安全越界。core AgentLoop 用
/// `temp_approved_tools` 在一轮结束时做同一件清理，各前端没有那套生命周期，
/// 故由守卫承载。若名字在本次之前就已存在（会话级或信任级授权），不会被移除。
#[derive(Debug)]
pub struct ApprovalGrant {
    overrides: Arc<RwLock<HashSet<String>>>,
    tool_name: String,
    added: bool,
}

impl Drop for ApprovalGrant {
    fn drop(&mut self) {
        if !self.added {
            return;
        }
        let mut guard = self.overrides.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.tool_name);
    }
}

impl ToolExecutor {
    /// 本次调用在执行器内部的准入结论
    ///
    /// 与 `execute` 里的门禁是同一条规则（`execute` 直接调用本函数），
    /// 四态语义：
    /// - `Allow`：可直接执行（含用户已运行时授权、全权模式、规则放行）
    /// - `Deny`：执行器会硬拒（权限规则 deny），不应当作「等用户批准」处理
    /// - `Ask`：执行器会返回 `ToolError::RequiresApproval`，需要用户确认
    /// - `Default`：不会从本函数返回，已按工具风险配置折算成 `Ask` 或 `Allow`
    ///
    /// MCP 工具不走这套门禁（与 `execute` 的 `if !is_mcp_tool` 一致），返回 `Allow`。
    pub fn permission_decision(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> PermissionDecision {
        if tool_name.starts_with("mcp__") {
            return PermissionDecision::Allow;
        }

        let is_user_approved = self
            .context
            .runtime_overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(tool_name);
        let is_full_permission_mode = self
            .context
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";
        if is_user_approved || is_full_permission_mode {
            return PermissionDecision::Allow;
        }

        let rules = self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .check(tool_name, args);
        match rules {
            PermissionDecision::Default => {
                let needs_approval = self
                    .registry
                    .get(tool_name)
                    .map(|tool| tool.requires_approval && !self.context.skip_approval)
                    .unwrap_or(false);
                if needs_approval {
                    PermissionDecision::Ask
                } else {
                    PermissionDecision::Allow
                }
            }
            other => other,
        }
    }

    /// 本次调用是否需要先问用户（`Ask` 的便捷读法，供各前端预检）
    pub fn needs_user_approval(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        matches!(
            self.permission_decision(tool_name, args),
            PermissionDecision::Ask
        )
    }

    /// 「始终允许该工具」这次能不能真的解开拒绝
    ///
    /// allow 规则在门禁里排在安全门**之后**：危险命令、受保护文件、沙箱越界、
    /// 路径遍历、Plan Mode、deny 规则都不是「往 allow 加一条」能解开的。
    /// 界面把「始终允许」的按键亮在这些拒绝上，就是让用户点了个不会生效的按钮。
    ///
    /// 这里不另立判定：拿当前规则表克隆一份、追加该按键真的会写进去的那条
    /// （工具名进 allow），再走同一条 `permission_rejection` 顺序，能过才算可持久化。
    pub fn allow_rule_can_unblock(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        let mut rules = self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !rules.allow.iter().any(|r| r == tool_name) {
            rules.allow.push(tool_name.to_string());
        }
        self.permission_rejection(tool_name, args, &rules).is_none()
    }

    /// 用户批准**本次**调用：临时放行，返回的守卫 drop 后自动撤销
    pub fn approve_once(&self, tool_name: &str) -> ApprovalGrant {
        let overrides = self.context.runtime_overrides.clone();
        let added = {
            let mut guard = overrides.write().unwrap_or_else(|e| e.into_inner());
            guard.insert(tool_name.to_string())
        };
        ApprovalGrant {
            overrides,
            tool_name: tool_name.to_string(),
            added,
        }
    }

    /// 本次调用里「按路径放行确实能解开拒绝」的目标路径
    ///
    /// 只对**受保护文件**这类拒绝返回 `Some`：路径白名单只在那一处被查，
    /// 沙箱越界与路径遍历即使用户「允许该路径」也仍会被拒（见 `protected_path_hit`
    /// 注释）。返回 `None` 时前端不该显示路径授权按键，否则就是给了一个兑现不了的承诺。
    ///
    /// 返回值是归一化后的绝对路径，调用方直接把它作为白名单模式登记
    /// （精确文件，不是 `目录/**`）——最小权限，与 core `ApprovedWithPath` 分支一致。
    pub fn path_grant_target(&self, args: &serde_json::Value) -> Option<String> {
        Self::PATH_ARG_KEYS
            .iter()
            .filter_map(|key| args.get(*key).and_then(|v| v.as_str()))
            .find_map(|file_path| self.protected_path_hit(file_path))
    }

    /// 用户批准**本会话后续同类**操作
    ///
    /// 工具名进 `runtime_overrides` 后不再撤销；命令类工具（`run_command` 等）
    /// 还要把用户实际确认过的那条命令写进 `session_allowed_commands`，否则执行器
    /// 的白名单门 `is_command_allowed` 仍会在下一次拦下它——工具级放行不等于
    /// 命令级放行（对齐 core AgentLoop 的 `ApprovedAll` 分支）。
    pub fn approve_for_session(&self, tool_name: &str, command: Option<&str>) {
        {
            let mut guard = self
                .context
                .runtime_overrides
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard.insert(tool_name.to_string());
        }
        if let Some(command) = command.filter(|c| !c.trim().is_empty()) {
            let mut guard = self
                .context
                .session_allowed_commands
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard.insert(command.to_string());
        }
    }
}
