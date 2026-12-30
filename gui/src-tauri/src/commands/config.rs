// =============================================================================
// Tauri Commands - 配置 / 模型提供商 / Hooks
// =============================================================================

use std::collections::HashMap;
use std::sync::Arc;

use sinocode_core::config::{ApiKeyValues, GeneralConfig, ProviderEntry};
use sinocode_models::provider::create_provider;
use sinocode_models::router::AUTO_MODEL_SELECT;
use sinocode_models::types::{ChatMessage as ModelChatMessage, ChatRequest, ChatStreamChunk};
use sinocode_sandbox::guard::SandboxGuard;

use crate::commands::plugins::reload_plugin_runtime;
use crate::commands::session::save_last_session_id;
use crate::dto::*;
use crate::state::build_sandbox_config;
use crate::AppState;

/// 应用 QQ 渠道配置项到 GeneralConfig（set_config 的 qq_* 分支调用）。
/// 独立成纯函数以便单测证明「前端 QQ 配置能持久化」这条接线，
/// 避免 set_config 依赖 AppState 无法在单测里构造。
fn apply_qq_config_field(
    general: &mut GeneralConfig,
    key: &str,
    value: &str,
) -> Result<(), String> {
    match key {
        "qq_enabled" => {
            general.qq_enabled = value.parse().map_err(|e| format!("无效的布尔值: {e}"))?;
        }
        "qq_app_id" => general.qq_app_id = value.to_string(),
        "qq_app_secret" => general.qq_app_secret = value.to_string(),
        _ => {}
    }
    Ok(())
}

/// 校验 #RRGGBB 高亮色格式（空串由调用方单独处理）。
fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7
        && bytes[0] == b'#'
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_digit() || (*b >= b'a' && *b <= b'f') || (*b >= b'A' && *b <= b'F'))
}

/// 消息渠道 webhook 只接受 https（本地开发允许 http://127.0.0.1/），避免明文外发。
fn validate_webhook_url(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Ok(());
    }
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Ok(());
    }
    // 本地开发仅允许 http://127.0.0.1（可带端口/路径），必须精确匹配主机：
    // 前缀匹配会让 http://127.0.0.1.evil.com 这类地址绕过校验，把明文 webhook
    // 发往外部域名。取 scheme 后的 authority 精确比对。
    if let Some(rest) = lower.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        // userinfo 必须整体拒绝：`http://127.0.0.1:80@evil.com` 的 authority
        // 以 `127.0.0.1` 开头，按 `:` 切出来的 host 也是 `127.0.0.1`，但真正的
        // 请求主机是 `@` 之后的 evil.com —— 明文流量会发往外部域名。
        // 同理端口必须是纯数字，否则 `127.0.0.1:abc` 的解析口径由底层 HTTP
        // 客户端决定，不能当作本机地址放行。
        if authority.contains('@') {
            return Err("Webhook 地址的 authority 不得包含用户信息（@）".to_string());
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        let port_ok = port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        if host == "127.0.0.1" && port_ok {
            return Ok(());
        }
    }
    Err("Webhook 地址必须使用 HTTPS".to_string())
}

/// 获取应用版本号
///
/// 返回 Cargo.toml 中定义的版本号（与 tauri.conf.json 保持一致）。
/// 前端通过此命令动态获取版本号，避免硬编码。
#[tauri::command]
pub(crate) fn get_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// 获取配置
#[tauri::command]
pub(crate) async fn get_config(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<AppConfig, String> {
    let config = state.config.read().await;
    let tool_permissions: HashMap<String, String> = config
        .agent
        .tool_permissions
        .iter()
        .map(|(k, v)| (k.clone(), format!("{:?}", v).to_lowercase()))
        .collect();
    // 直接返回原始密钥值（前端用 type="password" 默认隐藏，点击"显示"后可见）。
    // 之前用 mask_secret(v) 全 mask 成 "***" 导致密钥管理无法工作——
    // 用户看不到自己配过什么密钥、也无法编辑已有密钥。
    // 前端本身就能通过 save_config 提交明文密钥，read 回明文不是新安全漏洞。
    // 摊平成数组：一个提供商可配多把 key，前端只处理一种形态。
    // #13：凭证文件优先级最高，覆盖同名的旧 `[api_keys]` 值（否则界面显示的
    // 仍是旧明文，用户看到的与实际生效的不一致）。
    let mut api_keys: HashMap<String, Vec<String>> = config
        .api_keys
        .iter()
        .map(|(k, v)| (k.clone(), v.keys()))
        .collect();
    for (name, keys) in sinocode_core::credentials::all_keys() {
        api_keys.insert(name, keys);
    }
    Ok(AppConfig {
        model: config.general.default_model.clone(),
        default_model: config.general.default_model.clone(),
        default_provider: config.general.default_provider.clone(),
        api_keys,
        theme: config.general.theme.clone(),
        language: config.general.language.clone(),
        tool_permissions,
        allowed_commands: config.general.allowed_commands.clone(),
        trusted_tools: config.agent.trusted_tools.iter().cloned().collect(),
        network_enabled: config.sandbox.network_enabled,
        strict_mode: config.sandbox.strict_mode,
        plan_mode: config.agent.plan_mode,
        auto_approve_low_risk: config.agent.auto_approve_low_risk,
        permission_mode: config.agent.permission_mode.clone(),
        show_international_models: config.agent.show_international_models,
        auto_switch_model: config.agent.auto_switch_model,
        max_iterations: config.agent.max_iterations,
        auto_review: config.agent.auto_review,
        output_style: format!("{:?}", config.agent.output_style),
        agent_effort_level: format!("{:?}", config.agent.agent_effort_level).to_lowercase(),
        custom_instructions: String::new(),
        server_host: config.server.host.clone(),
        is_second_instance: state.is_second_instance,
        server_port: config.server.port,
        // 暴露**本窗口**的根，而不是磁盘上的 `config.general.project_root`：
        // 后者是跨进程共享的持久化字段，另一个窗口打开项目会把它写盘，读它会
        // 让本窗口跟着变根；第二实例打开项目后也必须返回新根，否则新窗口
        // 文件树永远是空的。规则见 `crate::state::expose_project_root`。
        project_root: state.visible_project_root().await,
        recent_projects: config.general.recent_projects.clone(),
        context_window: config.general.context_window,
        inference_timeout_secs: config.agent.inference_timeout_secs,
        agent_timeout_secs: config.agent.agent_timeout_secs,
        compaction_threshold: config.agent.compaction_threshold,
        stream_idle_timeout_secs: config.agent.stream_idle_timeout_secs,
        thinking_only_timeout_secs: config.agent.thinking_only_timeout_secs,
        no_content_wall_clock_timeout_secs: config.agent.no_content_wall_clock_timeout_secs,
        default_shell: config.agent.default_shell.clone(),
        channel_progress_interval: config.agent.channel_progress_interval,
        base_url: config
            .general
            .providers
            .iter()
            .find(|p| p.name == config.general.default_provider)
            .and_then(|p| p.base_url.clone())
            .unwrap_or_default(),
        extended_thinking_enabled: config.agent.extended_thinking.enabled,
        thinking_effort_level: format!("{:?}", config.agent.extended_thinking.effort_level)
            .to_lowercase(),
        auto_lint_after_edit: config.agent.auto_lint_after_edit,
        auto_test_after_edit: config.agent.auto_test_after_edit,
        auto_commit_after_task: config.agent.auto_commit_after_task,
        auto_fix_after_edit: config.agent.auto_fix_after_edit,
        simple_model: config.general.simple_model.clone(),
        complex_model: config.general.complex_model.clone(),
        auto_select_models: config.general.auto_select_models.clone(),
        auto_fallback_model: config.general.auto_fallback_model.clone(),
        reasoning_preview_len: config.general.reasoning_preview_len,
        collapse_completed_process: config.general.collapse_completed_process,
        gui_hotkeys: serde_json::from_str(&config.general.gui_hotkeys)
            .unwrap_or(serde_json::Value::Object(serde_json::Map::new())),
        send_enter_mode: config.general.send_enter_mode.clone(),
        accent_color: config.general.accent_color.clone(),
        image_model: config.image_model.clone(),
        video_model: config.video_model.clone(),
        feishu_enabled: config.general.feishu_enabled,
        feishu_app_id: config.general.feishu_app_id.clone(),
        feishu_app_secret: config.general.feishu_app_secret.clone(),
        feishu_target_open_id: config.general.feishu_target_open_id.clone(),
        feishu_timeout_minutes: config.general.feishu_timeout_minutes,
        dingtalk_enabled: config.general.dingtalk_enabled,
        dingtalk_webhook: config.general.dingtalk_webhook.clone(),
        wecom_enabled: config.general.wecom_enabled,
        wecom_webhook: config.general.wecom_webhook.clone(),
        clawbot_enabled: config.general.clawbot_enabled,
        clawbot_webhook: config.general.clawbot_webhook.clone(),
        dingtalk_client_id: config.general.dingtalk_client_id.clone(),
        dingtalk_client_secret: config.general.dingtalk_client_secret.clone(),
        wecom_bot_id: config.general.wecom_bot_id.clone(),
        wecom_bot_secret: config.general.wecom_bot_secret.clone(),
        clawbot_credentials: config.general.clawbot_credentials.clone(),
        qq_enabled: config.general.qq_enabled,
        qq_app_id: config.general.qq_app_id.clone(),
        qq_app_secret: config.general.qq_app_secret.clone(),
    })
}

/// 获取所有已注册（已配置且成功创建）提供商支持的模型列表
///
/// 遍历路由器中所有已注册的提供商，收集它们的 available_models。
/// 只有在 rebuild_router 中成功创建的提供商才会出现在路由器中，
/// 因此返回的模型列表均为已验证可用的模型。
#[tauri::command]
pub(crate) async fn list_available_models(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let router = state.router.read().await;
    let mut all_models: Vec<String> = Vec::new();
    for provider_name in router.list_providers() {
        if let Some(models) = router.list_models(provider_name) {
            for model in models {
                // 过滤掉内部使用的自动选择模型标识符，不在前端显示
                if model == AUTO_MODEL_SELECT {
                    continue;
                }
                if !all_models.contains(model) {
                    all_models.push(model.clone());
                }
            }
        }
    }
    Ok(all_models)
}

/// `list_available_models` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn list_available_models_impl(
    state: &Arc<AppState>,
) -> Result<Vec<String>, String> {
    let router = state.router.read().await;
    let mut all_models: Vec<String> = Vec::new();
    for provider_name in router.list_providers() {
        if let Some(models) = router.list_models(provider_name) {
            for model in models {
                if model == AUTO_MODEL_SELECT {
                    continue;
                }
                if !all_models.contains(model) {
                    all_models.push(model.clone());
                }
            }
        }
    }
    Ok(all_models)
}

