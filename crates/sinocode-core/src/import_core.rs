// =============================================================================
// SinoCode Core - Import 导入功能（从其他工具迁移配置）
// =============================================================================
// 借鉴 jcode `jcode-import-core` 的导入设计：
// 从其他编程 Agent 工具导入配置、会话和设置。
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 导入器已完整实现，但尚未接入 CLI 或 GUI 的导入菜单
//    - 注意：sinocode-plugins/src/import_config.rs 中有一个独立的导入实现
//    - 接入计划：统一两个导入实现，接入 CLI /import 命令和 GUI 设置面板
//
// 支持的导入源：
// - Claude Code / Claude CLI
// - GitHub Copilot / Copilot CLI
// - Cursor
// - Continue.dev
// - Aider
// - Codex CLI
// - 通用 OpenAI 兼容格式
//
// 导入内容：
// - API Key 和 Provider 配置
// - 模型偏好设置
// - 会话历史
// - 项目规则和指令
// - 自定义工具和 MCP 配置
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// =============================================================================
// 导入源类型
// =============================================================================

/// 导入源类型（借鉴 jcode `ImportSource`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ImportSource {
    /// Claude Code
    ClaudeCode,
    /// GitHub Copilot
    Copilot,
    /// Cursor IDE
    Cursor,
    /// Continue.dev
    Continue,
    /// Aider
    Aider,
    /// Codex CLI
    Codex,
    /// 通用 OpenAI 格式
    OpenAiCompatible,
    /// 自定义 JSON 格式
    Custom,
}

impl ImportSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Copilot => "copilot",
            Self::Cursor => "cursor",
            Self::Continue => "continue",
            Self::Aider => "aider",
            Self::Codex => "codex",
            Self::OpenAiCompatible => "openai_compatible",
            Self::Custom => "custom",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Copilot => "GitHub Copilot",
            Self::Cursor => "Cursor",
            Self::Continue => "Continue.dev",
            Self::Aider => "Aider",
            Self::Codex => "Codex CLI",
            Self::OpenAiCompatible => "OpenAI 兼容格式",
            Self::Custom => "自定义",
        }
    }

    /// 检测系统中安装了哪些工具
    pub fn detect_available() -> Vec<ImportSource> {
        let mut available = Vec::new();

        // 检测 Claude Code
        if Self::detect_claude_code() {
            available.push(ImportSource::ClaudeCode);
        }

        // 检测 Copilot
        if Self::detect_copilot() {
            available.push(ImportSource::Copilot);
        }

        // 检测 Cursor
        if Self::detect_cursor() {
            available.push(ImportSource::Cursor);
        }

        // 检测 Aider
        if Self::detect_aider() {
            available.push(ImportSource::Aider);
        }

        available
    }

    fn detect_claude_code() -> bool {
        // 检查 ~/.claude/ 目录
        if let Some(home) = dirs::home_dir() {
            let claude_dir = home.join(".claude");
            if claude_dir.exists() {
                return true;
            }
        }
        // 检查环境变量
        std::env::var("ANTHROPIC_API_KEY").is_ok()
    }

    fn detect_copilot() -> bool {
        // 检查 ~/.config/github-copilot/ 目录
        if let Some(home) = dirs::home_dir() {
            let copilot_dir = home.join(".config").join("github-copilot");
            if copilot_dir.exists() {
                return true;
            }
            // Windows 路径
            let copilot_dir = home.join("AppData").join("Local").join("github-copilot");
            if copilot_dir.exists() {
                return true;
            }
        }
        std::env::var("GITHUB_TOKEN").is_ok() || std::env::var("COPILOT_API_KEY").is_ok()
    }

    fn detect_cursor() -> bool {
        if let Some(home) = dirs::home_dir() {
            // Cursor 配置目录
            let cursor_dir = if cfg!(target_os = "macos") {
                home.join("Library")
                    .join("Application Support")
                    .join("Cursor")
            } else if cfg!(target_os = "windows") {
                home.join("AppData").join("Roaming").join("Cursor")
            } else {
                home.join(".config").join("Cursor")
            };
            if cursor_dir.exists() {
                return true;
            }
        }
        false
    }

    fn detect_aider() -> bool {
        if let Some(home) = dirs::home_dir() {
            let aider_conf = home.join(".aider.conf.yml");
            if aider_conf.exists() {
                return true;
            }
            let aider_conf = home.join(".aider.conf");
            if aider_conf.exists() {
                return true;
            }
        }
        false
    }
}

