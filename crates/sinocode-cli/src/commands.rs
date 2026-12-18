// =============================================================================
// SinoCode CLI - 子命令处理
// =============================================================================

use super::*;
use sinocode_core::session_store::SessionMetadata;

/// 校验媒体生成端点的 base_url（与 GUI `validate_webhook_url` 同口径）。
///
/// 只允许 HTTPS，或精确的 `http://127.0.0.1[:port][/path]` 本机开发地址。前缀匹配
/// 会让 `http://127.0.0.1.evil.com` 这类地址绕过校验，把明文请求发往外部域名，
/// 故取 scheme 后的 authority、去掉端口后与 `127.0.0.1` 精确比对。
fn validate_media_base_url(value: &str) -> anyhow::Result<()> {
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        // userinfo 必须整体拒绝：`http://127.0.0.1:80@evil.com` 的 authority
        // 以 `127.0.0.1` 开头，按 `:` 切出来的 "host" 也是 `127.0.0.1`，但
        // 真正的请求主机是 `@` 之后的 evil.com —— 明文流量会发往外部域名。
        // 同理端口必须是纯数字，否则 `127.0.0.1:abc` 这类地址的解析口径
        // 由底层 HTTP 客户端决定，不能当作本机地址放行。
        if authority.contains('@') {
            anyhow::bail!("媒体模型 base_url 的 authority 不得包含用户信息（@）");
        }
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        let port_ok = port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        if host == "127.0.0.1" && port_ok {
            return Ok(());
        }
    }
    anyhow::bail!("媒体模型 base_url 必须使用 HTTPS（本地开发仅允许 http://127.0.0.1）")
}

/// 把 `/config set image_model|video_model <JSON>` 的值写进配置槽位。
///
/// 与 GUI `set_config` 同形：值是**整个对象**的 JSON。解析失败或 base_url 非 HTTPS
/// 时返回错误、不落盘。抽成纯函数便于回归测试直接覆盖解析与校验分支。
fn apply_media_config_key(
    config: &mut SinoCodeConfig,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    let media: sinocode_core::media::MediaModelConfig = serde_json::from_str(value)
        .map_err(|e| anyhow::anyhow!("无效的 {key} 配置（应为 JSON 对象）: {e}"))?;
    if !media.base_url.trim().is_empty() {
        validate_media_base_url(&media.base_url)?;
    }
    if key == "image_model" {
        config.image_model = media;
    } else {
        config.video_model = media;
    }
    Ok(())
}

/// 解析并校验 agent 数值字段，范围与 `AgentLoopConfig::validate()` 保持一致。
fn parse_agent_bounded<T>(value: &str, field: &str, min: T, max: T) -> anyhow::Result<T>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
    T::Err: std::fmt::Display,
{
    let n: T = value
        .parse()
        .map_err(|e| anyhow::anyhow!("{field} 解析失败: {e}"))?;
    if n < min || n > max {
        anyhow::bail!("{field} 必须在 {min}..={max} 之间（当前: {n}）");
    }
    Ok(n)
}

/// 校验 agent.permission_mode 枚举，与 `AgentLoopConfig::validate()` 保持一致。
fn validate_permission_mode(value: &str) -> anyhow::Result<()> {
    match value {
        "strict" | "recommended" | "relaxed" | "full" => Ok(()),
        other => anyhow::bail!(
            "permission_mode '{}' 无效，必须是 strict/recommended/relaxed/full 之一",
            other
        ),
    }
}

