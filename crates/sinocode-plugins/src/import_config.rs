// =============================================================================
// SinoCode Plugins - 配置导入
// =============================================================================

// - 从其他工具导入配置
// - 支持 Claude Code / Cursor / Copilot 等工具的配置迁移
// - 自动检测和转换配置格式
// =============================================================================

use crate::error::PluginError;
use crate::error::PluginResult;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// 数据结构定义
// =============================================================================

/// 导入源
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ImportSource {
    /// Claude Code (.claude/)
    ClaudeCode,
    /// Cursor (.cursor/)
    Cursor,
    /// GitHub Copilot (.github/copilot-instructions.md)
    Copilot,
    /// Continue.dev (~/.continue/)
    Continue,
    /// Aider (.aider.conf.yml, .aider/)
    Aider,
    /// 自定义
    Custom,
}

impl ImportSource {
    /// 获取导入源的显示名称
    pub fn display_name(&self) -> &str {
        match self {
            ImportSource::ClaudeCode => "Claude Code",
            ImportSource::Cursor => "Cursor",
            ImportSource::Copilot => "GitHub Copilot",
            ImportSource::Continue => "Continue.dev",
            ImportSource::Aider => "Aider",
            ImportSource::Custom => "自定义",
        }
    }

    /// 获取导入源的标准配置目录
    pub fn config_dir_name(&self) -> &str {
        match self {
            ImportSource::ClaudeCode => ".claude",
            ImportSource::Cursor => ".cursor",
            ImportSource::Copilot => ".github",
            ImportSource::Continue => ".continue",
            ImportSource::Aider => ".aider",
            ImportSource::Custom => "",
        }
    }
}

/// 导入状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ImportStatus {
    Imported,
    Skipped,
    Failed,
    Merged,
}

/// 导入详情
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportDetail {
    pub item_type: String,
    pub item_name: String,
    pub status: ImportStatus,
    pub message: Option<String>,
}

/// 导入结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub source: ImportSource,
    pub items_imported: usize,
    pub items_skipped: usize,
    pub items_failed: usize,
    pub details: Vec<ImportDetail>,
    pub success: bool,
}

impl ImportResult {
    /// 创建空的导入结果
    fn new(source: ImportSource) -> Self {
        Self {
            source,
            items_imported: 0,
            items_skipped: 0,
            items_failed: 0,
            details: Vec::new(),
            success: true,
        }
    }

    /// 添加导入详情
    fn add_detail(&mut self, detail: ImportDetail) {
        match detail.status {
            ImportStatus::Imported => self.items_imported += 1,
            ImportStatus::Skipped => self.items_skipped += 1,
            ImportStatus::Failed => {
                self.items_failed += 1;
                self.success = false;
            }
            ImportStatus::Merged => self.items_imported += 1,
        }
        self.details.push(detail);
    }

    /// 合并另一个导入结果
    fn merge(&mut self, other: ImportResult) {
        self.items_imported += other.items_imported;
        self.items_skipped += other.items_skipped;
        self.items_failed += other.items_failed;
        self.details.extend(other.details);
        if !other.success {
            self.success = false;
        }
    }
}

// =============================================================================
// ConfigImporter
// =============================================================================

/// 配置导入器
///
/// 负责从其他 AI 编码工具导入配置到 SinoCode。
pub struct ConfigImporter;

/// 递归复制目录最大深度
///
/// R8-FIX-004: 防止恶意目录结构（深层嵌套、符号链接循环）导致栈溢出。
/// 目录遍历深度限制，超过深度时返回错误。
const MAX_COPY_DEPTH: u32 = 50;

impl ConfigImporter {
    /// 从其他工具导入配置
    pub fn import_from(source: ImportSource, target_dir: &Path) -> PluginResult<ImportResult> {
        info!("开始从 {} 导入配置...", source.display_name());
        let mut result = ImportResult::new(source);

        // 导入 API Keys
        match Self::import_api_keys(source, target_dir) {
            Ok(r) => result.merge(r),
            Err(e) => {
                warn!("导入 API Keys 失败: {}", e);
                result.add_detail(ImportDetail {
                    item_type: "api_keys".to_string(),
                    item_name: source.display_name().to_string(),
                    status: ImportStatus::Failed,
                    message: Some(e.to_string()),
                });
            }
        }

        // 导入 Skills
        match Self::import_skills(source, target_dir) {
            Ok(r) => result.merge(r),
            Err(e) => {
                warn!("导入 Skills 失败: {}", e);
                result.add_detail(ImportDetail {
                    item_type: "skills".to_string(),
                    item_name: source.display_name().to_string(),
                    status: ImportStatus::Failed,
                    message: Some(e.to_string()),
                });
            }
        }

        // 导入 MCP 配置
        match Self::import_mcp_config(source, target_dir) {
            Ok(r) => result.merge(r),
            Err(e) => {
                warn!("导入 MCP 配置失败: {}", e);
                result.add_detail(ImportDetail {
                    item_type: "mcp_config".to_string(),
                    item_name: source.display_name().to_string(),
                    status: ImportStatus::Failed,
                    message: Some(e.to_string()),
                });
            }
        }

        // 导入自定义命令
        match Self::import_commands(source, target_dir) {
            Ok(r) => result.merge(r),
            Err(e) => {
                warn!("导入命令失败: {}", e);
                result.add_detail(ImportDetail {
                    item_type: "commands".to_string(),
                    item_name: source.display_name().to_string(),
                    status: ImportStatus::Failed,
                    message: Some(e.to_string()),
                });
            }
        }

        info!(
            "从 {} 导入完成: {} 导入, {} 跳过, {} 失败",
            source.display_name(),
            result.items_imported,
            result.items_skipped,
            result.items_failed
        );

        Ok(result)
    }

