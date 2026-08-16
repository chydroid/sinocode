// =============================================================================
// CnCoder Core - 设置引导 (Setup Hints)
// =============================================================================
// 借鉴 jcode `jcode-setup-hints`：
// - 首次使用时引导用户完成基础配置
// - 检测缺少的依赖和配置项
// - 提供交互式设置向导
// - 根据环境自动推荐配置
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tracing::{debug, info};

// =============================================================================
// 数据结构定义
// =============================================================================

/// 设置步骤类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SetupStepType {
    /// API Key 配置
    ApiKey,
    /// 模型选择
    ModelSelection,
    /// 工作目录
    WorkingDirectory,
    /// 编辑器设置
    EditorSettings,
    /// 插件安装
    PluginInstall,
    /// 信息展示
    Info,
    /// 确认
    Confirmation,
}

/// 设置步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupStep {
    pub id: String,
    pub title: String,
    pub description: String,
    pub step_type: SetupStepType,
    pub required: bool,
    pub completed: bool,
    pub order: u32,
}

/// 设置配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupConfig {
    /// 是否已完成设置
    pub setup_completed: bool,
    /// 跳过可选步骤
    pub skip_optional: bool,
    /// 用户偏好
    pub preferences: HashMap<String, String>,
}

impl Default for SetupConfig {
    fn default() -> Self {
        Self {
            setup_completed: false,
            skip_optional: false,
            preferences: HashMap::new(),
        }
    }
}

/// 设置向导
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupWizard {
    pub steps: Vec<SetupStep>,
    pub current_step: usize,
    pub completed: bool,
    pub config: SetupConfig,
}

/// 提示严重级别
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum HintSeverity {
    Info,
    Warning,
    Error,
    Success,
}

/// 设置提示
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupHint {
    pub id: String,
    pub title: String,
    pub message: String,
    pub severity: HintSeverity,
    pub action: Option<String>,
    pub action_label: Option<String>,
}

// =============================================================================
// SetupHintManager
// =============================================================================

/// 设置提示管理器
///
/// 负责检测运行环境、生成设置提示、管理设置向导步骤。
#[derive(Debug)]
pub struct SetupHintManager {
    hints: Vec<SetupHint>,
    wizard: Option<SetupWizard>,
    config: SetupConfig,
}

impl SetupHintManager {
    /// 创建默认管理器并初始化设置向导
    pub fn new() -> Self {
        let mut manager = Self {
            hints: Vec::new(),
            wizard: None,
            config: SetupConfig::default(),
        };
        manager.init_wizard();
        manager.refresh_hints();
        manager
    }

    /// 从持久化配置创建管理器
    pub fn from_config(config: SetupConfig) -> Self {
        let mut manager = Self {
            hints: Vec::new(),
            wizard: None,
            config,
        };
        manager.init_wizard();
        manager.refresh_hints();
        manager
    }

    /// 初始化设置向导步骤
    fn init_wizard(&mut self) {
        if self.config.setup_completed {
            debug!("设置已完成，跳过向导初始化");
            return;
        }

        let steps = vec![
            SetupStep {
                id: "api_key".to_string(),
                title: "配置 API Key".to_string(),
                description: "设置 AI 模型提供商的 API Key，用于调用大语言模型。".to_string(),
                step_type: SetupStepType::ApiKey,
                required: true,
                completed: false,
                order: 1,
            },
            SetupStep {
                id: "model_selection".to_string(),
                title: "选择模型".to_string(),
                description: "选择默认使用的 AI 模型（如 Claude、GPT、DeepSeek 等）。".to_string(),
                step_type: SetupStepType::ModelSelection,
                required: true,
                completed: false,
                order: 2,
            },
            SetupStep {
                id: "working_dir".to_string(),
                title: "设置工作目录".to_string(),
                description: "设置 CnCoder 的工作目录，用于存储会话、配置和插件。".to_string(),
                step_type: SetupStepType::WorkingDirectory,
                required: false,
                completed: false,
                order: 3,
            },
            SetupStep {
                id: "editor_settings".to_string(),
                title: "编辑器设置".to_string(),
                description: "配置编辑器偏好（如缩进、编码风格等）。".to_string(),
                step_type: SetupStepType::EditorSettings,
                required: false,
                completed: false,
                order: 4,
            },
            SetupStep {
                id: "plugins".to_string(),
                title: "插件安装".to_string(),
                description: "安装推荐的插件以增强开发体验。".to_string(),
                step_type: SetupStepType::PluginInstall,
                required: false,
                completed: false,
                order: 5,
            },
        ];

        let current_step = if self.config.skip_optional {
            // 跳过可选步骤，从第一个未完成的必选步骤开始
            steps
                .iter()
                .position(|s| s.required && !s.completed)
                .unwrap_or(0)
        } else {
            0
        };

        self.wizard = Some(SetupWizard {
            steps,
            current_step,
            completed: false,
            config: self.config.clone(),
        });
    }