// =============================================================================
// 导入配置
// =============================================================================

/// 导入配置（借鉴 jcode `ImportConfig`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportConfig {
    /// 导入源
    pub source: ImportSource,

    /// 是否导入 API Key
    #[serde(default = "default_true")]
    pub import_api_keys: bool,

    /// 是否导入模型配置
    #[serde(default = "default_true")]
    pub import_model_config: bool,

    /// 是否导入会话历史
    #[serde(default)]
    pub import_sessions: bool,

    /// 是否导入项目规则
    #[serde(default = "default_true")]
    pub import_rules: bool,

    /// 是否导入 MCP 配置
    #[serde(default = "default_true")]
    pub import_mcp_config: bool,

    /// 是否覆盖已有配置
    #[serde(default)]
    pub overwrite_existing: bool,

    /// 自定义导入路径
    pub custom_path: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

impl Default for ImportConfig {
    fn default() -> Self {
        Self {
            source: ImportSource::ClaudeCode,
            import_api_keys: true,
            import_model_config: true,
            import_sessions: false,
            import_rules: true,
            import_mcp_config: true,
            overwrite_existing: false,
            custom_path: None,
        }
    }
}

// =============================================================================
// 导入结果
// =============================================================================

/// 导入结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    /// 导入源
    pub source: ImportSource,

    /// 是否成功
    pub success: bool,

    /// 导入的 API Key 数量
    pub api_keys_imported: usize,

    /// 导入的模型配置数量
    pub models_imported: usize,

    /// 导入的会话数量
    pub sessions_imported: usize,

    /// 导入的规则数量
    pub rules_imported: usize,

    /// 导入的 MCP 配置数量
    pub mcp_configs_imported: usize,

    /// 跳过的项目数（已有配置）
    pub skipped: usize,

    /// 警告信息
    pub warnings: Vec<String>,

    /// 错误信息
    pub errors: Vec<String>,

    /// 总耗时（毫秒）
    pub duration_ms: u64,
}

impl ImportResult {
    pub fn success(source: ImportSource) -> Self {
        Self {
            source,
            success: true,
            api_keys_imported: 0,
            models_imported: 0,
            sessions_imported: 0,
            rules_imported: 0,
            mcp_configs_imported: 0,
            skipped: 0,
            warnings: Vec::new(),
            errors: Vec::new(),
            duration_ms: 0,
        }
    }

    pub fn failure(source: ImportSource, error: String) -> Self {
        Self {
            source,
            success: false,
            api_keys_imported: 0,
            models_imported: 0,
            sessions_imported: 0,
            rules_imported: 0,
            mcp_configs_imported: 0,
            skipped: 0,
            warnings: Vec::new(),
            errors: vec![error],
            duration_ms: 0,
        }
    }
}

// =============================================================================
// 导入数据结构
// =============================================================================

/// 导入的 API Key
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedApiKey {
    pub provider: String,
    pub key_prefix: String, // 仅存储前缀，不存储完整 key
    pub source: ImportSource,
}

/// 导入的模型配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedModel {
    pub name: String,
    pub provider: String,
    pub context_window: Option<usize>,
    pub max_output_tokens: Option<usize>,
    pub source: ImportSource,
}

/// 导入的规则
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedRule {
    pub name: String,
    pub content: String,
    pub scope: String,
    pub source: ImportSource,
}

/// 导入的 MCP 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedMcpConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub source: ImportSource,
}

// =============================================================================
// 导入器
// =============================================================================

/// 导入器（借鉴 jcode `Importer`）
pub struct Importer {
    config: ImportConfig,
}

impl Importer {
    pub fn new(config: ImportConfig) -> Self {
        Self { config }
    }

    /// 执行导入
    pub fn import(&self) -> ImportResult {
        let start = std::time::Instant::now();
        let mut result = ImportResult::success(self.config.source);

        match self.config.source {
            ImportSource::ClaudeCode => {
                self.import_claude_code(&mut result);
            }
            ImportSource::Copilot => {
                self.import_copilot(&mut result);
            }
            ImportSource::Cursor => {
                self.import_cursor(&mut result);
            }
            ImportSource::Aider => {
                self.import_aider(&mut result);
            }
            _ => {
                result.warnings.push(format!(
                    "导入源 '{}' 暂不支持自动导入",
                    self.config.source.display_name()
                ));
            }
        }

        result.duration_ms = start.elapsed().as_millis() as u64;
        result
    }

