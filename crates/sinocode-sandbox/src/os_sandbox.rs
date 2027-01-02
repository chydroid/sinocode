// =============================================================================
// SinoCode Sandbox - OS 级沙箱隔离
// =============================================================================
// 提供 OS 级别的进程隔离，限制子进程的文件系统、网络等资源访问。
//
// 平台支持：
//   Linux:   bubblewrap (bwrap) - namespace/seccomp 隔离
//   macOS:   sandbox-exec (Seatbelt) - 策略文件隔离
//   Windows: 降级为进程级限制（超时控制）
//
// 当 OS 沙箱不可用时：
//   - strict_mode=false（默认）：自动降级为直接执行，记录 warn 日志
//   - strict_mode=true：拒绝执行，返回错误，防止在无隔离环境下运行不可信代码
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::Path;
use tracing::info;

/// 未配置 `wall_clock_timeout_secs` 时的默认壁钟超时（秒）。
///
/// 与 `run_command` 的 8 小时执行上限对齐：OS 沙箱不应比工具本身更早杀掉
/// 仍在正常推进的长构建/科学计算。仍可由配置项显式调小。
const DEFAULT_WALL_CLOCK_TIMEOUT_SECS: u64 = 8 * 60 * 60;
#[cfg(target_os = "linux")]
use tracing::{debug, warn};

// =============================================================================
// OS 沙箱配置
// =============================================================================

/// OS 沙箱配置
///
/// 定义 OS 级沙箱的隔离策略，包括文件系统访问、网络、资源限制等。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsSandboxConfig {
    /// 是否启用 OS 级沙箱
    #[serde(default)]
    pub enabled: bool,
    /// 允许读写的目录
    #[serde(default)]
    pub writable_dirs: Vec<String>,
    /// 只读目录
    #[serde(default)]
    pub readonly_dirs: Vec<String>,
    /// 禁止访问的目录
    #[serde(default)]
    pub denied_dirs: Vec<String>,
    /// 允许的网络访问
    #[serde(default)]
    pub network: NetworkPolicy,
    /// 内存限制（MB）
    pub memory_limit_mb: Option<u32>,
    /// CPU 时间限制（秒）—— 仅限制进程实际占用 CPU 的时间，不限制 I/O 等待
    ///
    /// 注意：与 `wall_clock_timeout_secs` 语义不同。一个 `sleep 60` 命令
    /// CPU 时间≈0 但壁钟时间=60秒。
    pub cpu_time_limit_secs: Option<u32>,
    /// 壁钟超时（秒）—— 限制命令总执行时间，无论 CPU 占用多少
    ///
    /// R7-BUG-008 修复：原实现将 `cpu_time_limit_secs` 同时用作 CPU 时间限制
    /// 和壁钟超时，导致 sleep/IO 密集命令被过早终止。新增此字段分离两种语义。
    /// None 时回退到 `cpu_time_limit_secs`，再 None 时使用默认 8 小时（与 run_command 上限对齐）。
    #[serde(default)]
    pub wall_clock_timeout_secs: Option<u32>,
    /// 严格模式：沙箱不可用时拒绝执行而非静默降级
    ///
    /// 安全考量：当 `enabled=true` 但平台不支持沙箱（如 bwrap 缺失）时，
    /// - `strict_mode=false`（默认）：静默降级为直接执行，记录 warn 日志
    /// - `strict_mode=true`：返回错误，拒绝执行，防止在无隔离环境下运行不可信代码
    #[serde(default)]
    pub strict_mode: bool,
}

impl Default for OsSandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            writable_dirs: vec![],
            readonly_dirs: vec![],
            denied_dirs: vec![],
            network: NetworkPolicy::Disabled,
            memory_limit_mb: None,
            cpu_time_limit_secs: None,
            wall_clock_timeout_secs: None,
            strict_mode: false,
        }
    }
}

/// 网络访问策略
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// 完全禁止网络
    #[default]
    Disabled,
    /// 允许特定主机
    AllowedHosts(Vec<String>),
    /// 允许所有网络
    Full,
}

// =============================================================================
// 沙箱执行输出
// =============================================================================

