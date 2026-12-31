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
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_executor(
    plan_mode: bool,
    project_dir: &str,
    custom_tools: &[CustomToolConfig],
    plugin_runtime: Arc<RwLock<PluginRuntime>>,
    extension_tools: Vec<CustomToolConfig>,
    agent_cfg: &AgentLoopConfig,
    allowed_commands: Vec<String>,
    media_config: Option<&sinocode_core::media_tools::MediaToolConfig>,
    lsp_config: &sinocode_tools::lsp::LspConfig,
) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());

    if let Some(config) = media_config {
        if let Err(error) = sinocode_core::media_tools::register_media_tools(
            &registry,
            config.clone(),
            std::path::PathBuf::from(project_dir),
        ) {
            tracing::warn!("生图/视频工具注册失败: {}", error);
        }
    }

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

    // 空串一律落回「推荐」：TUI/REPL 与 GUI 共用 `agent.permission_mode`，
    // serde 缺键时已由 core 的默认值兜底，但内存直构（含旧会话快照）仍可能
    // 带空串——交给审批门就成了非法模式，四档里一个都不选中。
    let permission_mode = if agent_cfg.permission_mode.trim().is_empty() {
        tracing::warn!("permission_mode 为空，已按默认推荐模式 recommended 生效");
        "recommended".to_string()
    } else {
        agent_cfg.permission_mode.clone()
    };

    let context = ToolContext {
        working_dir: project_dir.to_string(),
        plan_mode: Arc::new(StdRwLock::new(plan_mode)),
        skip_approval: false,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.permission_mode
        // （此前硬编码 "recommended"，/permissions mode 运行时可经句柄热切换）
        permission_mode: Arc::new(StdRwLock::new(permission_mode)),
        // 与 permission_mode 同源：脚本内嵌套调用按宿主同一阈值判定审批（S1）
        auto_approve_low_risk: Arc::new(StdRwLock::new(agent_cfg.auto_approve_low_risk)),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.command_idle_timeout_secs
        command_idle_timeout_secs: Arc::new(StdRwLock::new(agent_cfg.command_idle_timeout_secs)),
        default_shell: Arc::new(StdRwLock::new(
            sinocode_tools::types::ShellKind::from_config(&agent_cfg.default_shell),
        )),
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
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: lsp_config.clone(),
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
    executor.enable_job_persistence();
    Arc::new(executor)
}

// =============================================================================
// 权限规则持久化（对标 /permissions 命令）
// =============================================================================

/// permissions.json 的默认路径：~/.sinocode/permissions.json
pub(crate) fn permissions_file_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".sinocode").join("permissions.json"))
}

