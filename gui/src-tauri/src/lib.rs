// =============================================================================
// CnCoder GUI - Tauri 库入口
// =============================================================================
// Tauri 2.x 要求将命令定义在 lib.rs 中，main.rs 仅调用 lib::run()
// 本模块负责：
// 1. 定义 Tauri Commands（前端可调用的后端接口）
// 2. 管理应用状态（AppState）
// 3. 连接核心引擎（cncoder-core, cncoder-models, cncoder-tools 等）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

// 核心引擎导入
use cncoder_core::config::CnCoderConfig;
use cncoder_core::session_store::SessionStore;
use cncoder_models::provider::{ModelProvider, OpenAiProvider, ProviderConfig};
use cncoder_models::router::ModelRouter;
use cncoder_models::types::ChatMessage as ModelChatMessage;
use cncoder_models::types::EffortLevel;
use cncoder_sandbox::config::SandboxConfig;
use cncoder_sandbox::guard::SandboxGuard;
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::ToolContext;
use cncoder_plugins::runtime::PluginRuntime;

// =============================================================================
// 应用状态
// =============================================================================

/// 应用全局状态
///
/// 持有所有核心引擎组件的引用，通过 Tauri 的 State 管理共享给 Commands。
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<CnCoderConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器
    pub executor: Arc<ToolExecutor>,
    /// 沙箱守卫
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 插件运行时
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,
}

impl AppState {
    /// 初始化应用状态
    ///
    /// 加载配置、创建各核心组件。如果部分组件初始化失败，
    /// 使用降级方案（空实例）确保应用可以启动。
    pub async fn new() -> Result<Self, String> {
        // 加载配置
        let config = CnCoderConfig::load();
        let working_dir = config
            .general
            .project_root
            .clone()
            .unwrap_or_else(|| ".".to_string());

        // 创建模型路由器
        let mut router = ModelRouter::new();
        // 尝试根据配置添加提供商
        for provider_entry in &config.general.providers {
            match provider_entry.provider_type.as_str() {
                "openai" | "custom" => {
                    let api_key = config.get_api_key(&provider_entry.name);
                    if let Some(key) = api_key {
                        let mut provider_config =
                            ProviderConfig::openai(&key);
                        provider_config.default_model = provider_entry.model.clone();
                        if let Some(ref base_url) = provider_entry.base_url {
                            provider_config.base_url = base_url.clone();
                        }
                        if let Ok(provider) = OpenAiProvider::new(provider_config) {
                            router.add_provider(
                                provider_entry.name.clone(),
                                Arc::new(provider) as Arc<dyn ModelProvider>,
                                None,
                            );
                        }
                    }
                }
                _ => {
                    // 其他提供商类型暂不支持，后续扩展
                }
            }
        }
        // 如果没有配置任何提供商，使用默认配置（无 API Key，仅占位）
        if router.provider_count() == 0 {
            tracing::warn!("未配置任何模型提供商，AI 聊天功能将不可用");
        }

        // 创建工具执行器
        let registry = Arc::new(ToolRegistry::default());
        let tool_context = ToolContext {
            working_dir: working_dir.clone(),
            plan_mode: false,
            skip_approval: false,
            timeout_ms: 30_000,
        };
        let executor = Arc::new(ToolExecutor::new(registry, tool_context));

        // 创建会话存储
        let session_store = SessionStore::default_path()
            .map_err(|e| format!("创建会话存储失败: {}", e))?;

        // 创建沙箱守卫
        let sandbox_config = SandboxConfig::default();
        let sandbox_guard = SandboxGuard::new(sandbox_config);

        // 创建插件运行时
        let project_root = std::path::PathBuf::from(&working_dir);
        let plugin_runtime = PluginRuntime::new(project_root)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
                PluginRuntime::empty(std::path::PathBuf::from(&working_dir))
            });

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            session_store: Arc::new(session_store),
            router: Arc::new(RwLock::new(router)),
            executor,
            sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
            plugin_runtime: Arc::new(RwLock::new(plugin_runtime)),
        })
    }
}

// =============================================================================
// 前端数据结构
// =============================================================================

/// 配置信息（前端格式）
#[derive(Serialize, Deserialize)]
struct AppConfig {
    model: String,
    theme: String,
    language: String,
}

/// 聊天请求（前端格式）
#[derive(Deserialize)]
struct FrontendChatRequest {
    message: String,
    model: Option<String>,
}

/// 聊天响应
#[derive(Serialize)]
struct ChatResponse {
    reply: String,
    model: String,
    tokens_used: u32,
}

/// 文件条目
#[derive(Serialize)]
struct FileEntry {
    name: String,
    path: String,
    is_dir: bool,
    children: Option<Vec<FileEntry>>,
}