/// 处理配置子命令
pub(crate) fn handle_config(action: Option<ConfigAction>, quiet: bool) -> anyhow::Result<()> {
    match action {
        Some(ConfigAction::Show) => {
            let config = SinoCodeConfig::load();
            println!("📋 当前配置:");
            println!("   提供商: {}", config.general.default_provider);
            println!("   模型: {}", config.general.default_model);
            println!("   上下文窗口: {} tokens", config.general.context_window);
            println!(
                "   Plan Mode: {}",
                if config.agent.plan_mode {
                    "开启"
                } else {
                    "关闭"
                }
            );
            println!(
                "   自动审批低风险操作: {}",
                if config.agent.auto_approve_low_risk {
                    "开启"
                } else {
                    "关闭"
                }
            );
            println!("   最大迭代次数: {}", config.agent.max_iterations);
            println!(
                "   沙箱网络访问: {}",
                if config.sandbox.network_enabled {
                    "允许"
                } else {
                    "禁止"
                }
            );
            println!(
                "   沙箱严格模式: {}",
                if config.sandbox.strict_mode {
                    "开启"
                } else {
                    "关闭"
                }
            );

            // 显示配置的提供商列表
            if config.general.providers.is_empty() {
                println!("   已配置提供商: (无，使用默认)");
            } else {
                println!("   已配置提供商:");
                for entry in &config.general.providers {
                    println!(
                        "     - {} (类型: {}, 模型: {})",
                        entry.name, entry.provider_type, entry.model
                    );
                }
            }

            // 显示 API Key 配置状态（不显示实际值）
            // #13：明文优先看独立凭证文件（优先级最高），再回退旧 `[api_keys]`
            let credential_keys = sinocode_core::credentials::all_keys();
            println!("   API Keys:");
            if credential_keys.is_empty() && config.api_keys.is_empty() {
                println!("     (未在配置文件中设置，使用环境变量)");
            }
            for (name, keys) in &credential_keys {
                let pool = if keys.len() > 1 {
                    format!("（共 {} 把可轮换）", keys.len())
                } else {
                    String::new()
                };
                println!("     {}: 已配置{}（凭证文件）", name, pool);
            }
            for (name, values) in &config.api_keys {
                // 多把 key 只报把数，值绝不外泄
                let count = values.keys().len();
                let pool = if count > 1 {
                    format!("（共 {} 把可轮换）", count)
                } else {
                    String::new()
                };
                println!(
                    "     {}: 已配置{}（config.toml 明文，建议迁移）",
                    name, pool
                );
            }
            if !credential_keys.is_empty() {
                if let Some(path) = sinocode_core::credentials::credentials_path() {
                    println!("   凭证文件: {}", path.display());
                }
            }

            // 配置来源诊断：回答「这个值到底来自哪个文件」
            let report = SinoCodeConfig::source_report();
            println!("   配置来源（后者覆盖前者）:");
            if report.entries.is_empty() {
                println!("     (无配置文件，全部使用内置默认值)");
            }
            for entry in &report.entries {
                let scope = match entry.scope {
                    sinocode_core::ConfigScope::User => "用户级",
                    sinocode_core::ConfigScope::Project => "项目级",
                };
                match &entry.ignored_reason {
                    Some(reason) => println!(
                        "     - [{}] {}（未生效：{}）",
                        scope,
                        entry.path.display(),
                        reason
                    ),
                    None => {
                        println!("     - [{}] {}", scope, entry.path.display());
                        if entry.keys.is_empty() {
                            println!("        (未显式设置任何键)");
                        } else {
                            println!("        {}", entry.keys.join(", "));
                        }
                    }
                }
            }
            for warning in &report.warnings {
                println!("   ⚠️  {}", warning);
            }
        }
        Some(ConfigAction::Set { key, value, scope }) => {
            // 作用域感知写盘：基线是目标作用域文件自己的内容。此前的
            // `config.save()` 恒写用户级 + 深合并基线，会同时造成两个问题：
            // ① 项目级配置存在时改动「写了不生效」；② 合并结果把另一作用域
            // 的明文 API Key 物化进目标文件（泄漏）
            let (mut config, path) = crate::provider_cmd::load_and_target(&scope)?;
            // 根据键路径设置配置项
            match key.as_str() {
                "general.default_provider" => {
                    // fail-fast：指向不存在提供商的默认值只会让启动降级成简化循环
                    let v = value.trim();
                    if !v.is_empty() {
                        let merged = SinoCodeConfig::load();
                        if !merged.general.providers.iter().any(|p| p.name == v) {
                            let names: Vec<&str> = merged
                                .general
                                .providers
                                .iter()
                                .map(|p| p.name.as_str())
                                .collect();
                            anyhow::bail!("提供商 '{}' 不存在。已配置: {}", v, names.join(", "));
                        }
                    }
                    config.general.default_provider = v.to_string();
                }
                "general.default_model" => config.general.default_model = value.clone(),
                "general.context_window" => {
                    // 与加载期下限（config.rs 的 MIN_CONTEXT_WINDOW）同口径：
                    // 旧版先收下 0，下次启动又被静默重置回 200000
                    const MIN_CONTEXT_WINDOW: usize = 1000;
                    let n: usize = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("context_window 必须是正整数"))?;
                    if n < MIN_CONTEXT_WINDOW {
                        anyhow::bail!("context_window 不能小于 {MIN_CONTEXT_WINDOW}");
                    }
                    config.general.context_window = n;
                }
                "agent.max_iterations" => {
                    config.agent.max_iterations =
                        parse_agent_bounded(&value, "max_iterations", 1, 10000)?;
                }
                "agent.inference_timeout_secs" => {
                    config.agent.inference_timeout_secs =
                        parse_agent_bounded(&value, "inference_timeout_secs", 1, 3600)?;
                }
                "agent.agent_timeout_secs" => {
                    config.agent.agent_timeout_secs =
                        parse_agent_bounded(&value, "agent_timeout_secs", 1, 172_800)?;
                }
                "agent.compaction_threshold" => {
                    config.agent.compaction_threshold =
                        parse_agent_bounded(&value, "compaction_threshold", 1000, 2_000_000)?;
                }
                "agent.plan_mode" => {
                    config.agent.plan_mode = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("plan_mode 必须是 true 或 false"))?;
                }
                "agent.auto_approve_low_risk" => {
                    config.agent.auto_approve_low_risk = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_approve_low_risk 必须是 true 或 false")
                    })?;
                }
                "agent.permission_mode" => {
                    validate_permission_mode(&value)?;
                    config.agent.permission_mode = value.clone();
                }
                "agent.auto_review" => {
                    config.agent.auto_review = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("auto_review 必须是 true 或 false"))?;
                }
                "agent.auto_lint_after_edit" => {
                    config.agent.auto_lint_after_edit = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_lint_after_edit 必须是 true 或 false")
                    })?;
                }
                "agent.auto_test_after_edit" => {
                    config.agent.auto_test_after_edit = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_test_after_edit 必须是 true 或 false")
                    })?;
                }
                "agent.auto_fix_after_edit" => {
                    config.agent.auto_fix_after_edit = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("auto_fix_after_edit 必须是 true 或 false"))?;
                }
                "agent.auto_commit_after_task" => {
                    config.agent.auto_commit_after_task = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_commit_after_task 必须是 true 或 false")
                    })?;
                }
                "agent.stream_idle_timeout_secs" => {
                    config.agent.stream_idle_timeout_secs = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("stream_idle_timeout_secs 必须是正整数"))?;
                }
                "agent.thinking_only_timeout_secs" => {
                    config.agent.thinking_only_timeout_secs = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("thinking_only_timeout_secs 必须是正整数"))?;
                }
                "agent.no_content_wall_clock_timeout_secs" => {
                    config.agent.no_content_wall_clock_timeout_secs =
                        value.parse().map_err(|_| {
                            anyhow::anyhow!("no_content_wall_clock_timeout_secs 必须是正整数")
                        })?;
                }
                "agent.no_mutation_stall_secs" => {
                    config.agent.no_mutation_stall_secs = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("no_mutation_stall_secs 必须是正整数"))?;
                }
                "agent.command_idle_timeout_secs" => {
                    config.agent.command_idle_timeout_secs = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("command_idle_timeout_secs 必须是正整数"))?;
                }
                "agent.default_shell" => {
                    let kind = sinocode_tools::types::ShellKind::from_config(&value);
                    config.agent.default_shell = kind.as_config().to_string();
                }
                "agent.trusted_tools" => {
                    config.agent.trusted_tools = value
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "agent.tool_permissions" => {
                    let map: std::collections::HashMap<String, String> =
                        serde_json::from_str(&value)
                            .map_err(|e| anyhow::anyhow!("无效的工具权限策略 JSON: {}", e))?;
                    config.agent.tool_permissions = map
                        .into_iter()
                        .filter_map(|(k, v)| {
                            let policy = match v.to_lowercase().as_str() {
                                "auto" => sinocode_tools::types::PermissionPolicy::Auto,
                                "confirm" => sinocode_tools::types::PermissionPolicy::Confirm,
                                "deny" => sinocode_tools::types::PermissionPolicy::Deny,
                                _ => return None,
                            };
                            Some((k, policy))
                        })
                        .collect();
                }
                "agent.agent_effort_level" => {
                    config.agent.agent_effort_level = match value.to_lowercase().as_str() {
                        "fast" => sinocode_models::effort::EffortLevel::Fast,
                        "normal" => sinocode_models::effort::EffortLevel::Normal,
                        "high" => sinocode_models::effort::EffortLevel::High,
                        "ultra" => sinocode_models::effort::EffortLevel::Ultra,
                        _ => {
                            anyhow::bail!("无效努力级别: {}（可选 fast|normal|high|ultra）", value)
                        }
                    };
                }
                "agent.output_style" => {
                    config.agent.output_style = match value.to_lowercase().as_str() {
                        "default" => sinocode_core::config::OutputStyle::Default,
                        "explanatory" => sinocode_core::config::OutputStyle::Explanatory,
                        "learning" => sinocode_core::config::OutputStyle::Learning,
                        other => sinocode_core::config::OutputStyle::Custom {
                            instructions: other.to_string(),
                        },
                    };
                }
                "agent.extended_thinking_enabled" => {
                    config.agent.extended_thinking.enabled = value.parse().map_err(|_| {
                        anyhow::anyhow!("extended_thinking_enabled 必须是 true 或 false")
                    })?;
                }
                "agent.thinking_effort_level" => {
                    // v1.0.597：`auto` 清除显式定档，回到按任务难度自动定档；
                    // 显式档位必须**同时写派生预算**——`AgentLoop::effective_thinking_level`
                    // 用 `budget_tokens.is_some()` 区分「显式定档」与「未定档」，
                    // 只写档位不写预算会让这次设置被自动定档静默覆盖。
                    // 语义与 GUI `set_config` 共用 `ExtendedThinkingConfig::from_level_str`，
                    // 避免两处各写一份而漂移。
                    // 注意：不能在此提前 `return`——`save_to` 在本 match 之后统一
                    // 执行，提前返回会导致这次修改不落盘。
                    match sinocode_models::types::ExtendedThinkingConfig::from_level_str(&value) {
                        Ok(None) => {
                            // auto：只清预算即可，档位回到默认中档
                            config.agent.extended_thinking.enabled = true;
                            config.agent.extended_thinking.budget_tokens = None;
                            config.agent.extended_thinking.effort_level =
                                sinocode_models::types::EffortLevel::Medium;
                        }
                        Ok(Some((level, cfg))) => {
                            config.agent.extended_thinking.enabled = cfg.enabled;
                            config.agent.extended_thinking.budget_tokens = cfg.budget_tokens;
                            config.agent.extended_thinking.effort_level = level;
                        }
                        Err(e) => anyhow::bail!("{e}"),
                    }
                }
                "agent.show_international_models" => {
                    config.agent.show_international_models = value == "true";
                }
                "general.reasoning_preview_len" => {
                    let n: usize = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("reasoning_preview_len 必须是正整数"))?;
                    if n > 1000 {
                        anyhow::bail!("reasoning_preview_len 不能大于 1000");
                    }
                    config.general.reasoning_preview_len = n;
                }
                "general.collapse_completed_process" => {
                    config.general.collapse_completed_process = value.parse().map_err(|_| {
                        anyhow::anyhow!("collapse_completed_process 必须是 true 或 false")
                    })?;
                }
                "general.theme" | "theme" => {
                    // 只接受 dark / light：写进未知值会让 TUI 与 GUI 都静默回落，
                    // 用户以为切换成功却看不到变化。
                    let v = value.trim().to_ascii_lowercase();
                    if v != "dark" && v != "light" {
                        anyhow::bail!("theme 只能是 dark 或 light");
                    }
                    config.general.theme = v;
                }
                "general.language" => {
                    config.general.language = value.clone();
                }
                "general.simple_model" => {
                    config.general.simple_model = value.clone();
                }
                "general.complex_model" => {
                    config.general.complex_model = value.clone();
                }
                "general.allowed_commands" => {
                    // JSON 数组：命令白名单，限制 run_command 可执行的命令
                    let commands: Vec<String> = serde_json::from_str(&value)
                        .map_err(|e| anyhow::anyhow!("无效的命令白名单 JSON: {}", e))?;
                    config.general.allowed_commands = commands;
                }
                // ── R-v1.0.309: 飞书双向通知配置项 ──
                // 这些 key 自 v1.0.309 飞书功能上线起就在 GeneralConfig 中存在，
                // 但 CLI 的 config set 此前遗漏了处理，所有 feishu_* 修改被静默拒绝
                // （落到 fail-fast 分支），导致配置从未真正持久化。
                "general.feishu_enabled" => {
                    config.general.feishu_enabled = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("feishu_enabled 必须是 true 或 false"))?;
                }
                "general.feishu_app_id" => {
                    config.general.feishu_app_id = value.clone();
                }
                "general.feishu_app_secret" => {
                    config.general.feishu_app_secret = value.clone();
                }
                "general.feishu_target_open_id" => {
                    config.general.feishu_target_open_id = value.clone();
                }
                "general.feishu_timeout_minutes" => {
                    let n: u64 = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("feishu_timeout_minutes 必须是正整数"))?;
                    config.general.feishu_timeout_minutes = n.clamp(5, 1440);
                }
                // ── [memory] 持久记忆配置 ──
                "memory.auto_capture" => {
                    config.memory.auto_capture = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("memory.auto_capture 必须是 true 或 false"))?;
                }
                "memory.recall_budget_chars" => {
                    let n: usize = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("memory.recall_budget_chars 必须是正整数"))?;
                    config.memory.recall_budget_chars = n.clamp(100, 20_000);
                }
                "server.host" => {
                    config.server.host = value.clone();
                }
                "server.port" => {
                    config.server.port = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("server.port 必须是正整数"))?;
                }
                "sandbox.network_enabled" => {
                    config.sandbox.network_enabled = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("network_enabled 必须是 true 或 false"))?;
                }
                "sandbox.strict_mode" => {
                    config.sandbox.strict_mode = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("strict_mode 必须是 true 或 false"))?;
                }
                // ── [image_model] / [video_model] 任务型模型槽位 ──
                // 与 GUI `set_config` 同形：值是**整个对象**的 JSON（不是子键），
                // 例如 `{"provider":"openai","model":"gpt-image-1","base_url":"https://..."}`。
                // 直接解析成 MediaModelConfig 再整体覆盖，避免逐子键写盘时漏字段。
                "image_model" | "video_model" => {
                    apply_media_config_key(&mut config, &key, &value)?;
                }
                k if k.starts_with("api_keys.") => {
                    let provider_name = k
                        .strip_prefix("api_keys.")
                        .expect("starts_with 保证前缀存在");
                    // #13：密钥不再写进 config.toml（会被整份重写/可能进仓库），
                    // 统一落到 `<SINOCODE_HOME>/credentials.toml` 的 `[keys]` 段；
                    // 解析优先级里凭证文件最高，写后下一次请求即生效（热轮换）。
                    //
                    // 逗号分隔 = 一个提供商多把 key（顺序即优先级，429 时按序轮换）；
                    // 只有一把时仍存成字符串，不会把别人的配置改写成数组。
                    let keys: Vec<String> = value
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if keys.is_empty() {
                        return Err(anyhow::anyhow!(
                            "API Key 不能为空（逗号分隔可配多把轮换 key）"
                        ));
                    }
                    // 顺手清掉 config.toml 里的旧明文，避免同一条 key 留在两处
                    if config
                        .api_keys
                        .remove(&provider_name.to_lowercase())
                        .is_some()
                    {
                        crate::provider_cmd::save_to(&config, &path)?;
                    }
                    let written = sinocode_core::credentials::save_keys(provider_name, &keys)?;
                    if !quiet {
                        println!(
                            "🔑 已写入凭证文件: {}（提供商 {}，{} 把 key）",
                            written.display(),
                            provider_name.to_lowercase(),
                            keys.len()
                        );
                        println!(
                            "   提示：credentials.toml 权限应为 600（POSIX），该文件已加入沙箱保护清单"
                        );
                    }
                }
                _ => {
                    // 未知键 fail-fast：旧版只警告并以 0 退出，脚本无法感知拼写错误。
                    // 下方列表必须与上面的 match 分支保持同步，否则用户按提示仍会踩到 fail-fast。
                    anyhow::bail!(
                        "未知配置项: {}\n支持的配置项:\n  \
                         general.default_provider, general.default_model, general.context_window\n  \
                         general.reasoning_preview_len, general.collapse_completed_process\n  \
                         general.theme, general.language, general.simple_model, general.complex_model\n  \
                         general.allowed_commands\n  \
                         general.feishu_enabled, general.feishu_app_id, general.feishu_app_secret\n  \
                         general.feishu_target_open_id, general.feishu_timeout_minutes\n  \
                         agent.max_iterations, agent.inference_timeout_secs, agent.agent_timeout_secs\n  \
                         agent.compaction_threshold, agent.plan_mode, agent.auto_approve_low_risk\n  \
                         agent.permission_mode, agent.auto_review, agent.auto_lint_after_edit\n  \
                         agent.auto_test_after_edit, agent.auto_fix_after_edit\n  \
                         agent.auto_commit_after_task, agent.stream_idle_timeout_secs\n  \
                         agent.thinking_only_timeout_secs, agent.no_content_wall_clock_timeout_secs\n  \
                         agent.no_mutation_stall_secs\n  \
                         agent.command_idle_timeout_secs, agent.default_shell, agent.trusted_tools\n  \
                         agent.tool_permissions\n  \
                         agent.agent_effort_level, agent.output_style\n  \
                         agent.extended_thinking_enabled, agent.thinking_effort_level\n  \
                         agent.show_international_models\n  \
                         memory.auto_capture, memory.recall_budget_chars\n  \
                         server.host, server.port\n  \
                         sandbox.network_enabled, sandbox.strict_mode\n  \
                         image_model, video_model（整对象 JSON：{{\"provider\":..,\"model\":..,\"base_url\":..}}）\n  \
                         api_keys.<provider_name>\n（可加 --scope user|project|active 指定写入作用域）",
                        key
                    );
                }
            }

            crate::provider_cmd::save_to(&config, &path)?;
            // 安全：对 api_keys 等敏感值进行掩码输出，防止明文泄露到终端/日志
            // quiet 模式（TUI 复用同一套写盘逻辑）：不往 stdout 打点，
            // 否则会污染 TUI 的 alternate screen
            if !quiet {
                let display_value = if key.starts_with("api_keys.")
                    || key.contains("secret")
                    || key.contains("token")
                    || key.contains("password")
                {
                    mask_secret(&value)
                } else {
                    value.clone()
                };
                println!("⚙️  设置 {} = {}", key, display_value);
                println!("   已保存到: {}", path.display());
            }
        }
        Some(ConfigAction::Init) => match SinoCodeConfig::init() {
            Ok(path) => {
                println!("🔧 配置文件已创建: {:?}", path);
                println!("   你可以编辑此文件来配置 API Keys 和其他选项");
            }
            Err(e) => {
                println!("⚠️  初始化配置失败: {}", e);
            }
        },
        Some(ConfigAction::Schema { catalog }) => {
            // stdout 只放产物本身（可安全重定向给编辑器/CI），诊断信息一律走 stderr。
            if catalog {
                print!(
                    "{}",
                    sinocode_core::config_schema::render_catalog(
                        &sinocode_core::config_schema::config_schema()
                    )
                );
            } else {
                print!("{}", sinocode_core::config_schema::config_schema_pretty());
            }
        }
        None => {
            println!("📋 配置管理:");
            println!("   sinocode config show              - 显示当前配置");
            println!("   sinocode config set <key> <value> - 设置配置项");
            println!("   sinocode config init              - 初始化配置文件");
            println!(
                "   sinocode config schema            - 输出配置 JSON Schema（draft 2020-12）"
            );
            println!();
            println!("   示例:");
            println!("   sinocode config set general.default_model deepseek-v4-flash");
            println!();
            println!("   大模型提供商建议用专门的子命令（更安全，不会在 shell history 留下密钥）:");
            println!("   sinocode provider list                          - 列出全部 provider");
            println!("   sinocode provider add --name <名> --base-url <地址> --model <模型> \\");
            println!("                      --api-key-env <环境变量名> --set-default");
            println!("   sinocode provider test <名>                     - 测试连通性");
        }
    }
    Ok(())
}

