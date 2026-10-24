// =============================================================================
// SinoCode CLI - 执行器与权限规则装配
// =============================================================================

use super::*;

// =============================================================================
// 辅助函数
// =============================================================================

/// 截断字符串到指定长度（字符级别，UTF-8 安全）
pub(crate) fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

/// 对敏感信息进行掩码处理，防止明文泄露到终端/日志
pub(crate) fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        "*".repeat(chars.len())
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{}****{}", prefix, suffix)
    }
}

/// 创建工具执行器
pub(crate) fn create_executor(
    plan_mode: bool,
    project_dir: &str,
    custom_tools: &[CustomToolConfig],
    plugin_runtime: Arc<RwLock<PluginRuntime>>,
    extension_tools: Vec<CustomToolConfig>,
    agent_cfg: &AgentLoopConfig,
    allowed_commands: Vec<String>,
) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());

    // 注册配置文件中的自定义工具 + 运行时宿主扩展工具（差距 F）
    // 注：ext_tools 由调用方在 async 上下文中经 read().await 取出后传入，
    // 避免在 async 运行时内对 tokio RwLock 调用 blocking_read() 触发 panic。
    let mut all_tools = custom_tools.to_vec();
    let ext_count = extension_tools.len();
    all_tools.extend(extension_tools);
    if !all_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&all_tools) {
            tracing::warn!("注册自定义工具失败: {}", e);
        } else {
            println!(
                "[自定义工具] 已注册 {} 个自定义工具（{} 个来自宿主扩展）",
                all_tools.len(),
                ext_count
            );
        }
    }

    // v1.0.440：接线会话历史检索器。
    //
    // 此前 CLI 与 GUI 不一致：GUI 注入了 `SessionStoreSearcher`，CLI 一直是
    // `None`。而 `list_sessions` / `read_session_history` 只在这两者注入时才
    // 能真正工作 —— 也就是说 CLI 用户从来没有这两个工具（registry 里干脆
    // 不注册，理由正是"未接线，注册即必败"）。
    //
    // v1.0.440 把这两个工具改成延迟工具（不占每轮上下文），"注册即必败"的
    // 顾虑消失，于是这里可以顺手把 CLI 的 searcher 也接上，两个入口一视同仁。
    //
    // 会话存储初始化失败时降级到临时目录（与 GUI 一致），不因存储不可用而
    // 拖垮整个 CLI 启动。
    let session_store = Arc::new(SessionStore::default_path().unwrap_or_else(|e| {
        eprintln!("[警告] 默认会话存储初始化失败，降级到系统临时目录: {}", e);
        let fallback_dir = std::env::temp_dir().join("sinocode_sessions_fallback");
        SessionStore::new(fallback_dir)
    }));

    let context = ToolContext {
        working_dir: project_dir.to_string(),
        plan_mode: Arc::new(StdRwLock::new(plan_mode)),
        skip_approval: false,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.permission_mode
        // （此前硬编码 "recommended"，/permissions mode 运行时可经句柄热切换）
        permission_mode: Arc::new(StdRwLock::new(agent_cfg.permission_mode.clone())),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.command_idle_timeout_secs
        command_idle_timeout_secs: Arc::new(StdRwLock::new(agent_cfg.command_idle_timeout_secs)),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(StdRwLock::new(None)),
        session_history_searcher: Some(Arc::new(
            sinocode_core::session_store::SessionStoreSearcher::new(session_store),
        )),
        skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime))),
        output_callback: Arc::new(StdRwLock::new(None)),
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，config.general.allowed_commands
        // 命令白名单生效（此前恒 None，设置页配的白名单对 CLI 无效）
        allowed_commands: if allowed_commands.is_empty() {
            None
        } else {
            Some(allowed_commands)
        },
        allowed_commands_override: Arc::new(StdRwLock::new(None)),
        session_allowed_commands: Arc::new(StdRwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: load_permission_rules_with_settings(Path::new(project_dir)),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        // v1.0.437：调用方工具白名单（子代理隔离用，默认不限制）
        caller_tool_allowlist: Default::default(),
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
    };
    // R13-DEP-009：应用入口显式开启 script store 的跨进程持久化。
    // 必须由应用层决定 —— 库层的 `ToolExecutor::new` 有 100+ 调用点
    // （含全部单元测试），默认落盘会污染开发者真实数据。
    let mut executor = ToolExecutor::new_with_policy(
        registry,
        context,
        // 严格校验开关本就取自 agent_cfg（调用方原样传入），直接读配置省一个参数
        if agent_cfg.strict_tool_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    );
    executor.enable_script_store_persistence();
    Arc::new(executor)
}