/// 工具信息
#[derive(Serialize)]
struct ToolInfo {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

/// 执行工具请求
#[derive(Deserialize)]
struct ExecuteToolRequest {
    tool_name: String,
    arguments: serde_json::Value,
}

/// 执行工具响应
#[derive(Serialize)]
struct ExecuteToolResponse {
    result: serde_json::Value,
    success: bool,
}

/// 会话元数据（前端格式）
#[derive(Serialize)]
struct SessionMetadataFront {
    id: String,
    title: Option<String>,
    created_at: String,
    updated_at: String,
    status: String,
    message_count: usize,
    model: String,
}

/// 插件信息（前端格式）
#[derive(Serialize)]
struct PluginInfo {
    name: String,
    description: String,
    enabled: bool,
}

/// 终端输出事件（PTY 模式预留）
#[derive(Serialize, Clone)]
#[allow(dead_code)]
struct TerminalOutput {
    data: String,
    stream: String, // "stdout" 或 "stderr"
}

/// 仪表盘统计
#[derive(Serialize)]
struct DashboardStats {
    total_sessions: usize,
    total_messages: usize,
    active_plugins: usize,
    available_tools: usize,
}

// =============================================================================
// Tauri Commands - 基础
// =============================================================================

/// 测试命令
#[tauri::command]
fn greet(name: &str) -> String {
    format!("你好, {}! 欢迎使用 CnCoder!", name)
}

// =============================================================================
// Tauri Commands - 配置
// =============================================================================

/// 获取配置 - 使用实际配置
#[tauri::command]
async fn get_config(state: tauri::State<'_, Arc<AppState>>) -> Result<AppConfig, String> {
    let config = state.config.read().await;
    Ok(AppConfig {
        model: config.general.default_model.clone(),
        theme: "dark".to_string(),
        language: "zh-CN".to_string(),
    })
}

// =============================================================================
// Tauri Commands - 聊天
// =============================================================================

/// 发送消息给 AI - 使用实际模型路由
#[tauri::command]
async fn chat(
    state: tauri::State<'_, Arc<AppState>>,
    request: FrontendChatRequest,
) -> Result<ChatResponse, String> {
    let router = state.router.read().await;

    // 检查是否有可用的提供商
    if router.provider_count() == 0 {
        return Ok(ChatResponse {
            reply: "[提示] 未配置任何模型提供商，请在配置文件中添加 API Key。".to_string(),
            model: "none".to_string(),
            tokens_used: 0,
        });
    }

    // 构建请求
    let model = request.model.unwrap_or_else(|| "default".to_string());

    let chat_request = cncoder_models::types::ChatRequest::new(
        &model,
        vec![ModelChatMessage::user(&request.message)],
    );

    // 通过路由器执行推理
    match router.route_and_chat(&request.message, chat_request).await {
        Ok(response) => {
            let reply = response
                .choices
                .first()
                .map(|c| c.message.content.clone())
                .unwrap_or_default();
            Ok(ChatResponse {
                reply,
                model: response.model,
                tokens_used: response.usage.total_tokens,
            })
        }
        Err(e) => {
            // 模型调用失败时返回友好错误，不 panic
            Ok(ChatResponse {
                reply: format!("[模型调用失败] {}", e),
                model,
                tokens_used: 0,
            })
        }
    }
}

/// 内联代码补全
#[tauri::command]
async fn inline_completion(
    state: tauri::State<'_, Arc<AppState>>,
    prompt: String,
) -> Result<String, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let chat_request = cncoder_models::types::ChatRequest::new(
        "default",
        vec![ModelChatMessage::user(&prompt)],
    )
    .with_max_tokens(256)
    .with_temperature(0.2);

    match router.route_and_chat(&prompt, chat_request).await {
        Ok(response) => Ok(response
            .choices
            .first()
            .map(|c| c.message.content.clone())
            .unwrap_or_default()),
        Err(e) => Err(format!("补全失败: {}", e)),
    }
}

// =============================================================================
// Tauri Commands - 文件系统
// =============================================================================

/// 列出文件 - 使用实际文件系统
#[tauri::command]
async fn list_files(path: String) -> Result<Vec<FileEntry>, String> {
    let mut entries = Vec::new();
    let ignore_dirs = [
        ".git", "node_modules", "target", "__pycache__", ".vs", "dist", "build",
    ];

    let mut read_dir = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| format!("读取目录失败: {}", e))?;

    while let Some(entry) = read_dir
        .next_entry()
        .await
        .map_err(|e| e.to_string())?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if ignore_dirs.contains(&name.as_str()) {
            continue;
        }

        let path = entry.path().to_string_lossy().to_string();
        let is_dir = entry
            .file_type()
            .await
            .map(|t| t.is_dir())
            .unwrap_or(false);

        entries.push(FileEntry {
            name,
            path,
            is_dir,
            children: None, // 延迟加载
        });
    }

    // 目录优先，然后按名称排序
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

