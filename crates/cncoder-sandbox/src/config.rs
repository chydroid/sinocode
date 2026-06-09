// =============================================================================
// CnCoder Sandbox - 沙箱配置
// =============================================================================

use crate::os_sandbox::OsSandboxConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

/// 沙箱配置
///
/// 定义 Agent 的运行环境限制，包括文件系统、网络、进程等。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxConfig {
    /// 允许读写的目录列表
    pub allowed_paths: Vec<PathBuf>,

    /// 受保护的文件（完全禁止访问）
    pub protected_files: HashSet<String>,

    /// 允许访问的网络域名
    pub allowed_domains: Vec<String>,

    /// 允许执行的命令白名单
    pub allowed_commands: Vec<String>,

    /// 禁止的命令（即使在白名单中）
    pub forbidden_commands: Vec<String>,

    /// 是否启用网络访问
    pub network_enabled: bool,

    /// 是否严格模式（所有操作需显式授权）
    pub strict_mode: bool,

    /// 最大文件读取大小（字节）
    pub max_file_read_size: usize,

    /// 命令执行超时（秒）
    pub command_timeout_secs: u64,

    /// OS 级沙箱配置
    #[serde(default)]
    pub os_sandbox: OsSandboxConfig,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            allowed_paths: vec![PathBuf::from(".")],
            protected_files: {
                let mut set = HashSet::new();
                set.insert(".env".to_string());
                set.insert(".git/config".to_string());
                set.insert(".ssh/".to_string());
                set.insert(".aws/".to_string());
                set
            },
            allowed_domains: vec![
                "api.openai.com".to_string(),
                "api.anthropic.com".to_string(),
                "github.com".to_string(),
            ],
            allowed_commands: vec![
                "ls".to_string(), "cat".to_string(), "grep".to_string(),
                "git".to_string(), "cargo".to_string(), "npm".to_string(),
                "python".to_string(), "node".to_string(), "make".to_string(),
            ],
            forbidden_commands: vec![
                "rm -rf /".to_string(), "mkfs".to_string(), "dd".to_string(),
                ":(){ :|:& };:".to_string(), // fork bomb
            ],
            network_enabled: true,
            strict_mode: false,
            max_file_read_size: 10 * 1024 * 1024, // 10MB
            command_timeout_secs: 120,
            os_sandbox: OsSandboxConfig::default(),
        }
    }
}