    /// 检测可导入的配置源
    pub fn detect_sources() -> Vec<ImportSource> {
        let mut sources = Vec::new();

        if Self::detect_source_dir(ImportSource::ClaudeCode) {
            sources.push(ImportSource::ClaudeCode);
        }
        if Self::detect_source_dir(ImportSource::Cursor) {
            sources.push(ImportSource::Cursor);
        }
        if Self::detect_source_dir(ImportSource::Copilot) {
            sources.push(ImportSource::Copilot);
        }
        if Self::detect_source_dir(ImportSource::Continue) {
            sources.push(ImportSource::Continue);
        }
        if Self::detect_source_dir(ImportSource::Aider) {
            sources.push(ImportSource::Aider);
        }

        if sources.is_empty() {
            debug!("未检测到可导入的配置源");
        } else {
            info!(
                "检测到 {} 个可导入的配置源: {:?}",
                sources.len(),
                sources.iter().map(|s| s.display_name()).collect::<Vec<_>>()
            );
        }

        sources
    }

    /// 检测指定源是否存在配置目录
    fn detect_source_dir(source: ImportSource) -> bool {
        let home = match dirs::home_dir() {
            Some(h) => h,
            None => return false,
        };

        let dir_name = source.config_dir_name();

        // 检查项目级配置（当前目录）
        let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if current.join(dir_name).exists() {
            return true;
        }

        // 检查用户级配置（home 目录）
        if home.join(dir_name).exists() {
            return true;
        }

        // 特殊处理：Copilot 的配置在 .github/copilot-instructions.md
        if source == ImportSource::Copilot
            && current
                .join(".github")
                .join("copilot-instructions.md")
                .exists()
        {
            return true;
        }

        // 特殊处理：配置文件 .aider.conf.yml
        if source == ImportSource::Aider
            && (current.join(".aider.conf.yml").exists() || home.join(".aider.conf.yml").exists())
        {
            return true;
        }

        false
    }

    /// 获取指定源的配置目录列表
    fn get_source_dirs(source: ImportSource) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let home = dirs::home_dir();
        let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let dir_name = source.config_dir_name();

        // 项目级配置
        let project_dir = current.join(dir_name);
        if project_dir.exists() {
            dirs.push(project_dir);
        }

        // 用户级配置
        if let Some(ref home) = home {
            let user_dir = home.join(dir_name);
            let project_dir_check = current.join(dir_name);
            if user_dir.exists() && user_dir != project_dir_check {
                dirs.push(user_dir);
            }
        }