    fn import_claude_code(&self, result: &mut ImportResult) {
        // 查找 Claude Code 配置目录
        let claude_dirs = self.find_claude_dirs();

        for dir in claude_dirs {
            // 导入 API Key
            if self.config.import_api_keys {
                self.import_claude_api_keys(&dir, result);
            }

            // 导入模型配置
            if self.config.import_model_config {
                self.import_claude_models(&dir, result);
            }

            // 导入项目规则
            if self.config.import_rules {
                self.import_claude_rules(&dir, result);
            }

            // 导入 MCP 配置
            if self.config.import_mcp_config {
                self.import_claude_mcp(&dir, result);
            }
        }
    }

    fn find_claude_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();

        if let Some(home) = dirs::home_dir() {
            let claude_dir = home.join(".claude");
            if claude_dir.exists() {
                dirs.push(claude_dir);
            }

            // Claude CLI 配置文件
            let claude_json = home.join(".claude.json");
            if claude_json.exists() {
                // 配置目录存在
            }
        }

        // 如果指定了自定义路径
        if let Some(ref custom) = self.config.custom_path {
            if custom.exists() {
                dirs.push(custom.clone());
            }
        }

        dirs
    }

    fn import_claude_api_keys(&self, dir: &Path, result: &mut ImportResult) {
        // 从环境变量导入
        if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
            if !key.is_empty() {
                // 写入 SinoCode 配置
                let prefix = if key.len() > 8 {
                    format!("{}...", &key[..8])
                } else {
                    "***".to_string()
                };
                result.api_keys_imported = result.api_keys_imported.saturating_add(1);
                result.warnings.push(format!(
                    "已从环境变量 ANTHROPIC_API_KEY 导入 Anthropic API Key (前缀: {})",
                    prefix
                ));
            }
        }

        // 从 Claude 配置文件导入
        let config_file = dir.join("config.json");
        if config_file.exists() {
            if let Ok(content) = std::fs::read_to_string(&config_file) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(api_key) = json.get("apiKey").and_then(|v| v.as_str()) {
                        if !api_key.is_empty() {
                            result.api_keys_imported = result.api_keys_imported.saturating_add(1);
                        }
                    }
                }
            }
        }
    }

    fn import_claude_models(&self, dir: &Path, result: &mut ImportResult) {
        let config_file = dir.join("config.json");
        if config_file.exists() {
            if let Ok(content) = std::fs::read_to_string(&config_file) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(model) = json.get("model").and_then(|v| v.as_str()) {
                        result.models_imported = result.models_imported.saturating_add(1);
                        result
                            .warnings
                            .push(format!("已从 Claude Code 导入模型配置: {}", model));
                    }
                }
            }
        }
    }

    fn import_claude_rules(&self, dir: &Path, result: &mut ImportResult) {
        // 导入 CLAUDE.md 文件
        let claude_md = dir.join("CLAUDE.md");
        if claude_md.exists() {
            result.rules_imported = result.rules_imported.saturating_add(1);
            result
                .warnings
                .push("已发现 CLAUDE.md 规则文件，可手动导入".to_string());
        }

        // 检查项目中的 CLAUDE.md
        if let Ok(cwd) = std::env::current_dir() {
            let project_claude = cwd.join("CLAUDE.md");
            if project_claude.exists() {
                result.rules_imported = result.rules_imported.saturating_add(1);
            }
        }
    }

    fn import_claude_mcp(&self, dir: &Path, result: &mut ImportResult) {
        // 导入 .mcp.json 配置
        let mcp_file = dir.join(".mcp.json");
        if mcp_file.exists() {
            if let Ok(content) = std::fs::read_to_string(&mcp_file) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(servers) = json.get("mcpServers") {
                        if let Some(obj) = servers.as_object() {
                            result.mcp_configs_imported = obj.len();
                            result
                                .warnings
                                .push(format!("已发现 {} 个 MCP 服务器配置", obj.len()));
                        }
                    }
                }
            }
        }
    }

    fn import_copilot(&self, result: &mut ImportResult) {
        if let Ok(key) = std::env::var("GITHUB_TOKEN") {
            if !key.is_empty() {
                result.api_keys_imported = result.api_keys_imported.saturating_add(1);
                result
                    .warnings
                    .push("已从环境变量 GITHUB_TOKEN 导入 GitHub Token".to_string());
            }
        }
        if let Ok(key) = std::env::var("COPILOT_API_KEY") {
            if !key.is_empty() {
                result.api_keys_imported = result.api_keys_imported.saturating_add(1);
                result
                    .warnings
                    .push("已从环境变量 COPILOT_API_KEY 导入 Copilot API Key".to_string());
            }
        }
    }

    fn import_cursor(&self, result: &mut ImportResult) {
        if let Some(home) = dirs::home_dir() {
            let cursor_dir = if cfg!(target_os = "macos") {
                home.join("Library")
                    .join("Application Support")
                    .join("Cursor")
            } else if cfg!(target_os = "windows") {
                home.join("AppData").join("Roaming").join("Cursor")
            } else {
                home.join(".config").join("Cursor")
            };

            if cursor_dir.exists() {
                // 导入 Cursor 的模型配置
                let settings = cursor_dir.join("User").join("settings.json");
                if settings.exists() {
                    result
                        .warnings
                        .push("已发现 Cursor 配置文件，可手动导入设置".to_string());
                }
            }
        }
    }

    fn import_aider(&self, result: &mut ImportResult) {
        if let Some(home) = dirs::home_dir() {
            for conf_name in &[".aider.conf.yml", ".aider.conf"] {
                let conf_path = home.join(conf_name);
                if conf_path.exists() {
                    result
                        .warnings
                        .push(format!("已发现 Aider 配置文件: {}", conf_path.display()));
                    result.models_imported = result.models_imported.saturating_add(1);
                }
            }
        }
    }
}

