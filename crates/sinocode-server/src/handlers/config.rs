// =============================================================================
// SinoCode Server - 配置管理 Handler
// =============================================================================
// 处理配置的获取、更新和初始化操作。
// =============================================================================

use crate::error::ApiError;
use crate::handlers::models::{is_valid_model_name, validate_model_exists};
use crate::protocol::NegotiatedJson;
use crate::state::AppState;
use crate::types::UpdateConfigRequest;
use axum::extract::State;
use axum::Json;

/// 获取当前配置
///
/// GET /api/config
pub async fn get_config(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.config.read().await;

    // 返回配置时隐藏 API Key 的值
    let mut config_value =
        serde_json::to_value(&*config).map_err(|e| ApiError::config_load_failed(e.to_string()))?;

    drop(config);

    // 掩码 api_keys 中的值
    //
    // 一个提供商的值可能是字符串（一把 key）或数组（多把 key 池），两种都要盖住 ——
    // 只处理 as_str 会让数组形态的 key 明文出现在 GET /api/config 的响应里。
    if let Some(api_keys) = config_value
        .get_mut("api_keys")
        .and_then(|v| v.as_object_mut())
    {
        for (_key, value) in api_keys.iter_mut() {
            match value {
                serde_json::Value::String(secret) => *secret = mask_secret(secret),
                serde_json::Value::Array(list) => {
                    for item in list.iter_mut() {
                        if let serde_json::Value::String(secret) = item {
                            *secret = mask_secret(secret);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(Json(config_value))
}

/// 掩码敏感字符串
///
/// 统一返回固定掩码，避免泄露长度、前缀或后缀信息。
fn mask_secret(_s: &str) -> String {
    "***".to_string()
}

/// 更新配置
///
/// PUT /api/config
pub async fn update_config(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<UpdateConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // R7.3k: 将 canonicalize 和 save 移到锁外执行，避免写锁持有期间
    // 执行 async/sync IO 阻塞所有读请求

    // 1. 在锁外校验 project_root（async IO）和默认模型/提供商（与 switch_model 同口径）
    let canonical_root: Option<String> = if let Some(root) = req.project_root.as_ref() {
        let root_path = std::path::Path::new(root);
        if !root_path.is_absolute() {
            return Err(ApiError::bad_request("project_root 必须为绝对路径"));
        }
        let canonical = tokio::fs::canonicalize(root_path)
            .await
            .map_err(|e| ApiError::bad_request(format!("project_root 无法解析: {}", e)))?;
        if !canonical.is_dir() {
            return Err(ApiError::bad_request("project_root 必须是目录"));
        }
        Some(canonical.to_string_lossy().to_string())
    } else {
        None
    };
    // F12：与 switch_model 同口径校验默认模型（静态列表 ∪ 动态目录）和提供商。
    // 在获取 config 写锁前完成，避免无效默认模型写入后 /chat 全部被拒。
    validate_default_model(&state, &req).await?;

    // 2. 取写锁应用变更，克隆供锁外保存；此时不写内存权威值。
    //    save 失败时内存不能领先磁盘（否则返回 500 但路由/执行器已用新值）。
    let config_to_save = {
        let config = state.config.read().await;
        let mut updated = config.clone();
        apply_update(&mut updated, &req, canonical_root)?;
        updated
    };

    // 3. 锁外执行 save（同步 IO，不阻塞读请求）；失败即返回，内存配置保持旧值
    config_to_save
        .save()
        .map_err(|e| ApiError::config_save_failed(e.to_string()))?;

    // 3.5 落盘成功后才写回内存（内存与磁盘一致）
    *state.config.write().await = config_to_save.clone();

    // 4. 立即把新配置应用到派生组件（router / sandbox_guard / executor working_dir /
    //    permission_rules / plugin_runtime）。
    //    审计 3.8：ConfigWatcher 只在启动时已存在配置文件时启用（config_watch_paths
    //    过滤 p.exists()），启动时没有用户配置文件的部署里 save() 不会触发任何监听，
    //    只改内存 config 会让 project_root / network_enabled / strict_mode /
    //    default_model 等字段对派生组件不生效。这里直接同步重建，监听器若也在跑
    //    会因内容相同被去重，不会重复重建。
    crate::apply_hot_reload_config(&state, &config_to_save, ".").await;

    tracing::info!("配置已更新");

    Ok(Json(serde_json::json!({
        "success": true,
        "message": "配置已更新"
    })))
}

/// 校验并应用配置变更。
///
/// 契约：返回 `Err` 时不得留下任何已应用的字段（调用方只在成功后写回 state）。
fn apply_update(
    config: &mut sinocode_core::SinoCodeConfig,
    req: &UpdateConfigRequest,
    canonical_root: Option<String>,
) -> Result<(), ApiError> {
    // 先完成全部校验：任何一项失败都不得留下已应用的字段。
    // R17-BUG-005: context_window 下限防止 0 值触发 TokenBudget 除零 panic。
    if let Some(window) = req.context_window {
        if window < 1000 {
            return Err(ApiError::bad_request(
                "context_window 最小为 1000，防止 TokenBudget 计算异常",
            ));
        }
    }

    if let Some(provider) = &req.default_provider {
        config.general.default_provider = provider.clone();
    }
    if let Some(model) = &req.default_model {
        config.general.default_model = model.clone();
    }
    if let Some(window) = req.context_window {
        config.general.context_window = window;
    }
    if let Some(canonical) = canonical_root {
        config.general.project_root = Some(canonical);
    }
    if let Some(enabled) = req.network_enabled {
        config.sandbox.network_enabled = enabled;
    }
    if let Some(strict) = req.strict_mode {
        config.sandbox.strict_mode = strict;
    }
    Ok(())
}

/// 校验 `PUT /api/config` 中待写入的默认提供商/默认模型（与 [crate::handlers::models::switch_model] 同口径）。
///
/// 二者均为 None/缺省时放行；否则校验模型名合法性、模型在路由器的已知集合内，
/// 以及提供商已注册且支持该模型。
async fn validate_default_model(
    state: &AppState,
    req: &UpdateConfigRequest,
) -> Result<(), ApiError> {
    // 只改提供商（default_model 缺省）时，生效后的默认模型仍是当前配置里的那个，
    // 必须按目标提供商校验；旧实现只查提供商已注册就放行，PUT 成功但默认模型
    // 对新提供商不合法，下一次 /chat 全部被拒（与 switch_model 同口径）。
    let carried_model = if req.default_model.is_none() && req.default_provider.is_some() {
        state.config.read().await.general.default_model.clone()
    } else {
        String::new()
    };
    let model = match &req.default_model {
        Some(model) => model.as_str(),
        None => {
            if carried_model.trim().is_empty() {
                // 尚无默认模型：仅校验提供商注册即可
                if let Some(provider) = &req.default_provider {
                    let router = state.router.read().await;
                    if router.get_provider(provider).is_none() {
                        return Err(ApiError::invalid_provider(format!(
                            "提供商 '{}' 未注册",
                            provider
                        )));
                    }
                }
                return Ok(());
            }
            carried_model.as_str()
        }
    };

    if model.trim().is_empty() {
        return Err(ApiError::invalid_model("模型名称不能为空"));
    }
    if !is_valid_model_name(model) {
        return Err(ApiError::invalid_model("模型名称包含非法字符"));
    }

    // 待生效的提供商：显式指定优先，否则取当前配置中的默认提供商。
    // 先读 config 并立即释放，再取 router 锁：chat.rs 是 config → router，
    // 这里反着拿（router → config）会构成 ABBA 死锁。
    let current_provider = state.config.read().await.general.default_provider.clone();
    let router = state.router.read().await;
    validate_model_exists(&router, model)?;
    let effective_provider = match &req.default_provider {
        Some(provider) => Some(provider.as_str()),
        None => Some(current_provider.as_str()),
    };
    if let Some(provider) = effective_provider {
        if router.get_provider(provider).is_none() {
            return Err(ApiError::invalid_provider(format!(
                "提供商 '{}' 未注册",
                provider
            )));
        }
        if !router.is_model_known_for(provider, model) {
            return Err(ApiError::invalid_model(format!(
                "提供商 '{}' 不支持模型 '{}'",
                provider, model
            )));
        }
    }
    Ok(())
}

/// 初始化配置
///
/// POST /api/config/init
pub async fn init_config(State(_): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    // R13-DEEP-010: 移除不必要的读锁。
    // SinoCodeConfig::init() 是静态方法，不读取 state.config 内容，
    // 持有读锁会在同步文件 I/O 期间阻塞所有 config 写请求（如 update_config、
    // switch_model）和读请求，无任何保护作用。
    match sinocode_core::config::SinoCodeConfig::init() {
        Ok(path) => {
            tracing::info!("配置文件已初始化: {:?}", path);
            Ok(Json(serde_json::json!({
                "success": true,
                "message": format!("配置文件已创建: {:?}", path)
            })))
        }
        Err(_) => {
            // 配置文件已存在
            Err(ApiError::config_already_exists())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn sample_request(context_window: Option<usize>) -> UpdateConfigRequest {
        UpdateConfigRequest {
            default_provider: Some("probe-provider".to_string()),
            default_model: Some("probe-model".to_string()),
            context_window,
            project_root: None,
            network_enabled: Some(true),
            strict_mode: Some(true),
        }
    }

    /// 校验失败必须整体不生效。
    ///
    /// 曾经的问题：`context_window < 1000` 的检查夹在赋值中间，返回 400 时前面的
    /// `default_provider` / `default_model` 已写进内存，导致“请求失败但配置变了”。
    #[test]
    fn invalid_context_window_leaves_config_untouched() {
        let mut config = sinocode_core::SinoCodeConfig::default();
        let before = config.clone();

        let result = apply_update(&mut config, &sample_request(Some(10)), None);

        assert!(result.is_err(), "超小 context_window 应被拒绝");
        assert_eq!(
            config.general.default_provider,
            before.general.default_provider
        );
        assert_eq!(config.general.default_model, before.general.default_model);
        assert_eq!(config.general.context_window, before.general.context_window);
        assert_eq!(
            config.sandbox.network_enabled,
            before.sandbox.network_enabled
        );
        assert_eq!(config.sandbox.strict_mode, before.sandbox.strict_mode);
    }

    /// 合法请求正常应用全部字段
    #[test]
    fn valid_update_is_applied() {
        let mut config = sinocode_core::SinoCodeConfig::default();

        apply_update(&mut config, &sample_request(Some(8000)), None).unwrap();

        assert_eq!(config.general.default_provider, "probe-provider");
        assert_eq!(config.general.default_model, "probe-model");
        assert_eq!(config.general.context_window, 8000);
        assert!(config.sandbox.network_enabled);
        assert!(config.sandbox.strict_mode);
    }

    /// 回归（F12）：PUT /api/config 写入未知默认模型/未注册提供商时必须被拒，
    /// 与 switch_model 同口径；未指定默认模型/提供商时放行。
    #[tokio::test]
    async fn update_config_rejects_unknown_default_model_and_provider() {
        use sinocode_models::provider::{OpenAiProvider, ProviderConfig};

        let mut provider_cfg = ProviderConfig::openai("test-key");
        provider_cfg.available_models = vec!["known-model".to_string()];
        provider_cfg.default_model = "known-model".to_string();
        let provider = Arc::new(OpenAiProvider::new(provider_cfg).expect("OpenAiProvider 构造"));
        let mut router = sinocode_models::router::ModelRouter::new();
        router.add_provider("openai", provider, None);

        let state = AppState {
            config: Arc::new(tokio::sync::RwLock::new(
                sinocode_core::SinoCodeConfig::default(),
            )),
            session_store: Arc::new(sinocode_core::SessionStore::default_path().unwrap()),
            router: Arc::new(tokio::sync::RwLock::new(router)),
            executor: Arc::new(tokio::sync::RwLock::new(Arc::new(
                sinocode_tools::executor::ToolExecutor::new(
                    Arc::new(sinocode_tools::registry::ToolRegistry::default()),
                    sinocode_tools::types::ToolContext {
                        working_dir: ".".to_string(),
                        plan_mode: Arc::new(std::sync::RwLock::new(false)),
                        skip_approval: false,
                        permission_mode: Arc::new(std::sync::RwLock::new(
                            "recommended".to_string(),
                        )),
                        timeout_ms: 30_000,
                        max_file_read_size: 10 * 1024 * 1024,
                        command_timeout_secs: 120,
                        command_idle_timeout_secs: Arc::new(std::sync::RwLock::new(28_800)),
                        default_shell: Arc::new(std::sync::RwLock::new(
                            sinocode_tools::types::ShellKind::default(),
                        )),
                        os_sandbox_config: None,
                        checkpoint_callback: Arc::new(std::sync::RwLock::new(None)),
                        session_history_searcher: None,
                        skill_loader: None,
                        output_callback: Arc::new(std::sync::RwLock::new(None)),
                        allowed_commands: None,
                        allowed_commands_override: Arc::new(std::sync::RwLock::new(None)),
                        session_allowed_commands: Arc::new(std::sync::RwLock::new(
                            std::collections::HashSet::new(),
                        )),
                        tool_timeouts: Default::default(),
                        permission_rules: Default::default(),
                        protected_files: Default::default(),
                        runtime_overrides: Default::default(),
                        path_allowlist: Default::default(),
                        auto_approve_low_risk: Default::default(),
                        current_tool_name: Default::default(),
                        tool_exec_inflight: Default::default(),
                        cancellation_token: tokio_util::sync::CancellationToken::new(),
                        stdin_request_tx: None,
                        file_fingerprints: Default::default(),
                        lsp: Default::default(),
                    },
                ),
            ))),
            plugin_runtime: Arc::new(tokio::sync::RwLock::new(
                sinocode_plugins::runtime::PluginRuntime::empty(std::path::PathBuf::from(".")),
            )),
            sandbox_guard: Arc::new(tokio::sync::RwLock::new(
                sinocode_sandbox::guard::SandboxGuard::new(
                    sinocode_sandbox::config::SandboxConfig::default(),
                ),
            )),
            server_api_key: None,
            running_tasks: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            task_generations: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            session_event_txs: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            session_save_locks: Arc::new(
                tokio::sync::RwLock::new(std::collections::HashMap::new()),
            ),
            event_router: Arc::new(crate::session_router::SessionEventRouter::new()),
        };

        let mut unknown_model = sample_request(None);
        unknown_model.default_provider = Some("openai".to_string());
        unknown_model.default_model = Some("nonexistent-model".to_string());
        assert_eq!(
            validate_default_model(&state, &unknown_model)
                .await
                .unwrap_err()
                .code,
            "INVALID_MODEL"
        );

        let mut unknown_provider = sample_request(None);
        unknown_provider.default_provider = Some("missing-provider".to_string());
        unknown_provider.default_model = Some("known-model".to_string());
        assert_eq!(
            validate_default_model(&state, &unknown_provider)
                .await
                .unwrap_err()
                .code,
            "INVALID_PROVIDER"
        );

        let mut mismatch = sample_request(None);
        mismatch.default_provider = Some("openai".to_string());
        mismatch.default_model = Some("other-provider-model".to_string());
        // 其它提供商独有的模型对当前默认提供商同样应被拒
        assert_eq!(
            validate_default_model(&state, &mismatch)
                .await
                .unwrap_err()
                .code,
            "INVALID_MODEL"
        );

        let mut valid = sample_request(None);
        valid.default_provider = Some("openai".to_string());
        valid.default_model = Some("known-model".to_string());
        assert!(validate_default_model(&state, &valid).await.is_ok());

        let mut omitted = sample_request(Some(8000));
        omitted.default_provider = None;
        omitted.default_model = None;
        assert!(validate_default_model(&state, &omitted).await.is_ok());
    }
}