/// 处理插件子命令
pub(crate) async fn handle_plugin(action: PluginAction, project_dir: &str) -> anyhow::Result<()> {
    let client = MarketplaceClient::new();
    let project_root = std::path::PathBuf::from(project_dir);

    match action {
        PluginAction::Install {
            name,
            git,
            path,
            all,
            commit,
            scope,
        } => {
            handle_plugin_install(
                &client,
                &name,
                git,
                path,
                all,
                commit.as_deref(),
                &scope,
                &project_root,
            )
            .await?;
        }
        PluginAction::Uninstall { name, scope } => {
            handle_plugin_uninstall(&client, &name, &scope, &project_root).await?;
        }
        PluginAction::List => {
            handle_plugin_list(&project_root).await?;
        }
        PluginAction::Search { query } => {
            handle_plugin_search(&client, &query).await?;
        }
        PluginAction::Marketplace { action } => {
            handle_plugin_marketplace(&client, action).await?;
        }
        PluginAction::Update { name } => {
            handle_plugin_update(&client, name, &project_root).await?;
        }
        PluginAction::Rollback { name, scope } => {
            handle_plugin_rollback(&client, &name, &scope, &project_root).await?;
        }
        PluginAction::Enable { name } => {
            let msg = handle_plugin_toggle(&name, true).await?;
            println!("{}", msg);
        }
        PluginAction::Disable { name } => {
            let msg = handle_plugin_toggle(&name, false).await?;
            println!("{}", msg);
        }
    }
    Ok(())
}

/// 启用/禁用插件或技能
///
/// 状态持久化到 `~/.sinocode/disabled_plugins.json`（格式 `{"disabled": [...]}`）。
/// 启用：从 disabled 列表移除；禁用：加入 disabled 列表（去重）。
/// 仅修改持久化状态，运行时热加载由调用方（REPL 通过 `reload_plugin_runtime`）负责。
pub(crate) async fn handle_plugin_toggle(name: &str, enable: bool) -> anyhow::Result<String> {
    let mut disabled = sinocode_plugins::compat::load_disabled_plugins().await;
    let msg = if enable {
        let before = disabled.len();
        disabled.retain(|n| n != name);
        if disabled.len() == before {
            format!("✓ {} 已是启用状态", name)
        } else {
            format!("✓ 已启用: {}", name)
        }
    } else {
        if disabled.iter().any(|n| n == name) {
            format!("✓ {} 已是禁用状态", name)
        } else {
            disabled.push(name.to_string());
            format!("✓ 已禁用: {}", name)
        }
    };
    sinocode_plugins::compat::save_disabled_plugins(&disabled)
        .await
        .map_err(|e| anyhow::anyhow!("保存禁用状态失败: {}", e))?;
    Ok(msg)
}

/// 安装插件/技能
// 参数与 `plugin install` 的命令行开关一一对应，且彼此独立（git/path/all/commit/scope），
// 为两个调用点拆结构体只会让调用方更啰嗦。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_plugin_install(
    client: &MarketplaceClient,
    name: &str,
    git: bool,
    path: bool,
    all: bool,
    commit: Option<&str>,
    scope: &str,
    project_root: &std::path::Path,
) -> anyhow::Result<sinocode_plugins::InstalledEntry> {
    if commit.is_some() && (!git || all) {
        anyhow::bail!("--commit 只能与 --git 单条目安装一起使用");
    }
    println!("📦 安装: {} (作用域: {})", name, scope);

    let entry = if git {
        if !MarketplaceClient::check_git_available() {
            anyhow::bail!("系统未安装 git，无法从 Git URL 安装");
        }
        if all {
            println!("  → 从 Git 克隆并安装全部技能: {}", name);
            let installed = client
                .install_all_skills_from_git(name, scope, Some(project_root))
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            if installed.is_empty() {
                anyhow::bail!(
                    "没有可安装的技能：仓库中未发现技能，或全部技能均已存在（已跳过重复安装）"
                );
            }
            for e in &installed {
                println!("✓ 技能已安装: {} → {}", e.name, e.path.display());
            }
            let first = installed[0].clone();
            if installed.len() > 1 {
                println!(
                    "  （共 {} 个，本次完整安装，上方为主要条目）",
                    installed.len()
                );
            }
            return Ok(first);
        }
        match commit {
            Some(sha) => {
                println!("  → 按提交抓取: {} @ {}", name, sha);
                client
                    .install_git_at_commit(name, sha, scope, Some(project_root))
                    .await
            }
            None => {
                println!("  → 从 Git 克隆: {}", name);
                client
                    .install_from_git(name, scope, Some(project_root))
                    .await
            }
        }
        .map_err(|e| anyhow::anyhow!("{}", e))?
    } else if path {
        let src = std::path::Path::new(name);
        println!("  → 从本地路径复制: {}", name);
        client
            .install_from_path(src, scope, Some(project_root))
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?
    } else {
        // 市场安装：解析 name@marketplace
        let (skill_name, marketplace_name) = parse_market_ref(name);
        let config = MarketplaceConfig::load().await;
        let source = config.find(&marketplace_name).cloned().ok_or_else(|| {
            anyhow::anyhow!(
                "未找到市场源: {}（请先使用 `sinocode plugin marketplace add` 添加）",
                marketplace_name
            )
        })?;

        println!("  → 从市场 '{}' 拉取清单...", marketplace_name);
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| anyhow::anyhow!("拉取市场清单失败: {}", e))?;

        let entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| anyhow::anyhow!("市场中未找到技能: {}", skill_name))?
            .clone();

        println!("  → 安装: {} v{}", entry.name, entry.version);
        // 带依赖解析：plugin.json 声明的子依赖从同一市场递归补装
        // （已装且满足跳过；缺失/失败告警不阻断主体）
        client
            .install_skill_with_dependencies(&source, &entry, scope, Some(project_root))
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?
    };

    match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => {
            println!("✓ 插件包已安装: {} → {}", entry.name, entry.path.display());
        }
        sinocode_plugins::InstalledKind::Skill => {
            println!("✓ 技能已安装: {} → {}", entry.name, entry.path.display());
        }
    }
    // 提交号是「装的到底是哪一版」的答案，也是 rollback 的目标
    if let Some(commit) = &entry.commit {
        println!("  内容提交: {}", short_sha(commit));
    }

    Ok(entry)
}

/// 卸载插件/技能
pub(crate) async fn handle_plugin_uninstall(
    client: &sinocode_plugins::MarketplaceClient,
    name: &str,
    scope: &str,
    project_root: &std::path::Path,
) -> anyhow::Result<()> {
    println!("🗑️  卸载: {} (作用域: {})", name, scope);

    let (install_dir, kind) = client
        .uninstall(name, scope, Some(project_root))
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let kind_label = match kind {
        sinocode_plugins::InstalledKind::Plugin => "插件包",
        sinocode_plugins::InstalledKind::Skill => "技能",
    };
    println!("✓ {}卸载成功: {}", kind_label, install_dir.display());
    Ok(())
}

/// 回滚到安装记录里的上一版提交
pub(crate) async fn handle_plugin_rollback(
    client: &sinocode_plugins::MarketplaceClient,
    name: &str,
    scope: &str,
    project_root: &std::path::Path,
) -> anyhow::Result<()> {
    println!("⏪ 回滚: {} (作用域: {})", name, scope);
    let entry = client
        .rollback_install(name, scope, Some(project_root))
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let kind_label = match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => "插件包",
        sinocode_plugins::InstalledKind::Skill => "技能",
    };
    println!(
        "✓ {}已回滚到 {} → {}",
        kind_label,
        entry
            .commit
            .as_deref()
            .map(short_sha)
            .unwrap_or_else(|| "未知提交".to_string()),
        entry.path.display()
    );
    Ok(())
}

/// 列出已安装插件/技能
pub(crate) async fn handle_plugin_list(project_root: &std::path::Path) -> anyhow::Result<()> {
    println!("📋 已安装插件/技能:\n");

    // 安装记录：回答「这一份是从哪来的、哪一版」。没有记录（更早版本装的、
    // 手工放进目录的）就不打印来源行，而不是编造一个。
    let user_lock = sinocode_plugins::InstallLock::load("user", Some(project_root))
        .await
        .unwrap_or_default();
    let project_lock = sinocode_plugins::InstallLock::load("project", Some(project_root))
        .await
        .unwrap_or_default();

    let mut found = false;

    // 列出用户级插件包（~/.sinocode/plugins/）
    if let Some(home) = dirs::home_dir() {
        let user_plugins_dir = home.join(".sinocode").join("plugins");
        if user_plugins_dir.exists() {
            let mut plugin_count = 0;
            if let Ok(entries) = std::fs::read_dir(&user_plugins_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && sinocode_plugins::is_plugin_package(&path) {
                        if !found {
                            println!("【用户级 ~/.sinocode/plugins/】");
                        }
                        found = true;
                        plugin_count += 1;
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                        // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                        let version = match sinocode_plugins::PluginManifest::load_from_dir(&path) {
                            Ok(Some(m)) => format!(" v{}", m.version),
                            Ok(None) => String::new(),
                            Err(e) => {
                                eprintln!("  警告: 读取 {} 清单失败: {}", name, e);
                                String::new()
                            }
                        };
                        println!("  • [插件包] {}{}", name, version);
                        // WASM 扩展能力行（§7.8 M3）：纯文件解析，不加载不执行
                        if let Some(d) =
                            sinocode_plugins::wasm_manifest::parse_extension_section(&path)
                        {
                            println!("    {}（需启用 extension-wasm feature）", d.summary_line());
                        }
                        print_origin(&user_lock, sinocode_plugins::RecordKind::Plugin, name);
                    }
                }
            }
            if plugin_count > 0 {
                println!();
            }
        }
    }

    // 列出项目级插件包（.sinocode/plugins/）
    let project_plugins_dir = project_root.join(".sinocode").join("plugins");
    if project_plugins_dir.exists() {
        let mut plugin_count = 0;
        if let Ok(entries) = std::fs::read_dir(&project_plugins_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && sinocode_plugins::is_plugin_package(&path) {
                    if plugin_count == 0 {
                        println!("【项目级 .sinocode/plugins/】");
                    }
                    found = true;
                    plugin_count += 1;
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                    let version = match sinocode_plugins::PluginManifest::load_from_dir(&path) {
                        Ok(Some(m)) => format!(" v{}", m.version),
                        Ok(None) => String::new(),
                        Err(e) => {
                            eprintln!("  警告: 读取 {} 清单失败: {}", name, e);
                            String::new()
                        }
                    };
                    println!("  • [插件包] {}{}", name, version);
                    // WASM 扩展能力行（§7.8 M3）：纯文件解析，不加载不执行
                    if let Some(d) = sinocode_plugins::wasm_manifest::parse_extension_section(&path)
                    {
                        println!("    {}（需启用 extension-wasm feature）", d.summary_line());
                    }
                    print_origin(&project_lock, sinocode_plugins::RecordKind::Plugin, name);
                }
            }
        }
        if plugin_count > 0 {
            println!();
        }
    }

    // 列出用户级 Skills
    if let Some(home) = dirs::home_dir() {
        let user_skills_dir = home.join(".sinocode").join("skills");
        if user_skills_dir.exists() {
            println!("【用户级 ~/.sinocode/skills/】");
            if let Ok(entries) = std::fs::read_dir(&user_skills_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && path.join("SKILL.md").exists() {
                        found = true;
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                        println!("  • [技能] {}", name);
                        print_origin(&user_lock, sinocode_plugins::RecordKind::Skill, name);
                    }
                }
            }
            println!();
        }
    }

    // 列出项目级 Skills
    let project_skills_dir = project_root.join(".sinocode").join("skills");
    if project_skills_dir.exists() {
        println!("【项目级 .sinocode/skills/】");
        if let Ok(entries) = std::fs::read_dir(&project_skills_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("SKILL.md").exists() {
                    found = true;
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    println!("  • [技能] {}", name);
                    print_origin(&project_lock, sinocode_plugins::RecordKind::Skill, name);
                }
            }
        }
        println!();
    }

    if !found {
        println!("  （暂无已安装插件/技能）");
    }

    // 同名冲突诊断：谁在生效、谁被盖掉（与初始化时的 warn 同一份
    // ResolutionReport）。只读文件解析、不注册不执行，plugin list 本来
    // 就在扫这些目录；宿主扩展的冲突一并列出。
    let compat = sinocode_plugins::PluginCompatLayer::new(project_root.to_path_buf());
    match compat.load_all_with_report().await {
        Ok((_, mut report)) => {
            let (_, ext_conflicts) = sinocode_plugins::load_extensions_from_dir(project_root);
            report.extend(ext_conflicts);
            if !report.is_empty() {
                println!("⚠ 同名资源冲突（低优先级来源被忽略，改配置前先看这里）:");
                for line in report.lines(20) {
                    println!("  · {}", line);
                }
            }
        }
        Err(e) => {
            eprintln!("  警告: 加载资源解析报告失败: {}", e);
        }
    }

    Ok(())
}