/// P1-1：动态模型目录条目（刷新端点返回给前端的结构）
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct ModelCatalogEntry {
    /// 提供商名称
    name: String,
    /// 提供商类型标识（openai/anthropic/...）
    provider_type: String,
    /// 刷新后的模型列表（动态 ∪ 静态，已过滤内部自动选择标记）
    available_models: Vec<String>,
}

/// P1-1：刷新动态模型目录
///
/// 调用各 provider 的 `/models` 端点（OpenAI 兼容协议）拉取最新模型列表，
/// 结果写入 router 的 TTL 缓存（克隆体与主 router 共享 Arc 缓存）。
/// - `provider` 为 None 时刷新全部已注册提供商；
/// - `force` 为 true 时绕过 TTL 强制拉取；
/// - 单个 provider 不支持动态目录或网络失败时静默回退其静态配置列表。
#[tauri::command]
pub(crate) async fn refresh_model_catalog(
    state: tauri::State<'_, Arc<AppState>>,
    provider: Option<String>,
    force: Option<bool>,
) -> Result<Vec<ModelCatalogEntry>, String> {
    // 在 router 快照上执行可能跨网络的刷新，避免持有读锁跨 .await；
    // 快照与主 router 共享目录缓存（Arc<Mutex>），刷新结果对后续命令立即可见。
    let snapshot = state.router.read().await.clone();
    if let Some(ref name) = provider {
        if snapshot.get_provider(name).is_none() {
            return Err(format!("提供商 '{}' 未注册", name));
        }
    }

    let catalog = snapshot
        .refresh_catalog(provider.as_deref(), force.unwrap_or(false))
        .await;

    let mut entries: Vec<ModelCatalogEntry> = catalog
        .into_iter()
        .filter_map(|(name, models)| {
            let provider = snapshot.get_provider(&name)?;
            let available_models = models
                .into_iter()
                .filter(|m| m != AUTO_MODEL_SELECT)
                .collect();
            Some(ModelCatalogEntry {
                name,
                provider_type: provider.provider_type().as_str().to_string(),
                available_models,
            })
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// 判断指定模型是否支持图像输入（前端在发送图片前调用，用于给用户提示）
#[tauri::command]
pub(crate) async fn model_supports_images(
    state: tauri::State<'_, Arc<AppState>>,
    model: String,
) -> Result<bool, String> {
    let router = state.router.read().await;
    // 找不到提供该模型的提供商时，乐观返回 true，避免误阻塞用户发送图片
    Ok(router.supports_images(&model).unwrap_or(true))
}

/// 已配置的提供商信息（用于 Settings 页面显示已验证提供商列表）
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct ConfiguredProviderInfo {
    /// 提供商名称
    name: String,
    /// 提供商类型
    provider_type: String,
    /// 默认模型
    model: String,
    /// 该提供商支持的模型列表
    available_models: Vec<String>,
    /// 是否已成功注册到路由器（即验证可用）
    is_active: bool,
    /// API 端点 URL
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    /// 环境变量名（使用 env 模式时存储，明文模式为 None）
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key_env: Option<String>,
    /// 追加的 API Key 环境变量名（key 池的第 2..N 把；顺序即优先级）
    ///
    /// 明文那几把不在这里回显 —— 前端从 `get_config` 的 `api_keys[名称]` 数组读。
    api_key_envs: Vec<String>,
}

/// 列出所有已配置的提供商及其模型
///
/// 返回配置文件中的所有提供商条目，以及每个提供商是否已成功注册到路由器。
/// 已成功注册（is_active=true）的提供商表示在 rebuild_router 中成功创建了 provider 实例。
#[tauri::command]
pub(crate) async fn list_configured_providers(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ConfiguredProviderInfo>, String> {
    let config = state.config.read().await;
    let router = state.router.read().await;
    let active_providers: Vec<&str> = router.list_providers();

    // 过滤掉内部使用的自动选择模型标识符
    let filter_auto_model = |models: &[String]| -> Vec<String> {
        models
            .iter()
            .filter(|m| *m != AUTO_MODEL_SELECT)
            .cloned()
            .collect()
    };

    // 清洗默认模型：内部标记或空值回退到可用模型列表第一个，
    // 避免把 __sinocode_auto__ 内部标记作为真实模型显示在设置界面。
    let sanitize_model = |model: &str, available: &[String]| -> String {
        if model == AUTO_MODEL_SELECT || model.is_empty() {
            available.first().cloned().unwrap_or_default()
        } else {
            model.to_string()
        }
    };

    let mut result: Vec<ConfiguredProviderInfo> = Vec::new();

    // 从配置的 providers 列表中收集
    for entry in &config.general.providers {
        let is_active = active_providers.iter().any(|p| *p == entry.name);
        let available_models = router
            .list_models(&entry.name)
            .map(filter_auto_model)
            .unwrap_or_default();
        result.push(ConfiguredProviderInfo {
            name: entry.name.clone(),
            provider_type: entry.provider_type.clone(),
            model: sanitize_model(&entry.model, &available_models),
            available_models,
            is_active,
            base_url: entry.base_url.clone(),
            api_key_env: entry.api_key_env.clone(),
            api_key_envs: entry.api_key_envs.clone(),
        });
    }

    // 兜底：如果 default_provider 不在 providers 列表中，也添加
    let default_provider = config.general.default_provider.clone();
    if !default_provider.is_empty() && !result.iter().any(|p| p.name == default_provider) {
        let is_active = active_providers.iter().any(|p| *p == default_provider);
        let available_models = router
            .list_models(&default_provider)
            .map(filter_auto_model)
            .unwrap_or_default();
        result.push(ConfiguredProviderInfo {
            name: default_provider.clone(),
            provider_type: AppState::provider_type_for_name(&default_provider),
            model: sanitize_model(&config.general.default_model, &available_models),
            available_models,
            is_active,
            base_url: None,
            api_key_env: config
                .general
                .providers
                .iter()
                .find(|p| p.name == default_provider)
                .and_then(|p| p.api_key_env.clone()),
            api_key_envs: config
                .general
                .providers
                .iter()
                .find(|p| p.name == default_provider)
                .map(|p| p.api_key_envs.clone())
                .unwrap_or_default(),
        });
    }

    drop(config);
    drop(router);
    Ok(result)
}

/// 原子切换“下拉框里选中的模型”及其归属分组。
///
/// 之前前端并行下发 `default_model` 与 `default_provider`，而 `set_config` 内部
/// 又会按模型字符串猜归属，两个写入互相覆盖，最终把别的分组模型名写进当前
/// 分组的 `model` / `available_models`。这里一次修改整份配置快照并落盘。
#[tauri::command]
pub(crate) async fn select_model_provider(
    state: tauri::State<'_, Arc<AppState>>,
    provider: String,
    model: String,
) -> Result<(), String> {
    state
        .mutate_config(move |config| {
            sinocode_core::model_selection::select_qualified_model(
                &mut config.general,
                &provider,
                &model,
            )
        })
        .await?;
    state.rebuild_router().await;
    Ok(())
}

/// 调整提供商顺序（排在前面的优先使用）
///
/// 将配置文件中的 providers 列表重新排序，并设置 default_provider 为第一个。
#[tauri::command]
pub(crate) async fn reorder_providers(
    state: tauri::State<'_, Arc<AppState>>,
    ordered_names: Vec<String>,
) -> Result<(), String> {
    state
        .mutate_config(move |config| {
            // 按 ordered_names 的顺序重排 providers 列表
            let mut new_providers: Vec<ProviderEntry> = Vec::new();
            for name in &ordered_names {
                if let Some(pos) = config
                    .general
                    .providers
                    .iter()
                    .position(|p| &p.name == name)
                {
                    new_providers.push(config.general.providers[pos].clone());
                }
            }
            // 追加未在 ordered_names 中的条目
            for entry in &config.general.providers {
                if !ordered_names.contains(&entry.name) {
                    new_providers.push(entry.clone());
                }
            }
            config.general.providers = new_providers;

            // 第一个提供商设为 default_provider
            if let Some(first) = ordered_names.first() {
                config.general.default_provider = first.clone();
            }

            // 设置 fallback_models 为后续提供商的模型
            let fallback: Vec<String> = ordered_names
                .iter()
                .skip(1)
                .filter_map(|name| {
                    config
                        .general
                        .providers
                        .iter()
                        .find(|p| &p.name == name)
                        .map(|p| p.model.clone())
                })
                .collect();
            config.general.fallback_models = fallback;
            Ok(())
        })
        .await?;

    // 重建路由器使新顺序生效
    state.rebuild_router().await;
    Ok(())
}

/// 保存提供商配置（新增或更新），支持一次保存多个模型。
///
/// `model` 为默认模型，`available_models` 为该提供商的全部可用模型列表。
/// 这解决了"一个提供商只能配置一种模型"的问题：添加提供商时可以勾选多个模型，
/// 并指定其中一个为默认模型。
///
/// 凭据的四个参数是**三态**的（`None` = 不动已有值、`Some(空)` = 清空、
/// `Some(非空)` = 整体替换），判定逻辑在 `sinocode_core::provider_config::upsert_provider`。
/// `api_key` / `api_key_env` 是单把的历史入口，`api_keys` / `api_key_envs` 是多把池
/// （顺序 = 优先级，429 时按序轮换）；同一请求里给了池就优先用池。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 参数与前端 invoke 载荷字段一一对应，合并结构体会破坏 IPC 契约
pub(crate) async fn save_provider(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    original_name: Option<String>,
    provider_type: String,
    base_url: String,
    model: String,
    available_models: Vec<String>,
    api_key: Option<String>,
    api_key_env: Option<String>,
    api_keys: Option<Vec<String>>,
    api_key_envs: Option<Vec<String>>,
) -> Result<(), String> {
    state
        .mutate_config(move |config| {
            // v1.0.442：编排逻辑已抽到 `sinocode_core::provider_config`，与 CLI 的
            // `sinocode provider add/remove/reorder` 共用**同一份**实现。
            //
            // 【为什么抽】GUI 这 160 行编码了 6 处历史修复（模型列表清洗、AUTO_MODEL_SELECT
            // 过滤、api_keys 键小写化、重命名时迁移 key、设 env 时清明文、三段式定位）。
            // CLI 侧要独立完成同样的配置，若各写一份必然漂移 —— 典型症状就是
            // 「GUI 能用、CLI 说没配密钥」。共用一份后修一次两边都生效。
            //
            // 行为等价性由 core 的 24 个单元测试钉死（含重命名迁移、大小写兜底、
            // 空模型拒绝、env 清明文等分支）。名称校验也已包含在 core 内
            // （validate_provider_name），故此处不再重复。
            //
            // 字段拆分借用：`config` 已是 `&mut SinoCodeConfig`，`general.providers`
            // 与 `api_keys` 是互不重叠的字段，一次性拆开借用合法。
            let cfg = &mut *config;
            let providers = &mut cfg.general.providers;
            // 叫 key_store 而非 api_keys：后者已是本命令的入参名（多把 key 池），
            // 同名会让下面的结构体字面量把 &mut HashMap 填进 Option<Vec<String>> 字段。
            let key_store = &mut cfg.api_keys;
            let default_provider = &mut cfg.general.default_provider;
            let default_model = &mut cfg.general.default_model;

            let outcome = sinocode_core::provider_config::upsert_provider(
                providers,
                key_store,
                default_provider,
                default_model,
                sinocode_core::provider_config::ProviderUpsertRequest {
                    name,
                    original_name,
                    provider_type,
                    model,
                    available_models,
                    base_url,
                    api_key,
                    api_key_env,
                    // 多把 key 池：前端在编辑对话框里维护整组，None 表示这次没碰凭据
                    api_keys,
                    api_key_envs,
                    // GUI 保存提供商时恒设为默认（与原实现一致）
                    set_as_default: true,
                },
            )?;
            // #13：明文 key 迁到凭证文件，config.toml 不再保留明文
            sinocode_core::credentials::sync_after_upsert(config, &outcome)
                .map_err(|e| format!("写入凭证文件失败: {}", e))?;
            Ok(outcome)
        })
        .await?;

    state.rebuild_router().await;
    Ok(())
}

/// 删除自定义提供商
#[tauri::command]
pub(crate) async fn remove_custom_provider(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    state
        .mutate_config(move |config| {
            // 从 providers 列表中移除
            let before = config.general.providers.len();
            config.general.providers.retain(|p| p.name != name);
            if config.general.providers.len() == before {
                return Err(format!("提供商 '{}' 不存在", name));
            }

            // 从 api_keys 中移除（v1.0.375: api_keys 键统一用小写，兼容历史数据先查小写再查原始）
            config.api_keys.remove(&name.to_lowercase());
            config.api_keys.remove(&name);
            // #13：凭证明文已迁到凭证文件，删 provider 时一并清掉
            if let Err(e) = sinocode_core::credentials::save_keys(&name, &[]) {
                tracing::warn!("删除凭证文件中的 {} 失败: {}", name, e);
            }

            // 如果删除的是 default_provider，则重置为第一个
            if config.general.default_provider == name {
                config.general.default_provider = config
                    .general
                    .providers
                    .first()
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
            }
            Ok(())
        })
        .await?;

    // 重建路由器
    state.rebuild_router().await;
    Ok(())
}

/// 读取指定环境变量的值（v1.0.318 新增，供前端 UI 检测 env var 是否配置）
/// v1.0.325：进程环境未命中时回退读取 Windows 注册表（用户级/系统级），
/// 用户刚在系统设置中新增的环境变量无需重启应用即可被检测到。
#[tauri::command]
pub(crate) async fn get_env_var(key: String) -> Option<String> {
    sinocode_core::config::SinoCodeConfig::env_var_current(key.trim())
}

/// 测试 LLM 提供商连接
///
/// 使用提供的配置创建临时 provider，发送一个最小化流式测试请求。
/// 成功返回 Ok(模型回复文本)，失败返回 Err(错误信息)。
///
/// 探活判据是「收到首个流式数据块」而非「整轮生成结束」——详见函数体内的说明。
///
/// v1.0.375：加 State 参数做兜底——当前端没传 api_key 也没传 api_key_env 时，
/// 从当前运行时 config.general.providers 里按 provider_type 匹配读取已保存的
/// api_key_env / api_keys，避免因前端漏传字段导致连接测试无认证 → 401。
/// env_var_current 自带注册表兜底，刚保存的系统环境变量不重启也能读到。
#[allow(clippy::too_many_arguments)] // 参数与前端 invoke 载荷字段一一对应，合并结构体会破坏 IPC 契约
#[tauri::command]
pub(crate) async fn test_connection(
    state: tauri::State<'_, Arc<AppState>>,
    provider_type: String,
    api_key: String,
    base_url: String,
    model: String,
    secret_key: Option<String>,
    api_key_env: Option<String>,
    api_keys: Option<Vec<String>>,
    api_key_envs: Option<Vec<String>>,
) -> Result<String, String> {
    // v1.0.324 / v1.0.375：支持「环境变量」方式 + 运行时 config 兜底。
    // 凭据解析产出的是**一池** key 而不是单把 —— 「测试连接」必须和运行期走同一条
    // 路径（含 429 时轮换下一把），否则第一把已经超额的提供商会在界面上报
    // 「连接失败」，实际却能正常推理。
    //
    // 解析优先级：
    //   1. 前端显式传的明文池（api_keys；历史单把 api_key 并入其末尾）
    //   2. 前端显式传的 env 名（api_key_env 打头 + api_key_envs 追加）→ env_var_current
    //   3. 前端漏传（向导 saveModelConfig 等路径）→ 运行时 config 里该提供商的整个池
    //   4. 标准格式 {PROVIDER}_API_KEY → env_var_current
    //   5. 无 key
    let explicit_plaintext = ApiKeyValues::Many(
        api_keys
            .unwrap_or_default()
            .into_iter()
            .chain(std::iter::once(api_key))
            .collect(),
    )
    .keys();
    let declared_env_names = sinocode_core::provider_config::sanitize_env_names(
        &api_key_env
            .into_iter()
            .chain(api_key_envs.unwrap_or_default())
            .collect::<Vec<String>>(),
    );

    let key_pool: Vec<String> = if !explicit_plaintext.is_empty() {
        explicit_plaintext
    } else if !declared_env_names.is_empty() {
        // 声明了 env 名就必须解析出来：静默跳过等于「用户以为配了密钥来源、
        // 测试却说没认证」，报出变量名才可操作（与历史单 env 名行为一致）
        declared_env_names
            .iter()
            .map(|env_name| {
                // 与 get_env_var 相同的安全校验：只允许字母/数字/下划线
                if !env_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return Err(format!(
                        "环境变量名非法（仅允许字母、数字、下划线）: {}",
                        env_name
                    ));
                }
                // env_var_current 含注册表兜底：刚配置的系统环境变量不重启也能读到
                match sinocode_core::config::SinoCodeConfig::env_var_current(env_name) {
                    Some(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
                    _ => Err(format!(
                        "未检测到环境变量 {}（已检查进程环境与系统注册表）。请确认已在系统环境变量中配置并保存；若仍失败，重启一次 SinoCode 即可",
                        env_name
                    )),
                }
            })
            .collect::<Result<Vec<String>, String>>()?
    } else {
        // v1.0.375 兜底：从运行时 config 读取该提供商已保存的凭据（整个池）
        let config = state.config.read().await;
        let type_lower = provider_type.to_lowercase();
        let from_entry = config
            .general
            .providers
            .iter()
            .find(|p| {
                p.provider_type.eq_ignore_ascii_case(&type_lower)
                    || p.name.eq_ignore_ascii_case(&type_lower)
            })
            .map(|entry| {
                let keys = config.get_api_keys(&entry.name);
                if keys.len() > 1 {
                    tracing::debug!(
                        "test_connection：从 config.providers[{}] 兜底读到 {} 把可轮换 key",
                        entry.name,
                        keys.len()
                    );
                }
                keys
            })
            .unwrap_or_default();
        if !from_entry.is_empty() {
            from_entry
        } else {
            // 通用格式 {PROVIDER}_API_KEY
            let env_key = format!("{}_API_KEY", type_lower.to_uppercase());
            sinocode_core::config::SinoCodeConfig::env_var_current(&env_key)
                .into_iter()
                .collect()
        }
    };

    // 构建 ProviderConfig
    let provider_type_str = AppState::provider_type_for_name(&provider_type);
    let mut config = AppState::build_provider_config(
        &provider_type_str,
        &model,
        key_pool.first().cloned(),
        secret_key,
        &[],
    )
    .ok_or_else(|| format!("不支持的提供商类型: {}", provider_type))?;

    // 覆盖 base_url（如果用户提供了自定义值）
    if !base_url.is_empty() {
        config.base_url = base_url;
    }

    // 确保有模型名称
    if config.default_model.is_empty() {
        return Err("未指定模型名称".to_string());
    }

    // 创建临时 provider
    let provider = create_provider(config).map_err(|e| format!("创建提供商失败: {}", e))?;
    // 池里有第二把就包上轮换池 —— 与运行期（create_provider_from_entry、
    // rebuild_router）共用同一个包装函数，测的才是「429 时能否换到下一把」
    let provider = sinocode_core::config::with_key_pool(
        &provider_type,
        &provider_type_str,
        provider,
        &key_pool,
    );

    // 引擎归一 B1 边界登记：本命令是「配置页连通性探测」，用用户刚填、尚未保存的
    // 临时 provider 直连流式首块，验证的是端点/鉴权本身，不是一次面向用户的推理。
    // 因此刻意**不**过 gated_* 直连口：① 项目 hooks 属于当前工作区，拿它去拦
    // 一个尚未接入的新端点会误判；② 探测只取首个 SSE 数据块，与 chat()/chat_with_fallback
    // 的整轮响应形态不兼容。与「GUI 一次性推理调用全部纳入 Gate」不冲突——
    // 那条针对的是对已配置模型发起、会产生用户可见输出的调用。
    // 构建最小化测试请求（流式：首个数据块即可确认端点可达且鉴权通过）
    let request = ChatRequest {
        model: provider.default_model().to_string(),
        messages: vec![ModelChatMessage::user(
            "Say 'OK' if you can hear me. Respond with only the word OK.",
        )],
        tools: None,
        tool_choice: None,
        max_tokens: Some(16),
        temperature: Some(0.0),
        stream: Some(true),
        stop: None,
        extended_thinking: None,
        reasoning_effort: None,
        cancel_token: None,
        // 连通性探测是一次性调用，不复用会话级缓存路由键
        prompt_cache_key: None,
        // 探活不要求结构化输出
        structured_output: None,
    };

    // 探活改用流式，且只等「首个数据块」。
    // 旧实现用非流式 chat() + 15s 外层超时，必须等整轮生成结束；思考型模型
    // （DeepSeek-R1 / Qwen thinking / Claude extended thinking）在吐出 "OK" 之前
    // 会先生成大量思考 token，叠加国内网关冷启动与 TLS 握手重试，整轮常超 15s，
    // 于是出现「该模型实际可用、连接测试却报超时」的误判。流式下首块一到即判成功，
    // 慢思考不再是失败条件；端点真死时仍在预算内快速报错。
    // 30 秒内没有收到任何流式响应即判定该模型不可用（需求口径）。
    // 首块到达即判成功，慢思考模型不再受此预算影响。
    const PROBE_BUDGET_SECS: u64 = 30;
    const PROBE_DRAIN_SECS: u64 = 10;
    const PROBE_EXCERPT_CHARS: usize = 80;

    use futures::StreamExt;
    let probe_deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(PROBE_BUDGET_SECS);
    let mut stream =
        match tokio::time::timeout_at(probe_deadline, provider.chat_stream(request)).await {
            Err(_) => {
                return Err(format!(
                    "连接测试超时（{} 秒未收到流式响应），请检查网络或 API 端点",
                    PROBE_BUDGET_SECS
                ))
            }
            Ok(Err(e)) => return Err(format!("连接测试失败: {}", e)),
            Ok(Ok(stream)) => stream,
        };

    let chunk_text = |chunk: &ChatStreamChunk| -> String {
        chunk
            .choices
            .iter()
            .map(|c| c.delta.content.clone().unwrap_or_default())
            .collect::<String>()
    };

    let mut reply = match tokio::time::timeout_at(probe_deadline, stream.next()).await {
        Err(_) => {
            return Err(format!(
                "连接测试超时（{} 秒未收到首个数据块），请检查网络或 API 端点",
                PROBE_BUDGET_SECS
            ))
        }
        Ok(None) => return Err("连接测试失败：服务端未返回任何数据".to_string()),
        Ok(Some(Err(e))) => return Err(format!("连接测试失败: {}", e)),
        Ok(Some(Ok(chunk))) => chunk_text(&chunk),
    };

    // 连通性此时已确认：再给一小段排空预算，只为凑出可读的回复摘录，
    // 排空阶段的超时或中断一律按成功处理（不因此判失败）。
    let drain_deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(PROBE_DRAIN_SECS);
    while reply.chars().count() < PROBE_EXCERPT_CHARS {
        match tokio::time::timeout_at(drain_deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => reply.push_str(&chunk_text(&chunk)),
            _ => break,
        }
    }

    let reply = reply.trim().to_string();
    if reply.is_empty() {
        Ok("连接成功（模型已响应，未返回文本内容）".to_string())
    } else {
        Ok(format!("连接成功: {}", reply))
    }
}

/// 获取提供商的可用模型列表
///
/// 通过 HTTP GET 请求提供商的 /models 端点获取实时模型列表。
/// 对于不支持 /models 端点的提供商，返回内置的默认模型列表。
///
/// v1.0.375：加 State 参数做兜底——编辑模式前端可能没传 api_key/api_key_env 字段，
/// 从运行时 config.providers 按 provider_type 匹配读取已保存的 api_key_env 或 api_keys。
/// env_var_current 自带注册表兜底，刚配置的系统环境变量不重启也能读到。
#[tauri::command]
pub(crate) async fn fetch_provider_models(
    state: tauri::State<'_, Arc<AppState>>,
    provider_type: String,
    api_key: String,
    base_url: String,
    api_key_env: Option<String>,
) -> Result<Vec<String>, String> {
    let provider_type_lower = provider_type.to_lowercase();

    // v1.0.324 / v1.0.375：key 解析与 test_connection 同构——明文 > 显式 env 名 > config 兜底。
    // 这里只取池里第一把：拉模型列表失败会回退到内置列表（见下方各分支），
    // 不像推理那样致命，因此不做多 key 轮换。
    let resolved_api_key: Option<String> = if !api_key.trim().is_empty() {
        Some(api_key.trim().to_string())
    } else if let Some(env_name) = api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if env_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            sinocode_core::config::SinoCodeConfig::env_var_current(env_name)
        } else {
            None
        }
    } else {
        // v1.0.375 兜底：从运行时 config 读取该提供商已保存的整个 key 池
        // （env 名 → 隐式 {PROVIDER}_API_KEY → 明文，与运行期同一套优先级）
        let config = state.config.read().await;
        let pool = config
            .general
            .providers
            .iter()
            .find(|p| {
                p.provider_type.eq_ignore_ascii_case(&provider_type_lower)
                    || p.name.eq_ignore_ascii_case(&provider_type_lower)
            })
            .map(|entry| config.get_api_keys(&entry.name))
            .unwrap_or_default();
        if !pool.is_empty() {
            pool.first().cloned()
        } else {
            // 通用格式 {PROVIDER}_API_KEY
            let env_key = format!("{}_API_KEY", provider_type_lower.to_uppercase());
            sinocode_core::config::SinoCodeConfig::env_var_current(&env_key)
        }
    };

    // 获取内置默认模型列表
    let builtin_models = || -> Vec<String> {
        let config = AppState::build_provider_config(
            &AppState::provider_type_for_name(&provider_type_lower),
            "",
            resolved_api_key.clone(),
            None,
            &[],
        );
        config.map(|c| c.available_models).unwrap_or_default()
    };

    // 确定请求 URL
    let url = if base_url.is_empty() {
        // 从 build_provider_config 获取默认 base_url
        let config = AppState::build_provider_config(
            &AppState::provider_type_for_name(&provider_type_lower),
            "",
            resolved_api_key.clone(),
            None,
            &[],
        );
        match config {
            Some(c) if !c.base_url.is_empty() => c.base_url,
            _ => return Ok(builtin_models()),
        }
    } else {
        base_url
    };

    // 构建请求 URL：{base_url}/models
    let models_url = if url.ends_with('/') {
        format!("{}models", url)
    } else {
        format!("{}/models", url)
    };

    // 构建 HTTP 请求
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;

    let mut req = client.get(&models_url);
    if let Some(ref key) = resolved_api_key {
        // Anthropic 协议（含 custom_anthropic 自定义端点）的 /models 用
        // x-api-key + anthropic-version 鉴权，Bearer 头会被 401 拒绝。
        if AppState::provider_type_for_name(&provider_type_lower) == "anthropic" {
            req = req
                .header("x-api-key", key)
                .header("anthropic-version", "2024-10-22");
        } else {
            req = req.header("Authorization", format!("Bearer {}", key));
        }
    }

    // 发送请求（10 秒超时）
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), req.send()).await;

    match result {
        Ok(Ok(response)) => {
            if !response.status().is_success() {
                // 请求失败，返回内置模型列表
                return Ok(builtin_models());
            }
            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|e| format!("解析模型列表失败: {}", e))?;

            // OpenAI 兼容格式：{ "data": [{ "id": "model-name" }, ...] }
            let models: Vec<String> = body["data"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            if models.is_empty() {
                Ok(builtin_models())
            } else {
                Ok(models)
            }
        }
        Ok(Err(e)) => {
            // 网络错误，返回内置模型列表作为兜底
            tracing::warn!("获取模型列表失败 ({}): {}", provider_type, e);
            Ok(builtin_models())
        }
        Err(_) => {
            // 超时，返回内置模型列表
            tracing::warn!("获取模型列表超时 ({})", provider_type);
            Ok(builtin_models())
        }
    }
}

