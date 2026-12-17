// =============================================================================
// SinoCode Sandbox - 沙箱配置
// =============================================================================

use crate::os_sandbox::OsSandboxConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

/// 审批策略
///
/// 与 DSH 的 `ApprovalPolicy` 语义对齐：`ask` 走应答者链路，`never` 在**派发
/// 应答者之前**确定性地拒绝所有需要审批的操作——即使 GUI/CLI 已注入 notifier
/// 也不会弹窗。这样无人值守环境不会静默放行，交互环境也不会绕过显式策略。
///
/// 默认 `Ask`，保持既有行为不变；切换为 `Never` 会改变 GUI/CLI/headless 的行为，
/// 因此需要显式开启（配置字段或 `SINOCODE_APPROVAL_POLICY=never`）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// 交给应答者；无应答者时按既有策略回退（兼容）
    #[default]
    Ask,
    /// 不询问任何应答者，所有需审批的操作直接拒绝（fail-closed，权威策略）
    Never,
}

impl ApprovalPolicy {
    /// 从配置/环境变量文本解析；未知值返回 `None`，由调用方决定是否告警。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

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

    /// 无应答者时的审批策略（默认 `ask`）
    #[serde(default)]
    pub approval_policy: ApprovalPolicy,

    /// OS 级沙箱配置
    #[serde(default)]
    pub os_sandbox: OsSandboxConfig,
}

impl SandboxConfig {
    /// 把 `allowed_paths` 里的相对形态解析成绝对路径（`"."` / 空路径 → 当前工作目录）
    ///
    /// `PermissionManager::check_file_path` 拿白名单与工具目标做**路径前缀**比较，
    /// 而它内部的 `normalize_path` 只去 `.` 组件、不补工作目录。相对白名单留在
    /// 原地有两种坏结果：
    /// - `"."` 规范化成空串，命中「空 = 放开一切」的短路 → 严格模式的路径限制
    ///   整体失效（项目外的绝对路径也一并放行）；
    /// - 别的相对形态与模型给的绝对路径永不匹配，或绝对白名单与模型给的相对
    ///   路径永不匹配 → 项目内的正常读写被误判为越界硬拒。
    ///
    /// 装配守卫时统一成绝对口径（`SandboxGuard::new` / `PermissionManager::new`
    /// 都会调用），调用方不必各自处理。已是绝对路径的条目原样保留，故幂等。
    pub fn absolutize_allowed_paths(&mut self) {
        if self.allowed_paths.iter().all(|p| p.is_absolute()) {
            return;
        }
        let base = std::env::current_dir().unwrap_or_default();
        for path in &mut self.allowed_paths {
            if !path.is_absolute() {
                *path = base.join(&*path);
            }
        }
    }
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
                // #13：独立凭证文件（<SINOCODE_HOME>/credentials.toml）
                set.insert("credentials.toml".to_string());
                set
            },
            allowed_domains: vec![
                "api.openai.com".to_string(),
                "api.anthropic.com".to_string(),
                "github.com".to_string(),
                "api.deepseek.com".to_string(),
                "dashscope.aliyuncs.com".to_string(),
                "open.bigmodel.cn".to_string(),
                "qianfan.baidubce.com".to_string(),
                "openrouter.ai".to_string(),
                "api.groq.com".to_string(),
                "localhost".to_string(),
                "127.0.0.1".to_string(),
                "gitee.com".to_string(),
                "raw.githubusercontent.com".to_string(),
                "objects.githubusercontent.com".to_string(),
            ],
            // R7.3c: 默认白名单包含相对安全的开发工具命令与脚本解释器。
            // 仍被排除的高危命令（docker/ssh/scp/curl/wget/find/chmod/cmd）：
            //   - docker/docker-compose: 可挂载主机文件系统逃逸沙箱
            //   - ssh/scp: 可远程执行/传输，绕过本机沙箱
            //   - curl/wget: 可下载任意文件（已有 http_request/web_fetch 工具替代）
            //   - find: -exec/-delete 可执行任意命令（已有 search_files/grep 工具替代）
            //   - chmod: 修改文件权限
            //   - cmd: 原始 shell，绕过白名单
            // 脚本解释器（pwsh/powershell/bash/sh）与 python/node 同理：用于执行
            // Agent 自己 write_file 生成的 .ps1/.sh 脚本（批量/复杂操作），
            // 灾难性命令仍由 is_catastrophic_command 与执行层 is_dangerous_command 精确拦截。
            // 用户如有需要可在配置文件中显式添加
            allowed_commands: vec![
                "ls".to_string(),
                "cat".to_string(),
                "grep".to_string(),
                "git".to_string(),
                "cargo".to_string(),
                "npm".to_string(),
                "python".to_string(),
                "node".to_string(),
                "make".to_string(),
                "pnpm".to_string(),
                "yarn".to_string(),
                "npx".to_string(),
                "pip".to_string(),
                "pip3".to_string(),
                "python3".to_string(),
                "rustc".to_string(),
                "rustup".to_string(),
                "rustfmt".to_string(),
                "clippy-driver".to_string(),
                "cargo-clippy".to_string(),
                "tsc".to_string(),
                "eslint".to_string(),
                "prettier".to_string(),
                "vitest".to_string(),
                "jest".to_string(),
                "pytest".to_string(),
                "go".to_string(),
                "java".to_string(),
                "javac".to_string(),
                "mvn".to_string(),
                "gradle".to_string(),
                "mkdir".to_string(),
                "rmdir".to_string(),
                "cp".to_string(),
                "mv".to_string(),
                "touch".to_string(),
                "echo".to_string(),
                "head".to_string(),
                "tail".to_string(),
                "wc".to_string(),
                "which".to_string(),
                "where".to_string(),
                "type".to_string(),
                "sort".to_string(),
                "uniq".to_string(),
                "diff".to_string(),
                "cd".to_string(),
                "pwd".to_string(),
                "env".to_string(),
                "set".to_string(),
                "tasklist".to_string(),
                "pwsh".to_string(),
                "powershell".to_string(),
                "bash".to_string(),
                "sh".to_string(),
            ],
            // v1.0.646：默认黑名单与灾难性硬底线同口径。裸 `dd if=` 会误伤
            // `dd if=file of=backup` 这类日常备份，整盘 dd 由 is_catastrophic_command
            // 的 of=/dev/sdX 判定拦截，不再进默认黑名单。
            forbidden_commands: vec![
                "rm -rf /".to_string(),
                "mkfs".to_string(),
                ":(){ :|:& };:".to_string(), // fork bomb
            ],
            network_enabled: true,
            strict_mode: false,
            max_file_read_size: 10 * 1024 * 1024, // 10MB
            command_timeout_secs: 120,
            approval_policy: ApprovalPolicy::default(),
            os_sandbox: OsSandboxConfig::default(),
        }
    }
}