/// 读取文件
#[tauri::command]
async fn read_file(path: String) -> Result<String, String> {
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("读取文件失败: {}", e))
}

/// 写入文件
#[tauri::command]
async fn write_file(path: String, content: String) -> Result<(), String> {
    // 确保父目录存在
    if let Some(parent) = std::path::Path::new(&path).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目录失败: {}", e))?;
    }
    tokio::fs::write(&path, &content)
        .await
        .map_err(|e| format!("写入文件失败: {}", e))
}

// =============================================================================
// Tauri Commands - 工具
// =============================================================================

/// 列出工具 - 使用实际工具注册表
#[tauri::command]
fn list_tools(state: tauri::State<'_, Arc<AppState>>) -> Vec<ToolInfo> {
    state
        .executor
        .registry()
        .all()
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
        })
        .collect()
}

/// 执行工具 - 使用实际工具执行器
#[tauri::command]
async fn execute_tool(
    state: tauri::State<'_, Arc<AppState>>,
    request: ExecuteToolRequest,
) -> Result<ExecuteToolResponse, String> {
    let result = state
        .executor
        .execute(&request.tool_name, &request.arguments)
        .await
        .map_err(|e| e.to_string())?;

    let content = result.content.unwrap_or_default();
    let result_value = serde_json::from_str::<serde_json::Value>(&content)
        .unwrap_or(serde_json::Value::String(content));

    Ok(ExecuteToolResponse {
        result: result_value,
        success: result.success,
    })
}

// =============================================================================
// Tauri Commands - 会话
// =============================================================================

/// 列出会话 - 使用实际 SessionStore
#[tauri::command]
async fn list_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    Ok(metadata_list
        .iter()
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
        })
        .collect())
}

/// 获取会话详情
#[tauri::command]
async fn get_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<serde_json::Value, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(&data).map_err(|e| format!("序列化会话数据失败: {}", e))
}

/// 删除会话
#[tauri::command]
async fn delete_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    state
        .session_store
        .delete(&id)
        .await
        .map_err(|e| e.to_string())
}

/// 搜索会话
#[tauri::command]
async fn search_sessions(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let query_lower = query.to_lowercase();
    let filtered: Vec<SessionMetadataFront> = metadata_list
        .iter()
        .filter(|m| {
            m.title
                .as_ref()
                .map(|t| t.to_lowercase().contains(&query_lower))
                .unwrap_or(false)
                || m.id.to_lowercase().contains(&query_lower)
        })
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
        })
        .collect();

    Ok(filtered)
}

/// 导出会话
#[tauri::command]
async fn export_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    format: String,
) -> Result<String, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;

    match format.as_str() {
        "markdown" | "md" => Ok(SessionStore::export_markdown(&data)),
        "json" => SessionStore::export_json(&data).map_err(|e| e.to_string()),
        _ => Err(format!("不支持的导出格式: {}", format)),
    }
}

// =============================================================================
// Tauri Commands - 插件
// =============================================================================

/// 列出插件 - 使用实际 PluginRuntime
#[tauri::command]
async fn list_plugins(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<PluginInfo>, String> {
    let runtime = state.plugin_runtime.read().await;

    // 从插件运行时获取 Skill 信息作为插件列表
    let skills_info: Vec<PluginInfo> = runtime
        .list_commands()
        .iter()
        .map(|(name, desc)| PluginInfo {
            name: format!("/{}", name),
            description: desc.to_string(),
            enabled: true,
        })
        .chain(
            runtime
                .list_subagents()
                .iter()
                .map(|(name, desc)| PluginInfo {
                    name: name.to_string(),
                    description: desc.to_string(),
                    enabled: true,
                }),
        )
        .collect();

    Ok(skills_info)
}

/// 切换插件启用状态（占位实现）
#[tauri::command]
async fn toggle_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<(), String> {
    // 插件启用/禁用功能需要后续实现
    tracing::warn!("插件切换功能尚未实现: {} -> {}", name, enabled);
    Err("插件切换功能尚未实现".to_string())
}

/// 安装插件（占位实现）
#[tauri::command]
async fn install_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    source: String,
) -> Result<(), String> {
    let _ = source;
    Err("插件安装功能尚未实现".to_string())
}

/// 卸载插件（占位实现）
#[tauri::command]
async fn uninstall_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let _ = name;
    Err("插件卸载功能尚未实现".to_string())
}

/// 获取插件配置（占位实现）
#[tauri::command]
async fn get_plugin_config(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "name": name,
        "enabled": true,
    }))
}