/// 提交号短形式（git 惯例 7 位）
///
/// 按**字符**截取：commit 串来自 InstallLock 记录/市场 manifest，理论上是 hex，
/// 但被第三方内容写坏成多字节 UTF-8 时按字节切片会 panic（byte index not on
/// char boundary）。
fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// 打印安装记录的来源行
///
/// 没有记录 = 更早版本安装的或手工放进目录的，此时不编造来源。
fn print_origin(
    lock: &sinocode_plugins::InstallLock,
    kind: sinocode_plugins::RecordKind,
    name: &str,
) {
    if let Some(record) = lock.find(kind, name) {
        println!("      来源: {}", record.describe());
    }
}

/// 搜索市场中的技能
pub(crate) async fn handle_plugin_search(
    client: &MarketplaceClient,
    query: &str,
) -> anyhow::Result<()> {
    println!("🔍 搜索: {}\n", query);

    let config = MarketplaceConfig::load().await;
    if config.marketplaces.is_empty() {
        anyhow::bail!("未配置任何市场源，请先使用 `sinocode plugin marketplace add` 添加");
    }

    let mut total_found = 0;
    for source in &config.marketplaces {
        println!("【市场: {}】", source.name);
        match client.fetch_manifest(source).await {
            Ok(manifest) => {
                let query_lower = query.to_lowercase();
                let matches: Vec<_> = manifest
                    .skills
                    .iter()
                    .filter(|s| {
                        s.name.to_lowercase().contains(&query_lower)
                            || s.description.to_lowercase().contains(&query_lower)
                            || s.tags
                                .iter()
                                .any(|t| t.to_lowercase().contains(&query_lower))
                    })
                    .collect();

                if matches.is_empty() {
                    println!("  （无匹配结果）\n");
                } else {
                    for entry in matches {
                        total_found += 1;
                        println!("  • {} v{}", entry.name, entry.version);
                        if !entry.description.is_empty() {
                            println!("    {}", entry.description);
                        }
                        if !entry.tags.is_empty() {
                            println!("    标签: {}", entry.tags.join(", "));
                        }
                        println!(
                            "    安装: sinocode plugin install {}@{}\n",
                            entry.name, source.name
                        );
                    }
                }
            }
            Err(e) => {
                println!("  ⚠ 拉取清单失败: {}\n", e);
            }
        }
    }

    println!("共找到 {} 个匹配结果", total_found);
    Ok(())
}

/// 市场管理
pub(crate) async fn handle_plugin_marketplace(
    client: &MarketplaceClient,
    action: MarketplaceAction,
) -> anyhow::Result<()> {
    match action {
        MarketplaceAction::Add { name, source } => {
            println!("➕ 添加市场源: {} → {}", name, source);
            let parsed = MarketplaceClient::parse_source(&name, &source)
                .map_err(|e| anyhow::anyhow!("解析市场源失败: {}", e))?;
            let mut config = MarketplaceConfig::load().await;
            config.add(parsed);
            config
                .save()
                .await
                .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
            println!("✓ 市场源已添加: {}", name);
        }
        MarketplaceAction::List => {
            println!("📋 已配置的市场源:\n");
            let config = MarketplaceConfig::load().await;
            if config.marketplaces.is_empty() {
                println!("  （暂无市场源，使用 `sinocode plugin marketplace add` 添加）");
            } else {
                for source in &config.marketplaces {
                    println!("  • {} ({})", source.name, source.source_type);
                    println!("    源: {}", source.source);
                    println!("    URL: {}", source.url);
                    if !source.branch.is_empty() {
                        println!("    分支: {}", source.branch);
                    }
                    println!();
                }
            }
        }
        MarketplaceAction::Remove { name } => {
            println!("➖ 移除市场源: {}", name);
            let mut config = MarketplaceConfig::load().await;
            if config.remove(&name) {
                config
                    .save()
                    .await
                    .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
                println!("✓ 市场源已移除: {}", name);
            } else {
                anyhow::bail!("未找到市场源: {}", name);
            }
        }
        MarketplaceAction::Update { name } => {
            println!("🔄 更新市场清单缓存");
            let mut config = MarketplaceConfig::load().await;
            let sources_to_update: Vec<_> = match &name {
                Some(n) => config.find(n).into_iter().cloned().collect(),
                None => config.marketplaces.clone(),
            };

            if sources_to_update.is_empty() {
                println!("  （无市场源需要更新）");
            } else {
                for source in &sources_to_update {
                    match client.fetch_manifest(source).await {
                        Ok(manifest) => {
                            config.touch(&source.name);
                            println!("✓ {}: {} 个技能", source.name, manifest.skills.len());
                        }
                        Err(e) => {
                            println!("⚠ {}: {}", source.name, e);
                        }
                    }
                }
                config
                    .save()
                    .await
                    .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
            }
        }
    }
    Ok(())
}

/// 已安装内容所在的作用域（先 user 再 project，与卸载的查找顺序一致）
fn installed_scope(name: &str, project_root: &std::path::Path) -> Option<&'static str> {
    ["user", "project"].into_iter().find(|scope| {
        [
            sinocode_plugins::get_plugin_install_dir(scope, name, Some(project_root)),
            sinocode_plugins::get_install_dir(scope, name, Some(project_root)),
        ]
        .into_iter()
        .flatten()
        .any(|dir| dir.is_dir())
    })
}