/// 沙箱执行输出
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxOutput {
    /// 标准输出
    pub stdout: String,
    /// 标准错误
    pub stderr: String,
    /// 退出码
    pub exit_code: Option<i32>,
    /// 是否超时
    pub timed_out: bool,
}

// =============================================================================
// 沙箱错误
// =============================================================================

/// 沙箱执行错误
#[derive(Debug, thiserror::Error)]
pub enum OsSandboxError {
    /// 执行错误
    #[error("执行错误: {0}")]
    ExecutionError(String),
    /// 配置错误
    #[error("配置错误: {0}")]
    ConfigError(String),
}

// =============================================================================
// 核心执行函数
// =============================================================================

/// 解析有效壁钟超时（秒）：优先 `wall_clock_timeout_secs`，回退
/// `cpu_time_limit_secs`，再 None 用默认 8 小时（与其它沙箱分支同口径）。
fn effective_wall_clock_timeout_secs(config: &OsSandboxConfig) -> u64 {
    config
        .wall_clock_timeout_secs
        .or(config.cpu_time_limit_secs)
        .map(|s| s as u64)
        .unwrap_or(DEFAULT_WALL_CLOCK_TIMEOUT_SECS)
}

/// 在 OS 沙箱中执行命令
///
/// 根据当前平台选择合适的沙箱实现：
/// - Linux: bubblewrap (bwrap)
/// - macOS: sandbox-exec (Seatbelt)
/// - Windows: 进程级限制（降级方案）
///
/// 如果 OS 沙箱未启用（`config.enabled == false`），直接执行命令。
pub async fn execute_in_sandbox(
    config: &OsSandboxConfig,
    command: &str,
    args: &[&str],
    working_dir: &Path,
) -> Result<SandboxOutput, OsSandboxError> {
    if !config.enabled {
        // 未启用 OS 沙箱，直接执行
        return execute_directly(
            command,
            args,
            working_dir,
            effective_wall_clock_timeout_secs(config),
        )
        .await;
    }

    info!(
        "OS 沙箱执行: {} {} (工作目录: {})",
        command,
        args.join(" "),
        working_dir.display()
    );

    #[cfg(target_os = "linux")]
    {
        execute_with_bubblewrap(config, command, args, working_dir).await
    }

    #[cfg(target_os = "macos")]
    {
        execute_with_seatbelt(config, command, args, working_dir).await
    }

    #[cfg(target_os = "windows")]
    {
        execute_with_process_limits(config, command, args, working_dir).await
    }

    // 对于其他平台（如 wasm 等），直接执行
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        execute_directly(
            command,
            args,
            working_dir,
            effective_wall_clock_timeout_secs(config),
        )
        .await
    }
}

// =============================================================================
// Linux: bubblewrap 执行
// =============================================================================

