// =============================================================================
// SinoCode CLI - Provider/Executor 工厂
// =============================================================================
// 封装模型提供商与工具执行器的构建逻辑，供主入口和 subagent-worker 共用。
// =============================================================================

use std::path::Path;
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::Result;
use tokio::sync::RwLock;

use sinocode_core::config::SinoCodeConfig;
use sinocode_models::provider::ModelProvider;
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::{CustomToolConfig, ToolContext};

use crate::load_permission_rules_with_settings;

/// 构建结果：包含默认提供商和工具执行器。
pub struct BuiltRuntime {
    pub provider: Arc<dyn ModelProvider>,
    pub executor: Arc<ToolExecutor>,
}

/// 从配置构建默认 provider + executor。
///
/// 复用主入口的初始化逻辑，确保 subagent-worker 与主程序行为一致。
pub async fn build_provider_and_executor(
    config: &SinoCodeConfig,
    project_dir: &str,
    plan_mode: bool,
    default_model_hint: &str,
    oss: bool,
) -> Result<BuiltRuntime> {
    let router = config
        .create_router(default_model_hint, oss)
        .map_err(|e| anyhow::anyhow!("创建模型路由器失败: {}", e))?;

    let default_provider_name = router
        .default_provider_name()
        .ok_or_else(|| anyhow::anyhow!("没有可用的模型提供商"))?;

    let provider = router
        .get_provider(default_provider_name)
        .ok_or_else(|| anyhow::anyhow!("默认提供商 '{}' 不可用", default_provider_name))?
        .clone();

    let plugin_root = std::path::PathBuf::from(project_dir);
    let workspace_trusted = sinocode_core::is_workspace_trusted(&plugin_root);
    let plugin_runtime = PluginRuntime::new(plugin_root.clone(), workspace_trusted)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
            PluginRuntime::empty(plugin_root)
        });
    let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));

    // 在 async 上下文中经 read().await 取出扩展工具，避免在运行时内 blocking_read() panic
    let extension_tools = plugin_runtime.read().await.extension_tools();
    let media_tool_config = sinocode_core::media_tools::MediaToolConfig::from_config(config);
    let executor = create_executor(
        plan_mode,
        project_dir,
        &config.custom_tools,
        plugin_runtime.clone(),
        extension_tools,
        config.agent.strict_tool_param_validation,
        &config.agent.default_shell,
        Some(&media_tool_config),
        &config.lsp,
    );

    // 与主入口一致：一等扩展（SDK / WASM）工具接线
    let _ = plugin_runtime
        .read()
        .await
        .register_sdk_extension_tools(executor.registry());

    Ok(BuiltRuntime { provider, executor })
}

/// 创建工具执行器（与主入口逻辑一致，便于复用）。
#[allow(clippy::too_many_arguments)] // 与 headless 工厂同参数面：模式、工作目录、插件、校验、shell、媒体缺一不可
fn create_executor(
    plan_mode: bool,
    project_dir: &str,
    custom_tools: &[CustomToolConfig],
    plugin_runtime: Arc<RwLock<PluginRuntime>>,
    extension_tools: Vec<CustomToolConfig>,
    strict_param_validation: bool,
    default_shell: &str,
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

    // v1.0.440：与主入口一致，接线会话历史检索器（list_sessions /
    // read_session_history 现已改为延迟工具，不占每轮上下文，故可无条件接线）
    let session_store = Arc::new(
        sinocode_core::session_store::SessionStore::default_path().unwrap_or_else(|e| {
            tracing::warn!("默认会话存储初始化失败，降级到系统临时目录: {}", e);
            let fallback_dir = std::env::temp_dir().join("sinocode_sessions_fallback");
            sinocode_core::session_store::SessionStore::new(fallback_dir)
        }),
    );

    // 注册配置文件中的自定义工具 + 运行时宿主扩展工具（差距 F）
    // 注：ext_tools 由调用方在 async 上下文中经 read().await 取出后传入。
    let mut all_tools = custom_tools.to_vec();
    let ext_count = extension_tools.len();
    all_tools.extend(extension_tools);
    if !all_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&all_tools) {
            tracing::warn!("注册自定义工具失败: {}", e);
        }
    }
    if ext_count > 0 {
        tracing::info!("已注册 {} 个宿主扩展自定义工具", ext_count);
    }

    let context = ToolContext {
        working_dir: project_dir.to_string(),
        plan_mode: Arc::new(StdRwLock::new(plan_mode)),
        skip_approval: true,
        permission_mode: Arc::new(StdRwLock::new("recommended".to_string())),
        // 与硬编码的 recommended 同口径：阈值开关取默认值
        auto_approve_low_risk: Arc::new(StdRwLock::new(true)),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        command_idle_timeout_secs: Arc::new(StdRwLock::new(28_800)),
        default_shell: Arc::new(StdRwLock::new(
            sinocode_tools::types::ShellKind::from_config(default_shell),
        )),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(StdRwLock::new(None)),
        session_history_searcher: Some(Arc::new(
            sinocode_core::session_store::SessionStoreSearcher::new(session_store),
        )),
        skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime))),
        output_callback: Arc::new(StdRwLock::new(None)),
        allowed_commands: None,
        allowed_commands_override: Arc::new(StdRwLock::new(None)),
        session_allowed_commands: Arc::new(StdRwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: load_permission_rules_with_settings(Path::new(project_dir)),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: lsp_config.clone(),
    };
    Arc::new(ToolExecutor::new_with_policy(
        registry,
        context,
        if strict_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    ))
}

/// 从 `~/.sinocode/config.toml` 加载配置的便捷方法。
pub fn load_config() -> SinoCodeConfig {
    SinoCodeConfig::load()
}