/// 更新已安装的插件/技能
///
/// 判据来自安装记录：上游提交与记录一致时不动磁盘；不一致时原子替换，
/// 不再有「卸载 + 重装」的空窗，也不再依赖市场里恰好有同名条目。
/// 更早版本装的（没有记录）退回「按名字在市场源里找条目并覆盖安装」。
pub(crate) async fn handle_plugin_update(
    client: &MarketplaceClient,
    name: Option<String>,
    project_root: &std::path::Path,
) -> anyhow::Result<()> {
    let names_to_update: Vec<String> = match &name {
        Some(n) => vec![n.clone()],
        None => {
            // 收集所有已安装的插件包和技能名
            let mut names = Vec::new();
            for scope in &["user", "project"] {
                for kind_dir in &["plugins", "skills"] {
                    let base = if *scope == "user" {
                        dirs::home_dir().map(|h| h.join(".sinocode"))
                    } else {
                        Some(project_root.join(".sinocode"))
                    };
                    if let Some(base) = base {
                        let dir = base.join(kind_dir);
                        if dir.exists() {
                            if let Ok(entries) = std::fs::read_dir(&dir) {
                                for entry in entries.flatten() {
                                    if entry.path().is_dir() {
                                        if let Some(n) = entry.file_name().to_str() {
                                            names.push(n.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if names.is_empty() {
                println!("  （暂无已安装的插件/技能可更新）");
                return Ok(());
            }
            names
        }
    };

    for target_name in &names_to_update {
        let scope = match installed_scope(target_name, project_root) {
            Some(scope) => scope,
            None => {
                println!("🔄 更新: {}", target_name);
                println!("  ⚠ 未安装，跳过（更新不会替你新装一份）");
                continue;
            }
        };
        println!("🔄 更新: {} (作用域: {})", target_name, scope);

        match client
            .update_install(target_name, scope, Some(project_root))
            .await
        {
            Ok(UpdateOutcome::UpToDate { commit }) => {
                println!("  ✓ 已是最新（提交 {}）", short_sha(&commit));
            }
            Ok(UpdateOutcome::Updated {
                entry,
                previous_commit,
                warnings,
            }) => {
                for w in warnings {
                    println!("  ⚠ {}", w);
                }
                let kind_label = match entry.kind {
                    sinocode_plugins::InstalledKind::Plugin => "插件包",
                    sinocode_plugins::InstalledKind::Skill => "技能",
                };
                let version_note = match (&previous_commit, &entry.commit) {
                    (Some(old), Some(new)) => {
                        format!("（{} → {}，可回滚）", short_sha(old), short_sha(new))
                    }
                    (None, Some(new)) => format!("（→ {}）", short_sha(new)),
                    _ => String::new(),
                };
                println!(
                    "  ✓ {}已更新: {}{} → {}",
                    kind_label,
                    entry.name,
                    version_note,
                    entry.path.display()
                );
            }
            Ok(UpdateOutcome::Skipped { reason, warnings }) => {
                for w in warnings {
                    println!("  ⚠ {}", w);
                }
                println!("  ⚠ {}", reason);
            }
            Err(e) => {
                println!("  ⚠ 更新失败: {}", e);
            }
        }
    }

    Ok(())
}

/// 解析 <skill>@<marketplace> 格式的引用
///
/// 返回 (skill_name, marketplace_name)
/// 如果没有 @，则默认使用 "anthropic-official" 市场
pub(crate) fn parse_market_ref(input: &str) -> (String, String) {
    if let Some(idx) = input.find('@') {
        let skill = input[..idx].to_string();
        let marketplace = input[idx + 1..].to_string();
        (skill, marketplace)
    } else {
        (input.to_string(), "anthropic-official".to_string())
    }
}

/// 会话管理子命令处理。
///
/// 必须是 async：分发点在 tokio runtime 内（`#[tokio::main]`），
/// 此处禁止再 `Runtime::new()` + `block_on`（会 panic：
/// "Cannot start a runtime from within a runtime"）。
pub(crate) async fn handle_session(action: SessionAction) -> anyhow::Result<()> {
    match action {
        SessionAction::List => match SessionStore::default_path() {
            Ok(store) => match store.list().await {
                Ok(sessions) => {
                    if sessions.is_empty() {
                        println!("📋 历史会话: (暂无)");
                    } else {
                        println!("📋 历史会话 (共 {} 个):", sessions.len());
                        let mut seq = 0usize;
                        for group in
                            sinocode_core::session_store::group_sessions_by_project(&sessions)
                        {
                            let folder = group
                                .label
                                .rsplit(['/', '\\'])
                                .find(|seg| !seg.is_empty())
                                .unwrap_or(&group.label)
                                .to_string();
                            println!("📁 {}", folder);
                            for s in &group.sessions {
                                seq += 1;
                                let time_str = s.updated_at.format("%m-%d %H:%M").to_string();
                                let title = s.title.as_deref().unwrap_or("未命名");
                                println!(
                                    "  {:>3}. {:<36} {:<16} {:>4} 条  {}",
                                    seq, s.id, time_str, s.message_count, title
                                );
                            }
                        }
                        println!();
                        println!("使用 sinocode --resume <ID> 恢复会话");
                    }
                }
                Err(e) => println!("[错误] 列出会话失败: {}", e),
            },
            Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
        },
        SessionAction::Delete { id } => match SessionStore::default_path() {
            Ok(store) => match store.delete(&id).await {
                Ok(()) => println!("🗑️ 已删除会话: {}", id),
                Err(e) => println!("[错误] 删除会话失败: {}", e),
            },
            Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
        },
        SessionAction::Export { id, format } => {
            let fmt = format.unwrap_or_else(|| "json".to_string());
            match SessionStore::default_path() {
                Ok(store) => match store.load(&id).await {
                    Ok(data) => match fmt.as_str() {
                        "markdown" | "md" => {
                            let md = SessionStore::export_markdown(&data);
                            println!("{}", md);
                        }
                        "jsonl" => match SessionStore::export_jsonl(&data) {
                            Ok(text) => println!("{}", text),
                            Err(e) => println!("[错误] 导出失败: {}", e),
                        },
                        "json" => match SessionStore::export_json(&data) {
                            Ok(json) => println!("{}", json),
                            Err(e) => println!("[错误] 导出失败: {}", e),
                        },
                        "html" | "htm" => {
                            println!("{}", SessionStore::export_html(&data));
                        }
                        other => println!(
                            "[错误] 未知导出格式: {}（支持 json / markdown / jsonl / html）",
                            other
                        ),
                    },
                    Err(e) => println!("[错误] 加载会话失败: {}", e),
                },
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
        SessionAction::Import {
            file,
            id: target_id,
        } => {
            let path = std::path::PathBuf::from(&file);
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    println!("[错误] 读取 JSONL 文件失败 {:?}: {}", path, e);
                    return Ok(());
                }
            };
            let mut data = match SessionStore::import_jsonl(&content) {
                Ok(d) => d,
                Err(e) => {
                    println!("[错误] JSONL 解析失败: {}", e);
                    return Ok(());
                }
            };
            if let Some(tid) = target_id {
                data.id = tid;
            }
            match SessionStore::default_path() {
                Ok(store) => {
                    // v1.0.669：`load().is_ok()` 把「文件不存在」与「文件损坏/IO
                    // 失败」混为一谈——损坏时 Err 会被当成不存在而覆盖写入，销毁
                    // 可能可修复的数据。改用 `load_existing` 三态：Err 一律拒绝。
                    match store.load_existing(&data.id).await {
                        Ok(Some(_existing)) => {
                            println!(
                                "[错误] 会话 {} 已存在，未覆盖。请用 --id 指定新的会话 ID。",
                                data.id
                            );
                            return Ok(());
                        }
                        Ok(None) => {}
                        Err(e) => {
                            println!(
                                "[错误] 读取已存在会话 {} 失败（{}），为避免覆盖可能可修复的数据，已拒绝导入。",
                                data.id,
                                e
                            );
                            return Ok(());
                        }
                    }
                    match store.save_data(&data).await {
                        Ok(()) => {
                            println!(
                                "✅ 已导入会话: {}（{} 条消息）",
                                data.id,
                                data.messages.len()
                            );
                            println!("使用 sinocode --resume {} 恢复该会话", data.id);
                        }
                        Err(e) => println!("[错误] 保存导入会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
        SessionAction::Tree { from, depth } => {
            let store = match SessionStore::default_path() {
                Ok(s) => s,
                Err(e) => {
                    println!("[错误] 无法初始化会话存储: {}", e);
                    return Ok(());
                }
            };

            // 指定起点：渲染该会话及其子孙
            if let Some(start_id) = from {
                if store.load(&start_id).await.is_err() {
                    println!("[错误] 起点会话不存在: {}", start_id);
                    return Ok(());
                }
                let mut visited = std::collections::HashSet::new();
                // 打印起点自身（需临时构造 SessionMetadata）
                if let Ok(data) = store.load(&start_id).await {
                    let meta = SessionMetadata {
                        id: data.id.clone(),
                        title: data.title.clone(),
                        created_at: data.created_at,
                        updated_at: data.updated_at,
                        status: data.status.clone(),
                        message_count: data.messages.len(),
                        model: data.model.clone().unwrap_or_else(|| "unknown".into()),
                        parent_session_id: data.parent_session_id.clone(),
                        project_root: data.project_root.clone(),
                    };
                    println!("{}", tree_node_label(&meta));
                }
                render_tree_subtree(&store, &start_id, 1, depth, &mut visited).await;
                return Ok(());
            }

            // 缺省：列出全部根会话并递归渲染各自子树
            let all = match store.list().await {
                Ok(v) => v,
                Err(e) => {
                    println!("[错误] 列出会话失败: {}", e);
                    return Ok(());
                }
            };
            let roots: Vec<&SessionMetadata> = all
                .iter()
                .filter(|m| m.parent_session_id.is_none())
                .collect();
            if roots.is_empty() {
                println!("📋 会话树: (暂无会话)");
                return Ok(());
            }
            println!("📋 会话树（根会话 {} 个，深度 ≤ {}）:", roots.len(), depth);
            for root in roots.iter() {
                println!("{}", tree_node_label(root));
                let mut visited = std::collections::HashSet::new();
                render_tree_subtree(&store, &root.id, 1, depth, &mut visited).await;
            }
        }
        SessionAction::Verify { id } => {
            let store = match SessionStore::default_path() {
                Ok(s) => s,
                Err(e) => {
                    println!("[错误] 无法初始化会话存储: {}", e);
                    return Ok(());
                }
            };
            match id {
                Some(session_id) => verify_one_mirror(&store, &session_id).await,
                None => verify_all_mirrors(&store).await,
            }
        }
        SessionAction::Search { query, top } => {
            let store = match SessionStore::default_path() {
                Ok(s) => s,
                Err(e) => {
                    println!("[错误] 无法初始化会话存储: {}", e);
                    return Ok(());
                }
            };
            let opts = sinocode_core::session_search::SearchOptions {
                top_n: top.max(1),
                ..Default::default()
            };
            let results = sinocode_core::session_search::recall(&store, &query, &opts).await;
            let stats = sinocode_core::session_search::index_stats();
            if results.is_empty() {
                println!(
                    "未命中「{}」（已索引 {} 个会话 / {} 条消息）",
                    query, stats.total_sessions, stats.total_messages
                );
                return Ok(());
            }
            let titles: std::collections::HashMap<String, String> = store
                .list()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|m| (m.id, m.title.unwrap_or_else(|| "(无标题)".to_string())))
                .collect();
            println!(
                "跨会话检索「{}」：{} 条命中（索引 {} 个会话 / {} 条消息）\n",
                query,
                results.len(),
                stats.total_sessions,
                stats.total_messages
            );
            for (i, r) in results.iter().enumerate() {
                let title = titles
                    .get(&r.session_id)
                    .cloned()
                    .unwrap_or_else(|| "(无标题)".to_string());
                let snippet: String = r
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(160)
                    .collect();
                println!("{}. [{:.3}] {} — {}", i + 1, r.score, r.session_id, title);
                println!("   {}（{}）", snippet, r.role);
                println!("   恢复：sinocode --resume {}", r.session_id);
            }
        }
        SessionAction::Trajectory {
            id,
            kind,
            limit,
            json,
        } => {
            let path = sinocode_core::trajectory::session_path(&id);
            let records = match sinocode_core::trajectory::read_session(&id) {
                Ok(records) => records,
                Err(e) => {
                    println!("[错误] 读取轨迹失败（{}）: {}", path.display(), e);
                    return Ok(());
                }
            };
            if records.is_empty() {
                println!("📋 会话 {} 无轨迹记录（{}）", id, path.display());
                return Ok(());
            }

            let wanted: Vec<_> = records
                .iter()
                .filter(|r| match &kind {
                    Some(k) => trajectory_kind(&r.event) == k.as_str(),
                    None => true,
                })
                .collect();
            let total = wanted.len();
            if total == 0 {
                println!(
                    "📋 会话 {} 有 {} 条轨迹，但没有 kind = {} 的记录",
                    id,
                    records.len(),
                    kind.as_deref().unwrap_or("")
                );
                return Ok(());
            }

            // --json：原样输出 JSONL，供 jq / 脚本消费（保持 disk 上的字段布局）
            if json {
                for record in &wanted {
                    match serde_json::to_string(record) {
                        Ok(line) => println!("{}", line),
                        Err(e) => println!("[错误] 序列化轨迹失败: {}", e),
                    }
                }
                return Ok(());
            }

            let shown = if limit == 0 { total } else { total.min(limit) };
            println!("📋 会话 {} 轨迹：{} 条（显示最近 {} 条）", id, total, shown);
            println!("{:<5} {:<21} {:<14} 摘要", "SEQ", "时间", "KIND");
            println!("{}", "─".repeat(100));
            for record in wanted.iter().skip(total - shown) {
                println!(
                    "{:<5} {:<21} {:<14} {}",
                    record.seq,
                    format_epoch_ms(record.ts),
                    trajectory_kind(&record.event),
                    trajectory_summary(&record.event)
                );
            }
            println!("\n文件：{}", path.display());
            if total > shown {
                println!(
                    "（还有 {} 条更早的记录；--limit 0 看全部，--json 输出原始 JSONL）",
                    total - shown
                );
            }
        }
    }
    Ok(())
}

/// 轨迹事件的稳定短名（与落盘 JSON 的 `kind` 字段一致，便于 `--kind` 过滤）
fn trajectory_kind(event: &sinocode_core::trajectory::TrajectoryEvent) -> &'static str {
    use sinocode_core::trajectory::TrajectoryEvent as E;
    match event {
        E::RunStart { .. } => "run_start",
        E::ModelUsage { .. } => "model_usage",
        E::TokenCapture { .. } => "token_capture",
        E::ToolCall { .. } => "tool_call",
        E::TurnComplete { .. } => "turn_complete",
        E::RunEnd { .. } => "run_end",
        E::MessageFeedback { .. } => "message_feedback",
    }
}

/// 一行摘要：只放诊断时最想扫一眼的字段，全文用 `--json` 取
fn trajectory_summary(event: &sinocode_core::trajectory::TrajectoryEvent) -> String {
    use sinocode_core::trajectory::TrajectoryEvent as E;
    match event {
        E::RunStart { model, task, .. } => {
            format!("model={} task={}", model, truncate_chars(task, 60))
        }
        E::ModelUsage {
            model,
            prompt,
            completion,
            cache_hit,
            cost_usd,
            ..
        } => format!(
            "{} in={} out={} cache_hit={} ${:.6}",
            model, prompt, completion, cache_hit, cost_usd
        ),
        E::TokenCapture {
            model,
            turn_iteration,
            capture_level,
            prompt_token_count,
            completion_token_count,
            warnings,
            ..
        } => format!(
            "{} turn={} level={} prompt_ids={} completion_ids={} warnings={}",
            model,
            turn_iteration,
            capture_level,
            prompt_token_count,
            completion_token_count,
            warnings.len()
        ),
        E::ToolCall {
            name,
            duration_ms,
            success,
            error,
        } => {
            if *success {
                format!("{} {}ms ok", name, duration_ms)
            } else {
                format!(
                    "{} {}ms FAILED {}",
                    name,
                    duration_ms,
                    truncate_chars(error, 60)
                )
            }
        }
        E::TurnComplete { no_content } => format!("no_content={}", no_content),
        E::RunEnd { reason } => format!("reason={}", reason),
        E::MessageFeedback {
            message_id,
            rating,
            category,
            ..
        } => format!(
            "{} {} {}",
            rating,
            truncate_chars(message_id, 40),
            category.as_deref().unwrap_or("-")
        ),
    }
}

/// 按字符（不是字节）截断，避免把中文切坏
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// 毫秒时间戳 → 本地时间（`%Y-%m-%d %H:%M:%S`）；越界时退回原始数字
fn format_epoch_ms(ts: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ts)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| ts.to_string())
}

/// JSONL 镜像审计中的「异常」判定（缺失 / 截断 / 不留 meta）
fn mirror_issue(audit: &sinocode_core::session_store::MirrorAudit) -> Option<String> {
    if audit.truncated_tail_bytes > 0 {
        return Some(format!(
            "尾部 {} 字节被截断（崩溃恢复时可忽略）",
            audit.truncated_tail_bytes
        ));
    }
    if !audit.complete {
        return Some("缺少会话头或 meta 记录".to_string());
    }
    None
}

/// 汇总校验：只列出缺失/异常的镜像，避免上百条正常会话刷屏
async fn verify_all_mirrors(store: &SessionStore) {
    let sessions = match store.list().await {
        Ok(s) => s,
        Err(e) => {
            println!("[错误] 列出会话失败: {}", e);
            return;
        }
    };
    if sessions.is_empty() {
        println!("📋 会话镜像校验: (暂无会话)");
        return;
    }

    let mut ok = 0usize;
    let mut missing = 0usize;
    let mut issues = 0usize;
    for meta in &sessions {
        match store.mirror_audit(&meta.id).await {
            Ok(audit) => match mirror_issue(&audit) {
                Some(reason) => {
                    issues += 1;
                    println!("⚠️  {}: {}", meta.id, reason);
                }
                None => ok += 1,
            },
            Err(_) => {
                missing += 1;
            }
        }
    }

    println!(
        "📋 会话镜像校验: 共 {} 个会话 —— 正常 {}，缺失 {}（旧版本保存或未启用镜像），异常 {}",
        sessions.len(),
        ok,
        missing,
        issues
    );
}

/// 单会话详细校验：审计 + 从镜像重建并与 JSON 权威文件逐条比对
async fn verify_one_mirror(store: &SessionStore, session_id: &str) {
    let audit = match store.mirror_audit(session_id).await {
        Ok(a) => a,
        Err(e) => {
            println!("[错误] 读取会话镜像失败: {}", e);
            println!("提示：镜像随保存生成；旧版本保存的会话没有镜像。");
            return;
        }
    };
    println!("🔍 会话镜像校验: {}", session_id);
    println!(
        "   记录: {} 条（messages {} / replace {} / reset {} / meta {}）",
        audit.records,
        audit.message_records,
        audit.replace_records,
        audit.reset_records,
        audit.meta_records
    );
    println!("   消息: {} 条", audit.messages);
    match mirror_issue(&audit) {
        Some(reason) => println!("   状态: ⚠️ {}", reason),
        None => println!("   状态: ✅ 完整"),
    }

    let authoritative = match store.load(session_id).await {
        Ok(d) => d,
        Err(e) => {
            println!("[错误] 加载 JSON 权威会话失败: {}", e);
            return;
        }
    };
    let rebuilt = match store.load_from_mirror(session_id).await {
        Ok(d) => d,
        Err(e) => {
            println!("[错误] 从镜像重建失败: {}", e);
            return;
        }
    };

    let json_msgs = serde_json::to_string(&authoritative.messages).unwrap_or_default();
    let mirror_msgs = serde_json::to_string(&rebuilt.messages).unwrap_or_default();
    if json_msgs == mirror_msgs {
        println!(
            "   重建比对: ✅ 与 JSON 一致（{} 条消息）",
            authoritative.messages.len()
        );
    } else {
        println!(
            "   重建比对: ⚠️ 不一致（JSON {} 条，镜像 {} 条）",
            authoritative.messages.len(),
            rebuilt.messages.len()
        );
        if authoritative.title != rebuilt.title {
            println!(
                "   标题: JSON={:?} 镜像={:?}",
                authoritative.title, rebuilt.title
            );
        }
        if authoritative.model != rebuilt.model {
            println!(
                "   模型: JSON={:?} 镜像={:?}",
                authoritative.model, rebuilt.model
            );
        }
    }
}

/// B 档（会话树）：单个节点摘要行
fn tree_node_label(meta: &SessionMetadata) -> String {
    let title = meta.title.as_deref().unwrap_or("未命名");
    format!(
        "{} [{}] {} 条消息 | {}",
        meta.id, meta.model, meta.message_count, title
    )
}

/// B 档（会话树）：递归渲染某节点的子分支（每层缩进 4 空格 + 连接符）
///
/// 环保护：visited 集合记录已渲染节点，parent_session_id 异常成环时截断。
/// 深度保护：depth >= max_depth 时不再递归。
/// 递归 async fn：用 Box::pin 打破固定大小的 Future 自引用循环。
async fn render_tree_subtree(
    store: &SessionStore,
    parent_id: &str,
    depth: u32,
    max_depth: u32,
    visited: &mut std::collections::HashSet<String>,
) {
    if depth > max_depth {
        return;
    }
    let indent = " ".repeat((depth * 4) as usize);
    let children = match store.children_of(parent_id).await {
        Ok(c) => c,
        Err(e) => {
            println!("{}└─ [子分支查询失败: {}]", indent, e);
            return;
        }
    };
    for (i, child) in children.iter().enumerate() {
        if !visited.insert(child.id.clone()) {
            println!("{}└─ {} [环保护截断]", indent, child.id);
            continue;
        }
        let connector = if i == children.len() - 1 {
            "└─"
        } else {
            "├─"
        };
        println!("{}{} {}", indent, connector, tree_node_label(child));
        // 递归渲染该节点的子分支
        Box::pin(async {
            render_tree_subtree(store, &child.id, depth + 1, max_depth, visited).await;
        })
        .await;
    }
}

/// 显示版本信息
pub(crate) fn handle_version() -> anyhow::Result<()> {
    println!("SinoCode v{}", env!("CARGO_PKG_VERSION"));
    println!("许可证: Apache License 2.0");
    println!();
    println!("核心引擎: sinocode-core v{}", env!("CARGO_PKG_VERSION"));
    println!("模型层: sinocode-models v{}", env!("CARGO_PKG_VERSION"));
    println!("工具系统: sinocode-tools v{}", env!("CARGO_PKG_VERSION"));
    println!("安全沙箱: sinocode-sandbox v{}", env!("CARGO_PKG_VERSION"));
    println!("插件系统: sinocode-plugins v{}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("SinoCode - 快 · 稳 · 强");
    Ok(())
}

/// 显示帮助
pub(crate) fn handle_help() -> anyhow::Result<()> {
    println!("SinoCode - 使用帮助");
    println!();
    println!("基本用法:");
    println!("  sinocode                             TUI 模式（默认）");
    println!("  sinocode --repl                      经典 REPL 交互模式");
    println!("  sinocode -p \"修复所有 clippy 警告\"   非交互模式");
    println!("  sinocode -m \"消息\"                  单次任务模式");
    println!("  sinocode --stdin                     从标准输入读取（管道模式）");
    println!("  sinocode -e fast -p \"解释这个函数\"  快速模式");
    println!("  sinocode --plan                      Plan 模式（只读）");
    println!("  sinocode --model minimax-m2.5          指定模型");
    println!("  sinocode --oss                       使用本地模型");
    println!("  sinocode -o json -p \"查询状态\"      JSON 输出");
    println!();
    println!("选项:");
    println!("  -m, --message <MSG>     用户消息（非交互模式）");
    println!("  -p, --prompt <MSG>      非交互模式，执行提示词后退出");
    println!("  --stdin                 从标准输入读取提示词（用于管道）");
    println!("  -o, --output-format <F> 输出格式: text | json | json-stream | quiet [默认: text]");
    println!("  -e, --effort <LEVEL>    努力级别: fast | normal | high | ultra");
    println!("  -P, --project <PATH>    项目路径");
    println!("  --model <MODEL>         指定模型");
    println!("  --plan                  Plan 模式（只读）");
    println!("  --headless <PROMPT>     Headless 非交互执行");
    println!("  --resume <SESSION>      恢复指定会话");
    println!("  -v, --verbose           详细输出");
    println!("  --version               版本信息");
    println!("  -h, --help              帮助信息");
    println!();
    println!("示例:");
    println!("  sinocode                             TUI 模式（默认）");
    println!("  sinocode -p \"修复所有 clippy 警告\"   非交互模式");
    println!("  git diff | sinocode --stdin          管道模式");
    println!("  sinocode -e fast -p \"解释这个函数\"   快速模式");
    println!();
    println!("子命令:");
    println!("  sinocode config             配置管理");
    println!("  sinocode plugin             插件管理");
    println!("  sinocode session            会话管理");
    println!("  sinocode doctor             诊断检查");
    println!("  sinocode hotkeys            显示生效的 TUI 键位表");
    println!("  sinocode models             列出可用模型");
    println!("  sinocode tools              列出已注册工具");
    println!("  sinocode completions <SHELL> 生成 Shell 补全脚本");
    println!();
    println!("交互命令:");
    println!("  /help            显示帮助");
    println!("  /exit            退出");
    println!("  /model <name>    切换模型");
    println!("  /models          列出所有可用模型");
    println!("  /plan            切换 Plan 模式");
    println!("  /fast            快速模式（更快、更便宜）");
    println!("  /normal          标准模式（默认）");
    println!("  /high            高级模式（更强、更全面）");
    println!("  /ultra           超级模式（动态工作流、并行子代理）");
    println!("  /compact         压缩上下文");
    println!("  /recap           生成会话回顾摘要");
    println!("  /status          显示状态");
    println!("  /clear           清空对话");
    println!("  /rewind [n|last] 回滚到指定检查点（被回滚的对话会存入分支，可 /checkout 切回）");
    println!("  /branch <n|last> 在指定消息处开分支（保留后缀可切换）");
    println!("  /tree            查看分支与上下文编辑");
    println!("  /checkout <ID>   切换到指定分支");
    println!("  /context-edit <消息ID|#N> [--clear|<内容>] 编辑未来上下文（原始历史不变）");
    println!("  /undo            撤销最近一次写操作");
    println!("  /redo            重做最近一次被撤销的操作");
    println!("  /batch t1 | t2   并行执行多个任务");
    println!("  /checkpoints     列出所有检查点");
    println!("  /skills          列出已安装技能");
    println!("  /plugin ...      插件/技能市场管理（search/install/list）");
    println!();
    println!("消息中的 @ 引用（发送时自动展开注入当轮上下文）:");
    println!("  @skill:<名称>    显式要求模型使用某技能（名称用 /skills 查询）");
    println!("  @file:<路径>     附带文件全文   @folder:<路径>  递归附带目录");
    println!("  @symbol:<符号>   附带符号定义   @docs:<关键词>  附带文档段落");
    println!("  @url:<网址>      抓取网页内容   @image:<路径>  附带图片（需多模态模型）");
    println!();
    println!("更多信息: https://github.com/sinocode-community/sinocode");
    Ok(())
}

/// 处理 completions 子命令：生成 Shell 补全脚本
///
/// 支持 bash、zsh、fish、powershell、elvish 五种 Shell。
/// 生成的脚本输出到标准输出，用户可重定向到对应 Shell 的补全脚本目录。
pub(crate) fn handle_completions(shell: String) -> anyhow::Result<()> {
    use clap::CommandFactory;
    use clap_complete::Shell;

    let shell_lower = shell.to_lowercase();
    let target_shell = match shell_lower.as_str() {
        "bash" => Shell::Bash,
        "zsh" => Shell::Zsh,
        "fish" => Shell::Fish,
        "powershell" | "pwsh" => Shell::PowerShell,
        "elvish" => Shell::Elvish,
        other => {
            anyhow::bail!(
                "不支持的 Shell 类型: {}\n支持的 Shell: bash, zsh, fish, powershell, elvish",
                other
            );
        }
    };

    let mut cmd = Cli::command();
    let bin_name = "sinocode".to_string();
    clap_complete::generate(target_shell, &mut cmd, &bin_name, &mut std::io::stdout());

    eprintln!();
    eprintln!("# ──────────────────────────────────────────────────────────");
    eprintln!("# Shell 补全脚本已生成（输出到 stdout）");
    eprintln!("# 安装方式（{shell}）：", shell = shell_lower);
    match shell_lower.as_str() {
        "bash" => {
            eprintln!("#   sinocode completions bash | sudo tee /etc/bash_completion.d/sinocode > /dev/null");
            eprintln!("#   或写入 ~/.local/share/bash-completion/completions/sinocode");
            eprintln!("#   然后执行: source ~/.bashrc  (或重新打开终端)");
        }
        "zsh" => {
            eprintln!("#   sinocode completions zsh > \"${{fpath[1]}}/_sinocode\"");
            eprintln!("#   或放入 ~/.zsh/completions/_sinocode 并确保该目录在 fpath 中");
            eprintln!("#   然后执行: exec zsh  (重启 shell)");
        }
        "fish" => {
            eprintln!("#   sinocode completions fish > ~/.config/fish/completions/sinocode.fish");
            eprintln!("#   然后执行: exec fish  (重启 shell)");
        }
        "powershell" | "pwsh" => {
            eprintln!("#   sinocode completions powershell | Out-String | Invoke-Expression");
            eprintln!("#   永久安装: 将上述输出追加到 $PROFILE 文件中");
        }
        "elvish" => {
            eprintln!("#   sinocode completions elvish >> ~/.config/elvish/rc.elv");
        }
        _ => {}
    }
    eprintln!("# ──────────────────────────────────────────────────────────");
    Ok(())
}

/// 处理 doctor 诊断命令
pub(crate) fn handle_doctor() -> anyhow::Result<()> {
    println!("SinoCode 诊断检查\n");

    let mut all_ok = true;
    let config = SinoCodeConfig::load();

    // 检查 1: 配置文件
    match SinoCodeConfig::find_config_file() {
        Some(path) => println!("[OK] 配置文件: {}", path.display()),
        None => {
            println!("[!!] 未找到配置文件，使用默认配置");
            all_ok = false;
        }
    }

    // 检查 2: API Key
    if config.general.providers.is_empty() {
        // 没有配置 providers，检查默认提供商的 API Key
        let key_status = config.get_api_key(&config.general.default_provider);
        match key_status {
            Some(_) => println!(
                "[OK] 提供商 {} API Key: 已设置",
                config.general.default_provider
            ),
            None => {
                println!(
                    "[!!] 提供商 {} API Key: 未设置",
                    config.general.default_provider
                );
                all_ok = false;
            }
        }
    } else {
        for p in &config.general.providers {
            let key_status = config.get_api_key(&p.name);
            match key_status {
                Some(_) => println!(
                    "[OK] 提供商 {} ({}) API Key: 已设置",
                    p.name, p.provider_type
                ),
                None => {
                    println!(
                        "[!!] 提供商 {} ({}) API Key: 未设置",
                        p.name, p.provider_type
                    );
                    all_ok = false;
                }
            }
        }
    }

    // 检查 3: 网络连通性 - 尝试创建 reqwest 客户端
    match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(_) => println!("[OK] HTTP 客户端可用"),
        Err(e) => {
            println!("[!!] HTTP 客户端创建失败: {}", e);
            all_ok = false;
        }
    }

    // 检查 4: Git
    // 使用同步方式检查，因为 handle_doctor 不是 async 函数
    let mut git_cmd = std::process::Command::new("git");
    git_cmd.arg("--version");
    // R8.3e: Windows 上隐藏控制台窗口
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        git_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    match git_cmd.output() {
        Ok(output) => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            println!("[OK] Git: {}", version);
        }
        Err(_) => {
            println!("[!!] Git 未安装或不在 PATH 中");
            all_ok = false;
        }
    }

    // 检查 5: 工作目录
    println!(
        "[OK] 工作目录: {}",
        std::env::current_dir().unwrap_or_default().display()
    );

    // 检查 6: 工具注册
    let registry = ToolRegistry::default();
    println!("[OK] 已注册工具: {} 个", registry.all().len());

    // 检查 7: 默认模型
    println!("[OK] 默认模型: {}", config.general.default_model);

    println!();
    if all_ok {
        println!("所有检查通过！SinoCode 已准备就绪。");
    } else {
        println!("部分检查未通过，请根据上述提示修复。");
    }

    Ok(())
}

/// 处理 models 命令
pub(crate) fn handle_models() -> anyhow::Result<()> {
    let config = SinoCodeConfig::load();

    println!("可用模型:\n");

    if config.general.providers.is_empty() {
        // 没有配置 providers，显示默认提供商信息
        println!("  提供商: {} (默认)", config.general.default_provider);
        println!("    默认模型: {}", config.general.default_model);
        println!("\n切换模型命令: /model <模型名>");
    } else {
        for entry in &config.general.providers {
            println!("  提供商: {} (类型: {})", entry.name, entry.provider_type);
            println!("    默认模型: {}", entry.model);
            if let Some(ref base_url) = entry.base_url {
                println!("    基础 URL: {}", base_url);
            }
            // R21-CLI-FIX: 显示提供商可用的所有模型
            if !entry.available_models.is_empty() {
                println!("    可用模型:");
                for m in &entry.available_models {
                    let marker = if m == &entry.model { " (默认)" } else { "" };
                    println!("      - {}{}", m, marker);
                }
            }
        }
    }

    println!("\n默认模型: {}", config.general.default_model);
    println!("默认提供商: {}", config.general.default_provider);
    println!("\n切换模型命令示例:");
    println!("  /model minimax-m2.5        (设置当前会话使用的模型)");
    println!("  /set model glm-5-base      (永久修改默认模型)");
    Ok(())
}

/// 显示生效的 TUI 键位表（§9.17）
///
/// 与 TUI 启动时走同一个 `Keymap::load`，因此打印的就是实际生效值：
/// 默认表 → 用户级 → 项目级 → 冲突消解后的结果。
pub(crate) fn handle_hotkeys(project_dir: &str) -> anyhow::Result<()> {
    use crate::tui::keymap::Keymap;

    let home = dirs::home_dir();
    let project_root = std::path::Path::new(project_dir);
    let map = Keymap::load(home.as_deref(), project_root);

    println!("TUI 键位表（生效值）\n");
    // 分组展示与 TUI `/hotkeys` 共用 `Keymap::summary_text`（同一口径不漂移）
    print!("{}", map.summary_text());
    println!();

    println!("覆盖来源（后者覆盖前者，动作粒度整表替换）:");
    match Keymap::user_file(home.as_deref()) {
        Some(path) => println!(
            "  - 用户级 {}（{}）",
            path.display(),
            if path.exists() {
                "已加载"
            } else {
                "未找到"
            }
        ),
        None => println!("  - 用户级（无法确定主目录）"),
    }
    let project_file = Keymap::project_file(project_root);
    println!(
        "  - 项目级 {}（{}）",
        project_file.display(),
        if project_file.exists() {
            "已加载"
        } else {
            "未找到"
        }
    );
    println!();

    if map.diagnostics.is_empty() {
        println!("诊断: 无（键位表自洽，无解析错误或冲突）");
    } else {
        println!("诊断:");
        for d in &map.diagnostics {
            println!("  - {d}");
        }
    }
    println!();
    println!("固定键（不可配置）: Esc（退出/取回排队消息/取消聚焦）");
    println!("  审批条 y/a/s/p/n（与界面文案互锁）；字符输入、Backspace、裸 ←/→（编辑器物理层）");
    println!("自定义示例: ~/.sinocode/keybindings.json 写入 {{\"scroll_up\": [\"up\", \"k\"]}}");
    Ok(())
}

/// 处理 tools 命令
pub(crate) fn handle_tools() -> anyhow::Result<()> {
    let registry = ToolRegistry::default();
    let all_tools = registry.all();

    println!("已注册工具 ({} 个):\n", all_tools.len());

    // 按分类分组
    let categories = [
        ("FileSystem", "文件系统"),
        ("Command", "命令执行"),
        ("Git", "Git 版本控制"),
        ("Network", "网络操作"),
        ("CodeAnalysis", "代码分析"),
        ("System", "系统信息"),
        ("ProjectManagement", "项目管理"),
        ("UserInteraction", "用户交互"),
    ];

    for (cat_key, cat_name) in &categories {
        let tools: Vec<_> = all_tools
            .iter()
            .filter(|t| format!("{:?}", t.category) == *cat_key)
            .collect();
        if !tools.is_empty() {
            println!("[{}]", cat_name);
            for tool in tools {
                let risk = format!("{:?}", tool.risk_level);
                let parallel = if tool.parallelizable {
                    "可并发"
                } else {
                    "串行"
                };
                println!(
                    "  {:<24} {:<10} {:<8} {}",
                    tool.name, risk, parallel, tool.description
                );
            }
            println!();
        }
    }

    // 显示自定义分类的工具（如果有）
    let custom_tools: Vec<_> = all_tools
        .iter()
        .filter(|t| matches!(t.category, sinocode_tools::types::ToolCategory::Custom(_)))
        .collect();
    if !custom_tools.is_empty() {
        println!("[自定义]");
        for tool in custom_tools {
            let risk = format!("{:?}", tool.risk_level);
            let parallel = if tool.parallelizable {
                "可并发"
            } else {
                "串行"
            };
            println!(
                "  {:<24} {:<10} {:<8} {}",
                tool.name, risk, parallel, tool.description
            );
        }
        println!();
    }

    Ok(())
}

/// 处理训练轨迹子命令（`sinocode trace ...`）
///
/// 采集侧（`SINOCODE_TRACE_FULL=1`）把每轮完整 token 轨迹写到
/// `<SINOCODE_HOME>/trace/<session>.jsonl`；本命令负责查看与导出，
/// 导出默认脱敏，`reward` 为 null 表示未评分（不是 0 分）。
/// 处理离线评分子命令。
///
/// canary 是「故意很小、已知必须通过」的冒烟集：3 个确定性用例覆盖写文件、
/// 改文件、纯文本收尾三条主链路，零网络零 API Key，几秒出结论。任一失败即
/// 非零退出码，可直接当 CI 门禁使用。
pub(crate) async fn handle_eval(action: EvalAction) -> anyhow::Result<()> {
    match action {
        EvalAction::Canary => {
            let suite = sinocode_evals::canary::canary_suite();
            println!(
                "🐤 canary 冒烟集：{} 个用例（确定性、零网络、零 API Key）",
                suite.len()
            );
            let started = std::time::Instant::now();
            let report = sinocode_evals::run_suite(&suite).await;
            for case in &report.cases {
                let mark = if case.success { "✓" } else { "✗" };
                println!("   {mark} {}", case.case_id);
            }
            let canary = sinocode_evals::canary::evaluate(&report);
            println!("{}", canary.summary());
            println!("   耗时: {} ms", started.elapsed().as_millis());
            if !canary.is_ok() {
                anyhow::bail!(
                    "canary 未通过（{} 个用例失败）",
                    canary.total - canary.passed
                );
            }
            Ok(())
        }
    }
}

pub(crate) async fn handle_trace(action: TraceAction) -> anyhow::Result<()> {
    match action {
        TraceAction::Export {
            report,
            out_dir,
            no_redact,
        } => {
            let path = std::path::PathBuf::from(&report);
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    println!("[错误] 读取报告失败 {}: {}", path.display(), e);
                    return Ok(());
                }
            };
            let parsed: sinocode_evals::metrics::EvalReport = match serde_json::from_str(&content) {
                Ok(r) => r,
                Err(e) => {
                    println!("[错误] 报告不是合法的 EvalReport JSON: {}", e);
                    return Ok(());
                }
            };
            if out_dir.is_empty() {
                println!("[错误] 输出目录不能为空");
                return Ok(());
            }
            if no_redact && std::env::var("SINOCODE_ALLOW_UNREDACTED_EXPORT").as_deref() != Ok("1")
            {
                println!("[拒绝] 未脱敏导出需显式设置 SINOCODE_ALLOW_UNREDACTED_EXPORT=1");
                return Ok(());
            }
            if !trace_capture_enabled() {
                println!(
                    "[提示] 未检测到 SINOCODE_TRACE_FULL=1：本次运行的评测可能没有落盘全量轨迹，\
                     报告里多数 case 会被跳过。"
                );
            }
            let options = sinocode_evals::export::ExportOptions {
                out_dir: std::path::PathBuf::from(&out_dir),
                redact: !no_redact,
            };
            match sinocode_evals::export::export_training_traces(&parsed, &options) {
                Ok(summary) => {
                    println!("📦 训练轨迹导出完成");
                    println!("   输出目录: {}", out_dir);
                    println!("   文件数:   {}", summary.files);
                    println!("   样本轮数: {}", summary.turns);
                    println!("   脱敏替换: {}", summary.redactions);
                    println!("   未评分:   {}", summary.unscored);
                    println!("   跳过非法: {}", summary.skipped_invalid);
                    if summary.files == 0 {
                        println!();
                        println!(
                            "提示：没有可导出的轨迹。确认评测时已设置 SINOCODE_TRACE_FULL=1，\
                             且 provider 已开启 return_token_ids。"
                        );
                    }
                }
                Err(e) => println!("[错误] 导出失败: {:#}", e),
            }
        }
        TraceAction::Show {
            session,
            limit,
            json,
        } => {
            let turns = match sinocode_core::trace::read_session(&session) {
                Ok(t) => t,
                Err(e) => {
                    println!("[错误] 读取会话轨迹失败 {}: {}", session, e);
                    return Ok(());
                }
            };
            if turns.is_empty() {
                println!("📭 会话 {} 暂无训练轨迹", session);
                println!("   目录: {}", sinocode_core::trace::trace_dir().display());
                if !trace_capture_enabled() {
                    println!("   采集开关: 未开启（需 SINOCODE_TRACE_FULL=1）");
                }
                return Ok(());
            }
            let start = if limit == 0 || limit >= turns.len() {
                0
            } else {
                turns.len() - limit
            };
            let shown = &turns[start..];
            if json {
                for turn in shown {
                    match serde_json::to_string(turn) {
                        Ok(line) => println!("{}", line),
                        Err(e) => println!("[错误] 序列化失败: {}", e),
                    }
                }
                return Ok(());
            }
            println!(
                "🧪 会话 {} 训练轨迹（共 {} 轮，显示 {} 轮）",
                session,
                turns.len(),
                shown.len()
            );
            println!(
                "{:<40} {:>8} {:>8} {:>9} {:>10} {:>8}",
                "node_id", "prompt", "compl", "logprobs", "loss_mask", "reward"
            );
            println!("{}", "─".repeat(90));
            for turn in shown {
                let mask_on = turn.loss_mask.iter().filter(|v| **v == 1).count();
                let reward = match turn.reward {
                    Some(r) => format!("{:.4}", r),
                    None => "null".to_string(),
                };
                println!(
                    "{:<40} {:>8} {:>8} {:>9} {:>10} {:>8}",
                    truncate_cell(&turn.node_id, 40),
                    turn.prompt_token_ids.len(),
                    turn.completion_token_ids.len(),
                    turn.per_token_logps.len(),
                    mask_on,
                    reward
                );
            }
        }
        TraceAction::Status => {
            println!("🔍 训练轨迹状态");
            println!(
                "   采集开关: {}",
                if trace_capture_enabled() {
                    "已开启（SINOCODE_TRACE_FULL=1）"
                } else {
                    "未开启（需 SINOCODE_TRACE_FULL=1）"
                }
            );
            let dir = sinocode_core::trace::trace_dir();
            println!("   目录:     {}", dir.display());
            match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    let files: Vec<_> = entries
                        .filter_map(|e| e.ok())
                        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl"))
                        .collect();
                    println!("   会话文件: {} 个", files.len());
                    for f in files.iter().take(20) {
                        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                        println!("     - {} ({} B)", f.file_name().to_string_lossy(), size);
                    }
                    if files.len() > 20 {
                        println!("     ... 另有 {} 个", files.len() - 20);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    println!("   会话文件: 0 个（目录尚未创建）");
                }
                Err(e) => println!("[错误] 读取目录失败: {}", e),
            }
        }
    }
    Ok(())
}

/// 采集开关：与 stream_inference / run_single 的判定口径保持一致。
fn trace_capture_enabled() -> bool {
    std::env::var("SINOCODE_TRACE_FULL").as_deref() == Ok("1")
}

/// 表格单元格按字符数截断，避免中文/长 id 撑破列宽。
fn truncate_cell(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/config set image_model` 走整对象 JSON：解析后落到正确槽位。
    #[test]
    fn media_config_key_writes_image_slot() {
        let mut config = SinoCodeConfig::default();
        apply_media_config_key(
            &mut config,
            "image_model",
            r#"{"provider":"openai","model":"gpt-image-1","base_url":"https://api.example.com","timeout_secs":120}"#,
        )
        .expect("合法配置应通过");
        assert_eq!(config.image_model.model, "gpt-image-1");
        assert_eq!(config.image_model.base_url, "https://api.example.com");
        assert_eq!(config.image_model.timeout_secs, 120);
        // 只写对应槽位，视频槽位保持默认
        assert!(config.video_model.model.is_empty());
    }

    #[test]
    fn media_config_key_writes_video_slot() {
        let mut config = SinoCodeConfig::default();
        apply_media_config_key(
            &mut config,
            "video_model",
            r#"{"provider":"openai","model":"sora","base_url":"https://api.example.com"}"#,
        )
        .expect("合法配置应通过");
        assert_eq!(config.video_model.model, "sora");
        assert!(config.image_model.model.is_empty(), "不应误写生图槽位");
    }

    /// 非对象 JSON 必须 fail-fast，而不是静默把槽位清空。
    #[test]
    fn media_config_key_rejects_non_object() {
        let mut config = SinoCodeConfig::default();
        let err = apply_media_config_key(&mut config, "image_model", "not-json")
            .expect_err("非法 JSON 必须报错");
        assert!(err.to_string().contains("应为 JSON 对象"), "{err}");
        assert!(config.image_model.model.is_empty(), "失败不得改动配置");
    }

    /// base_url 校验：只放行 HTTPS 与精确的 127.0.0.1 本机地址。
    #[test]
    fn media_base_url_validation_is_exact() {
        assert!(validate_media_base_url("https://api.example.com").is_ok());
        assert!(validate_media_base_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_media_base_url("  HTTPS://API.EXAMPLE.COM  ").is_ok());
        // 前缀绕过必须被挡：127.0.0.1.evil.com 不是本机
        assert!(validate_media_base_url("http://127.0.0.1.evil.com").is_err());
        assert!(validate_media_base_url("http://example.com").is_err());
        assert!(validate_media_base_url("ftp://api.example.com").is_err());
        // userinfo 绕过：authority 以 127.0.0.1 开头，真实主机却是 evil.com
        assert!(validate_media_base_url("http://127.0.0.1:80@evil.com").is_err());
        assert!(validate_media_base_url("http://user@127.0.0.1").is_err());
        assert!(validate_media_base_url("http://127.0.0.1@evil.com/v1").is_err());
        // 非法端口不能当本机放行
        assert!(validate_media_base_url("http://127.0.0.1:abc").is_err());
        assert!(validate_media_base_url("http://127.0.0.1:").is_err());
    }

    /// 端到端：非 HTTPS 的 base_url 经 `apply_media_config_key` 也被拒，配置不变。
    #[test]
    fn media_config_key_rejects_plain_http_remote() {
        let mut config = SinoCodeConfig::default();
        let err = apply_media_config_key(
            &mut config,
            "video_model",
            r#"{"model":"sora","base_url":"http://example.com"}"#,
        )
        .expect_err("明文远程地址必须被拒");
        assert!(err.to_string().contains("必须使用 HTTPS"), "{err}");
        assert!(config.video_model.model.is_empty());
    }
}

#[cfg(test)]
mod config_schema_snapshot {
    use sinocode_core::config_schema::{
        config_schema, config_schema_pretty, render_catalog, UPDATE_ENV,
    };

    /// 仓库根（`crates/sinocode-cli/src/commands.rs` 上溯三级）。
    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .canonicalize()
            .expect("仓库根必须可解析")
    }

    /// 落盘的生成物必须与代码里的 schema 一致。
    ///
    /// 变更流程：
    /// 1. 确认这是**有意的**配置字段/标注变化；
    /// 2. `SINOCODE_UPDATE_CONFIG_SCHEMA=1 cargo test -p sinocode-cli --bins config_schema_snapshot`；
    /// 3. 在提交里单独 review `docs/config-schema.json` / `docs/config-catalog.md` 的 diff。
    ///
    /// 普通测试运行**绝不**改写文档：没有开关时只比对。
    #[test]
    fn docs_are_up_to_date() {
        let root = repo_root();
        let schema_path = root.join("docs").join("config-schema.json");
        let catalog_path = root.join("docs").join("config-catalog.md");

        let schema = config_schema();
        let expected_schema = config_schema_pretty();
        let expected_catalog = render_catalog(&schema);

        if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
            std::fs::write(&schema_path, &expected_schema).expect("写入 config-schema.json 失败");
            std::fs::write(&catalog_path, &expected_catalog).expect("写入 config-catalog.md 失败");
            return;
        }

        let actual_schema = std::fs::read_to_string(&schema_path).unwrap_or_default();
        assert_eq!(
            actual_schema, expected_schema,
            "docs/config-schema.json 已过期：用 {UPDATE_ENV}=1 刷新并 review diff"
        );

        let actual_catalog = std::fs::read_to_string(&catalog_path).unwrap_or_default();
        assert_eq!(
            actual_catalog, expected_catalog,
            "docs/config-catalog.md 已过期：用 {UPDATE_ENV}=1 刷新并 review diff"
        );
    }

    /// `config schema` 的输出必须是可解析的 JSON 且版本固定。
    #[test]
    fn schema_output_is_valid_json() {
        let parsed: serde_json::Value =
            serde_json::from_str(&config_schema_pretty()).expect("输出必须是合法 JSON");
        assert_eq!(
            parsed["$schema"],
            serde_json::Value::String(
                sinocode_core::config_schema::CONFIG_SCHEMA_DRAFT.to_string()
            )
        );
    }
}

#[cfg(test)]
mod audit_tests {
    use super::{parse_agent_bounded, validate_permission_mode};

    #[test]
    fn agent_numeric_bounds_match_validate() {
        assert!(parse_agent_bounded("10000", "max_iterations", 1, 10000usize).is_ok());
        assert!(parse_agent_bounded("0", "max_iterations", 1, 10000usize).is_err());
        assert!(parse_agent_bounded("10001", "max_iterations", 1, 10000usize).is_err());
        assert!(parse_agent_bounded("500", "compaction_threshold", 1000, 2_000_000usize).is_err());
        assert!(parse_agent_bounded("3601", "inference_timeout_secs", 1, 3600u64).is_err());
        assert!(parse_agent_bounded("0", "agent_timeout_secs", 1, 172_800u64).is_err());
        assert!(parse_agent_bounded("172800", "agent_timeout_secs", 1, 172_800u64).is_ok());
        assert!(parse_agent_bounded("172801", "agent_timeout_secs", 1, 172_800u64).is_err());
    }

    #[test]
    fn permission_mode_rejects_unknown() {
        assert!(validate_permission_mode("full").is_ok());
        assert!(validate_permission_mode("recommended").is_ok());
        assert!(validate_permission_mode("yolo").is_err());
    }

    /// v1.0.669：`session import` 读取失败（文件损坏/IO 错误）不得当
    ///「会话不存在」覆盖——会销毁可能可修复的数据。`handle_session` 直连
    /// 真实 SessionStore，无法端到端单测，走源码契约：导入分支必须用
    /// `load_existing` 三态 match，不得再 `load().is_ok()`。
    #[test]
    fn session_import_uses_load_existing_not_load_is_ok() {
        let source = include_str!("commands.rs");
        let start = source
            .find("SessionAction::Import")
            .expect("应能找到 Import 分支");
        let end = source[start..]
            .find("SessionAction::Tree")
            .expect("应能找到 Tree 分支结束锚点");
        let import_block = &source[start..start + end];
        assert!(
            import_block.contains("load_existing"),
            "导入分支必须走 load_existing 三态而不是 load().is_ok()"
        );
        assert!(
            !import_block.contains("store.load(&data.id)"),
            "导入分支不得再用 store.load 判存在"
        );
        assert!(
            import_block.contains("已拒绝导入"),
            "Err 分支必须明确拒绝导入而不是静默覆盖"
        );
    }
}