// =============================================================================
// 权限规则持久化（对标 /permissions 命令）
// =============================================================================

/// permissions.json 的默认路径：~/.sinocode/permissions.json
pub(crate) fn permissions_file_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".sinocode").join("permissions.json"))
}

/// 加载权限规则
///
/// 文件格式：`{"allow": [...], "deny": [...], "ask": [...]}`
/// 文件不存在时返回空规则集（全部使用默认行为）。
pub(crate) fn load_permission_rules() -> PermissionRules {
    let path = match permissions_file_path() {
        Some(p) => p,
        None => return PermissionRules::default(),
    };
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            let value: serde_json::Value =
                serde_json::from_str(&content).unwrap_or(serde_json::Value::Null);
            PermissionRules::from_json(&value)
        }
        Err(_) => PermissionRules::default(),
    }
}

/// 加载权限规则并合并 .claude/settings.json / .sinocode/settings.json 的 permissions 字段
///
/// 优先级：~/.sinocode/permissions.json（用户级，/permissions 命令管理）
///       > .sinocode/settings.json（项目级）
///       > .claude/settings.json（Claude Code 兼容）
///
/// settings.json 的 permissions 格式：
/// `{"permissions": {"allow": [...], "deny": [...], "ask": [...]}}`
pub(crate) fn load_permission_rules_with_settings(project_dir: &Path) -> PermissionRules {
    let mut rules = load_permission_rules();

    // 合并 .claude/settings.json 和 .sinocode/settings.json 的 permissions 字段
    let settings_candidates = [
        project_dir.join(".claude").join("settings.json"),
        project_dir.join(".sinocode").join("settings.json"),
    ];
    for path in &settings_candidates {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(permissions) = value.get("permissions") {
                    let settings_rules = PermissionRules::from_json(permissions);
                    // 合并：settings.json 的规则追加到现有列表（去重）
                    for r in &settings_rules.allow {
                        if !rules.allow.contains(r) {
                            rules.allow.push(r.clone());
                        }
                    }
                    for r in &settings_rules.deny {
                        if !rules.deny.contains(r) {
                            rules.deny.push(r.clone());
                        }
                    }
                    for r in &settings_rules.ask {
                        if !rules.ask.contains(r) {
                            rules.ask.push(r.clone());
                        }
                    }
                }
            }
        }
    }

    rules
}

/// 保存权限规则到 ~/.sinocode/permissions.json
pub(crate) fn save_permission_rules(rules: &PermissionRules) -> anyhow::Result<()> {
    let path = permissions_file_path().ok_or_else(|| anyhow::anyhow!("无法获取用户主目录"))?;
    save_permission_rules_to(&path, rules)
}

/// 把规则集写到**指定路径**
///
/// 路径单列出来是因为「写到真实 `~/.sinocode`」这件事没法在测试里做：
/// `/permissions add`、TUI 的「始终允许」和它们的测试都需要同一个落盘动作，
/// 但只有前者可以碰真用户目录。
pub(crate) fn save_permission_rules_to(path: &Path, rules: &PermissionRules) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::json!({
        "allow": rules.allow,
        "deny": rules.deny,
        "ask": rules.ask,
    });
    let content = serde_json::to_string_pretty(&json)?;
    std::fs::write(path, content)?;
    Ok(())
}