/// 列出所有已注册的 Hooks
#[tauri::command]
pub(crate) async fn list_hooks(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<sinocode_plugins::Hook>, String> {
    let runtime = state.plugin_runtime.read().await;
    let manager = runtime.hook_manager().read().await;
    Ok(manager.list_hooks().to_vec())
}

/// 保存 Hooks 到 ~/.sinocode/hooks/hooks.json 并更新内存
#[tauri::command]
pub(crate) async fn save_hooks(
    state: tauri::State<'_, Arc<AppState>>,
    hooks: Vec<sinocode_plugins::Hook>,
) -> Result<(), String> {
    // 1. 写入 hooks.json（HookEntry 格式，兼容 compat 层加载）
    let home_dir = dirs::home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let hooks_dir = home_dir.join(".sinocode").join("hooks");
    tokio::fs::create_dir_all(&hooks_dir)
        .await
        .map_err(|e| format!("创建 hooks 目录失败: {}", e))?;
    let entries: Vec<serde_json::Value> = hooks
        .iter()
        .map(|h| {
            // R11-F2: 完整序列化 Hook 全部字段（之前仅保留 4 个字段，丢失 name/hook_type/prompt/agent_config/enabled/timeout/async_run）
            serde_json::to_value(h).unwrap_or_else(|e| {
                tracing::error!("序列化 Hook 失败，使用部分字段: {} (hook: {})", e, h.name);
                serde_json::json!({
                    "name": h.name,
                    "event": format!("{:?}", h.event),
                    "hook_type": format!("{:?}", h.hook_type),
                    "command": h.command,
                    "matcher": h.matcher,
                    "status_message": h.status_message,
                })
            })
        })
        .collect();
    let json = serde_json::json!({ "hooks": entries });
    let json_str =
        serde_json::to_string_pretty(&json).map_err(|e| format!("序列化 hooks 失败: {}", e))?;
    let hooks_path = hooks_dir.join("hooks.json");
    tokio::fs::write(&hooks_path, json_str)
        .await
        .map_err(|e| format!("写入 hooks.json 失败: {}", e))?;
    tracing::info!("已保存 {} 个 Hooks 到 {:?}", hooks.len(), hooks_path);

    // 2. 更新内存中的 hook_manager（清空后重新注册）
    let runtime = state.plugin_runtime.read().await;
    let mut manager = runtime.hook_manager().write().await;
    manager.clear();
    for hook in hooks {
        manager.register(hook);
    }

    Ok(())
}

/// 设置配置项
#[tauri::command]
pub(crate) async fn set_config(
    state: tauri::State<'_, Arc<AppState>>,
    key: String,
    value: String,
) -> Result<(), String> {
    set_config_impl(&state, key, value).await
}

/// `set_config` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn set_config_impl(
    state: &Arc<AppState>,
    key: String,
    value: String,
) -> Result<(), String> {
    // 落盘走「跨进程读-改-写」：先取磁盘最新基线 → 应用本次修改 → 只提交差异。
    // 这样前端并发 set_config（Promise.allSettled）与「另一个窗口刚保存过」都不会
    // 互相覆盖，实现见 `crate::config_store` 模块头。
    //
    // 这里不用闭包版 `mutate_config`：本函数的匹配分支要做异步的路径解析、重建沙箱
    // 守卫、重置会话状态，闭包版只接受同步修改。
    let before = state.fresh_config().await;
    let committed = {
        let mut config = before.clone();
        match key.as_str() {
            "default_model" => {
                config.general.default_model = value.clone();
                // 同步更新 providers 列表中对应提供商的 model 字段和 available_models
                // 避免 ProviderEntry.model 与 default_model 不一致导致 rebuild_router 使用过期模型
                // （default_model 自身已独立持久化，list_available_models 会从内置/自定义模型列表返回）
                //
                // 关键修复：AUTO_MODEL_SELECT（__sinocode_auto__）是"让AI自行选择"的内部路由标记，
                // 绝不是真实模型名。当聊天框选择"让AI自行选择"时前端会以 default_model 持久化该标记
                // 用于重启后恢复选择状态，但绝不能把它写进提供商的 model / available_models，
                // 否则 rebuild_router 会把它当成真实模型，导致 API 请求 model 字段变成 __sinocode_auto__。
                //
                // 跨提供商污染修复：若所选模型属于其他提供商（如 minimax-m2.5 属于 Ecloud），
                // 绝不能把它写入当前默认提供商（如 mimo）的 model/available_models——
                // 否则路由会随机把该模型发给不支持它的 API（HashMap 遍历顺序不定），
                // 触发 HTTP 400 "Unsupported model"。此时应切换默认提供商到模型归属方。
                let provider_name = config.general.default_provider.clone();
                if !provider_name.is_empty() && value != AUTO_MODEL_SELECT {
                    // 当前默认提供商是否声明支持该模型（model 字段或 available_models）
                    let current_claims = config.general.providers.iter().any(|p| {
                        p.name == provider_name
                            && (p.model == value || p.available_models.contains(&value))
                    });
                    if current_claims {
                        if let Some(entry) = config
                            .general
                            .providers
                            .iter_mut()
                            .find(|p| p.name == provider_name)
                        {
                            entry.model = value.clone();
                            // 仅当 available_models 非空时才追加默认模型。
                            // 内置提供商（deepseek/qwen 等）的 available_models 初始为空，
                            // 依赖 build_provider_config 的内置默认模型列表；若在此往空列表压入单个模型，
                            // 会把它变成单元素列表，历史版本会误当作自定义模型覆盖掉完整内置列表，
                            // 导致聊天框只显示一个模型（如只剩 deepseek-v4-pro）。
                            // 自定义提供商创建时已显式写入模型列表（非空），此处追加仍能保证选中模型在列表中。
                            if !entry.available_models.is_empty()
                                && !entry.available_models.contains(&value)
                            {
                                entry.available_models.push(value);
                            }
                        }
                    } else {
                        // 当前默认提供商不支持该模型：查找模型归属的其他提供商
                        let owner = config
                            .general
                            .providers
                            .iter()
                            .find(|p| {
                                p.name != provider_name
                                    && (p.model == value || p.available_models.contains(&value))
                            })
                            .map(|p| p.name.clone());
                        if let Some(owner_name) = owner {
                            // 模型属于其他提供商：切换默认提供商到归属方，
                            // 保证请求路由到真正支持该模型的 API
                            config.general.default_provider = owner_name.clone();
                        } else if let Some(entry) = config
                            .general
                            .providers
                            .iter_mut()
                            .find(|p| p.name == provider_name)
                        {
                            // 无人声明该模型：视为默认提供商的自定义模型（保持原有行为）
                            entry.model = value.clone();
                            if !entry.available_models.is_empty()
                                && !entry.available_models.contains(&value)
                            {
                                entry.available_models.push(value);
                            }
                        }
                    }
                }
            }
            "default_provider" => {
                config.general.default_provider = value;
            }
            "context_window" => {
                config.general.context_window = value
                    .parse()
                    .map_err(|e| format!("无效的上下文窗口大小: {}", e))?;
            }
            "inference_timeout_secs" => {
                config.agent.inference_timeout_secs = value
                    .parse()
                    .map_err(|e| format!("无效的超时时间: {}", e))?;
            }
            "agent_timeout_secs" => {
                config.agent.agent_timeout_secs = value
                    .parse()
                    .map_err(|e| format!("无效的 Agent 总超时时间: {}", e))?;
            }
            "compaction_threshold" => {
                config.agent.compaction_threshold = value
                    .parse()
                    .map_err(|e| format!("无效的压缩阈值: {}", e))?;
            }
            "stream_idle_timeout_secs" => {
                config.agent.stream_idle_timeout_secs = value
                    .parse()
                    .map_err(|e| format!("无效的流式空闲超时: {}", e))?;
            }
            "thinking_only_timeout_secs" => {
                config.agent.thinking_only_timeout_secs = value
                    .parse()
                    .map_err(|e| format!("无效的思考超时: {}", e))?;
            }
            "no_content_wall_clock_timeout_secs" => {
                config.agent.no_content_wall_clock_timeout_secs = value
                    .parse()
                    .map_err(|e| format!("无效的全程无正文超时: {}", e))?;
            }
            "channel_progress_interval" => {
                config.agent.channel_progress_interval = value
                    .parse()
                    .map_err(|e| format!("无效的渠道进度间隔: {}", e))?;
            }
            "project_root" => {
                let root_path = std::path::Path::new(&value);
                if !root_path.is_absolute() {
                    return Err("project_root 必须为绝对路径".to_string());
                }
                let canonical = tokio::fs::canonicalize(root_path)
                    .await
                    .map_err(|e| format!("project_root 无法解析: {}", e))?;
                if !canonical.is_dir() {
                    return Err("project_root 必须是目录".to_string());
                }
                // 去除 Windows canonicalize 产生的 \\?\ 前缀（UNC 路径还原为 \\server\share，
                // 不能只剥掉 \\?\ 得到畸形的 \UNC\...），避免路径比较时与
                // 模型提供的普通绝对路径不匹配，导致所有文件操作都返回 PermissionDenied
                let canonical_str = strip_verbatim_prefix(&canonical.to_string_lossy());
                config.general.project_root = Some(canonical_str.clone());
                // 记录到最近打开项目列表（用于「从历史项目中打开」下拉菜单）
                {
                    let mut recent = config.general.recent_projects.clone();
                    // 去重：移除同路径项后前置，保持最近打开在前
                    recent.retain(|p| p != &canonical_str);
                    recent.insert(0, canonical_str.clone());
                    // 最多保留 20 条，避免配置文件无限膨胀
                    if recent.len() > 20 {
                        recent.truncate(20);
                    }
                    config.general.recent_projects = recent;
                }

                // 打开目录后立即授予该文件夹的默认沙箱权限（类似 VS Code 信任当前文件夹）
                // 将项目根目录加入 sandbox_guard 的 allowed_paths，使项目内文件操作自动放行，
                // 并加载该项目已有的持久化审批规则，避免每次会话重复审批。
                {
                    let root = canonical_str.clone();
                    let new_sandbox_config = build_sandbox_config(
                        config.sandbox.network_enabled,
                        config.sandbox.strict_mode,
                        config.sandbox.approval_policy,
                        &root,
                    );
                    let mut guard = state.sandbox_guard.write().await;
                    // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                    if let Err(e) = guard.flush_audit().await {
                        tracing::warn!("GUI 打开目录：旧沙箱审计日志落盘失败: {}", e);
                    }
                    *guard = SandboxGuard::new(new_sandbox_config);
                    guard.permissions_mut().load_persistent_rules(&root);
                    tracing::info!("GUI 打开目录后已授予默认沙箱权限: {}", root);
                }

                // 关键修复：项目根目录变更后，立即重置会话状态
                // 防止旧会话的消息历史/session_id 在新项目中被错误沿用
                {
                    // 清空消息历史
                    let mut messages = state.current_messages.write().await;
                    messages.clear();
                    drop(messages);

                    // 清空当前事件缓存
                    state.current_events.write().await.clear();
                    // 项目切换等价于新会话：窗口级目标状态不得带进新项目。
                    *state.goal_condition.write().await = None;
                    *state.goal_restore_suppressed.write().await = false;
                    // 项目根目录已切换，旧会话的实时历史镜像必须丢弃
                    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;

                    // 生成新的会话 ID
                    let new_session_id = sinocode_core::generate_session_id(None);
                    {
                        let mut sid = state.current_session_id.write().await;
                        *sid = Some(new_session_id.clone());
                    }
                    save_last_session_id(&new_session_id).await;

                    // 清空会话元数据
                    {
                        let mut meta = state.current_session_meta.write().await;
                        *meta = None;
                    }

                    // 清空审批通道
                    {
                        let mut tx = state.approval_tx.write().await;
                        *tx = None;
                    }

                    // 清空 checkpoing 回调的会话变更记录
                    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
                        callback.clear_session_changes();
                        callback.clear_round_checkpoints();
                    }

                    // 清空取消令牌
                    *state.cancel_token.write().await = None;

                    // 同步更新 AppState.project_root 供工具和 executor 使用
                    {
                        let mut root = state.project_root.write().await;
                        *root = canonical_str.clone();
                    }

                    // 记忆库按项目隔离（<project>/.sinocode/memory）。
                    // 项目切换后必须重新打开，否则记忆面板/检索/写入仍指向旧项目，
                    // 既看不到新项目记忆，也会把旧项目记忆注入新项目上下文。
                    if let Err(e) =
                        crate::commands::memory::reopen_memory_store(state, &canonical_str).await
                    {
                        tracing::warn!("项目根目录变更后切换记忆存储失败: {}", e);
                    }

                    // 关键：项目根目录变更后，立即重建 PluginRuntime。
                    // 此前遗漏此步骤，导致用户在第二窗口选择新项目后，PluginRuntime 仍指向
                    // 初始临时目录（%TEMP%\sinocode_second_instance），项目级插件/Skills/
                    // Subagents 全部丢失。
                    // 显式传新根目录，而不是让 reload 去读配置/状态：此刻本次修改还只存在于
                    // 局部副本里（尚未 commit_config），任何「按 state 现读」的路径都会拿到
                    // 旧项目根，重建出来的运行时又指回上一个项目。
                    if let Err(e) = reload_plugin_runtime(state, &canonical_str).await {
                        tracing::warn!("项目根目录变更后重建 PluginRuntime 失败: {}", e);
                    }

                    tracing::info!("项目根目录变更，已重置会话状态: {}", canonical_str);

                    // v1.0.371: 同步更新跨进程窗口注册表
                    crate::window_registry::update_project_root(canonical_str.clone());

                    // 切项目重置了会话（新会话还没有名字）：窗口标题回到基线
                    // 「项目文件夹名-SinoCode」，作为后续「保持原名」的兜底。
                    if let Some(handle) = state.app_handle.read().unwrap().clone() {
                        crate::window_title::apply_base_window_title(&handle, &canonical_str);
                        tracing::info!("窗口标题已重置为项目基线: {}", canonical_str);
                    }
                }
            }
            "plan_mode" => {
                config.agent.plan_mode =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                // B/C 同源派生：这个开关既是引擎侧（提示词 / 批次拦截 /
                // 计划写盘）的真相源，也是工具执行层风险拦截的真相源。
                // 写入后同步 ToolContext.plan_mode，使正在运行与后续轮次
                // 的工具调用立即按同一计划开关判定（对齐 permission_mode）。
                *state
                    .executor
                    .context()
                    .plan_mode
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = config.agent.plan_mode;
            }
            "auto_approve_low_risk" => {
                config.agent.auto_approve_low_risk =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                // 同步执行器上下文：脚本内嵌套调用按「权限模式 + 本开关」共同
                // 决定的阈值判定审批（S1），不同步会让设置改了但脚本仍按旧阈值放行。
                {
                    let mut auto_guard = state
                        .executor
                        .context()
                        .auto_approve_low_risk
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    *auto_guard = config.agent.auto_approve_low_risk;
                }
            }
            "auto_review" => {
                config.agent.auto_review =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
            }
            "permission_mode" => {
                config.agent.permission_mode = value.clone();
                // 同步更新执行器上下文中的权限模式，使正在运行/后续的工具调用立即感知
                {
                    let mut mode_guard = state
                        .executor
                        .context()
                        .permission_mode
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    *mode_guard = value;
                }
            }
            "show_international_models" => {
                config.agent.show_international_models = value == "true";
            }
            "auto_switch_model" => {
                // 模型自动切换开关（默认开启）：关闭后 try_model_recovery 三个调用点
                // 全部返回 false，引擎不再自动切备用模型。
                config.agent.auto_switch_model = value == "true";
            }
            "max_iterations" => {
                config.agent.max_iterations = value
                    .parse()
                    .map_err(|e| format!("无效的迭代次数: {}", e))?;
            }
            "output_style" => {
                config.agent.output_style = match value.to_lowercase().as_str() {
                    "default" => sinocode_core::config::OutputStyle::Default,
                    "explanatory" => sinocode_core::config::OutputStyle::Explanatory,
                    "learning" => sinocode_core::config::OutputStyle::Learning,
                    _ => sinocode_core::config::OutputStyle::Custom {
                        instructions: value.to_string(),
                    },
                };
            }
            "agent_effort_level" => {
                config.agent.agent_effort_level = match value.to_lowercase().as_str() {
                    "fast" => sinocode_models::effort::EffortLevel::Fast,
                    "normal" => sinocode_models::effort::EffortLevel::Normal,
                    "high" => sinocode_models::effort::EffortLevel::High,
                    "ultra" => sinocode_models::effort::EffortLevel::Ultra,
                    _ => return Err(format!("无效努力级别: {}", value)),
                };
            }
            "trusted_tools" => {
                config.agent.trusted_tools = value
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "tool_permissions" => {
                let map: HashMap<String, String> = serde_json::from_str(&value)
                    .map_err(|e| format!("无效的工具权限策略: {}", e))?;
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
            "allowed_commands" => {
                let commands: Vec<String> =
                    serde_json::from_str(&value).map_err(|e| format!("无效的命令白名单: {}", e))?;
                config.general.allowed_commands = commands.clone();
                // v1.0.410：白名单热同步到执行器（旧实现仅启动时读取，需重启才生效）
                let effective = if commands.is_empty() {
                    None
                } else {
                    Some(commands)
                };
                match state.executor.allowed_commands_override_handle().write() {
                    Ok(mut g) => *g = effective,
                    Err(e) => *e.into_inner() = effective,
                }
            }
            "network_enabled" => {
                config.sandbox.network_enabled =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                // M14 加固：网络开关必须即时重建并共享 sandbox_guard，
                // 使正在运行/后续的任务都能立刻读到最新值。此前仅写 config 并依赖
                // 配置文件 watcher 重建，局部不稳定且运行中的 agent 读不到新值，
                // 导致用户在「安全与沙箱」勾选"网络访问"后任务仍报"沙箱无外网访问权限"。
                // 根必须取**本窗口**的根，不能读 `config.general.project_root`：
                // 它是多窗口共享的持久化字段，另一个窗口打开项目会把它写盘，
                // 跟随磁盘值会把本窗口的沙箱白名单换成别的窗口的项目（跨窗口串根）。
                let root = {
                    let r = state.project_root.read().await.clone();
                    if r.is_empty() || r == "." || r == "./" {
                        String::new()
                    } else {
                        r
                    }
                };
                let new_sandbox_config = build_sandbox_config(
                    config.sandbox.network_enabled,
                    config.sandbox.strict_mode,
                    config.sandbox.approval_policy,
                    &root,
                );
                let mut guard = state.sandbox_guard.write().await;
                // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                if let Err(e) = guard.flush_audit().await {
                    tracing::warn!("GUI set_config：旧沙箱审计日志落盘失败: {}", e);
                }
                *guard = SandboxGuard::new(new_sandbox_config);
                guard.permissions_mut().load_persistent_rules(&root);
                tracing::info!(
                    "GUI set_config：network_enabled={} 已即时重建 sandbox_guard",
                    config.sandbox.network_enabled
                );
            }
            "strict_mode" => {
                config.sandbox.strict_mode =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                // M14 加固：严格模式开关同样即时重建共享 sandbox_guard（理由同上）。
                let root = {
                    let r = state.project_root.read().await.clone();
                    if r.is_empty() || r == "." || r == "./" {
                        String::new()
                    } else {
                        r
                    }
                };
                let new_sandbox_config = build_sandbox_config(
                    config.sandbox.network_enabled,
                    config.sandbox.strict_mode,
                    config.sandbox.approval_policy,
                    &root,
                );
                let mut guard = state.sandbox_guard.write().await;
                // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                if let Err(e) = guard.flush_audit().await {
                    tracing::warn!("GUI set_config：旧沙箱审计日志落盘失败: {}", e);
                }
                *guard = SandboxGuard::new(new_sandbox_config);
                guard.permissions_mut().load_persistent_rules(&root);
                tracing::info!(
                    "GUI set_config：strict_mode={} 已即时重建 sandbox_guard",
                    config.sandbox.strict_mode
                );
            }
            "command_idle_timeout_secs" => {
                let n: u64 = value.parse().map_err(|e| format!("无效的数字: {}", e))?;
                // 钳制到合法区间 60..=28800（8 小时，与 run_command 上限对齐）
                let clamped = n.clamp(60, 28_800);
                config.agent.command_idle_timeout_secs = clamped;
                // 热更新：立即写入 executor 的 ToolContext，使运行中/后续命令即时生效，无需重启
                if let Ok(mut lock) = state.executor.context().command_idle_timeout_secs.write() {
                    *lock = clamped;
                }
                tracing::info!(
                    "GUI set_config：command_idle_timeout_secs={} 已热更新",
                    clamped
                );
            }
            "default_shell" => {
                let kind = sinocode_tools::types::ShellKind::from_config(&value);
                let normalized = kind.as_config().to_string();
                config.agent.default_shell = normalized.clone();
                // 热更新：与 command_idle_timeout_secs 同口径，设置页切换后立即生效，
                // 无需重启/新开会话（正在进行的命令仍按启动时 shell 跑完）。
                state.executor.context().set_shell_kind(kind);
                tracing::info!("GUI set_config：default_shell={} 已热更新", normalized);
            }
            "server_host" => {
                config.server.host = value;
            }
            "server_port" => {
                config.server.port = value.parse().map_err(|e| format!("无效的端口号: {}", e))?;
            }
            "theme" => {
                config.general.theme = value;
            }
            "language" => {
                config.general.language = value;
            }
            "accent_color" => {
                // 空串 = 回到默认青色；只接受 #RRGGBB，避免把任意 CSS 注入前端。
                let v = value.trim().to_string();
                if !v.is_empty() && !is_hex_color(&v) {
                    return Err("高亮色必须是 #RRGGBB 格式".to_string());
                }
                config.general.accent_color = v;
            }
            "custom_instructions" => {
                // 前端展示字段，后端暂不持久化
            }
            "extended_thinking_enabled" => {
                config.agent.extended_thinking.enabled =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                // v1.0.597：**不再**在这里写入 `budget_tokens`。
                // `AgentLoop::effective_thinking_level` 用 `budget_tokens.is_some()`
                // 区分「显式定档」与「未定档，按任务难度自动定档」；仅拨动开关
                // 不应顺手把档位钉成固定值，否则自动定档从此失效。
                // 关闭时清空档位与预算，避免残留值在下次开启时被当成显式定档。
                if !config.agent.extended_thinking.enabled {
                    config.agent.extended_thinking.effort_level =
                        sinocode_models::types::EffortLevel::Medium;
                    config.agent.extended_thinking.budget_tokens = None;
                }
                // v1.0.410：同步运行时级别（状态栏控件已移除，保留给其它读取方）
                let synced = if config.agent.extended_thinking.enabled {
                    config.agent.extended_thinking.effort_level.clone()
                } else {
                    sinocode_models::types::EffortLevel::None
                };
                *state.effort_level.write().await = synced;
            }
            "thinking_effort_level" => {
                // v1.0.597：`auto` 清除显式定档，恢复按任务难度自动定档。
                // 档位/预算语义与 CLI `/config set` 共用
                // `ExtendedThinkingConfig::from_level_str`，避免两处漂移。
                use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};
                match ExtendedThinkingConfig::from_level_str(&value)? {
                    None => {
                        // auto：清预算即「未定档」，档位回默认中档
                        config.agent.extended_thinking.enabled = true;
                        config.agent.extended_thinking.budget_tokens = None;
                        config.agent.extended_thinking.effort_level = EffortLevel::Medium;
                    }
                    Some((level, cfg)) => {
                        config.agent.extended_thinking.enabled = cfg.enabled;
                        config.agent.extended_thinking.budget_tokens = cfg.budget_tokens;
                        config.agent.extended_thinking.effort_level = level;
                    }
                }
                *state.effort_level.write().await =
                    config.agent.extended_thinking.effort_level.clone();
            }
            "auto_lint_after_edit" => {
                config.agent.auto_lint_after_edit =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
            }
            "auto_test_after_edit" => {
                config.agent.auto_test_after_edit =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
            }
            "auto_commit_after_task" => {
                config.agent.auto_commit_after_task =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
            }
            "auto_fix_after_edit" => {
                config.agent.auto_fix_after_edit =
                    value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
            }
            "base_url" => {
                // 查找或创建 default_provider 对应的 ProviderEntry，写入 base_url
                // 这样 create_router 会走 providers 列表路径，正确应用自定义端点
                let provider_name = config.general.default_provider.clone();
                let provider_type = match provider_name.as_str() {
                    "custom_openai" => "openai".to_string(),
                    "custom_anthropic" => "anthropic".to_string(),
                    "lmstudio" => "openai".to_string(),
                    other => other.to_string(),
                };
                let entry = config
                    .general
                    .providers
                    .iter_mut()
                    .find(|p| p.name == provider_name);
                if let Some(entry) = entry {
                    entry.base_url = if value.is_empty() { None } else { Some(value) };
                } else {
                    // 避免把 __sinocode_auto__ 内部标记当作真实模型写入提供商条目
                    let model = if config.general.default_model == AUTO_MODEL_SELECT {
                        String::new()
                    } else {
                        config.general.default_model.clone()
                    };
                    config.general.providers.push(ProviderEntry {
                        name: provider_name,
                        provider_type,
                        api: None,
                        model,
                        available_models: Vec::new(),
                        api_key_env: None,
                        api_key_envs: Vec::new(),
                        base_url: if value.is_empty() { None } else { Some(value) },
                        secret_key_env: None,
                        send_stream_options: false,
                        cache_ttl: None,
                        cache_routing_key: None,
                        compat: Default::default(),
                        extra_body: None,
                        adapter_profile: None,
                    });
                }
            }
            _ if key.starts_with("api_key.") => {
                let provider_name = key.strip_prefix("api_key.").unwrap();
                let slot = provider_name.to_lowercase();
                // #13：明文 key 写凭证文件（config.toml 不再保留明文）；空值 = 删除
                if value.is_empty() {
                    config.api_keys.remove(&slot);
                    if let Err(e) = sinocode_core::credentials::save_keys(&slot, &[]) {
                        return Err(format!("删除凭证文件中的 {} 失败: {}", slot, e));
                    }
                } else {
                    // 替换**首把**并保留 2..N：这个入口一次只写一把（GUI 的
                    // 「API 密钥管理」每行就是一个提供商的首把密钥）。直接写成
                    // Single 会把已配好的多把池压成一把 —— 用户只是改了密钥，
                    // 却悄悄丢掉了 429 轮换能力。整池编辑走 save_provider。
                    // 现有池优先取凭证文件（优先级最高），没有再回退旧 [api_keys]。
                    let mut pool: Vec<String> = vec![value];
                    let existing = {
                        let from_credentials = sinocode_core::credentials::keys_for(&slot);
                        if from_credentials.is_empty() {
                            config
                                .api_keys
                                .get(&slot)
                                .map(|values| values.keys())
                                .unwrap_or_default()
                        } else {
                            from_credentials
                        }
                    };
                    pool.extend(existing.into_iter().skip(1));
                    if let Err(e) = sinocode_core::credentials::save_keys(&slot, &pool) {
                        return Err(format!("写入凭证文件失败: {}", e));
                    }
                    // 清掉 config.toml 里的旧明文，避免同一把 key 留在两处
                    config.api_keys.remove(&slot);
                }
            }
            "simple_model" => {
                config.general.simple_model = value;
            }
            "complex_model" => {
                config.general.complex_model = value;
            }
            "reasoning_preview_len" => {
                let len: usize = value
                    .parse()
                    .map_err(|e| format!("无效的思考预览字符数: {}", e))?;
                if len > 1000 {
                    return Err("思考预览字符数最大为 1000".to_string());
                }
                config.general.reasoning_preview_len = len;
            }
            "collapse_completed_process" => {
                let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                config.general.collapse_completed_process = v;
            }
            // ── R-v1.0.334: 飞书双向通知配置项 ──
            // 这些 key 自 v1.0.309 飞书功能上线起就在 GeneralConfig 中存在，
            // 但 set_config 的 match 此前遗漏了处理，所有 feishu_* 修改被静默拒绝（前端
            // void invoke() 吞掉 Err，用户看不到错误），导致配置从未真正持久化，
            // ConfigWatcher 热重载也读不到 feishu_enabled=true，WS 长连接永远不会启动。
            // 补上后，前端设置页的飞书配置修改才能真正生效。
            "feishu_enabled" => {
                let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                config.general.feishu_enabled = v;
            }
            "feishu_app_id" => {
                config.general.feishu_app_id = value;
            }
            "feishu_app_secret" => {
                config.general.feishu_app_secret = value;
            }
            "feishu_target_open_id" => {
                config.general.feishu_target_open_id = value;
            }
            "feishu_timeout_minutes" => {
                let n: u64 = value.parse().map_err(|e| format!("无效的分钟数: {}", e))?;
                let clamped = n.clamp(5, 1440);
                config.general.feishu_timeout_minutes = clamped;
            }
            // ── QQ 官方机器人配置项 ──
            // 与 feishu_* 同因：这些 key 自 QQ 渠道上线（a3844a89）起就在
            // GeneralConfig 中存在，但 set_config 的 match 遗漏了处理，前端
            // void invoke() 吞掉 Err，QQ 配置永不持久化，ConfigWatcher 热重载
            // 读不到 qq_enabled=true，QQ 桥永远无法通过 UI 启用。补上分支后
            // 前端设置页的 QQ 配置修改才能真正生效并触发热重载。
            "qq_enabled" | "qq_app_id" | "qq_app_secret" => {
                apply_qq_config_field(&mut config.general, key.as_str(), &value)?;
            }
            // ── 消息渠道（Webhook 机器人）──
            "dingtalk_enabled" | "wecom_enabled" | "clawbot_enabled" => {
                let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                match key.as_str() {
                    "dingtalk_enabled" => config.general.dingtalk_enabled = v,
                    "wecom_enabled" => config.general.wecom_enabled = v,
                    _ => config.general.clawbot_enabled = v,
                }
            }
            "dingtalk_webhook" => {
                validate_webhook_url(&value)?;
                config.general.dingtalk_webhook = value;
            }
            "wecom_webhook" => {
                validate_webhook_url(&value)?;
                config.general.wecom_webhook = value;
            }
            "clawbot_webhook" => {
                validate_webhook_url(&value)?;
                config.general.clawbot_webhook = value;
            }
            "dingtalk_client_id" => config.general.dingtalk_client_id = value,
            "dingtalk_client_secret" => config.general.dingtalk_client_secret = value,
            "wecom_bot_id" => config.general.wecom_bot_id = value,
            "wecom_bot_secret" => config.general.wecom_bot_secret = value,
            "clawbot_credentials" => config.general.clawbot_credentials = value,
            // ── [image_model] / [video_model] 任务型模型槽位 ──
            "image_model" | "video_model" => {
                let media: sinocode_core::media::MediaModelConfig = serde_json::from_str(&value)
                    .map_err(|e| format!("无效的 {} 配置: {}", key, e))?;
                if !media.base_url.trim().is_empty() {
                    validate_webhook_url(&media.base_url)?;
                }
                if key == "image_model" {
                    config.image_model = media;
                } else {
                    config.video_model = media;
                }
            }
            // ── [memory] 持久记忆配置 ──
            "memory.auto_capture" => {
                let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                config.memory.auto_capture = v;
            }
            "memory.recall_budget_chars" => {
                let n: usize = value
                    .parse()
                    .map_err(|e| format!("无效的字符预算: {}", e))?;
                config.memory.recall_budget_chars = n.clamp(100, 20_000);
            }
            // ── GUI 快捷键 ──
            "gui_hotkeys" => {
                // 存 JSON 字符串（Record<action, chord>），空串表示恢复默认。
                if !value.is_empty() {
                    let _parsed: serde_json::Value = serde_json::from_str(&value)
                        .map_err(|e| format!("无效的 gui_hotkeys JSON: {}", e))?;
                }
                config.general.gui_hotkeys = value;
            }
            "send_enter_mode" => match value.as_str() {
                "enter" | "ctrl_enter" => config.general.send_enter_mode = value,
                _ => {
                    return Err("无效的 send_enter_mode（须为 enter 或 ctrl_enter）".to_string());
                }
            },
            _ => {
                return Err(format!("未知的配置项: {}", key));
            }
        }
        config
    };
    state.commit_config(&before, committed).await?;

    // 模型相关配置变更后，无需重启即可重建路由器使新配置生效
    let needs_router_rebuild = matches!(
        key.as_str(),
        "default_model"
            | "default_provider"
            | "base_url"
            | "context_window"
            | "inference_timeout_secs"
            | "simple_model"
            | "complex_model"
    ) || key.starts_with("api_key.");
    if needs_router_rebuild {
        state.rebuild_router().await;
    }

    // 媒体槽位保存后立即重注册工具：文件 watcher 是异步的，若用户在保存后
    // 马上发起对话，spawn_image / spawn_video 仍会拿着旧配置（旧端点/旧密钥）。
    if matches!(key.as_str(), "image_model" | "video_model") {
        let config = state.config.read().await.clone();
        let media_config = sinocode_core::media_tools::MediaToolConfig::from_config(&config);
        let root = state.project_root.read().await.clone();
        let working_dir = if root.is_empty() || root == "." || root == "./" {
            std::env::current_dir().unwrap_or_default()
        } else {
            std::path::PathBuf::from(root)
        };
        if let Err(e) = sinocode_core::media_tools::refresh_media_tools(
            state.executor.registry(),
            media_config,
            working_dir,
        ) {
            return Err(format!("媒体工具重注册失败：{}", e));
        }
    }

    Ok(())
}