#[cfg(target_os = "linux")]
async fn execute_with_bubblewrap(
    config: &OsSandboxConfig,
    command: &str,
    args: &[&str],
    working_dir: &Path,
) -> Result<SandboxOutput, OsSandboxError> {
    // 检查 bwrap 是否可用
    if which::which("bwrap").is_err() {
        if config.strict_mode {
            // 严格模式：沙箱不可用时拒绝执行，防止在无隔离环境下运行不可信代码
            return Err(OsSandboxError::ConfigError(
                "bwrap 不可用且 strict_mode=true，拒绝在无沙箱环境下执行命令".to_string(),
            ));
        }
        warn!("bwrap 不可用，降级为直接执行（strict_mode=false）");
        return execute_directly(
            command,
            args,
            working_dir,
            effective_wall_clock_timeout_secs(config),
        )
        .await;
    }

    let mut bwrap_args = vec!["--unshare-all".to_string(), "--die-with-parent".to_string()];

    // R7-BUG-012 修复：校验 writable_dirs / readonly_dirs / denied_dirs 路径，
    // 防止配置中包含 ".." 或相对路径逃逸导致 bwrap 挂载项目外目录。
    // 要求所有目录必须是绝对路径且规范化后不含 ".."。
    let validate_dir = |dir: &str| -> Result<(), OsSandboxError> {
        let p = std::path::Path::new(dir);
        if !p.is_absolute() {
            return Err(OsSandboxError::ConfigError(format!(
                "沙箱目录配置必须是绝对路径: {}",
                dir
            )));
        }
        // 规范化后与原路径比较，若不同说明含 ".." 或 "." 等相对组件
        let canonical = p.canonicalize().map_err(|e| {
            OsSandboxError::ConfigError(format!("沙箱目录不存在或无法访问: {} ({})", dir, e))
        })?;
        if canonical != p {
            return Err(OsSandboxError::ConfigError(format!(
                "沙箱目录配置包含 '..' 或 '.' 相对组件，请使用规范化绝对路径: {} -> {}",
                dir,
                canonical.display()
            )));
        }
        Ok(())
    };
    for dir in &config.writable_dirs {
        validate_dir(dir)?;
    }
    for dir in &config.readonly_dirs {
        validate_dir(dir)?;
    }
    for dir in &config.denied_dirs {
        validate_dir(dir)?;
    }

    // 挂载项目目录为可写
    for dir in &config.writable_dirs {
        bwrap_args.push("--bind".to_string());
        bwrap_args.push(dir.clone());
        bwrap_args.push(dir.clone());
    }

    // 挂载只读目录
    for dir in &config.readonly_dirs {
        bwrap_args.push("--ro-bind".to_string());
        bwrap_args.push(dir.clone());
        bwrap_args.push(dir.clone());
    }

    // 网络策略
    if config.network == NetworkPolicy::Disabled {
        bwrap_args.push("--unshare-net".to_string());
    }

    // proc 和 dev
    bwrap_args.push("--proc".to_string());
    bwrap_args.push("/proc".to_string());
    bwrap_args.push("--dev".to_string());
    bwrap_args.push("/dev".to_string());

    // 禁止访问的目录：用 --dir 创建空目录覆盖，屏蔽实际内容
    for dir in &config.denied_dirs {
        bwrap_args.push("--dir".to_string());
        bwrap_args.push(dir.clone());
    }

    // 执行命令
    bwrap_args.push("--".to_string());
    bwrap_args.push(command.to_string());
    for arg in args {
        bwrap_args.push(arg.to_string());
    }

    debug!("bwrap 参数: {:?}", bwrap_args);

    // 壁钟超时（区别于 CPU 时间限制）
    // R8-BUG-004 修复：Linux bwrap 实现仅使用 cpu_time_limit_secs，忽略了
    // wall_clock_timeout_secs 字段，导致 sleep/IO 密集命令被过早终止。
    // 应用与 Windows 一致的逻辑：优先 wall_clock_timeout_secs，回退 cpu_time_limit_secs。
    let timeout_duration = config
        .wall_clock_timeout_secs
        .or(config.cpu_time_limit_secs)
        .map(|s| std::time::Duration::from_secs(s as u64))
        .unwrap_or(std::time::Duration::from_secs(
            DEFAULT_WALL_CLOCK_TIMEOUT_SECS,
        ));

    let result = tokio::time::timeout(
        timeout_duration,
        tokio::process::Command::new("bwrap")
            .args(&bwrap_args)
            .current_dir(working_dir)
            .kill_on_drop(true)
            .output(),
    )
    .await;

    match result {
        Ok(Ok(output)) => Ok(SandboxOutput {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            exit_code: output.status.code(),
            timed_out: false,
        }),
        Ok(Err(e)) => Err(OsSandboxError::ExecutionError(format!(
            "bwrap 执行失败: {}",
            e
        ))),
        Err(_) => Ok(SandboxOutput {
            stdout: String::new(),
            stderr: "命令超时".to_string(),
            exit_code: None,
            timed_out: true,
        }),
    }
}

// =============================================================================
// macOS: sandbox-exec (Seatbelt) 执行
// =============================================================================

#[cfg(target_os = "macos")]
use tracing::{debug, warn};