    /// 刷新环境检测提示
    fn refresh_hints(&mut self) {
        self.hints = self.detect_environment();
    }

    /// 检测环境并生成设置提示
    pub fn detect_environment(&self) -> Vec<SetupHint> {
        let mut hints = Vec::new();

        // 检测 API Key 是否配置
        self.detect_api_key(&mut hints);

        // 检测 Git 是否安装
        self.detect_git(&mut hints);

        // 检测 Node.js 是否安装（如需）
        self.detect_nodejs(&mut hints);

        // 检测 Rust 工具链是否就绪
        self.detect_rust_toolchain(&mut hints);

        // 检测磁盘空间是否充足
        self.detect_disk_space(&mut hints);

        hints
    }

    /// 检测 API Key 配置
    fn detect_api_key(&self, hints: &mut Vec<SetupHint>) {
        // 常见的 API Key 环境变量
        let api_key_env_vars = [
            ("ANTHROPIC_API_KEY", "Anthropic (Claude)"),
            ("OPENAI_API_KEY", "OpenAI"),
            ("DEEPSEEK_API_KEY", "DeepSeek"),
            ("GOOGLE_API_KEY", "Google (Gemini)"),
            ("MOONSHOT_API_KEY", "Moonshot (Kimi)"),
            ("ZHIPU_API_KEY", "智谱 (GLM)"),
            ("QWEN_API_KEY", "通义千问 (Qwen)"),
        ];

        let mut found = Vec::new();
        for (var_name, provider_name) in &api_key_env_vars {
            if std::env::var(var_name).is_ok() {
                found.push((*var_name, *provider_name));
            }
        }

        if found.is_empty() {
            hints.push(SetupHint {
                id: "no_api_key".to_string(),
                title: "未检测到 API Key".to_string(),
                message: "未检测到任何 AI 模型提供商的 API Key。请设置至少一个 API Key 环境变量（如 ANTHROPIC_API_KEY、OPENAI_API_KEY 等）。".to_string(),
                severity: HintSeverity::Warning,
                action: Some("setup_api_key".to_string()),
                action_label: Some("配置 API Key".to_string()),
            });
        } else {
            let provider_list: Vec<String> = found
                .iter()
                .map(|(_, name)| name.to_string())
                .collect();
            hints.push(SetupHint {
                id: "api_key_found".to_string(),
                title: "API Key 已配置".to_string(),
                message: format!("检测到以下提供商的 API Key：{}", provider_list.join("、")),
                severity: HintSeverity::Success,
                action: None,
                action_label: None,
            });
        }
    }