/// 保存「让AI自行选择」的顺序模型列表与兜底模型
///
/// 一次写入两个字段（列表 + 兜底），保证顺序链与兜底不会出现一半新一半旧的
/// 中间状态；保存成功后立即重建路由器，使下次聊天即生效。
#[tauri::command]
pub(crate) async fn set_auto_select_models(
    state: tauri::State<'_, Arc<AppState>>,
    models: Vec<String>,
    fallback_model: String,
) -> Result<(), String> {
    state
        .mutate_config(|config| {
            let mut cleaned: Vec<String> = Vec::new();
            for model in models.iter().map(|m| m.trim()) {
                if model.is_empty() || model == sinocode_models::router::AUTO_MODEL_SELECT {
                    continue;
                }
                if cleaned.iter().any(|m| m == model) {
                    continue;
                }
                cleaned.push(model.to_string());
            }
            config.general.auto_select_models = cleaned;

            let fallback = fallback_model.trim().to_string();
            config.general.auto_fallback_model =
                if fallback == sinocode_models::router::AUTO_MODEL_SELECT {
                    String::new()
                } else {
                    fallback
                };
            Ok(())
        })
        .await?;

    state.rebuild_router().await;
    Ok(())
}

/// v1.0.371: 跨窗口打开历史项目 — 三分支决策：
/// 1) 本窗口已打开 → 返回 SAME_PROCESS，前端 toast "本项目已经在当前窗口打开"
/// 2) 其他窗口已打开 → SetForegroundWindow 拉到前台，返回 FOCUSED
/// 3) 没任何窗口打开 → spawn 新进程 --project-root PATH
///    Windows verbatim 前缀剥离：`\\?\C:\…` → `C:\…`；UNC 形式 `\\?\UNC\…`
///    必须还原成 `\\…`，直接剥 `\\?\` 会得到畸形的 `\UNC\…`（落盘/传参会失败）。
///    纯函数便于回归测试（非 Windows 路径原样透传）。
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
    }
}

