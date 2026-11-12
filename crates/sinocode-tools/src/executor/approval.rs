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
///
/// `run_command` 类工具还带一条**命令级**临时放行：批准时把用户确认过的那条
/// 命令写进 `session_allowed_commands`，drop 时一并撤销。没有这一条，
/// 「本次允许」解不开执行期的命令白名单门 `is_command_allowed`——工具级放行
/// 与命令级放行是两道独立的门（对齐 `approve_for_session` 的语义，只是加了
/// 生命周期）。同样只撤销自己加进去的：命令在本次之前就已在会话放行集里时，
/// drop 不动它。
#[derive(Debug)]
pub struct ApprovalGrant {
    overrides: Arc<RwLock<HashSet<String>>>,
    tool_name: String,
    added: bool,
    /// 本次临时放行的命令（仅 `run_command` 类工具且参数带 `command` 时才有）
    command: Option<String>,
    /// 该命令在守卫建立前是否已在会话放行集里（已在则 drop 不移除）
    command_preexisting: bool,
    /// `session_allowed_commands` 的句柄，drop 撤销时用
    session_allowed_commands: Arc<RwLock<HashSet<String>>>,
}

impl Drop for ApprovalGrant {
    fn drop(&mut self) {
        if self.added {
            let mut guard = self.overrides.write().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.tool_name);
        }
        if let Some(command) = &self.command {
            if !self.command_preexisting {
                let mut guard = self
                    .session_allowed_commands
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                guard.remove(command);
            }
        }
    }
}