/// 更新插件配置（占位实现）
#[tauri::command]
async fn update_plugin_config(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
    config: serde_json::Value,
) -> Result<(), String> {
    let _ = (name, config);
    Err("插件配置更新功能尚未实现".to_string())
}

// =============================================================================
// Tauri Commands - 终端
// =============================================================================

/// 启动终端进程（简单模式占位）
#[tauri::command]
async fn terminal_spawn(
    command: Option<String>,
    cwd: Option<String>,
) -> Result<String, String> {
    // 简单模式：不支持持久化 PTY，返回提示信息
    let _ = (command, cwd);
    Err("终端持久化进程尚未实现，请使用 execute_terminal_command".to_string())
}

/// 向终端发送输入（简单模式占位）
#[tauri::command]
async fn terminal_write(id: String, data: String) -> Result<(), String> {
    let _ = (id, data);
    Err("终端写入尚未实现".to_string())
}

/// 调整终端大小（简单模式占位）
#[tauri::command]
async fn terminal_resize(id: String, cols: u32, rows: u32) -> Result<(), String> {
    let _ = (id, cols, rows);
    Err("终端调整大小尚未实现".to_string())
}

/// 终止终端进程（简单模式占位）
#[tauri::command]
async fn terminal_kill(id: String) -> Result<(), String> {
    let _ = id;
    Err("终止终端尚未实现".to_string())
}

/// 执行终端命令（简单模式，非 PTY）
///
/// 在子进程中执行命令，等待完成后返回输出。
/// 不支持交互式命令（如 vim, top）。
/// 超时控制为 30 秒。
#[tauri::command]
async fn execute_terminal_command(
    command: String,
    cwd: Option<String>,
) -> Result<String, String> {
    let shell = if cfg!(windows) { "cmd" } else { "sh" };
    let shell_arg = if cfg!(windows) { "/C" } else { "-c" };

    let work_dir = cwd.unwrap_or_else(|| ".".to_string());

    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new(shell)
            .arg(shell_arg)
            .arg(&command)
            .current_dir(&work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| "命令执行超时 (30秒)".to_string())?
    .map_err(|e| format!("执行命令失败: {}", e))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&stderr);
    }

    if result.is_empty() {
        result = format!("命令完成 (退出码: {})", output.status.code().unwrap_or(-1));
    }

    Ok(result)
}

// =============================================================================
// Tauri Commands - 扩展思考
// =============================================================================

/// 设置思考级别
#[tauri::command]
async fn set_effort_level(level: String) -> Result<String, String> {
    let effort = match level.to_lowercase().as_str() {
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "x-high" | "extreme" => EffortLevel::XHigh,
        _ => return Err(format!("未知思考级别: {}。可选: low, medium, high, xhigh", level)),
    };
    Ok(format!("{:?}", effort))
}

// =============================================================================
// Tauri Commands - 仪表盘
// =============================================================================

/// 获取仪表盘统计
#[tauri::command]
async fn get_dashboard_stats(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<DashboardStats, String> {
    let sessions = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let total_messages: usize = sessions.iter().map(|s| s.message_count).sum();

    let plugin_runtime = state.plugin_runtime.read().await;
    let active_plugins = plugin_runtime.list_commands().len() + plugin_runtime.list_subagents().len();

    let available_tools = state.executor.registry().count();

    Ok(DashboardStats {
        total_sessions: sessions.len(),
        total_messages,
        active_plugins,
        available_tools,
    })
}

// =============================================================================
// Tauri 应用入口
// =============================================================================

/// Tauri 应用入口
pub fn run() {
    // 在阻塞上下文中初始化 AppState
    let app_state = tauri::async_runtime::block_on(async {
        AppState::new().await.unwrap_or_else(|e| {
            eprintln!("初始化应用状态失败: {}", e);
            std::process::exit(1);
        })
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .manage(Arc::new(app_state))
        .invoke_handler(tauri::generate_handler![
            // 基础
            greet,
            // 配置
            get_config,
            // 聊天
            chat,
            inline_completion,
            // 文件系统
            list_files,
            read_file,
            write_file,
            // 工具
            list_tools,
            execute_tool,
            // 会话
            list_sessions,
            get_session,
            delete_session,
            search_sessions,
            export_session,
            // 插件
            list_plugins,
            toggle_plugin,
            install_plugin,
            uninstall_plugin,
            get_plugin_config,
            update_plugin_config,
            // 终端
            terminal_spawn,
            terminal_write,
            terminal_resize,
            terminal_kill,
            execute_terminal_command,
            // 扩展思考
            set_effort_level,
            // 仪表盘
            get_dashboard_stats,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
}