#[tauri::command]
pub(crate) async fn launch_new_window(
    _state: tauri::State<'_, Arc<AppState>>,
    project_path: String,
) -> Result<String, String> {
    let canonical = tokio::fs::canonicalize(&project_path)
        .await
        .map_err(|e| format!("无法解析路径 {}: {}", project_path, e))?;
    if !canonical.is_dir() {
        return Err(format!("路径不是目录: {}", canonical.display()));
    }
    let canonical_str = strip_verbatim_prefix(&canonical.to_string_lossy());

    // 跨进程查找：是否已有窗口打开该项目
    match crate::window_registry::find_window_with_project(&canonical_str) {
        (true, Some(_)) => {
            // 分支 1：本进程（本窗口）已打开 → 前端 toast 提示，不 reload 不开新窗口
            tracing::info!("launch_new_window: 本窗口已打开项目 {}", canonical_str);
            return Ok("SAME_PROCESS".to_string());
        }
        (false, Some(entry)) => {
            // 分支 2：其他进程（其他窗口）已打开 → SetForegroundWindow 拉到前台
            tracing::info!(
                "launch_new_window: 其他窗口已打开项目 {} (hwnd={}, pid={})，拉到前台",
                canonical_str,
                entry.hwnd,
                entry.pid
            );
            crate::window_registry::focus_window(entry.hwnd);
            return Ok("FOCUSED".to_string());
        }
        (_, None) => {
            // 分支 3：没有任何窗口打开 → 继续 spawn 新进程
        }
    }

    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;
    let path_str = canonical_str;

    // G5: 进程创建是同步阻塞调用，移入 spawn_blocking（exe/path_str 先 clone 成 owned）
    let spawn_exe = exe.clone();
    let spawn_path = path_str.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let mut cmd = std::process::Command::new(&spawn_exe);
            cmd.arg("--project-root").arg(&spawn_path);
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
            const DETACHED_PROCESS: u32 = 0x00000008;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
            cmd.spawn().map_err(|e| format!("启动新进程失败: {}", e))?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::process::Command::new(&spawn_exe)
                .arg("--project-root")
                .arg(&spawn_path)
                .spawn()
                .map_err(|e| format!("启动新进程失败: {}", e))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("启动新进程任务失败: {}", e))??;

    tracing::info!("launch_new_window: 已启动新进程加载 {}", path_str);
    Ok("LAUNCHED".to_string())
}