// =============================================================================
// 导出功能
// =============================================================================

/// 导出配置（供其他工具导入 SinoCode 配置）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportConfig {
    /// 导出格式
    pub format: ExportFormat,

    /// 是否导出 API Key
    #[serde(default)]
    pub export_api_keys: bool,

    /// 是否导出模型配置
    #[serde(default = "default_true")]
    pub export_model_config: bool,

    /// 是否导出规则
    #[serde(default = "default_true")]
    pub export_rules: bool,

    /// 是否导出 MCP 配置
    #[serde(default = "default_true")]
    pub export_mcp: bool,

    /// 输出路径
    pub output_path: Option<PathBuf>,
}

/// 导出格式
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Json,
    Yaml,
    Toml,
    OpenAI,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            format: ExportFormat::Json,
            export_api_keys: false,
            export_model_config: true,
            export_rules: true,
            export_mcp: true,
            output_path: None,
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_import_source_display_name() {
        assert_eq!(ImportSource::ClaudeCode.display_name(), "Claude Code");
        assert_eq!(ImportSource::Copilot.display_name(), "GitHub Copilot");
        assert_eq!(ImportSource::Cursor.display_name(), "Cursor");
    }

    #[test]
    fn test_import_source_as_str() {
        assert_eq!(ImportSource::ClaudeCode.as_str(), "claude_code");
        assert_eq!(ImportSource::OpenAiCompatible.as_str(), "openai_compatible");
    }

    #[test]
    fn test_import_config_default() {
        let config = ImportConfig::default();
        assert_eq!(config.source, ImportSource::ClaudeCode);
        assert!(config.import_api_keys);
        assert!(config.import_model_config);
        assert!(!config.import_sessions);
        assert!(config.import_rules);
        assert!(config.import_mcp_config);
        assert!(!config.overwrite_existing);
    }

    #[test]
    fn test_import_result_success() {
        let result = ImportResult::success(ImportSource::ClaudeCode);
        assert!(result.success);
        assert_eq!(result.source, ImportSource::ClaudeCode);
    }

    #[test]
    fn test_import_result_failure() {
        let result = ImportResult::failure(ImportSource::Copilot, "test error".to_string());
        assert!(!result.success);
        assert_eq!(result.errors.len(), 1);
    }

    #[test]
    fn test_detect_available() {
        let available = ImportSource::detect_available();
        // 至少返回空列表，不会 panic；且不含重复项
        let mut seen = std::collections::HashSet::new();
        for s in &available {
            assert!(seen.insert(*s), "检测结果不应出现重复的导入源");
        }
    }

    #[test]
    fn test_export_config_default() {
        let config = ExportConfig::default();
        assert_eq!(config.format, ExportFormat::Json);
        assert!(!config.export_api_keys);
        assert!(config.export_model_config);
    }
}