/// 加载权限规则并合并 .claude/settings.json / .sinocode/settings.json 的 permissions 字段
///
/// 优先级：~/.sinocode/permissions.json（用户级，/permissions 命令管理）
///       > .sinocode/settings.json（项目级）
///       > .claude/settings.json（Claude Code 兼容）
///
/// settings.json 的 permissions 格式：
/// `{"permissions": {"allow": [...], "deny": [...], "ask": [...]}}`
///
/// 实现走 `sinocode_tools::permission_io`——CLI 与 GUI 共用同一份加载逻辑，
/// 避免两侧对同一份 permissions.json 得出不同规则表。
pub(crate) fn load_permission_rules_with_settings(project_dir: &Path) -> PermissionRules {
    sinocode_tools::permission_io::load_permission_rules(
        permissions_file_path().as_deref(),
        Some(project_dir),
    )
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

/// 「始终允许」某个工具或某条命令：规则加进 allow 列表（就地生效）并落盘，返回是否新增
///
/// `rule` 可以是**工具名**（`run_command`）或**specifier 形态**（§9.28 的
/// `run_command(git status)`，规则引擎 `matches_specifier` 按命令 glob 匹配）。
///
/// 与 TUI 的「本会话都允许」是两档：那一档只动 `runtime_overrides`（进程内），
/// 这一档动的是 `permissions.json`，重启后仍有效，所以必须说清楚放开的范围——
/// 它放开的是**规则匹配的那部分调用**，不是这个工具能做的所有事：`check_permission`
/// 里的 `is_dangerous_command`、`check_path_permission`、配置保护都在规则判定之前跑
/// （`impl_core.rs:407-440` 的注释就是这条边界），命令白名单也照旧生效。
///
/// 落盘失败**不回滚**内存里的规则：本次会话已经按用户的意思放开，只是下次启动
/// 要重新确认；把已经给出去的授权悄悄收回来更糟。
// 引擎归一 B4：TUI 手写审批门删除后，生产路径改由 core 的
// `ApprovedAll`/`ApprovedCommand` 分支落盘；保留本函数给 runtime.rs 的
// 持久化回归用例（钉住 permissions.json 的规则形态）。
#[allow(dead_code)]
pub(crate) fn add_persistent_allow_rule(
    path: &Path,
    rules: &Arc<std::sync::RwLock<PermissionRules>>,
    rule: &str,
) -> anyhow::Result<bool> {
    let (added, snapshot) = {
        let mut guard = rules.write().unwrap_or_else(|e| e.into_inner());
        let added = !guard.allow.iter().any(|r| r == rule);
        if added {
            guard.allow.push(rule.to_string());
        }
        (added, guard.clone())
    };
    save_permission_rules_to(path, &snapshot)?;
    Ok(added)
}

/// 把权限模式落盘到用户级 `~/.sinocode/config.toml`（GUI 设置页 / CLI / TUI 三端共用）
///
/// 用「现读现改现写」而不是会话内的启动快照：只落盘 `agent.permission_mode`
/// 这一个字段，其余字段保持磁盘现状——另一端（GUI/TUI）在本会话期间写下的
/// 设置不会被过期的快照悄悄回退。REPL `/permissions mode` 与 TUI
/// `/permissions mode` 共用本助手，保证三端同一份文件、同一种写法。
///
/// 写盘失败由调用方决定降级语义（两端均为「本会话已生效，重启回旧值」，
/// 不回滚内存里已经生效的模式）。
pub(crate) fn persist_permission_mode_to_user_config(mode: &str) -> anyhow::Result<()> {
    persist_config_edit_to_user_config(|c| c.agent.permission_mode = mode.to_string())
}

/// 把一次配置编辑落盘到用户级 `~/.sinocode/config.toml`
///
/// 「目标作用域的磁盘现状 + 编辑」口径（与 [`persist_permission_mode_to_user_config`]
/// 同源）：只改编辑闭包触及的字段，其余字段保持磁盘现状——另一端运行期间写下的
/// 设置不会被会话启动快照悄悄回退。REPL/TUI 的权限设置命令共用本助手。
///
/// 基线**只取用户级文件**（`load_scope_file`），不用 `SinoCodeConfig::load()`：
/// 后者是「用户级 + 已信任项目级」的深合并结果，整体回写会把项目级的明文
/// API Key、feishu secret 等敏感字段物化进 `~/.sinocode/config.toml`——跨作用域
/// 泄漏，且此后对所有项目生效（见 `SinoCodeConfig::load_scope_file` 的同款警告）。
/// 项目级设置留在项目文件里，读取时照常按信任门覆盖，两边语义都不受影响。
pub(crate) fn persist_config_edit_to_user_config(
    edit: impl FnOnce(&mut SinoCodeConfig),
) -> anyhow::Result<()> {
    let path = SinoCodeConfig::user_config_path_pub()
        .ok_or_else(|| anyhow::anyhow!("无法确定用户主目录，config.toml 未写入"))?;
    let mut config = SinoCodeConfig::load_scope_file(&path);
    edit(&mut config);
    config
        .save_to_file(&path)
        .map_err(|e| anyhow::anyhow!("写入 config.toml 失败: {e}"))
}

/// 按用户配置装配沙箱守卫（CLI/TUI 与 GUI 同一份语义）
///
/// 对齐 GUI `AppState::new` 的装配（`gui/src-tauri/src/state.rs:404-415`）：
/// `config.sandbox` 的「网络访问 / 沙箱严格模式」两档在这里真正生效——
/// - `network_enabled = false`：web_fetch / web_search 等网络操作被守卫硬拒；
/// - `strict_mode = true`：白名单外命令需用户审批、越界路径硬拒；
/// - 附加生效项：危险命令/黑名单硬检、受保护文件（.env 等）硬拒、
///   持久化「始终允许」规则（`~/.sinocode/approval_rules.json`，与 GUI
///   安全页的已信任命令列表共用同一份）。
///
/// `allowed_paths` 对齐 GUI：配置了项目根就只放开项目根本身，否则放开 `.`。
pub(crate) fn build_sandbox_guard(
    config: &SinoCodeConfig,
    project_dir: &str,
) -> sinocode_sandbox::SandboxGuard {
    let mut sandbox_config = sinocode_sandbox::SandboxConfig {
        network_enabled: config.sandbox.network_enabled,
        strict_mode: config.sandbox.strict_mode,
        approval_policy: config.sandbox.approval_policy,
        ..Default::default()
    };
    if project_dir.is_empty() || project_dir == "." {
        sandbox_config.allowed_paths = vec![std::path::PathBuf::from(".")];
    } else {
        sandbox_config.allowed_paths = vec![std::path::PathBuf::from(project_dir)];
    }
    let mut guard = sinocode_sandbox::SandboxGuard::new(sandbox_config);
    guard.permissions_mut().load_persistent_rules(project_dir);
    guard
}

/// 包装成共享句柄（启动装配用）
pub(crate) fn create_sandbox_guard(
    config: &SinoCodeConfig,
    project_dir: &str,
) -> Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>> {
    Arc::new(tokio::sync::RwLock::new(build_sandbox_guard(
        config,
        project_dir,
    )))
}

/// **就地重建**共享守卫的内容（CLI/TUI 的 `/sandbox` 热更新用）
///
/// AgentLoop / 审批门都攥着同一个 Arc 句柄，就地替换内容即可让所有持有者
/// 立即用上新配置；持久化「始终允许」规则随重建重新加载（与启动装配同一份
/// 语义，见 [`build_sandbox_guard`]）。
pub(crate) async fn apply_sandbox_settings_in_place(
    guard: &Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>,
    config: &SinoCodeConfig,
    project_dir: &str,
) {
    *guard.write().await = build_sandbox_guard(config, project_dir);
}

#[cfg(test)]
mod tests {
    use super::{
        add_persistent_allow_rule, build_sandbox_guard, create_executor, save_permission_rules_to,
    };
    use sinocode_core::SinoCodeConfig;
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
            deny: vec!["edit_file".to_string()],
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

    /// 配置文件的 approval_policy 必须真的传到运行时 SandboxConfig
    #[test]
    fn sandbox_guard_maps_approval_policy_from_config() {
        let mut config = SinoCodeConfig::default();
        config.sandbox.approval_policy = sinocode_sandbox::ApprovalPolicy::Never;
        let guard = build_sandbox_guard(&config, ".");
        assert_eq!(
            guard.config().approval_policy,
            sinocode_sandbox::ApprovalPolicy::Never
        );
    }

    /// TUI/REPL 共用装配口：审批门读到的权限模式必须来自 `config.agent.permission_mode`
    ///
    /// 三个断言分别对应：新安装默认「推荐」、显式档位原样透传、
    /// 内存直构的空串（旧会话快照等）落回「推荐」而不是非法值。
    #[test]
    fn executor_permission_mode_comes_from_agent_config() {
        use sinocode_core::AgentLoopConfig;

        let dir = tempfile::TempDir::new().unwrap();
        let project_dir = dir.path().to_string_lossy().to_string();
        let build = |agent_cfg: &AgentLoopConfig| {
            create_executor(
                false,
                &project_dir,
                &[],
                Arc::new(tokio::sync::RwLock::new(
                    sinocode_plugins::runtime::PluginRuntime::empty(dir.path().to_path_buf()),
                )),
                Vec::new(),
                agent_cfg,
                Vec::new(),
                None,
                &sinocode_tools::lsp::LspConfig::default(),
            )
        };
        let mode_of = |executor: &sinocode_tools::executor::ToolExecutor| {
            executor
                .context()
                .permission_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };

        let default_cfg = AgentLoopConfig::default();
        assert_eq!(default_cfg.permission_mode, "recommended", "新安装默认推荐");
        assert_eq!(mode_of(&build(&default_cfg)), "recommended");

        let relaxed_cfg = AgentLoopConfig {
            permission_mode: "relaxed".to_string(),
            ..Default::default()
        };
        assert_eq!(mode_of(&build(&relaxed_cfg)), "relaxed", "显式档位透传");

        let empty_cfg = AgentLoopConfig {
            permission_mode: String::new(),
            ..Default::default()
        };
        assert_eq!(mode_of(&build(&empty_cfg)), "recommended", "空串落回推荐");
    }
}