/// v1.0.370: 前端 mount 后主动查询启动时是否有 --project-root 参数（兜底）。
/// setup emit 和 React useEffect 存在 race condition，这个 command 确保即使事件丢了也能加载。
#[tauri::command]
pub(crate) async fn get_pending_project_root(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    let mut pending = state.cli_pending_project_root.write().await;
    let val = pending.clone();
    // 读后清空，防止下次轮询重复触发
    *pending = None;
    Ok(val)
}

#[cfg(test)]
mod channel_config_tests {
    use super::*;

    /// 接线回归：QQ 三项配置经 apply_qq_config_field 写入 GeneralConfig。
    /// 这是「前端设置页能真正启用 QQ 渠道」的关键链路：set_config 的 qq_* 分支
    /// 调用本函数，缺任一分支前端 invoke 的 Err 被 void 吞掉，QQ 永不持久化。
    #[test]
    fn qq_config_fields_are_persisted() {
        let mut general = GeneralConfig::default();
        apply_qq_config_field(&mut general, "qq_enabled", "true").unwrap();
        assert!(general.qq_enabled);
        apply_qq_config_field(&mut general, "qq_app_id", "app-123").unwrap();
        assert_eq!(general.qq_app_id, "app-123");
        apply_qq_config_field(&mut general, "qq_app_secret", "sec-456").unwrap();
        assert_eq!(general.qq_app_secret, "sec-456");
        // 关闭与非法布尔值
        apply_qq_config_field(&mut general, "qq_enabled", "false").unwrap();
        assert!(!general.qq_enabled);
        assert!(apply_qq_config_field(&mut general, "qq_enabled", "not-bool").is_err());
        // 非 QQ key 不受影响
        assert!(apply_qq_config_field(&mut general, "other_key", "x").is_ok());
    }