/// 「始终允许」某个工具：加进 allow 列表（就地生效）并落盘，返回是否新增
///
/// 与 TUI 的「本会话都允许」是两档：那一档只动 `runtime_overrides`（进程内），
/// 这一档动的是 `permissions.json`，重启后仍有效，所以必须说清楚放开的范围——
/// 它放开的是**工具名**，不是这个工具能做的所有事：`check_permission` 里的
/// `is_dangerous_command`、`check_path_permission`、配置保护都在规则判定之前跑
/// （`impl_core.rs:407-440` 的注释就是这条边界），命令白名单也照旧生效。
///
/// 落盘失败**不回滚**内存里的规则：本次会话已经按用户的意思放开，只是下次启动
/// 要重新确认；把已经给出去的授权悄悄收回来更糟。
pub(crate) fn add_persistent_allow_rule(
    path: &Path,
    rules: &Arc<std::sync::RwLock<PermissionRules>>,
    tool_name: &str,
) -> anyhow::Result<bool> {
    let (added, snapshot) = {
        let mut guard = rules.write().unwrap_or_else(|e| e.into_inner());
        let added = !guard.allow.iter().any(|r| r == tool_name);
        if added {
            guard.allow.push(tool_name.to_string());
        }
        (added, guard.clone())
    };
    save_permission_rules_to(path, &snapshot)?;
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::{add_persistent_allow_rule, save_permission_rules_to};
    use sinocode_tools::types::PermissionRules;
    use std::sync::{Arc, RwLock};

    /// 从磁盘读回规则集（`load_permission_rules` 钉死在真实 `~/.sinocode`，测试不能用）
    fn read_back(path: &std::path::Path) -> PermissionRules {
        let content = std::fs::read_to_string(path).expect("规则文件应已写出");
        let value: serde_json::Value = serde_json::from_str(&content).expect("应是合法 JSON");
        PermissionRules::from_json(&value)
    }

    #[test]
    fn three_lists_survive_a_save_load_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        // 父目录不存在：写规则时要顺手建出来，否则 /permissions add 首次使用就会失败
        let path = dir.path().join(".sinocode").join("permissions.json");

        let rules = PermissionRules {
            allow: vec!["read_file".to_string()],
            deny: vec!["write_file".to_string()],
            ask: vec!["run_command".to_string()],
        };
        save_permission_rules_to(&path, &rules).unwrap();

        let loaded = read_back(&path);
        assert_eq!(loaded.allow, rules.allow);
        assert_eq!(loaded.deny, rules.deny);
        assert_eq!(loaded.ask, rules.ask);
    }

    /// 「始终允许」的落点：磁盘上那条规则必须与内存里生效的是同一条
    ///
    /// 分两半验证：只测落盘会漏掉「内存没改 → 本次仍被问」，只测内存会漏掉
    /// 「重启后规则消失」。这两件事对用户是同一次授权。
    #[test]
    fn persistent_allow_rule_lands_in_memory_and_on_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("permissions.json");
        let rules = Arc::new(RwLock::new(PermissionRules {
            allow: vec![],
            deny: vec!["web_search".to_string()],
            ask: vec![],
        }));

        assert!(
            add_persistent_allow_rule(&path, &rules, "run_command").unwrap(),
            "首次添加应报告新增"
        );
        assert!(
            !add_persistent_allow_rule(&path, &rules, "run_command").unwrap(),
            "重复的「始终允许」不应堆出第二条相同规则"
        );

        assert_eq!(rules.read().unwrap().allow, vec!["run_command".to_string()]);
        let loaded = read_back(&path);
        assert_eq!(loaded.allow, vec!["run_command".to_string()]);
        // 追加 allow 不能把别的列表冲掉
        assert_eq!(loaded.deny, vec!["web_search".to_string()]);
    }

    /// 落盘失败时内存里的授权保持不动
    ///
    /// 回滚会更糟：用户已经点头放开，悄悄收回去只会让下一次调用莫名其妙又被拦。
    #[test]
    fn a_failed_write_keeps_the_grant_that_already_took_effect() {
        let dir = tempfile::TempDir::new().unwrap();
        // 父路径指向一个普通文件，create_dir_all 必然失败
        std::fs::write(dir.path().join("blocker"), b"x").unwrap();
        let path = dir.path().join("blocker").join("permissions.json");
        let rules = Arc::new(RwLock::new(PermissionRules::default()));

        assert!(add_persistent_allow_rule(&path, &rules, "edit_file").is_err());
        assert_eq!(
            rules.read().unwrap().allow,
            vec!["edit_file".to_string()],
            "写盘失败不该撤销本次会话已给出去的放行"
        );
    }
}