    /// 检测 Git 是否安装
    fn detect_git(&self, hints: &mut Vec<SetupHint>) {
        let output = {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                let mut cmd = std::process::Command::new("git");
                cmd.arg("--version").creation_flags(0x08000000);
                cmd.output()
            }
            #[cfg(not(target_os = "windows"))]
            std::process::Command::new("git").arg("--version").output()
        };
        match output
        {
            Ok(output) if output.status.success() => {
                let version = String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .to_string();
                hints.push(SetupHint {
                    id: "git_installed".to_string(),
                    title: "Git 已安装".to_string(),
                    message: format!("检测到 Git：{}", version),
                    severity: HintSeverity::Success,
                    action: None,
                    action_label: None,
                });
            }
            _ => {
                hints.push(SetupHint {
                    id: "git_missing".to_string(),
                    title: "Git 未安装".to_string(),
                    message: "未检测到 Git。Git 是版本控制的基础工具，建议安装。".to_string(),
                    severity: HintSeverity::Warning,
                    action: Some("install_git".to_string()),
                    action_label: Some("安装 Git".to_string()),
                });
            }
        }
    }

    /// 检测 Node.js 是否安装
    fn detect_nodejs(&self, hints: &mut Vec<SetupHint>) {
        let output = {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                let mut cmd = std::process::Command::new("node");
                cmd.arg("--version").creation_flags(0x08000000);
                cmd.output()
            }
            #[cfg(not(target_os = "windows"))]
            std::process::Command::new("node").arg("--version").output()
        };
        match output
        {
            Ok(output) if output.status.success() => {
                let version = String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .to_string();
                hints.push(SetupHint {
                    id: "node_installed".to_string(),
                    title: "Node.js 已安装".to_string(),
                    message: format!("检测到 Node.js：{}", version),
                    severity: HintSeverity::Info,
                    action: None,
                    action_label: None,
                });
            }
            _ => {
                hints.push(SetupHint {
                    id: "node_missing".to_string(),
                    title: "Node.js 未安装".to_string(),
                    message: "未检测到 Node.js。某些 MCP 服务器和工具需要 Node.js 运行时。".to_string(),
                    severity: HintSeverity::Info,
                    action: Some("install_nodejs".to_string()),
                    action_label: Some("安装 Node.js".to_string()),
                });
            }
        }
    }

    /// 检测 Rust 工具链
    fn detect_rust_toolchain(&self, hints: &mut Vec<SetupHint>) {
        let output = {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                let mut cmd = std::process::Command::new("rustc");
                cmd.arg("--version").creation_flags(0x08000000);
                cmd.output()
            }
            #[cfg(not(target_os = "windows"))]
            std::process::Command::new("rustc").arg("--version").output()
        };
        match output
        {
            Ok(output) if output.status.success() => {
                let version = String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .to_string();
                hints.push(SetupHint {
                    id: "rust_installed".to_string(),
                    title: "Rust 工具链已就绪".to_string(),
                    message: format!("检测到 Rust：{}", version),
                    severity: HintSeverity::Success,
                    action: None,
                    action_label: None,
                });

                // 检测 cargo
                let cargo_output = {
                    #[cfg(target_os = "windows")]
                    {
                        use std::os::windows::process::CommandExt;
                        let mut cmd = std::process::Command::new("cargo");
                        cmd.arg("--version").creation_flags(0x08000000);
                        cmd.output()
                    }
                    #[cfg(not(target_os = "windows"))]
                    std::process::Command::new("cargo").arg("--version").output()
                };
                if let Ok(cargo_output) = cargo_output
                {
                    if cargo_output.status.success() {
                        let cargo_version = String::from_utf8_lossy(&cargo_output.stdout)
                            .trim()
                            .to_string();
                        hints.push(SetupHint {
                            id: "cargo_installed".to_string(),
                            title: "Cargo 已就绪".to_string(),
                            message: format!("检测到 Cargo：{}", cargo_version),
                            severity: HintSeverity::Info,
                            action: None,
                            action_label: None,
                        });
                    }
                }
            }
            _ => {
                hints.push(SetupHint {
                    id: "rust_missing".to_string(),
                    title: "Rust 工具链未安装".to_string(),
                    message: "未检测到 Rust 工具链。CnCoder 本身需要 Rust 编译，建议安装 rustup。".to_string(),
                    severity: HintSeverity::Info,
                    action: Some("install_rust".to_string()),
                    action_label: Some("安装 Rust".to_string()),
                });
            }
        }
    }

    /// 检测磁盘空间
    fn detect_disk_space(&self, hints: &mut Vec<SetupHint>) {
        // 检查当前工作目录所在磁盘的可用空间
        let path = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        #[cfg(windows)]
        {
            // 使用 kernel32.dll 的 GetDiskFreeSpaceExW（无需额外依赖）
            use std::os::windows::ffi::OsStrExt;
            let path_str: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            extern "system" {
                fn GetDiskFreeSpaceExW(
                    lp_directory_name: *const u16,
                    lp_free_bytes_available_to_caller: *mut u64,
                    lp_total_number_of_bytes: *mut u64,
                    lp_total_number_of_free_bytes: *mut u64,
                ) -> i32;
            }

            let mut free_bytes: u64 = 0;
            let mut total_bytes: u64 = 0;
            let mut total_free_bytes: u64 = 0;

            unsafe {
                let success = GetDiskFreeSpaceExW(
                    path_str.as_ptr(),
                    &mut free_bytes as *mut u64,
                    &mut total_bytes as *mut u64,
                    &mut total_free_bytes as *mut u64,
                );
                if success != 0 {
                    self.add_disk_space_hint(hints, free_bytes, total_bytes);
                    return;
                }
            }
        }

        #[cfg(not(windows))]
        {
            // Unix 系统：使用 statvfs 获取磁盘空间信息
            let path_cstr = std::ffi::CString::new(
                path.to_string_lossy().as_bytes(),
            );
            if let Ok(path_cstr) = path_cstr {
                let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
                let ret = unsafe {
                    libc::statvfs(path_cstr.as_ptr(), &mut stat)
                };
                if ret == 0 {
                    let free_bytes = stat.f_frsize as u64 * stat.f_bavail;
                    let total_bytes = stat.f_frsize as u64 * stat.f_blocks;
                    if total_bytes > 0 {
                        self.add_disk_space_hint(hints, free_bytes, total_bytes);
                        return;
                    }
                }
            }
        }

        // 回退：无法检测磁盘空间
        hints.push(SetupHint {
            id: "disk_space_unknown".to_string(),
            title: "磁盘空间".to_string(),
            message: "无法检测磁盘空间。建议确保至少有 1GB 可用空间。".to_string(),
            severity: HintSeverity::Info,
            action: None,
            action_label: None,
        });
    }

    /// 添加磁盘空间提示
    fn add_disk_space_hint(&self, hints: &mut Vec<SetupHint>, free_bytes: u64, total_bytes: u64) {
        let free_gb = free_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let total_gb = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);

        if free_gb < 1.0 {
            hints.push(SetupHint {
                id: "disk_space_low".to_string(),
                title: "磁盘空间不足".to_string(),
                message: format!(
                    "可用磁盘空间仅 {:.1} GB（总计 {:.1} GB）。建议清理磁盘以确保正常运行。",
                    free_gb, total_gb
                ),
                severity: HintSeverity::Warning,
                action: Some("clean_disk".to_string()),
                action_label: Some("清理磁盘".to_string()),
            });
        } else if free_gb < 5.0 {
            hints.push(SetupHint {
                id: "disk_space_moderate".to_string(),
                title: "磁盘空间偏低".to_string(),
                message: format!(
                    "可用磁盘空间 {:.1} GB（总计 {:.1} GB）。建议关注磁盘使用情况。",
                    free_gb, total_gb
                ),
                severity: HintSeverity::Info,
                action: None,
                action_label: None,
            });
        } else {
            hints.push(SetupHint {
                id: "disk_space_ok".to_string(),
                title: "磁盘空间充足".to_string(),
                message: format!(
                    "可用磁盘空间 {:.1} GB（总计 {:.1} GB）。",
                    free_gb, total_gb
                ),
                severity: HintSeverity::Success,
                action: None,
                action_label: None,
            });
        }
    }

    // =========================================================================
    // 向导管理
    // =========================================================================

    /// 获取当前设置步骤
    pub fn get_current_step(&self) -> Option<&SetupStep> {
        self.wizard.as_ref().and_then(|w| {
            if w.current_step < w.steps.len() {
                Some(&w.steps[w.current_step])
            } else {
                None
            }
        })
    }

    /// 获取所有向导步骤
    pub fn get_steps(&self) -> &[SetupStep] {
        self.wizard
            .as_ref()
            .map(|w| w.steps.as_slice())
            .unwrap_or(&[])
    }

    /// 完成当前步骤
    pub fn complete_step(&mut self, step_id: &str) -> Result<(), String> {
        let wizard = self
            .wizard
            .as_mut()
            .ok_or_else(|| "设置向导未初始化".to_string())?;

        if wizard.completed {
            return Err("设置向导已完成".to_string());
        }

        // 查找并标记步骤为完成
        let found = wizard.steps.iter_mut().any(|s| {
            if s.id == step_id {
                s.completed = true;
                true
            } else {
                false
            }
        });

        if !found {
            return Err(format!("未找到步骤: {}", step_id));
        }

        // 前进到下一个未完成的步骤
        wizard.current_step = wizard
            .steps
            .iter()
            .position(|s| !s.completed)
            .unwrap_or(wizard.steps.len());

        // 检查是否所有步骤都已完成
        if wizard.steps.iter().all(|s| s.completed) {
            wizard.completed = true;
            self.config.setup_completed = true;
            info!("设置向导已完成！");
        }

        debug!("完成步骤: {}, 当前步骤索引: {}", step_id, wizard.current_step);
        Ok(())
    }

    /// 跳过当前步骤
    pub fn skip_step(&mut self) -> Result<(), String> {
        let wizard = self
            .wizard
            .as_mut()
            .ok_or_else(|| "设置向导未初始化".to_string())?;

        if wizard.completed {
            return Err("设置向导已完成".to_string());
        }

        if wizard.current_step >= wizard.steps.len() {
            return Err("没有更多步骤".to_string());
        }

        let current = &wizard.steps[wizard.current_step];
        if current.required {
            return Err(format!(
                "步骤 '{}' 是必选步骤，无法跳过",
                current.title
            ));
        }

        wizard.current_step += 1;
        debug!("跳过步骤: {}, 当前步骤索引: {}", current.id, wizard.current_step);

        // 检查是否所有步骤都已完成或跳过
        if wizard.current_step >= wizard.steps.len() {
            wizard.completed = true;
            self.config.setup_completed = true;
            info!("设置向导已完成（部分步骤已跳过）！");
        }

        Ok(())
    }

    /// 跳转到指定步骤
    pub fn go_to_step(&mut self, step_index: usize) -> Result<(), String> {
        let wizard = self
            .wizard
            .as_mut()
            .ok_or_else(|| "设置向导未初始化".to_string())?;

        if step_index >= wizard.steps.len() {
            return Err(format!(
                "步骤索引 {} 超出范围（共 {} 个步骤）",
                step_index,
                wizard.steps.len()
            ));
        }

        wizard.current_step = step_index;
        debug!("跳转到步骤: {}", step_index);
        Ok(())
    }

    /// 重置设置向导
    pub fn reset_wizard(&mut self) {
        self.config.setup_completed = false;
        self.config.preferences.clear();
        self.wizard = None;
        self.init_wizard();
        self.refresh_hints();
        info!("设置向导已重置");
    }

    // =========================================================================
    // 提示管理
    // =========================================================================

    /// 获取所有提示
    pub fn get_hints(&self) -> &[SetupHint] {
        &self.hints
    }

    /// 获取警告和错误级别的提示
    pub fn get_actionable_hints(&self) -> Vec<&SetupHint> {
        self.hints
            .iter()
            .filter(|h| matches!(h.severity, HintSeverity::Warning | HintSeverity::Error))
            .collect()
    }

    /// 是否已完成设置
    pub fn is_setup_complete(&self) -> bool {
        self.config.setup_completed
    }

    /// 获取设置配置
    pub fn get_config(&self) -> &SetupConfig {
        &self.config
    }

    /// 获取设置配置（可变引用）
    pub fn get_config_mut(&mut self) -> &mut SetupConfig {
        &mut self.config
    }

    /// 更新用户偏好
    pub fn set_preference(&mut self, key: &str, value: &str) {
        self.config
            .preferences
            .insert(key.to_string(), value.to_string());
    }

    /// 获取用户偏好
    pub fn get_preference(&self, key: &str) -> Option<&String> {
        self.config.preferences.get(key)
    }

    /// 设置是否跳过可选步骤
    pub fn set_skip_optional(&mut self, skip: bool) {
        self.config.skip_optional = skip;
    }

    /// 保存设置配置到文件
    pub fn save_config(&self) -> Result<(), String> {
        let config_path = self.get_config_path()?;
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let json = serde_json::to_string_pretty(&self.config)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        std::fs::write(&config_path, json).map_err(|e| format!("写入配置失败: {}", e))?;
        debug!("设置配置已保存到: {:?}", config_path);
        Ok(())
    }

    /// 从文件加载设置配置
    pub fn load_config() -> Result<SetupConfig, String> {
        let config_path = Self::get_config_path_static()?;
        if !config_path.exists() {
            debug!("设置配置文件不存在，使用默认配置");
            return Ok(SetupConfig::default());
        }
        let json = std::fs::read_to_string(&config_path)
            .map_err(|e| format!("读取配置文件失败: {}", e))?;
        let config: SetupConfig = serde_json::from_str(&json)
            .map_err(|e| format!("解析配置文件失败: {}", e))?;
        debug!("设置配置已加载: {:?}", config_path);
        Ok(config)
    }

    /// 获取配置文件路径
    fn get_config_path(&self) -> Result<PathBuf, String> {
        Self::get_config_path_static()
    }

    fn get_config_path_static() -> Result<PathBuf, String> {
        let home = dirs::home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
        Ok(home.join(".cncoder").join("setup_config.json"))
    }
}