    /// 回归：`http://127.0.0.1` 前缀不能成为绕过校验的跳板。
    ///
    /// 旧实现按 `:` 取 host 就放行，`http://127.0.0.1:80@evil.com` 的 authority
    /// 以 `127.0.0.1` 开头，会被判为本机，明文 webhook / 媒体请求实际发往
    /// evil.com。CLI 侧 validate_media_base_url 已按 authority 精确校验修复，
    /// GUI 侧必须同口径，否则设置页仍可写入外部明文端点。
    #[test]
    fn webhook_url_rejects_localhost_prefix_bypass() {
        assert!(validate_webhook_url("https://api.example.com/hook").is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:8080/hook").is_ok());
        // 前缀绕过
        assert!(validate_webhook_url("http://127.0.0.1.evil.com/hook").is_err());
        // userinfo 绕过：真实主机是 @ 之后的 evil.com
        assert!(validate_webhook_url("http://127.0.0.1:80@evil.com/hook").is_err());
        assert!(validate_webhook_url("http://user@127.0.0.1/hook").is_err());
        assert!(validate_webhook_url("http://127.0.0.1@evil.com/v1").is_err());
        // 非法端口不能当本机放行
        assert!(validate_webhook_url("http://127.0.0.1:abc/hook").is_err());
        assert!(validate_webhook_url("http://127.0.0.1:/hook").is_err());
        assert!(validate_webhook_url("http://example.com/hook").is_err());
        assert!(validate_webhook_url("ftp://api.example.com").is_err());
    }

    /// 回归：`\\?\UNC\…` verbatim 路径必须还原成 `\\…`，不能剥成畸形的 `\UNC\…`。
    ///
    /// 旧实现统一剥 `\\?\` 前缀：canonicalize 对 UNC 路径返回 `\\?\UNC\server\share`，
    /// 剥完变成 `\UNC\server\share` —— 落盘/传参/跨窗口查找全错。
    #[test]
    fn strip_verbatim_prefix_restores_unc() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\proj"), r"C:\proj");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share"),
            r"\\server\share"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\sub"),
            r"\\server\share\sub"
        );
        // 非 verbatim 路径原样透传（含 Linux 路径）
        assert_eq!(strip_verbatim_prefix(r"D:\plain"), r"D:\plain");
        assert_eq!(strip_verbatim_prefix("/home/user/proj"), "/home/user/proj");
    }

    /// 回归（2026-12-19-r2）：set_config 的 project_root 分支必须走
    /// `strip_verbatim_prefix`，不能裸剥 `\\?\`——UNC canonicalize 返回
    /// `\\?\UNC\server\share`，裸剥会得到畸形的 `\UNC\server\share`。
    #[test]
    fn set_config_project_root_uses_strip_verbatim_prefix() {
        let src = include_str!("config.rs");
        let start = src
            .find("\"project_root\" =>")
            .expect("set_config 必须处理 project_root");
        let branch = &src[start..start + 1200];
        assert!(
            branch.contains("strip_verbatim_prefix"),
            "project_root 分支必须走 strip_verbatim_prefix"
        );
        assert!(
            !branch.contains(r#"strip_prefix(r"\\?\")"#),
            "project_root 分支不得裸剥 \\\\?\\ 前缀"
        );
    }
}