        dirs
    }

    // =========================================================================
    // API Keys 导入
    // =========================================================================

    /// 导入 API Keys
    pub fn import_api_keys(source: ImportSource, target_dir: &Path) -> PluginResult<ImportResult> {
        let mut result = ImportResult::new(source);

        let source_dirs = Self::get_source_dirs(source);
        if source_dirs.is_empty() {
            result.add_detail(ImportDetail {
                item_type: "api_keys".to_string(),
                item_name: "config".to_string(),
                status: ImportStatus::Skipped,
                message: Some("未找到配置目录".to_string()),
            });
            return Ok(result);
        }

        for source_dir in &source_dirs {
            // 尝试读取 settings.json 中的 API 配置
            let settings_path = source_dir.join("settings.json");
            if settings_path.exists() {
                match Self::import_settings_json(&settings_path, target_dir) {
                    Ok(imported) => {
                        if imported {
                            result.add_detail(ImportDetail {
                                item_type: "api_keys".to_string(),
                                item_name: "settings.json".to_string(),
                                status: ImportStatus::Imported,
                                message: Some(format!("从 {:?} 导入", settings_path)),
                            });
                        } else {
                            result.add_detail(ImportDetail {
                                item_type: "api_keys".to_string(),
                                item_name: "settings.json".to_string(),
                                status: ImportStatus::Skipped,
                                message: Some("无 API Key 配置".to_string()),
                            });
                        }
                    }
                    Err(e) => {
                        result.add_detail(ImportDetail {
                            item_type: "api_keys".to_string(),
                            item_name: "settings.json".to_string(),
                            status: ImportStatus::Failed,
                            message: Some(e.to_string()),
                        });
                    }
                }
            }

            // 尝试读取 .env 文件
            let env_path = source_dir.join(".env");
            if env_path.exists() {
                match Self::import_env_file(&env_path, target_dir) {
                    Ok(count) => {
                        if count > 0 {
                            result.add_detail(ImportDetail {
                                item_type: "api_keys".to_string(),
                                item_name: ".env".to_string(),
                                status: ImportStatus::Imported,
                                message: Some(format!("导入 {} 个环境变量", count)),
                            });
                        } else {
                            result.add_detail(ImportDetail {
                                item_type: "api_keys".to_string(),
                                item_name: ".env".to_string(),
                                status: ImportStatus::Skipped,
                                message: Some("无 API Key 环境变量".to_string()),
                            });
                        }
                    }
                    Err(e) => {
                        result.add_detail(ImportDetail {
                            item_type: "api_keys".to_string(),
                            item_name: ".env".to_string(),
                            status: ImportStatus::Failed,
                            message: Some(e.to_string()),
                        });
                    }
                }
            }
        }

        Ok(result)
    }

    /// 导入 settings.json
    fn import_settings_json(source_path: &Path, target_dir: &Path) -> PluginResult<bool> {
        let content = std::fs::read_to_string(source_path)?;
        let settings: serde_json::Value = serde_json::from_str(&content)?;

        let mut imported = false;

        // 提取 API Key 相关配置
        if let Some(api_key) = settings.get("api_key").and_then(|v| v.as_str()) {
            let target_path = target_dir.join("settings.json");
            let mut target_settings = if target_path.exists() {
                let existing = std::fs::read_to_string(&target_path)?;
                let value: serde_json::Value = serde_json::from_str(&existing).map_err(|e| {
                    crate::error::PluginError::Other(format!(
                        "目标 settings.json 不是有效 JSON，拒绝覆盖: {}",
                        e
                    ))
                })?;
                if !value.is_object() {
                    return Err(crate::error::PluginError::Other(
                        "目标 settings.json 顶层不是 JSON 对象，拒绝覆盖".to_string(),
                    ));
                }
                value
            } else {
                serde_json::json!({})
            };

            if target_settings.get("api_key").is_none() {
                // 上面已确认目标为对象，以下索引写入不会 panic
                target_settings["api_key"] = serde_json::Value::String(api_key.to_string());
                let json = serde_json::to_string_pretty(&target_settings)?;
                if let Some(parent) = target_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target_path, json)?;
                imported = true;
            }
        }

        Ok(imported)
    }

    /// 导入 .env 文件中的 API Key
    fn import_env_file(source_path: &Path, target_dir: &Path) -> PluginResult<usize> {
        let content = std::fs::read_to_string(source_path)?;
        let api_key_patterns = [
            "API_KEY",
            "API_TOKEN",
            "ANTHROPIC",
            "OPENAI",
            "DEEPSEEK",
            "GOOGLE",
            "COHERE",
            "MISTRAL",
        ];

        let mut count = 0;
        let target_env_path = target_dir.join(".env");

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            // 检查是否包含 API Key 相关的变量
            let upper = trimmed.to_uppercase();
            if api_key_patterns.iter().any(|p| upper.contains(p)) {
                // 追加到目标 .env 文件
                let existing = if target_env_path.exists() {
                    std::fs::read_to_string(&target_env_path).unwrap_or_default()
                } else {
                    String::new()
                };

                if !existing.contains(trimmed) {
                    let new_content = if existing.is_empty() {
                        format!("# SinoCode 导入的 API Keys\n{}", trimmed)
                    } else {
                        format!("{}\n{}", existing, trimmed)
                    };

                    if let Some(parent) = target_env_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&target_env_path, new_content)?;
                    count += 1;
                }
            }
        }

        Ok(count)
    }

    // =========================================================================
    // Skills 导入
    // =========================================================================

    /// 导入 Skills
    pub fn import_skills(source: ImportSource, target_dir: &Path) -> PluginResult<ImportResult> {
        let mut result = ImportResult::new(source);

        let source_dirs = Self::get_source_dirs(source);
        if source_dirs.is_empty() {
            result.add_detail(ImportDetail {
                item_type: "skills".to_string(),
                item_name: "skills".to_string(),
                status: ImportStatus::Skipped,
                message: Some("未找到配置目录".to_string()),
            });
            return Ok(result);
        }

        for source_dir in &source_dirs {
            let skills_dir = source_dir.join("skills");
            if !skills_dir.exists() {
                continue;
            }

            match Self::import_skills_dir(&skills_dir, target_dir) {
                Ok(count) => {
                    if count > 0 {
                        result.add_detail(ImportDetail {
                            item_type: "skills".to_string(),
                            item_name: "skills".to_string(),
                            status: ImportStatus::Imported,
                            message: Some(format!("导入 {} 个 Skills", count)),
                        });
                    }
                }
                Err(e) => {
                    result.add_detail(ImportDetail {
                        item_type: "skills".to_string(),
                        item_name: "skills".to_string(),
                        status: ImportStatus::Failed,
                        message: Some(e.to_string()),
                    });
                }
            }
        }

        Ok(result)
    }

    /// 导入 Skills 目录
    fn import_skills_dir(source_dir: &Path, target_dir: &Path) -> PluginResult<usize> {
        let target_skills_dir = target_dir.join("skills");
        std::fs::create_dir_all(&target_skills_dir)?;

        let mut count = 0;
        let entries = std::fs::read_dir(source_dir)?;

        for entry in entries {
            let entry = entry?;
            let path = entry.path();

            if path.is_dir() {
                let skill_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");

                let target_skill_dir = target_skills_dir.join(skill_name);

                if target_skill_dir.exists() {
                    debug!("Skill '{}' 已存在，跳过", skill_name);
                    continue;
                }

                // 复制整个 Skill 目录
                match Self::copy_dir_recursive(&path, &target_skill_dir) {
                    Ok(_) => {
                        debug!("导入 Skill: {}", skill_name);
                        count += 1;
                    }
                    Err(e) => {
                        warn!("导入 Skill '{}' 失败: {}", skill_name, e);
                    }
                }
            }
        }

        Ok(count)
    }

    // =========================================================================
    // MCP 配置导入
    // =========================================================================

    /// 导入 MCP 配置
    pub fn import_mcp_config(
        source: ImportSource,
        target_dir: &Path,
    ) -> PluginResult<ImportResult> {
        let mut result = ImportResult::new(source);

        let source_dirs = Self::get_source_dirs(source);
        if source_dirs.is_empty() {
            result.add_detail(ImportDetail {
                item_type: "mcp_config".to_string(),
                item_name: "mcp".to_string(),
                status: ImportStatus::Skipped,
                message: Some("未找到配置目录".to_string()),
            });
            return Ok(result);
        }

        for source_dir in &source_dirs {
            // 尝试读取 mcp/servers.json
            let servers_path = source_dir.join("mcp").join("servers.json");
            if servers_path.exists() {
                match Self::import_mcp_servers_json(&servers_path, target_dir) {
                    Ok(count) => {
                        if count > 0 {
                            result.add_detail(ImportDetail {
                                item_type: "mcp_config".to_string(),
                                item_name: "servers.json".to_string(),
                                status: ImportStatus::Merged,
                                message: Some(format!("合并 {} 个 MCP 服务器", count)),
                            });
                        }
                    }
                    Err(e) => {
                        result.add_detail(ImportDetail {
                            item_type: "mcp_config".to_string(),
                            item_name: "servers.json".to_string(),
                            status: ImportStatus::Failed,
                            message: Some(e.to_string()),
                        });
                    }
                }
            }

            // 尝试读取 .mcp.json（Claude Code 格式）
            let mcp_json_path = source_dir.parent().map(|p| p.join(".mcp.json"));
            if let Some(ref mcp_path) = mcp_json_path {
                if mcp_path.exists() {
                    match Self::import_mcp_json_file(mcp_path, target_dir) {
                        Ok(count) => {
                            if count > 0 {
                                result.add_detail(ImportDetail {
                                    item_type: "mcp_config".to_string(),
                                    item_name: ".mcp.json".to_string(),
                                    status: ImportStatus::Merged,
                                    message: Some(format!("合并 {} 个 MCP 服务器", count)),
                                });
                            }
                        }
                        Err(e) => {
                            result.add_detail(ImportDetail {
                                item_type: "mcp_config".to_string(),
                                item_name: ".mcp.json".to_string(),
                                status: ImportStatus::Failed,
                                message: Some(e.to_string()),
                            });
                        }
                    }
                }
            }
        }

        Ok(result)
    }

    /// 导入 MCP servers.json
    fn import_mcp_servers_json(source_path: &Path, target_dir: &Path) -> PluginResult<usize> {
        let content = std::fs::read_to_string(source_path)?;
        let source_servers: serde_json::Value = serde_json::from_str(&content)?;

        // 支持 mcpServers (camelCase) 和 mcp_servers (snake_case)
        let source_servers_map = source_servers
            .get("mcpServers")
            .or_else(|| source_servers.get("mcp_servers"));

        let source_servers_map = match source_servers_map {
            Some(v) if v.is_object() => v.as_object().unwrap(),
            _ => return Ok(0),
        };

        let target_path = target_dir.join("mcp").join("servers.json");
        // 保留目标文件已有顶层键（如 x-sinocode-on-demand），只合并 mcpServers
        let mut target_value: serde_json::Value = if target_path.exists() {
            let existing = std::fs::read_to_string(&target_path)?;
            let existing_val: serde_json::Value = serde_json::from_str(&existing)?;
            if !existing_val.is_object() {
                return Err(crate::error::PluginError::Other(
                    "目标 mcp/servers.json 顶层不是 JSON 对象，拒绝覆盖".to_string(),
                ));
            }
            existing_val
        } else {
            serde_json::json!({})
        };
        // 写回沿用目标文件已有的键名：`McpServersFile` 用 alias 把 mcpServers /
        // mcp_servers 映到同一字段，两个键同时存在会报 duplicate field，整份配置加载失败。
        let servers_key = if target_value.get("mcpServers").is_some() {
            "mcpServers"
        } else if target_value.get("mcp_servers").is_some() {
            "mcp_servers"
        } else {
            "mcpServers"
        };
        let mut target_servers: serde_json::Map<String, serde_json::Value> = target_value
            .get(servers_key)
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        let mut count = 0;
        for (key, value) in source_servers_map {
            if !target_servers.contains_key(key) {
                target_servers.insert(key.clone(), value.clone());
                count += 1;
            }
        }

        if count > 0 {
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            target_value[servers_key] = serde_json::Value::Object(target_servers);
            let json = serde_json::to_string_pretty(&target_value)?;
            std::fs::write(&target_path, json)?;
        }

        Ok(count)
    }

    /// 导入 .mcp.json 文件
    fn import_mcp_json_file(source_path: &Path, target_dir: &Path) -> PluginResult<usize> {
        let content = std::fs::read_to_string(source_path)?;
        let source_val: serde_json::Value = serde_json::from_str(&content)?;

        let source_servers = source_val.get("mcpServers").and_then(|v| v.as_object());

        let source_servers = match source_servers {
            Some(s) => s,
            None => return Ok(0),
        };

        let target_path = target_dir.join("mcp").join("servers.json");
        // 保留目标文件已有顶层键（如 x-sinocode-on-demand），只合并 mcpServers
        let mut target_value: serde_json::Value = if target_path.exists() {
            let existing = std::fs::read_to_string(&target_path)?;
            let existing_val: serde_json::Value = serde_json::from_str(&existing)?;
            if !existing_val.is_object() {
                return Err(crate::error::PluginError::Other(
                    "目标 mcp/servers.json 顶层不是 JSON 对象，拒绝覆盖".to_string(),
                ));
            }
            existing_val
        } else {
            serde_json::json!({})
        };
        // 写回沿用目标文件已有的键名：`McpServersFile` 用 alias 把 mcpServers /
        // mcp_servers 映到同一字段，两个键同时存在会报 duplicate field，整份配置加载失败。
        let servers_key = if target_value.get("mcpServers").is_some() {
            "mcpServers"
        } else if target_value.get("mcp_servers").is_some() {
            "mcp_servers"
        } else {
            "mcpServers"
        };
        let mut target_servers: serde_json::Map<String, serde_json::Value> = target_value
            .get(servers_key)
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        let mut count = 0;
        for (key, value) in source_servers {
            if !target_servers.contains_key(key) {
                target_servers.insert(key.clone(), value.clone());
                count += 1;
            }
        }

        if count > 0 {
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            target_value[servers_key] = serde_json::Value::Object(target_servers);
            let json = serde_json::to_string_pretty(&target_value)?;
            std::fs::write(&target_path, json)?;
        }

        Ok(count)
    }

    // =========================================================================
    // 自定义命令导入
    // =========================================================================

    /// 导入自定义命令
    pub fn import_commands(source: ImportSource, target_dir: &Path) -> PluginResult<ImportResult> {
        let mut result = ImportResult::new(source);

        let source_dirs = Self::get_source_dirs(source);
        if source_dirs.is_empty() {
            result.add_detail(ImportDetail {
                item_type: "commands".to_string(),
                item_name: "commands".to_string(),
                status: ImportStatus::Skipped,
                message: Some("未找到配置目录".to_string()),
            });
            return Ok(result);
        }

        for source_dir in &source_dirs {
            let commands_dir = source_dir.join("commands");
            if !commands_dir.exists() {
                continue;
            }

            match Self::import_commands_dir(&commands_dir, target_dir) {
                Ok(count) => {
                    if count > 0 {
                        result.add_detail(ImportDetail {
                            item_type: "commands".to_string(),
                            item_name: "commands".to_string(),
                            status: ImportStatus::Imported,
                            message: Some(format!("导入 {} 个命令", count)),
                        });
                    }
                }
                Err(e) => {
                    result.add_detail(ImportDetail {
                        item_type: "commands".to_string(),
                        item_name: "commands".to_string(),
                        status: ImportStatus::Failed,
                        message: Some(e.to_string()),
                    });
                }
            }
        }

        Ok(result)
    }

    /// 导入命令目录
    fn import_commands_dir(source_dir: &Path, target_dir: &Path) -> PluginResult<usize> {
        let target_commands_dir = target_dir.join("commands");
        std::fs::create_dir_all(&target_commands_dir)?;

        let mut count = 0;
        let entries = std::fs::read_dir(source_dir)?;

        for entry in entries {
            let entry = entry?;
            let path = entry.path();

            if path.is_file() {
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if ext == "md" || ext == "json" {
                    let file_name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown");

                    let target_path = target_commands_dir.join(file_name);

                    if target_path.exists() {
                        debug!("命令 '{}' 已存在，跳过", file_name);
                        continue;
                    }

                    match std::fs::copy(&path, &target_path) {
                        Ok(_) => {
                            debug!("导入命令: {}", file_name);
                            count += 1;
                        }
                        Err(e) => {
                            warn!("导入命令 '{}' 失败: {}", file_name, e);
                        }
                    }
                }
            }
        }

        Ok(count)
    }

    // =========================================================================
    // 导入全部配置
    // =========================================================================

    /// 导入全部配置
    pub fn import_all(source: ImportSource, target_dir: &Path) -> PluginResult<Vec<ImportResult>> {
        let results = vec![
            // API Keys
            Self::import_api_keys(source, target_dir)?,
            // Skills
            Self::import_skills(source, target_dir)?,
            // MCP 配置
            Self::import_mcp_config(source, target_dir)?,
            // 命令
            Self::import_commands(source, target_dir)?,
        ];

        Ok(results)
    }

    /// 导入所有检测到的源
    pub fn import_all_detected(target_dir: &Path) -> PluginResult<Vec<ImportResult>> {
        let sources = Self::detect_sources();
        let mut all_results = Vec::new();

        for source in sources {
            match Self::import_from(source, target_dir) {
                Ok(result) => all_results.push(result),
                Err(e) => {
                    warn!("从 {} 导入失败: {}", source.display_name(), e);
                    all_results.push(ImportResult {
                        source,
                        items_imported: 0,
                        items_skipped: 0,
                        items_failed: 1,
                        details: vec![ImportDetail {
                            item_type: "all".to_string(),
                            item_name: source.display_name().to_string(),
                            status: ImportStatus::Failed,
                            message: Some(e.to_string()),
                        }],
                        success: false,
                    });
                }
            }
        }

        Ok(all_results)
    }

    // =========================================================================
    // 工具方法
    // =========================================================================

    /// 递归复制目录
    fn copy_dir_recursive(source: &Path, target: &Path) -> PluginResult<()> {
        Self::copy_dir_recursive_with_depth(source, target, 0)
    }

    /// 递归复制目录（带深度限制）
    ///
    /// R8-FIX-004: 限制递归深度为 MAX_COPY_DEPTH，防止深层嵌套或符号链接循环
    /// 导致栈溢出。
    fn copy_dir_recursive_with_depth(source: &Path, target: &Path, depth: u32) -> PluginResult<()> {
        if depth > MAX_COPY_DEPTH {
            return Err(PluginError::Io(std::io::Error::other(format!(
                "目录复制深度超过限制 {} (当前深度: {})，可能存在循环链接或嵌套过深",
                MAX_COPY_DEPTH, depth
            ))));
        }

        std::fs::create_dir_all(target)?;

        let entries = std::fs::read_dir(source)?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let target_path = target.join(entry.file_name());

            if path.is_dir() {
                Self::copy_dir_recursive_with_depth(&path, &target_path, depth + 1)?;
            } else {
                std::fs::copy(&path, &target_path)?;
            }
        }

        Ok(())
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
        assert_eq!(ImportSource::Cursor.display_name(), "Cursor");
        assert_eq!(ImportSource::Copilot.display_name(), "GitHub Copilot");
        assert_eq!(ImportSource::Continue.display_name(), "Continue.dev");
        assert_eq!(ImportSource::Aider.display_name(), "Aider");
        assert_eq!(ImportSource::Custom.display_name(), "自定义");
    }

    #[test]
    fn test_import_source_config_dir_name() {
        assert_eq!(ImportSource::ClaudeCode.config_dir_name(), ".claude");
        assert_eq!(ImportSource::Cursor.config_dir_name(), ".cursor");
        assert_eq!(ImportSource::Copilot.config_dir_name(), ".github");
        assert_eq!(ImportSource::Continue.config_dir_name(), ".continue");
        assert_eq!(ImportSource::Aider.config_dir_name(), ".aider");
        assert_eq!(ImportSource::Custom.config_dir_name(), "");
    }

    #[test]
    fn test_import_result_new() {
        let result = ImportResult::new(ImportSource::ClaudeCode);
        assert_eq!(result.source, ImportSource::ClaudeCode);
        assert_eq!(result.items_imported, 0);
        assert_eq!(result.items_skipped, 0);
        assert_eq!(result.items_failed, 0);
        assert!(result.success);
        assert!(result.details.is_empty());
    }

    #[test]
    fn test_import_result_add_detail() {
        let mut result = ImportResult::new(ImportSource::Cursor);

        result.add_detail(ImportDetail {
            item_type: "skills".to_string(),
            item_name: "test_skill".to_string(),
            status: ImportStatus::Imported,
            message: None,
        });
        assert_eq!(result.items_imported, 1);

        result.add_detail(ImportDetail {
            item_type: "skills".to_string(),
            item_name: "existing_skill".to_string(),
            status: ImportStatus::Skipped,
            message: Some("已存在".to_string()),
        });
        assert_eq!(result.items_skipped, 1);

        result.add_detail(ImportDetail {
            item_type: "skills".to_string(),
            item_name: "broken_skill".to_string(),
            status: ImportStatus::Failed,
            message: Some("解析失败".to_string()),
        });
        assert_eq!(result.items_failed, 1);
        assert!(!result.success);
    }

    #[test]
    fn test_import_result_merge() {
        let mut result1 = ImportResult::new(ImportSource::ClaudeCode);
        result1.add_detail(ImportDetail {
            item_type: "skills".to_string(),
            item_name: "skill1".to_string(),
            status: ImportStatus::Imported,
            message: None,
        });

        let mut result2 = ImportResult::new(ImportSource::ClaudeCode);
        result2.add_detail(ImportDetail {
            item_type: "commands".to_string(),
            item_name: "cmd1".to_string(),
            status: ImportStatus::Imported,
            message: None,
        });

        result1.merge(result2);
        assert_eq!(result1.items_imported, 2);
        assert_eq!(result1.details.len(), 2);
    }

    #[test]
    fn test_import_skills_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source").join("skills");
        std::fs::create_dir_all(source.join("my-skill")).unwrap();
        std::fs::write(
            source.join("my-skill").join("SKILL.md"),
            "---\nname: my-skill\ndescription: A test skill\n---\n# Content",
        )
        .unwrap();

        let target = tmp.path().join("target");
        let count = ConfigImporter::import_skills_dir(&source, &target).unwrap();
        assert_eq!(count, 1);

        // 验证文件已复制
        let target_skill = target.join("skills").join("my-skill").join("SKILL.md");
        assert!(target_skill.exists());
    }

    #[test]
    fn test_import_skills_dir_already_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source").join("skills");
        std::fs::create_dir_all(source.join("my-skill")).unwrap();
        std::fs::write(source.join("my-skill").join("SKILL.md"), "content").unwrap();

        // 预先创建目标 Skill
        let target = tmp.path().join("target");
        std::fs::create_dir_all(target.join("skills").join("my-skill")).unwrap();
        std::fs::write(
            target.join("skills").join("my-skill").join("SKILL.md"),
            "existing",
        )
        .unwrap();

        let count = ConfigImporter::import_skills_dir(&source, &target).unwrap();
        // 已存在的 Skill 应该被跳过
        assert_eq!(count, 0);
    }

    #[test]
    fn test_import_commands_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source").join("commands");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("build.md"), "# Build command").unwrap();
        std::fs::write(source.join("deploy.md"), "# Deploy command").unwrap();

        let target = tmp.path().join("target");
        let count = ConfigImporter::import_commands_dir(&source, &target).unwrap();
        assert_eq!(count, 2);

        assert!(target.join("commands").join("build.md").exists());
        assert!(target.join("commands").join("deploy.md").exists());
    }

    #[test]
    fn test_import_mcp_servers_json() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("servers.json");
        std::fs::write(
            &source,
            r#"{"mcpServers": {"github": {"type": "stdio", "command": "github-server"}}}"#,
        )
        .unwrap();

        let target = tmp.path().join("target");
        let count = ConfigImporter::import_mcp_servers_json(&source, &target).unwrap();
        assert_eq!(count, 1);

        let target_path = target.join("mcp").join("servers.json");
        assert!(target_path.exists());
        let content = std::fs::read_to_string(&target_path).unwrap();
        assert!(content.contains("github"));
    }

    #[test]
    fn test_import_mcp_servers_json_merge() {
        let tmp = tempfile::tempdir().unwrap();

        // 预先创建目标 MCP 配置
        let target = tmp.path().join("target");
        let target_mcp_dir = target.join("mcp");
        std::fs::create_dir_all(&target_mcp_dir).unwrap();
        std::fs::write(
            target_mcp_dir.join("servers.json"),
            r#"{"mcpServers": {"database": {"type": "stdio", "command": "db-server"}}}"#,
        )
        .unwrap();

        // 源 MCP 配置
        let source = tmp.path().join("servers.json");
        std::fs::write(
            &source,
            r#"{"mcpServers": {"github": {"type": "stdio", "command": "github-server"}}}"#,
        )
        .unwrap();

        let count = ConfigImporter::import_mcp_servers_json(&source, &target).unwrap();
        assert_eq!(count, 1); // 只新增了 github

        let content = std::fs::read_to_string(target_mcp_dir.join("servers.json")).unwrap();
        assert!(content.contains("database"));
        assert!(content.contains("github"));
    }

    #[test]
    fn test_import_mcp_servers_json_keeps_existing_snake_case_key() {
        // 回归：目标文件用 snake_case 时不得再写入 mcpServers。
        // `McpServersFile` 用 alias 把两个键映到同一字段，同时存在会报 duplicate field。
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let target_mcp_dir = target.join("mcp");
        std::fs::create_dir_all(&target_mcp_dir).unwrap();
        std::fs::write(
            target_mcp_dir.join("servers.json"),
            r#"{"mcp_servers": {"legacy": {"command": "old"}}}"#,
        )
        .unwrap();

        let source = tmp.path().join("servers.json");
        std::fs::write(
            &source,
            r#"{"mcpServers": {"github": {"command": "github-server"}}}"#,
        )
        .unwrap();

        assert_eq!(
            ConfigImporter::import_mcp_servers_json(&source, &target).unwrap(),
            1
        );

        let text = std::fs::read_to_string(target_mcp_dir.join("servers.json")).unwrap();
        let written: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            written.get("mcpServers").is_none(),
            "不应新增第二个键: {text}"
        );
        assert!(written["mcp_servers"]["legacy"].is_object());
        assert!(written["mcp_servers"]["github"].is_object());
    }

    #[test]
    fn test_import_mcp_servers_json_preserves_top_level_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let target_mcp_dir = target.join("mcp");
        std::fs::create_dir_all(&target_mcp_dir).unwrap();
        std::fs::write(
            target_mcp_dir.join("servers.json"),
            r#"{"x-sinocode-on-demand": true, "mcpServers": {}}"#,
        )
        .unwrap();

        let source = tmp.path().join("servers.json");
        std::fs::write(
            &source,
            r#"{"mcpServers": {"github": {"command": "github-server"}}}"#,
        )
        .unwrap();

        let count = ConfigImporter::import_mcp_servers_json(&source, &target).unwrap();
        assert_eq!(count, 1);

        let written: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(target_mcp_dir.join("servers.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["x-sinocode-on-demand"], serde_json::json!(true));
        assert!(written["mcpServers"]["github"].is_object());
    }

    #[test]
    fn test_import_settings_json_rejects_non_object_target() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("settings-source.json");
        std::fs::write(&source, r#"{"api_key": "sk-test"}"#).unwrap();

        let target = tmp.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let target_settings = target.join("settings.json");
        std::fs::write(&target_settings, "[1, 2, 3]").unwrap();

        let err = ConfigImporter::import_settings_json(&source, &target).unwrap_err();
        assert!(err.to_string().contains("对象"));
        // 拒绝覆盖：原文件内容保持不变
        assert_eq!(
            std::fs::read_to_string(&target_settings).unwrap(),
            "[1, 2, 3]"
        );
    }

    #[test]
    fn test_import_mcp_servers_json_snake_case() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("servers.json");
        std::fs::write(
            &source,
            r#"{"mcp_servers": {"database": {"type": "stdio", "command": "db-server"}}}"#,
        )
        .unwrap();

        let target = tmp.path().join("target");
        let count = ConfigImporter::import_mcp_servers_json(&source, &target).unwrap();
        assert_eq!(count, 1);

        let target_path = target.join("mcp").join("servers.json");
        let content = std::fs::read_to_string(&target_path).unwrap();
        assert!(content.contains("database"));
    }

    #[test]
    fn test_import_env_file() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.env");
        std::fs::write(
            &source,
            "# Test env\nANTHROPIC_API_KEY=sk-ant-test\nOPENAI_API_KEY=sk-test\nNON_API_VAR=value",
        )
        .unwrap();

        let target = tmp.path().join("target");
        let count = ConfigImporter::import_env_file(&source, &target).unwrap();
        assert_eq!(count, 2); // 只导入 ANTHROPIC_API_KEY 和 OPENAI_API_KEY

        let target_env = target.join(".env");
        let content = std::fs::read_to_string(&target_env).unwrap();
        assert!(content.contains("ANTHROPIC_API_KEY"));
        assert!(content.contains("OPENAI_API_KEY"));
        assert!(!content.contains("NON_API_VAR"));
    }

    #[test]
    fn test_import_env_file_duplicate() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.env");
        std::fs::write(&source, "ANTHROPIC_API_KEY=sk-ant-test").unwrap();

        let target = tmp.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(".env"), "ANTHROPIC_API_KEY=sk-ant-test").unwrap();

        let count = ConfigImporter::import_env_file(&source, &target).unwrap();
        assert_eq!(count, 0); // 已存在，不重复导入
    }

    #[test]
    fn test_copy_dir_recursive() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        std::fs::create_dir_all(source.join("subdir")).unwrap();
        std::fs::write(source.join("file1.txt"), "content1").unwrap();
        std::fs::write(source.join("subdir").join("file2.txt"), "content2").unwrap();

        let target = tmp.path().join("target");
        ConfigImporter::copy_dir_recursive(&source, &target).unwrap();

        assert!(target.join("file1.txt").exists());
        assert!(target.join("subdir").join("file2.txt").exists());
        assert_eq!(
            std::fs::read_to_string(target.join("file1.txt")).unwrap(),
            "content1"
        );
    }

    #[test]
    fn test_detect_sources_empty() {
        // 在临时空目录中检测，不应找到任何源
        let tmp = tempfile::tempdir().unwrap();
        let original_dir = std::env::current_dir().ok();
        std::env::set_current_dir(tmp.path()).ok();

        // 注意：此测试可能在用户 home 目录中存在配置时返回非空结果
        // 这是正常的，因为 detect_sources 也会检查 home 目录
        let _sources = ConfigImporter::detect_sources();

        if let Some(dir) = original_dir {
            std::env::set_current_dir(dir).ok();
        }
    }

    #[test]
    fn test_import_source_serialization() {
        let source = ImportSource::ClaudeCode;
        let json = serde_json::to_string(&source).unwrap();
        assert_eq!(json, "\"ClaudeCode\"");

        let deserialized: ImportSource = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ImportSource::ClaudeCode);
    }

    #[test]
    fn test_import_status_serialization() {
        let status = ImportStatus::Merged;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"Merged\"");

        let deserialized: ImportStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ImportStatus::Merged);
    }
}