impl Default for SetupHintManager {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 全局单例
// =============================================================================

/// 全局设置提示管理器
static SETUP_HINT_MANAGER: OnceLock<Mutex<SetupHintManager>> = OnceLock::new();

/// 获取全局设置提示管理器
pub fn global_setup_hints() -> &'static Mutex<SetupHintManager> {
    SETUP_HINT_MANAGER.get_or_init(|| Mutex::new(SetupHintManager::new()))
}

/// 初始化全局设置提示管理器
///
/// 从持久化配置加载，如果配置不存在则创建默认实例。
/// 调用此函数后，`global_setup_hints()` 返回已初始化的管理器。
pub fn init_setup_hints() {
    SETUP_HINT_MANAGER.get_or_init(|| {
        let config = SetupHintManager::load_config().unwrap_or_default();
        Mutex::new(SetupHintManager::from_config(config))
    });
    info!("全局设置提示管理器已初始化");
}

/// 保存全局设置提示管理器配置
pub fn save_global_setup_config() -> Result<(), String> {
    let manager = global_setup_hints()
        .lock()
        .map_err(|e| format!("获取全局管理器锁失败: {}", e))?;
    manager.save_config()
}

/// 获取设置状态摘要
pub fn get_setup_status_summary() -> String {
    let manager = match global_setup_hints().lock() {
        Ok(m) => m,
        Err(_) => return "无法获取设置状态".to_string(),
    };

    if manager.is_setup_complete() {
        "设置已完成 ✓".to_string()
    } else if let Some(step) = manager.get_current_step() {
        let required = if step.required { "（必选）" } else { "（可选）" };
        format!(
            "设置进行中: 步骤 {}/{} - {} {}",
            manager.wizard.as_ref().map(|w| w.current_step + 1).unwrap_or(0),
            manager.wizard.as_ref().map(|w| w.steps.len()).unwrap_or(0),
            step.title,
            required,
        )
    } else {
        "设置已完成 ✓".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_setup_hint_manager_new() {
        let manager = SetupHintManager::new();
        assert!(!manager.is_setup_complete());
        assert!(manager.get_current_step().is_some());
        assert!(!manager.get_hints().is_empty());
    }

    #[test]
    fn test_detect_environment() {
        let manager = SetupHintManager::new();
        let hints = manager.detect_environment();
        // 至少应该有 Git、磁盘空间等检测结果
        assert!(!hints.is_empty());
        // 检查所有 hint 都有有效的 id
        for hint in &hints {
            assert!(!hint.id.is_empty());
            assert!(!hint.title.is_empty());
            assert!(!hint.message.is_empty());
        }
    }

    #[test]
    fn test_complete_step() {
        let mut manager = SetupHintManager::new();
        let first_step = manager.get_current_step().unwrap().clone();
        let first_id = first_step.id.clone();

        // 完成第一个步骤
        assert!(manager.complete_step(&first_id).is_ok());

        // 第一个步骤应该被标记为完成
        let steps = manager.get_steps();
        assert!(steps.iter().any(|s| s.id == first_id && s.completed));
    }

    #[test]
    fn test_complete_step_not_found() {
        let mut manager = SetupHintManager::new();
        let result = manager.complete_step("non_existent_step");
        assert!(result.is_err());
    }

    #[test]
    fn test_skip_optional_step() {
        let mut manager = SetupHintManager::new();

        // 跳到第一个可选步骤
        let steps = manager.get_steps().to_vec();
        let optional_idx = steps.iter().position(|s| !s.required);

        if let Some(idx) = optional_idx {
            manager.go_to_step(idx).unwrap();
            assert!(manager.skip_step().is_ok());
        }
    }

    #[test]
    fn test_skip_required_step_fails() {
        let mut manager = SetupHintManager::new();

        // 第一个步骤是必选的（API Key）
        let result = manager.skip_step();
        assert!(result.is_err());
    }

    #[test]
    fn test_go_to_step() {
        let mut manager = SetupHintManager::new();
        let steps = manager.get_steps().to_vec();

        // 跳转到最后一个步骤
        let last_idx = steps.len() - 1;
        assert!(manager.go_to_step(last_idx).is_ok());
        assert_eq!(
            manager.wizard.as_ref().unwrap().current_step,
            last_idx
        );

        // 跳转到无效索引
        assert!(manager.go_to_step(100).is_err());
    }

    #[test]
    fn test_reset_wizard() {
        let mut manager = SetupHintManager::new();

        // 完成一个步骤
        let first_id = manager.get_current_step().unwrap().id.clone();
        manager.complete_step(&first_id).unwrap();

        // 重置
        manager.reset_wizard();
        assert!(!manager.is_setup_complete());
        assert!(manager.get_current_step().is_some());
    }

    #[test]
    fn test_get_actionable_hints() {
        let manager = SetupHintManager::new();
        let actionable = manager.get_actionable_hints();
        // 只包含 Warning 和 Error 级别的
        for hint in &actionable {
            assert!(matches!(
                hint.severity,
                HintSeverity::Warning | HintSeverity::Error
            ));
        }
    }

    #[test]
    fn test_preferences() {
        let mut manager = SetupHintManager::new();
        manager.set_preference("editor", "vscode");
        manager.set_preference("language", "zh-CN");

        assert_eq!(manager.get_preference("editor"), Some(&"vscode".to_string()));
        assert_eq!(manager.get_preference("language"), Some(&"zh-CN".to_string()));
        assert_eq!(manager.get_preference("nonexistent"), None);
    }

    #[test]
    fn test_set_skip_optional() {
        let mut manager = SetupHintManager::new();
        assert!(!manager.config.skip_optional);
        manager.set_skip_optional(true);
        assert!(manager.config.skip_optional);
    }

    #[test]
    fn test_save_and_load_config() {
        let mut manager = SetupHintManager::new();
        manager.set_preference("test_key", "test_value");
        manager.set_skip_optional(true);

        // 保存配置
        let save_result = manager.save_config();
        // 在测试环境中可能无法保存（取决于是否有 home 目录），这没关系
        if save_result.is_ok() {
            let loaded = SetupHintManager::load_config();
            if let Ok(config) = loaded {
                assert_eq!(config.skip_optional, true);
                assert_eq!(
                    config.preferences.get("test_key"),
                    Some(&"test_value".to_string())
                );
            }
        }
    }

    #[test]
    fn test_setup_config_default() {
        let config = SetupConfig::default();
        assert!(!config.setup_completed);
        assert!(!config.skip_optional);
        assert!(config.preferences.is_empty());
    }

    #[test]
    fn test_global_singleton() {
        // 初始化全局管理器
        init_setup_hints();
        let manager = global_setup_hints();
        let locked = manager.lock().unwrap();
        assert!(!locked.get_hints().is_empty());
    }

    #[test]
    fn test_get_setup_status_summary() {
        init_setup_hints();
        let summary = get_setup_status_summary();
        assert!(!summary.is_empty());
    }

    #[test]
    fn test_complete_all_steps() {
        let mut manager = SetupHintManager::new();
        let step_ids: Vec<String> = manager
            .get_steps()
            .iter()
            .map(|s| s.id.clone())
            .collect();

        for id in &step_ids {
            // 如果步骤是必选的，完成它；否则跳过
            let step = manager
                .get_steps()
                .iter()
                .find(|s| s.id == *id)
                .cloned();
            if let Some(step) = step {
                if step.required {
                    manager.complete_step(id).unwrap();
                } else {
                    // 跳到该步骤然后跳过
                    let idx = manager
                        .get_steps()
                        .iter()
                        .position(|s| s.id == *id)
                        .unwrap();
                    manager.go_to_step(idx).unwrap();
                    let _ = manager.skip_step();
                }
            }
        }

        // 所有步骤完成后应该标记为完成
        assert!(manager.is_setup_complete());
    }

    #[test]
    fn test_hint_severity_display() {
        // 验证 HintSeverity 的序列化/反序列化
        let info = HintSeverity::Info;
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(json, "\"Info\"");

        let deserialized: HintSeverity = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, HintSeverity::Info);
    }

    #[test]
    fn test_setup_step_type_serialization() {
        let step_type = SetupStepType::ApiKey;
        let json = serde_json::to_string(&step_type).unwrap();
        assert_eq!(json, "\"ApiKey\"");

        let deserialized: SetupStepType = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, SetupStepType::ApiKey);
    }
}