/// 宿主审批阈值：风险等级 **>=** 本值的工具需要用户确认
///
/// **单一事实源**：core `AgentLoop::approval_threshold` 委托到这里。前端审批条
/// 与执行器（脚本内嵌套调用）必须用同一条规则——两套阈值一旦漂移，就会出现
/// 「直调要审批、脚本内不审批直接执行」的绕过（S1，已实证）。
///
/// - `strict`：Medium 及以上
/// - `recommended`（默认）：High 及以上
/// - `relaxed`：仅 Dangerous
/// - `auto_approve_low_risk = false`：一律收紧到 Medium（写入也要确认）
///
/// `full` 模式不在本函数表达：调用方先短路（用户显式全权优先于本开关）。
///
/// 收紧用 `min` 而非 `max`：所有 `mode_threshold` 均 ≥ Medium，`max` 会让开关
/// 在任何模式下都变成 no-op（v1.0.459 初版曾因此失效，见 commit 5c4dd43 复盘）。
pub fn approval_threshold(mode: &str, auto_approve_low_risk: bool) -> RiskLevel {
    let mode_threshold = match mode {
        "strict" => RiskLevel::Medium,
        "relaxed" => RiskLevel::Dangerous,
        _ => RiskLevel::High,
    };
    if auto_approve_low_risk {
        mode_threshold
    } else {
        std::cmp::min(mode_threshold, RiskLevel::Medium)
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

        // deny 高于一切授权（含全权模式）：与 `permission_rejection` 的判定顺序
        // 同一条收紧——显式配置的禁止不允许被批准绕过（此前 runtime_overrides
        // 命中或 full 模式直接 Allow，deny 工具被批准一次后永久失效）。
        if self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .check(tool_name, args)
            == PermissionDecision::Deny
        {
            return PermissionDecision::Deny;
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
                let Some(tool) = self.registry.get(tool_name) else {
                    return PermissionDecision::Allow;
                };
                if self.context.skip_approval {
                    return PermissionDecision::Allow;
                }
                // 脚本内的嵌套调用**不经宿主审批条**（审批是前端在 execute 之前
                // 做的），故这里必须按宿主同一阈值判定：否则 Medium 工具
                // （write_file / edit_file）在 strict 或关掉「低风险自动放行」时，
                // 直调要审批、脚本内却直接执行 —— 真实审批绕过。
                // 判据用 script_result_mode 而非 in_script_batch：后者只包住并发段
                // （host.rs 的 Parallel 分支），串行段不在作用域内，会漏掉一半调用。
                // 只在脚本嵌套作用域内收紧，直调与子代理的既有语义不变。
                if super::script_result_mode() {
                    let mode = self
                        .context
                        .permission_mode
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let auto_low_risk = *self
                        .context
                        .auto_approve_low_risk
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    if tool.risk_level >= approval_threshold(&mode, auto_low_risk) {
                        return PermissionDecision::Ask;
                    }
                }
                if tool.requires_approval {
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
    ///
    /// 还有一道 allow 规则同样解不开的门：`run_command` 的命令白名单
    /// `is_command_allowed`（config.general.allowed_commands 启用时）不读权限规则，
    /// 只认白名单与 `session_allowed_commands`。「始终允许」写的是工具级 allow，
    /// 对「命令不在白名单」这类拒绝无能为力，此时按键同样不该亮。
    pub fn allow_rule_can_unblock(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        let mut rules = self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !rules.allow.iter().any(|r| r == tool_name) {
            rules.allow.push(tool_name.to_string());
        }
        if self
            .permission_rejection(tool_name, args, &rules, false)
            .is_some()
        {
            return false;
        }
        Self::command_arg_of(tool_name, args)
            .map(|command| is_command_allowed(&self.context, command).is_ok())
            .unwrap_or(true)
    }

    /// 「本次允许 / 本会话都允许」这次能不能真的解开拒绝
    ///
    /// 两档共用同一个判定，因为它们写入的是**同一类**放行——工具名进
    /// `runtime_overrides`、命令进 `session_allowed_commands`——差别只在
    /// 生命周期（once 由 `ApprovalGrant` 守卫撤销，session 保留到进程退出）。
    /// 判定依然是真实门禁的试跑：`permission_rejection` 带
    /// `user_approved = true`，即「工具名已在放行集里」这一档会怎么判。
    ///
    /// 与 allow 档（`allow_rule_can_unblock`）的差别：
    /// - Plan Mode 与规则 ask 排在授权短路**之后**，这两档解得开，allow 也解得开；
    /// - 危险命令、路径安全（受保护文件/沙箱越界/路径遍历）排在授权短路**之前**，
    ///   两档都解不开；
    /// - 命令白名单门对这两档**不构成**独立拒绝源：批准时整条命令进
    ///   `session_allowed_commands`，`is_command_allowed` 对会话放行的整条命令
    ///   直接放行——真正被这道门卡住的是 allow 档，由上面那个函数单独把关。
    pub fn grant_can_unblock(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        let rules = self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        self.permission_rejection(tool_name, args, &rules, true)
            .is_none()
    }

    /// `run_command` 类工具参数里的命令原文，其他工具返回 `None`
    ///
    /// 与 `permission_rejection` 开头的命令门用同一份工具名清单
    /// （run_command/bash/shell）：清单漂移会让可用性判定漏掉命令白名单门。
    fn command_arg_of<'a>(tool_name: &str, args: &'a serde_json::Value) -> Option<&'a str> {
        let is_command_tool =
            tool_name == "run_command" || tool_name == "bash" || tool_name == "shell";
        if !is_command_tool {
            return None;
        }
        args.get("command").and_then(|v| v.as_str())
    }

    /// 用户批准**本次**调用：临时放行，返回的守卫 drop 后自动撤销
    ///
    /// `command` 是 `run_command` 类工具本次要执行的那条命令原文（取自参数，
    /// 与执行期 `is_command_allowed` 看到的是同一个字符串，不做 trim/归一）：
    /// 批准的同时把它临时写进 `session_allowed_commands`，否则工具级放行过不了
    /// 执行期的命令白名单门——「本次允许」就名不副实。drop 时一并撤销，
    /// 且只撤销自己加进去的（命令本来就已在会话放行集里时不动）。
    pub fn approve_once(&self, tool_name: &str, command: Option<&str>) -> ApprovalGrant {
        let overrides = self.context.runtime_overrides.clone();
        let added = {
            let mut guard = overrides.write().unwrap_or_else(|e| e.into_inner());
            guard.insert(tool_name.to_string())
        };
        let session_allowed_commands = self.context.session_allowed_commands.clone();
        let (command, command_preexisting) = match command.filter(|c| !c.trim().is_empty()) {
            Some(command) => {
                let preexisting = session_allowed_commands
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(command);
                if !preexisting {
                    session_allowed_commands
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(command.to_string());
                }
                (Some(command.to_string()), preexisting)
            }
            None => (None, false),
        };
        ApprovalGrant {
            overrides,
            tool_name: tool_name.to_string(),
            added,
            command,
            command_preexisting,
            session_allowed_commands,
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
        Self::path_arg_values(args)
            .into_iter()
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
        self.approve_command_for_session(command);
    }

    /// 只把命令写进会话放行集，**不动**工具名
    ///
    /// 为「按路径放行」这类**刻意不插工具名**的授权准备（core `ApprovedWithPath`
    /// 的明确注释：把工具名加进放行集合等于该工具触及的所有路径一并放行，远超
    /// 用户确认的范围——但命令类工具仍需按既有机制放行被确认的那条命令本身）。
    /// `approve_for_session` 的命令段与这里是同一份代码。
    pub fn approve_command_for_session(&self, command: Option<&str>) {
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