#[cfg(target_os = "macos")]
async fn execute_with_seatbelt(
    config: &OsSandboxConfig,
    command: &str,
    args: &[&str],
    working_dir: &Path,
) -> Result<SandboxOutput, OsSandboxError> {
    // 与 Linux 分支同口径：sandbox-exec 缺失时按 strict_mode 决定拒绝还是降级，
    // 旧实现直接进入执行并把「sandbox-exec 执行失败」当运行错误抛出，
    // 导致 strict_mode=false 在未装该命令的环境下任何命令都失败。
    if which::which("sandbox-exec").is_err() {
        if config.strict_mode {
            return Err(OsSandboxError::ConfigError(
                "sandbox-exec 不可用且 strict_mode=true，拒绝在无沙箱环境下执行命令".to_string(),
            ));
        }
        warn!("sandbox-exec 不可用，降级为直接执行（strict_mode=false）");
        return execute_directly(
            command,
            args,
            working_dir,
            effective_wall_clock_timeout_secs(config),
        )
        .await;
    }

    // 生成 Seatbelt 策略
    let policy = generate_seatbelt_policy(config);

    // 使用 UUID 命名策略文件，避免同一进程内并发沙箱执行共享 PID 导致策略文件互相覆盖；
    // 以 0600 独占创建（create_new），防同机其他用户在 exec 前替换成宽松策略。
    let policy_file =
        std::env::temp_dir().join(format!("sinocode_sandbox_{}.sb", uuid::Uuid::new_v4()));
    {
        use tokio::io::AsyncWriteExt as _;
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&policy_file)
            .await
            .map_err(|e| OsSandboxError::ExecutionError(format!("创建策略文件失败: {}", e)))?;
        f.write_all(policy.as_bytes())
            .await
            .map_err(|e| OsSandboxError::ExecutionError(format!("写入策略文件失败: {}", e)))?;
    }

    debug!("Seatbelt 策略文件: {:?}", policy_file);

    // 壁钟超时
    // R8-BUG-004 修复：macOS seatbelt 实现与 Linux 同步，优先使用 wall_clock_timeout_secs
    let timeout_duration = config
        .wall_clock_timeout_secs
        .or(config.cpu_time_limit_secs)
        .map(|s| std::time::Duration::from_secs(s as u64))
        .unwrap_or(std::time::Duration::from_secs(
            DEFAULT_WALL_CLOCK_TIMEOUT_SECS,
        ));

    let result = tokio::time::timeout(
        timeout_duration,
        tokio::process::Command::new("sandbox-exec")
            // `-p` 收的是内联策略字符串，策略文件必须用 `-f <文件>`
            // （用 `-p` 传路径会让 sandbox-exec 把路径当策略解析失败，macOS 上每条命令必败）
            .arg("-f")
            .arg(&policy_file)
            .arg(command)
            .args(args)
            .current_dir(working_dir)
            .kill_on_drop(true)
            .output(),
    )
    .await;

    // 清理策略文件
    let _ = tokio::fs::remove_file(&policy_file).await;

    match result {
        Ok(Ok(output)) => Ok(SandboxOutput {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            exit_code: output.status.code(),
            timed_out: false,
        }),
        Ok(Err(e)) => Err(OsSandboxError::ExecutionError(format!(
            "sandbox-exec 执行失败: {}",
            e
        ))),
        Err(_) => Ok(SandboxOutput {
            stdout: String::new(),
            stderr: "命令超时".to_string(),
            exit_code: None,
            timed_out: true,
        }),
    }
}

/// 生成 Seatbelt 策略
#[cfg(target_os = "macos")]
fn generate_seatbelt_policy(config: &OsSandboxConfig) -> String {
    // 转义 Seatbelt 策略字符串中的特殊字符，防止目录/主机名注入额外策略规则
    fn escape_seatbelt_string(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }

    let mut rules = Vec::new();

    // 默认拒绝
    rules.push("(version 1)".to_string());
    rules.push("(deny default)".to_string());

    // 允许读写目录
    for dir in &config.writable_dirs {
        rules.push(format!(
            "(allow file-read* file-write* (subpath \"{}\"))",
            escape_seatbelt_string(dir)
        ));
    }

    // 允许只读目录
    for dir in &config.readonly_dirs {
        rules.push(format!(
            "(allow file-read* (subpath \"{}\"))",
            escape_seatbelt_string(dir)
        ));
    }

    // 禁止访问的目录
    for dir in &config.denied_dirs {
        rules.push(format!(
            "(deny file-read* file-write* (subpath \"{}\"))",
            escape_seatbelt_string(dir)
        ));
    }

    // 网络策略
    match &config.network {
        NetworkPolicy::Disabled => {
            rules.push("(deny network*)".to_string());
        }
        NetworkPolicy::AllowedHosts(hosts) => {
            rules.push("(deny network*)".to_string());
            for host in hosts {
                rules.push(format!(
                    "(allow network* (host \"{}\"))",
                    escape_seatbelt_string(host)
                ));
            }
        }
        NetworkPolicy::Full => {
            rules.push("(allow network*)".to_string());
        }
    }

    // 允许进程执行
    rules.push("(allow process-exec)".to_string());
    rules.push("(allow process-fork)".to_string());
    rules.push("(allow signal)".to_string());
    rules.push("(allow sysctl-read)".to_string());

    rules.join("\n")
}

// =============================================================================
// Windows: Job Object 进程隔离
// =============================================================================

/// Windows HANDLE 的 Send 包装器。
///
/// Windows 句柄是进程级资源（非线程亲和），在同一进程内可安全跨线程使用。
/// 但 `HANDLE` 内部包含裸指针导致默认 `!Send`，这里显式声明 Send 以便其跨越
/// await 边界（tokio::spawn 要求 Future: Send）。
#[cfg(target_os = "windows")]
struct SendHandle(windows::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
unsafe impl Send for SendHandle {}

// R6-BUG-003 修复：原 SendHandle 缺少 Drop 实现，若 execute_with_process_limits
// 在 CreateJobObjectW 成功后、手动 CloseHandle 前提前 return（如
// SetInformationJobObject 失败、Command::spawn 失败）或 panic，
// Job Object 句柄会泄漏，长期运行可能耗尽内核句柄表。
// 实现 Drop 自动关闭句柄，保证所有退出路径都释放资源。
#[cfg(target_os = "windows")]
impl Drop for SendHandle {
    fn drop(&mut self) {
        // SAFETY: CloseHandle 对有效句柄调用是安全的；重复关闭或关闭无效句柄
        // 仅返回错误（此处忽略）。windows crate 保证调用安全。
        // is_invalid 检查避免对默认零值句柄调用 CloseHandle（如构造失败时）。
        if !self.0.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
async fn execute_with_process_limits(
    config: &OsSandboxConfig,
    command: &str,
    args: &[&str],
    working_dir: &Path,
) -> Result<SandboxOutput, OsSandboxError> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_JOB_TIME, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

    info!("Windows 平台使用 Job Object 进程隔离");

    // 创建 Job Object，将子进程纳入管理。
    // KILL_ON_JOB_CLOSE 确保：SinoCode 进程崩溃/退出时，所有子进程一并被终止，
    // 避免出现孤儿进程持续占用资源或继续运行不可信代码。
    // 使用 SendHandle 包装以使其可跨越 await 边界（见 SendHandle 文档）。
    let job =
        SendHandle(unsafe { CreateJobObjectW(None, None) }.map_err(|e| {
            OsSandboxError::ExecutionError(format!("CreateJobObjectW 失败: {}", e))
        })?);

    // 配置 Job 限制
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

    if let Some(mem_mb) = config.memory_limit_mb {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        // 使用 saturating_mul 防止 32 位平台上大内存值溢出（溢出时钳制为 usize::MAX）
        limits.JobMemoryLimit = (mem_mb as usize).saturating_mul(1024).saturating_mul(1024);
    }
    if let Some(cpu_secs) = config.cpu_time_limit_secs {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_TIME;
        // CPU 时间以 100ns 为单位
        // BUG-032 修复：使用 saturating_mul 防止大 cpu_secs 值溢出
        // （与上方 JobMemoryLimit 的 saturating_mul 模式保持一致）
        limits.BasicLimitInformation.PerJobUserTimeLimit =
            (cpu_secs as i64).saturating_mul(10_000_000);
    }

    unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(|e| OsSandboxError::ExecutionError(format!("SetInformationJobObject 失败: {}", e)))?;

    // 壁钟超时（区别于 Job 的 CPU 时间限制）
    // R7-BUG-008 修复：优先使用 wall_clock_timeout_secs，回退到 cpu_time_limit_secs
    // 保持向后兼容，再 None 时使用默认 120 秒
    let timeout = config
        .wall_clock_timeout_secs
        .or(config.cpu_time_limit_secs)
        .map(|s| std::time::Duration::from_secs(s as u64))
        .unwrap_or(std::time::Duration::from_secs(
            DEFAULT_WALL_CLOCK_TIMEOUT_SECS,
        ));

    // 同步创建子进程并将其加入 Job Object。
    // BUG-2.1 修复：补齐 CREATE_NO_WINDOW，与 execute_directly 保持一致，
    // 避免 OS 沙箱启用时（Windows 路径）执行命令闪现控制台窗口。
    let mut sandbox_cmd = tokio::process::Command::new(command);
    sandbox_cmd
        .args(args)
        .current_dir(working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    sandbox_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW（勿叠加 DETACHED_PROCESS，会与管道 stdio 组合令进程挂起）
    let child = sandbox_cmd
        .spawn()
        .map_err(|e| OsSandboxError::ExecutionError(format!("执行失败: {}", e)))?;

    // 将子进程加入 Job Object。即使此处失败（例如权限不足），
    // 也不影响命令执行，只是失去 Job 限制保护。
    if let Some(pid) = child.id() {
        let handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) };
        if let Ok(handle) = handle {
            // R14-F5: Job Object 分配失败时记录 warn，让用户知道沙箱限制未生效
            if unsafe { AssignProcessToJobObject(job.0, handle) }.is_err() {
                tracing::warn!(
                    "AssignProcessToJobObject 失败 (pid={})，沙箱资源限制未生效",
                    pid
                );
            }
            let _ = unsafe { CloseHandle(handle) };
        } else {
            tracing::warn!("OpenProcess 失败 (pid={})，无法加入 Job Object", pid);
        }
    }

    // 仅对子进程的等待使用 timeout；job 句柄不进入该 Future，
    // 保证 Future 满足 Send 约束。
    let result = tokio::time::timeout(timeout, child.wait_with_output()).await;

    // R6-BUG-003 修复：关闭 Job Object 句柄（会杀掉所有仍在 job 中的进程，
    // KILL_ON_JOB_CLOSE）。改用显式 drop(job) 触发 Drop trait 自动 CloseHandle，
    // 避免与 SendHandle 的 Drop 实现双重关闭。保留"先关 job 再处理 result"
    // 的语义，确保超时路径下子进程被尽快终止。
    drop(job);

    match result {
        Ok(Ok(output)) => Ok(SandboxOutput {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            exit_code: output.status.code(),
            timed_out: false,
        }),
        Ok(Err(e)) => Err(OsSandboxError::ExecutionError(format!("等待失败: {}", e))),
        Err(_) => Ok(SandboxOutput {
            stdout: String::new(),
            stderr: "命令超时".to_string(),
            exit_code: None,
            timed_out: true,
        }),
    }
}

// =============================================================================
// 直接执行（无沙箱）
// =============================================================================

/// 直接执行命令（无沙箱隔离）
async fn execute_directly(
    command: &str,
    args: &[&str],
    working_dir: &Path,
    timeout_secs: u64,
) -> Result<SandboxOutput, OsSandboxError> {
    // R12-F6: 添加 kill_on_drop 防止子进程在 panic/abort 路径泄漏
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .current_dir(working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }

    // 2027-01-02 审计：超时原先硬编码 120s，忽略 wall_clock_timeout_secs，
    // 导致降级/无沙箱路径与 bwrap/Seatbelt/Job Object 分支口径不一致
    // （长构建被 2 分钟提前杀掉）。改为由调用方按配置传入。
    let output = match tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        cmd.output(),
    )
    .await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return Err(OsSandboxError::ExecutionError(format!("执行失败: {}", e)));
        }
        Err(_) => {
            return Err(OsSandboxError::ExecutionError(format!(
                "命令执行超时（{}秒）: {} {}",
                timeout_secs,
                command,
                args.join(" ")
            )));
        }
    };

    Ok(SandboxOutput {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        exit_code: output.status.code(),
        timed_out: false,
    })
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_os_sandbox_config_default() {
        let config = OsSandboxConfig::default();
        assert!(!config.enabled);
        assert!(config.writable_dirs.is_empty());
        assert!(config.readonly_dirs.is_empty());
        assert!(config.denied_dirs.is_empty());
        assert_eq!(config.network, NetworkPolicy::Disabled);
        assert!(config.memory_limit_mb.is_none());
        assert!(config.cpu_time_limit_secs.is_none());
    }

    #[test]
    fn test_network_policy_serialization() {
        let policy = NetworkPolicy::AllowedHosts(vec!["api.openai.com".to_string()]);
        let json = serde_json::to_string(&policy).unwrap();
        assert!(json.contains("allowed_hosts"));

        let disabled = NetworkPolicy::Disabled;
        let json = serde_json::to_string(&disabled).unwrap();
        assert!(json.contains("disabled"));

        let full = NetworkPolicy::Full;
        let json = serde_json::to_string(&full).unwrap();
        assert!(json.contains("full"));
    }

    #[test]
    fn test_network_policy_deserialization() {
        // 直接序列化/反序列化测试
        let policy = NetworkPolicy::AllowedHosts(vec!["api.openai.com".to_string()]);
        let json = serde_json::to_string(&policy).unwrap();
        let deserialized: NetworkPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, policy);
    }

    #[test]
    fn test_os_sandbox_config_serialization() {
        let config = OsSandboxConfig {
            enabled: true,
            writable_dirs: vec!["/tmp/project".to_string()],
            readonly_dirs: vec!["/usr".to_string()],
            denied_dirs: vec!["/etc/shadow".to_string()],
            network: NetworkPolicy::AllowedHosts(vec!["api.openai.com".to_string()]),
            memory_limit_mb: Some(512),
            cpu_time_limit_secs: Some(30),
            wall_clock_timeout_secs: Some(60),
            strict_mode: false,
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("enabled"));
        assert!(json.contains("/tmp/project"));
        assert!(json.contains("allowed_hosts"));

        let deserialized: OsSandboxConfig = serde_json::from_str(&json).unwrap();
        assert!(deserialized.enabled);
        assert_eq!(deserialized.writable_dirs.len(), 1);
        assert_eq!(deserialized.memory_limit_mb, Some(512));
    }

    #[test]
    fn test_sandbox_output_serialization() {
        let output = SandboxOutput {
            stdout: "hello".to_string(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
        };
        let json = serde_json::to_string(&output).unwrap();
        let deserialized: SandboxOutput = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.stdout, "hello");
        assert_eq!(deserialized.exit_code, Some(0));
        assert!(!deserialized.timed_out);
    }

    #[tokio::test]
    async fn test_execute_directly() {
        // 测试直接执行（不启用沙箱）
        let result = execute_directly(
            if cfg!(target_os = "windows") {
                "cmd"
            } else {
                "echo"
            },
            if cfg!(target_os = "windows") {
                &["/C", "echo", "hello"]
            } else {
                &["hello"]
            },
            Path::new("."),
            60,
        )
        .await;
        assert!(result.is_ok());
        let output = result.unwrap();
        assert!(output.stdout.contains("hello") || output.stderr.contains("hello"));
        assert!(!output.timed_out);
    }

    #[tokio::test]
    async fn test_execute_in_sandbox_disabled() {
        // 未启用沙箱时应直接执行
        let config = OsSandboxConfig::default();
        assert!(!config.enabled);

        let result = execute_in_sandbox(
            &config,
            if cfg!(target_os = "windows") {
                "cmd"
            } else {
                "echo"
            },
            if cfg!(target_os = "windows") {
                &["/C", "echo", "test"]
            } else {
                &["test"]
            },
            Path::new("."),
        )
        .await;
        assert!(result.is_ok());
    }

    /// Windows Job Object 路径：启用沙箱后命令仍能正常执行并捕获输出。
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_execute_with_job_object_windows() {
        let config = OsSandboxConfig {
            enabled: true,
            cpu_time_limit_secs: Some(30),
            memory_limit_mb: Some(256),
            ..Default::default()
        };
        let result =
            execute_in_sandbox(&config, "cmd", &["/C", "echo", "jobtest"], Path::new(".")).await;
        assert!(result.is_ok(), "Job Object 执行失败: {:?}", result.err());
        let out = result.unwrap();
        assert!(out.stdout.contains("jobtest") || out.stderr.contains("jobtest"));
        assert!(!out.timed_out);
        assert_eq!(out.exit_code, Some(0));
    }
}
