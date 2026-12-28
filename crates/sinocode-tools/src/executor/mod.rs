/// 内联 hash_line：对文件内容一行计算 SHA-256 前 12 hex 字符的短哈希。
/// 独立于 hash_edit 工具，供 read_file(with_hashes=true) 输出使用。
fn hash_line(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
    let mut hasher = Sha256::new();
    hasher.update(trimmed.as_bytes());
    let result = hasher.finalize();
    let hex: String = result.iter().map(|b| format!("{:02x}", b)).collect();
    hex[..12].to_string()
}

/// v1.0.368: 清洗 LLM 输出污染的工具名。
/// 实测会话：tool_call.name = "git add -A\n</parameter" → registry 找不到。
/// 本函数剥离 HTML/XML 闭合标签、尾随引号/反引号、控制字符、非 ASCII 尾部垃圾。
pub fn sanitize_tool_name(input: &str) -> String {
    let mut s = input.trim().to_string();

    // 1. 剥离尾部 HTML/XML 闭合标签（完整 </xxx> 或不完整的 </xxx 残片）
    //    实测 LLM 输出 "git add -A\n</parameter"（无闭合 >）→ 也要截
    while let Some(idx) = s.rfind("</") {
        s.truncate(idx);
        s = s.trim_end().to_string();
    }

    // 2. 剥离尾随反引号、引号、逗号
    s = s.trim_end_matches(['`', '"', '\'', ',']).to_string();

    // 3. 剥离尾随的 ASCII 控制字符和空格
    s = s
        .trim_end_matches(|c: char| {
            c == '\n' || c == '\r' || c == '\t' || c == '\x0B' || c == '\x0C' || c == ' '
        })
        .to_string();

    // 4. 剥离尾部非合法工具名字符（保留 [a-zA-Z0-9_-]）
    while let Some(last) = s.chars().last() {
        let is_valid = last.is_ascii_alphanumeric() || last == '_' || last == '-';
        if is_valid {
            break;
        }
        s.pop();
    }

    // 5. 别名/废弃工具名重写。
    //    v1.0.388 起统一复用 types::resolve_tool_name 的单一映射表
    //    （agent 预过滤层与 executor 执行层必须同口径，否则旧名在预过滤层
    //    就被拒、根本走不到这里）。registry 已删除这些旧工具，但 LLM 从
    //    历史对话/训练语料里仍会输出（实测 grep_search 被调 4 次全 ToolNotFound）。
    let rewritten = crate::types::resolve_tool_name(&s);
    if rewritten != s.as_str() {
        warn!("sanitize_tool_name: 工具名 '{}' 重写为 '{}'", s, rewritten);
    }
    rewritten.to_string()
}

/// v1.0.388：剥离 MCP 工具参数中 schema 未声明的顶层额外字段。
///
/// 背景：部分模型（实测 agnes/playwright 会话）会"自作主张"给工具调用加
/// `intent` / `reason` / `explanation` 等说明性字段。MCP 服务器的 inputSchema
/// 普遍带 `additionalProperties: false`，本地预检（JSONSchema::validate）和
/// MCP 服务器自身都会拒绝这些字段，导致一次本该成功的调用直接失败——而模型
/// 往往不理解错误、反复带同一个字段重试。
///
/// 策略（与 OpenAI strict function calling 的字段剥离一致）：
/// - 仅对 MCP 工具、仅剥离顶层；
/// - 仅当 schema 显式 `additionalProperties: false` 且声明了 `properties` 时才处理
///   （JSON Schema 默认允许额外属性；只在服务器明确禁止时剥离，避免误伤动态参数）；
/// - 删除 properties 中未声明的键，保留已声明参数（类型错误/缺必填仍照常报错）。
///
/// 返回 Some(清洗后的对象) 表示发生了剥离；None 表示无需处理。
pub(crate) fn strip_mcp_undeclared_args(
    args: &serde_json::Value,
    schema: &serde_json::Value,
) -> Option<serde_json::Value> {
    let obj = args.as_object()?;
    // 仅在服务器明确禁止额外属性时介入
    if schema.get("additionalProperties").and_then(|v| v.as_bool()) != Some(false) {
        return None;
    }
    let properties = schema.get("properties")?.as_object()?;
    let mut cleaned = obj.clone();
    let undeclared: Vec<String> = cleaned
        .keys()
        .filter(|k| !properties.contains_key(*k))
        .cloned()
        .collect();
    if undeclared.is_empty() {
        return None;
    }
    for k in &undeclared {
        cleaned.remove(k);
    }
    warn!(
        "MCP 参数容错：剥离 schema 未声明的额外字段 {:?}",
        undeclared
    );
    Some(serde_json::Value::Object(cleaned))
}

/// 模型常在工具参数里附加"这次调用想做什么"的描述字段。
///
/// 项目在 Strict 模式下会注入 `additionalProperties:false`（见 `validation.rs`），
/// 于是 `run_command {"command":"...","intent":"..."}` 会直接被参数校验拒绝。
/// 这不只是 MCP 工具的问题：会话 A/C 都卡在第一步。这里在 schema 校验之前
/// 只剥离白名单里的**描述性**键；真实参数拼错（如 `comand`）仍然照常报错。
pub(crate) fn strip_undeclared_descriptive_args(
    args: &serde_json::Value,
    schema: &serde_json::Value,
) -> Option<serde_json::Value> {
    const DESCRIPTIVE_KEYS: &[&str] = &[
        "intent",
        "reason",
        "explanation",
        "thought",
        "comment",
        "note",
        "purpose",
        "why",
        "summary",
    ];

    let obj = args.as_object()?;
    let properties = schema.get("properties")?.as_object()?;
    let removed: Vec<String> = obj
        .keys()
        .filter(|k| DESCRIPTIVE_KEYS.contains(&k.as_str()) && !properties.contains_key(*k))
        .cloned()
        .collect();
    if removed.is_empty() {
        return None;
    }
    let mut cleaned = obj.clone();
    for k in &removed {
        cleaned.remove(k);
    }
    warn!("已忽略 schema 未声明的描述性参数 {:?}", removed);
    Some(serde_json::Value::Object(cleaned))
}

// =============================================================================
// SinoCode Tools - 工具执行器
// =============================================================================
// 工具执行器负责：
// 1. 接收工具调用请求并执行
// 2. 管理执行上下文（工作目录、沙箱配置）
// 3. 超时控制和错误处理
// 4. 执行结果格式化
// =============================================================================

use crate::error::{ToolError, ToolResult};
#[cfg(test)]
use crate::html_utils::{decode_html_entities, extract_first_match, strip_html_blocks};
use crate::html_utils::{html_to_markdown, html_to_text};
use crate::mcp::SharedMcpClient;
use crate::process_tree::{spawn_with_process_tree, ProcessTreeChild};
use crate::registry::ToolRegistry;
use crate::types::{
    BackgroundProcessInfo, PermissionRules, RiskLevel, Tool, ToolCategory, ToolContext,
    ToolExecutionResult, ToolImage, UndoAction,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::sync::Mutex;
use tracing::{debug, warn};

// =============================================================================
// v1.0.426：脚本专用「完整结果」通道（Pi 式双额度模型）
// =============================================================================

tokio::task_local! {
    /// 标记当前工具调用是**服务于脚本**的（而非直接服务于模型）
    ///
    /// 用途：脚本在沙箱内消费工具结果，只把摘要交回模型。因此脚本可以安全地
    /// 看到比模型更多的原始数据——这正是 Pi 式双额度模型的核心收益来源。
    /// 本标记让共享的截断原语知道应当放宽到「脚本可见额度」。
    ///
    /// 用 task-local 而非全局原子，原因同 `SCRIPT_DEPTH`：并发子代理会互相干扰。
    pub(crate) static SCRIPT_FULL_RESULT: bool;
}

/// 脚本可见额度：单条工具结果允许返回给**沙箱脚本**的上限（1 MiB）。
///
/// 为什么是放宽而不是取消上限：取消等于把 512MB 的 `read_file` 硬顶直接交给
/// Rhai 字符串，一次调用就能打爆进程内存。1 MiB 是「足够聚合/过滤」与
/// 「内存可控」的交点，约为模型额度（50KB）的 20 倍。
pub const SCRIPT_VISIBLE_MAX_BYTES: usize = 1024 * 1024;
pub const SCRIPT_VISIBLE_MAX_LINES: usize = 20_000;

/// 低于此额度的调用**不参与**脚本放宽。
///
/// 语义边界：`truncate_output_smart` 既用于「工具正文」，也用于「嵌入他处的
/// 短预览」（如 300 字节的诊断摘要）。前者放开有收益，后者放开只会把无关
/// 片段撑到 1MiB 再被外层丢弃——纯浪费。8KB 是这两类用途的分水岭。
const SCRIPT_RELAX_FLOOR_BYTES: usize = 8 * 1024;

/// 当前调用是否服务于脚本（不在 task-local 作用域内时返回 false）
///
/// 两个消费方：①截断额度放宽（`script_max_bytes` / `script_max_lines`）；
/// ②审批准入——脚本内嵌套调用不经宿主审批条，`permission_decision` 据此
/// 改按宿主阈值判定（见 `approval.rs`）。两者都依赖「这次执行是脚本的嵌套
/// 调用」这一事实，故共用同一标记；`execute_for_script` 是唯一置位点，
/// 串行段与并发段都经它，覆盖面比 `in_script_batch` 完整。
pub(crate) fn script_result_mode() -> bool {
    SCRIPT_FULL_RESULT.try_with(|v| *v).unwrap_or(false)
}

/// 双额度核心：把「模型额度」提升为「脚本可见额度」。
///
/// 仅在脚本模式下生效，且不降低任何既有额度（`max` 而非直接覆盖）。
pub(crate) fn script_max_bytes(requested: usize) -> usize {
    if script_result_mode() && requested >= SCRIPT_RELAX_FLOOR_BYTES {
        requested.max(SCRIPT_VISIBLE_MAX_BYTES)
    } else {
        requested
    }
}

/// 行数维度的同类放宽
pub(crate) fn script_max_lines(requested: usize) -> usize {
    if script_result_mode() {
        requested.max(SCRIPT_VISIBLE_MAX_LINES)
    } else {
        requested
    }
}

/// 将 `std::io::Error` 精简为简洁可读的中文原因描述。
///
/// 背景：Rust 的 `io::Error Display` 在 Windows 上带有本地化长文本和 `(os error N)` 噪音，
/// 如 "系统找不到指定的文件。 (os error 2)"。直接拼进 ToolError::message 会导致前端
/// 显示冗长的完整路径 + 原生错误文本，既占视觉空间又把真正的"文件不存在"埋在后面。
///
/// 此函数按 `io::ErrorKind` 分类，返回固定中文短句，足够模型理解又足够人眼一扫就懂。
/// 如果 io::Error 携带更具体的 raw_os_error 文本（如 WinAPI 的 "拒绝访问"），
/// 也会截取关键描述，但始终丢弃 `(os error N)` 这类调试噪音。
pub(crate) fn io_error_reason(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "文件或目录不存在",
        std::io::ErrorKind::PermissionDenied => "权限不足",
        std::io::ErrorKind::AlreadyExists => "目标已存在",
        std::io::ErrorKind::InvalidInput => "路径参数无效",
        std::io::ErrorKind::InvalidData => "文件内容格式无效",
        std::io::ErrorKind::Interrupted => "操作被中断",
        std::io::ErrorKind::UnexpectedEof => "文件内容不完整",
        std::io::ErrorKind::OutOfMemory => "内存不足",
        std::io::ErrorKind::TimedOut => "操作超时",
        std::io::ErrorKind::BrokenPipe => "管道破裂",
        std::io::ErrorKind::ConnectionRefused => "连接被拒绝",
        std::io::ErrorKind::ConnectionReset => "连接被重置",
        std::io::ErrorKind::ConnectionAborted => "连接被中止",
        std::io::ErrorKind::NotConnected => "未连接",
        std::io::ErrorKind::AddrInUse => "地址被占用",
        std::io::ErrorKind::AddrNotAvailable => "地址不可用",
        std::io::ErrorKind::WouldBlock => "操作会阻塞",
        _ => {
            // 兜底：尝试从 raw_os_error 截取关键描述
            let raw = e.to_string();
            // Windows 中文 io 错误如 "系统找不到指定的文件。 (os error 2)"
            // English io 错误如 "The system cannot find the file specified. (os error 2)"
            // 去掉尾部的 " (os error N)" 噪音
            let cleaned = raw.split(" (os error ").next().unwrap_or(&raw);
            // 去掉尾部句号
            let trimmed = cleaned.trim_end_matches('.').trim_end_matches('。');
            // 映射到固定短句（覆盖常见 Windows 中文本地化）
            if trimmed.contains("找不到指定的文件") || trimmed.contains("cannot find the file")
            {
                "文件或目录不存在"
            } else if trimmed.contains("拒绝访问") || trimmed.contains("Access is denied") {
                "权限不足"
            } else if trimmed.contains("目录名称无效")
                || trimmed.contains("directory name is invalid")
                || trimmed.contains("文件名、目录名或卷标语法不正确")
                || trimmed.contains("syntax of the filename")
            {
                "路径参数无效"
            } else {
                // 真的无法分类就返回兜底，但也丢弃 os error 噪音
                // 注意：返回 &'static str，所以不能直接返回 String
                // 映射到最可能的通用分类
                "文件系统错误"
            }
        }
    }
}

/// v1.0.437：判断一个 IO 错误是否为「权限不足」。
///
/// 用于把**操作系统层面**的拒绝访问（如 Windows 的「拒绝访问」、受 ACL 保护的
/// 目录、UAC 提升过的文件）转成 `ToolError::PermissionDenied`，从而触发
/// Agent 的权限请求对话框，让用户有机会授权，而不是只得到一句干巴巴的
/// 「读取文件 失败: 权限不足」——后者对模型毫无可操作性，只能反复重试。
///
/// 双重判据（缺一不可）：
/// 1. `io::ErrorKind::PermissionDenied`（Rust 已归类的）；
/// 2. 文本判据，覆盖 Windows 上未被正确归类到该 kind 的本地化文案。
pub(crate) fn is_permission_denied_io(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    let raw = e.to_string();
    raw.contains("拒绝访问")
        || raw.contains("Access is denied")
        || raw.contains("Permission denied")
        // 部分 Windows 变体
        || raw.contains("拒绝存取")
}

/// 把文件类工具的 IO 错误转成合适的 `ToolError`：
/// 权限不足 → `PermissionDenied`（触发用户授权），其余 → `ExecutionFailed`。
///
/// v1.0.437 新增。用户的诉求是「读文件遇到权限不足不应只是失败，应立即发起权限请求」。
/// 此前所有 IO 错误一律走 `ExecutionFailed`，权限请求对话框永远不会被触发。
pub(crate) fn file_io_error(tool: &str, action: &str, path: &str, e: &std::io::Error) -> ToolError {
    if is_permission_denied_io(e) {
        ToolError::PermissionDenied(format!(
            "{} {} 失败：权限不足（系统拒绝访问）。{}",
            action,
            path,
            "请在权限对话框中选择「允许」或「加入白名单」后重试；\
             若确认是系统级 ACL 限制，需在操作系统层面授予当前用户访问权限。"
        ))
    } else {
        ToolError::ExecutionFailed {
            tool: tool.to_string(),
            message: format!("{} {} 失败: {}", action, path, io_error_reason(e)),
        }
    }
}

/// Windows 创建进程时隐藏控制台窗口的标志。
///
/// 仅使用 `CREATE_NO_WINDOW`（0x08000000）隐藏控制台窗口，**不要**叠加
/// `DETACHED_PROCESS`（0x00000004）：实测 DETACHED_PROCESS 与管道重定向 stdio
/// 组合会导致 `cmd /C` 等命令挂起不退出（0 CPU、无子进程、永不结束），使
/// run_command 超时。CREATE_NO_WINDOW 单独即可抑制控制台窗口，且 exe 输出
/// 已被重定向到管道，无需 DETACHED_PROCESS 防止附加到父控制台。
#[cfg(target_os = "windows")]
const NO_CONSOLE_FLAGS: u32 = 0x08000000;

/// 创建外部命令，Windows 平台自动附加 `CREATE_NO_WINDOW` 标志，
/// 避免每次调用都弹出控制台窗口。
fn command_no_window(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(NO_CONSOLE_FLAGS);
    }
    // P7.3d: 设置 kill_on_drop，确保 future 被 drop（取消/超时）时子进程被杀死，
    // 避免僵尸/孤儿进程。git_*、ripgrep 等短命令工具都通过此工厂创建。
    cmd.kill_on_drop(true);
    cmd
}

/// 后台进程输出缓冲区（跨异步任务共享）
///
/// 由 spawn 时的读取任务写入，由 check/list 读取。
type OutputBuffer = Arc<Mutex<String>>;

/// 后台进程管道读取任务计数器。
///
/// stdout/stderr 各由一个 `tokio::spawn` 的读取任务写入缓冲区。子进程退出
/// （`try_wait` 返回 `Some`）**不代表**读取任务已把管道里的剩余字节写完：
/// 两者是独立调度的，慢机器上「先看到进程结束、再读缓冲区」会读到空输出。
/// CI 上 `run_command` 的 `timeout_to_background` 完成路径就因此返回过空内容。
/// 计数器归零表示所有读取任务已收尾，此时缓冲区内容才完整。
#[derive(Clone, Default)]
struct OutputDrain {
    pending: Arc<AtomicUsize>,
}

impl OutputDrain {
    fn reader_started(&self) {
        self.pending.fetch_add(1, Ordering::SeqCst);
    }

    fn reader_finished(&self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
    }

    fn is_drained(&self) -> bool {
        self.pending.load(Ordering::SeqCst) == 0
    }

    /// 有界等待读取任务收尾。超时返回 `false`：宁可少等，也不能阻塞查询路径
    /// （例如子进程留下了继承管道的孙进程时，管道 EOF 可能永远不来）。
    async fn wait_drained(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_drained() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            tokio::time::sleep(std::cmp::min(Duration::from_millis(5), deadline - now)).await;
        }
    }
}

/// 读取任务收尾时递减计数；用 Drop 保证提前 break / panic 也不会漏减。
struct OutputDrainGuard(OutputDrain);

impl Drop for OutputDrainGuard {
    fn drop(&mut self) {
        self.0.reader_finished();
    }
}

/// 后台进程快照（持锁期间采集，释放锁后用于构造 info）
///
/// 避免在持有 `background_processes` 锁时 await 获取 stdout/stderr 锁导致死锁。
struct BackgroundProcessSnapshot {
    /// OS 进程 ID（v1.0.439）
    pid: Option<u32>,
    command: String,
    cwd: String,
    elapsed: u64,
    running: bool,
    exit_code: Option<i32>,
    stdout: OutputBuffer,
    stderr: OutputBuffer,
    /// 管道读取任务计数器（进程已结束时用于等输出写完）
    drain: OutputDrain,
    /// 进程是否「刚刚结束」：只有刚结束才值得等读取任务收尾。
    /// 结束已久仍等不到 EOF，说明是孙进程长期占用管道，再等只会拖慢查询。
    drain_grace: bool,
}

/// 后台进程句柄
///
/// 后台命令启动结果（v1.0.439）
///
/// 原先只返回内部 ID，模型因此两件事都做不到：
///   1. 拿不到 OS PID → 无法用 `taskkill /PID n /T`（Windows）或
///      `kill -TERM -n`（Unix，进程已 setsid 自成会话，pgid == pid）终止；
///   2. 拿不到输出 → 输出只在内存缓冲里，且超 1MB 会丢掉开头。
///
/// 现在把 ID / PID / 日志路径一并给出，「查状态」和「终止」都能用操作系统
/// 自带命令完成，故 `check_command` / `list_background_commands` /
/// `kill_background_command` 三个内置工具不再必要（v1.0.439 移除）。
pub struct BackgroundLaunch {
    /// 内部递增 ID
    pub id: u64,
    /// OS 进程 ID（用于 taskkill / kill）
    pub pid: Option<u32>,
    /// 输出日志文件（位于 .sinocode/background/，已被 gitignore）
    pub log_path: Option<PathBuf>,
}

/// 存储后台运行的子进程及其输出缓冲区。
struct BackgroundProcessHandle {
    /// 子进程（使用 ProcessTreeChild 以进程树隔离，确保 drop 时回收孙子进程）
    child: ProcessTreeChild,
    /// OS 进程 ID（v1.0.439：供终止与状态查询使用）
    pid: Option<u32>,
    /// 命令字符串
    command: String,
    /// 工作目录
    cwd: String,
    /// 启动时间
    started_at: Instant,
    /// stdout 输出缓冲区（由后台读取任务写入）
    stdout: OutputBuffer,
    /// stderr 输出缓冲区（由后台读取任务写入）
    stderr: OutputBuffer,
    /// 管道读取任务计数器（进程结束后等输出写完再返回）
    drain: OutputDrain,
    /// 是否已完成
    finished: bool,
    /// 完成时间（用于按「完成时刻」而非「启动时刻」计算保留期，
    /// 否则启动早于 60 秒的长任务一结束就会被立刻清理，终态再也查不到）
    finished_at: Option<Instant>,
    /// 退出码
    exit_code: Option<i32>,
}

impl Drop for BackgroundProcessHandle {
    /// 兜底清理：当 ToolExecutor 被 drop 时，确保后台子进程被回收，
    /// 避免孤儿进程持续占用资源。
    ///
    /// 注意：这是最后的兜底；正常流程应通过 `kill_background_process`
    /// 或 `list_background_processes` 后台 wait 显式结束进程。
    fn drop(&mut self) {
        if !self.finished {
            // R14-DEEP-001: 使用 terminate_tree 杀死整个进程树（含孙子进程），
            // 避免 start_kill 只杀直接子进程导致孙子进程成为孤儿。
            self.child.terminate_tree();
            // 尝试非阻塞回收，避免僵尸进程占位（try_wait 不阻塞）。
            let _ = self.child.try_wait();
            tracing::debug!(
                "BackgroundProcessHandle 兜底回收: {} (cwd={})",
                self.command,
                self.cwd
            );
        }
    }
}

/// MCP 服务器信息（用于 list_mcp_servers 工具输出）
struct McpServerInfo {
    /// 服务器名称
    name: String,
    /// 是否已连接
    connected: bool,
    /// 工具数量
    tool_count: usize,
    /// 工具名称列表
    tools: Vec<String>,
}

/// 缓存的工具结果（M3 LRU 修复）
///
/// 包装原始结果和最后访问序号（逻辑时钟），用于 LRU 淘汰策略。
#[derive(Clone)]
struct CachedToolResult {
    /// 工具执行结果
    result: ToolExecutionResult,
    /// 最后访问序号（逻辑时钟，单调递增；同毫秒内的访问也能严格排序）
    last_accessed: u64,
}

/// Doom Loop 检测的单条调用记录。
///
/// 除工具名与参数哈希外，还携带两个「是否有进展」的信号，供
/// [`ToolExecutor::check_doom_loop`] 判定重复调用究竟是空转还是正常推进：
/// - `result_at`：调用发起时刻，用于识别**间隔较长的主动轮询**（如等构建完成）；
/// - `result_fingerprint`：执行完成后回填的输出指纹，输出发生变化即说明有进展。
pub(super) struct RecentCall {
    pub tool_name: String,
    pub args_hash: u64,
    /// 本次调用发起时刻（用于计算相邻重复调用的间隔）
    pub at: std::time::Instant,
    /// 执行结果指纹（None = 尚未执行完成 / 被拦截 / 仍在后台）
    pub result_fingerprint: Option<u64>,
}

impl RecentCall {
    fn same_call(&self, tool_name: &str, args_hash: u64) -> bool {
        self.tool_name == tool_name && self.args_hash == args_hash
    }
}

/// 工具执行器
///
/// 接收工具调用请求，在安全沙箱中执行工具，返回执行结果。
/// 支持 Clone，用于并发执行时跨 tokio::spawn 传递。
#[derive(Clone)]
pub struct ToolExecutor {
    /// 工具注册表
    registry: Arc<ToolRegistry>,

    /// 执行上下文
    context: ToolContext,

    /// MCP 客户端列表（可选，用于执行 MCP 工具）
    ///
    /// 使用 `Arc<RwLock<>>` 包装以支持运行时设置：即使 ToolExecutor 被 `Arc` 包装
    /// 且引用计数 > 1，也能通过 `write()` 更新，避免 `Arc::get_mut` 静默失败。
    mcp_clients: Arc<RwLock<Option<crate::mcp::SharedMcpClients>>>,

    /// 持久 PTY 终端会话表（跨任务共享；owner 隔离）。
    terminals: Arc<std::sync::Mutex<crate::terminal::TerminalRegistry>>,

    /// 用户 MCP 按需连接中枢（可选）：设置后，受管服务器的工具调用在无存活
    /// 连接时触发冷启动，空闲超时后由中枢自动停用
    lazy_user_mcp: Arc<RwLock<Option<Arc<crate::lazy_user_mcp::LazyUserMcpHub>>>>,

    /// 撤销栈（共享，跨 Clone 实例）
    undo_stack: Arc<Mutex<Vec<UndoAction>>>,

    /// C1: 重做栈（共享，跨 Clone 实例）— undo 弹出时压入 redo，redo 弹出时压回 undo
    redo_stack: Arc<Mutex<Vec<UndoAction>>>,

    /// 后台进程表（共享，跨 Clone 实例）
    background_processes: Arc<Mutex<HashMap<u64, BackgroundProcessHandle>>>,

    /// 后台进程 ID 计数器（共享，跨 Clone 实例）
    background_process_counter: Arc<AtomicU64>,

    /// 后台作业元数据持久化（可选，应用入口 `enable_job_persistence` 开启；
    /// 共享跨 Clone 实例）。重启后 job_list/job_output 仍可追踪历史作业。
    job_persistence: Arc<tokio::sync::Mutex<Option<job_snapshot::JobPersistence>>>,

    /// Doom Loop 检测：最近工具调用记录
    ///
    /// 当相同工具以相同参数重复调用达到阈值时
    /// 判定为 Doom Loop 并拒绝执行，防止 Agent 陷入死循环浪费 token。
    /// 默认保留最近 12 次调用，阈值为 3 次。
    recent_calls: Arc<Mutex<VecDeque<RecentCall>>>,

    /// Doom Loop 检测阈值（相同调用达到此次数时触发）
    doom_loop_threshold: usize,

    /// 权限规则（allow/deny/ask），共享句柄，支持运行时热更新
    ///
    /// 从 `ToolContext.permission_rules` 初始化，但以 `Arc<RwLock>` 形式持有，
    /// 使得 `/permissions` 斜杠命令可以在运行时修改规则而无需重建 executor。
    permission_rules: Arc<RwLock<PermissionRules>>,

    /// 写工具的**按文件**串行队列
    ///
    /// v1.0.419 接线。存在理由（此前本模块是死代码）：
    /// `run_subagents_parallel` 会用 `JoinSet` 真正并发跑多个子代理
    /// （`subagent/` `MAX_CONCURRENT_AGENTS = 4`），而**所有子代理共享同一个
    /// `Arc<ToolExecutor>`**。`general` 子代理工具集含 `write_file`/`edit_file`，
    /// 且没有 worktree 目录隔离——于是「两个子代理同时改同一个文件」是**今天就
    /// 存在的真实并发写**，而 `parallelizable = false` 只管单轮内的工具循环，
    /// 管不到跨子代理。
    ///
    /// 语义（**不是**"让同一文件并行写"，恰恰相反）：
    /// - 同一文件 → 串行。`edit_file` 的读-改-写在单次工具调用内完成
    ///   （新鲜读取 → 替换 → 原子写），整段持锁，因此不会发生
    ///   「A 读→B 读→A 写→B 写」的**静默丢更新**。
    /// - 不同文件 → **互不阻塞**，完整保留并发度。
    ///
    /// 未来若要把写工具标记为可并发（`parallelizable(true)`），
    /// 本队列即是其安全前提，且已按文件隔离，无需再改。
    ///
    /// 死锁安全性：`execute_edit_file_full_content` / `execute_edit_file` 的签名里**没有**
    /// executor 参数，无法重入 `execute()`；`run_command` 虽持有 executor，
    /// 但 `extract_affected_files` 对它返回空（路径无法静态确定），故不会取锁。
    file_queue: Arc<crate::file_mutation_queue::FileMutationQueue>,

    /// 只读幂等工具的结果缓存（tool_name:args_hash → result）
    ///
    /// 工具结果缓存：对 read_file/grep/glob 等只读工具
    /// 按参数哈希缓存结果，避免重复读取同一文件。写操作执行时自动清空。
    /// 使用 `std::sync::Mutex` 因为锁仅持有极短时间（HashMap 查找/插入），不跨 await。
    ///
    /// M3 修复：改为 LRU 缓存，记录最后访问序号（逻辑时钟），淘汰最久未访问的条目，
    /// 而非随机淘汰（原 `cache.keys().next()` 是 HashMap 迭代顺序，近似随机）。
    result_cache: Arc<std::sync::Mutex<HashMap<String, CachedToolResult>>>,

    /// 结果缓存最大条目数
    result_cache_capacity: usize,

    /// P0-2：工具参数运行时校验器（JSONSchema 编译缓存 + additionalProperties 策略）
    ///
    /// 共享同一份编译缓存（内部 Mutex，Clone 时克隆缓存快照）。
    /// 默认 Lenient 策略：不改变现有工具行为。
    schema_validator: crate::validation::SchemaValidator,

    /// `script` 工具的会话级 `store`（跨 script 调用共享）
    ///
    /// 设计见 `script/store.rs`。**必须跨 Clone 共享**，理由与 `undo_stack` 同：
    /// 它是会话数据而非单次执行状态 —— 子代理 / 每次推理新建的 executor
    /// 都应看到同一份 store，否则 `store` 的「跨调用持久化」承诺形同虚设。
    ///
    /// 注意与 `clone_isolated` 的区别：那个方法刻意**重置**所有可变状态
    /// （撤销栈、Doom Loop 计数、结果缓存）以隔离批量任务；
    /// 但 store 是**脚本之间传数据的通道**，隔离它等于让 store 完全无用。
    script_store: Arc<crate::script::store::ScriptStore>,
}

// ============================================================================
// R13-DEP-007：script 批量调用的 Doom Loop 豁免
// ============================================================================
//
// 标记当前 task 是否处于「script 工具的批量调用子树」内。
//
// 用 task-local 而非全局状态，两个理由与 script 深度计数相同：
// 并发的顶层调用各在各的 task，互不干扰；而嵌套调用在同一 task，能被覆盖。
tokio::task_local! {
    static IN_SCRIPT_BATCH: std::cell::Cell<bool>;
}

/// 标记作用域内的工具调用来自 script 批量执行
pub async fn in_script_batch_scope<F, T>(f: F) -> T
where
    F: std::future::Future<Output = T>,
{
    IN_SCRIPT_BATCH.scope(std::cell::Cell::new(true), f).await
}

/// 当前是否处于 script 批量调用作用域内
pub fn in_script_batch() -> bool {
    IN_SCRIPT_BATCH.try_with(|c| c.get()).unwrap_or(false)
}

// R13-DEP-007：为什么 script 的批量调用必须豁免 Doom Loop 检测
// =============================================================================
//
// **实测症状**（v1.0.423 探针）：脚本里对**同一个文件** `read_file` 3 次，
// 第 3 次被拒：
//
// ```text
// 工具执行失败: 工具权限不足: 检测到 Doom Loop：
// 工具 'read_file' 以相同参数重复调用 3 次
// ```
//
// 而「对同一工具调用多次」正是 `script` 工具**存在的全部理由** ——
// 工具描述第一句就是「可多次调用其他工具并在脚本内过滤结果」。
// 故这个行为不是误报，是**把工具的核心功能堵死**。
//
// **为什么两者语义相反**
//
// | | Doom Loop 检测的目标 | script 批量调用 |
// |---|---|---|
// | 行为来源 | Agent 反复选同一个工具、参数也不变 | 模型**显式**在脚本里编排 N 次 |
// | 是否有进展 | 无 —— 拿到的结果完全相同 | 有 —— 每次结果汇入 `tools.result(i)` 供筛选聚合 |
// | 应当阻止吗 | 是（它在烧 token 空转） | 否（这正是本工具的用途） |
//
// Doom Loop 的存在前提是「Agent 没意识到该换个做法」；
// 脚本里写 `for` 循环调 10 次 `read_file` 是**深思熟虑**的结果，
// 不需要「提醒它换个方法」。
//
// **为什么 task-local 而不是给 API 加豁免参数**
//
// 加参数会让「跳过 doom_loop」成为一个**可被外部调用的开关**，
// 一旦泄露到别的路径就成了真实的绕过通道。task-local 则天然限定在
// `in_script_batch(...)` 这个作用域内 —— 只有 script 模块能设置它，
// 且设置范围仅限该子树。作用域退出即自动失效。
//
// **这不是安全绕过**。豁免的只有「重复调用计数」这一项，
// 权限规则、审批流、Plan Mode、路径沙箱、命令白名单、
// 文件串行队列（`file_mutation_queue`）**全部照走**。
//
// **安全性另有兜底**：脚本自身有 `max_operations`（默认 100 万指令）、
// 硬超时、以及覆盖全程的总预算（R13-DEP-005），
// 写不出「无限重复调用」——即便写得出，也会在预算内被中止。

/// 计算参数的简单哈希（用于 Doom Loop 检测的快速比较）
/// 工具参数的规范化哈希（缓存键与调用去重的共同基础）
///
/// # 【v1.0.430】键序归一化：**当前靠 serde_json 的默认行为，而非显式实现**
///
/// ## 一次误判的记录（值得留档）
///
/// 我一度以为这里有缺陷：`args.to_string()` 直接哈希字符串形式，
/// 而 JSON 对象的键序会因写入顺序不同 —— 于是推断
/// `{"file_path":"x","offset":10}` 与 `{"offset":10,"file_path":"x"}`
/// 会算出不同哈希，导致缓存大量漏命中。
///
/// **实测后确认：这个推断是错的。** 本项目未启用 serde_json 的
/// `preserve_order` 特性（`sinocode-tools` 与 workspace 均无该 feature；
/// `gui/src-tauri/Cargo.toml` 里那处提及属于 tauri-build 的依赖链，
/// 不影响本 crate），因此 `serde_json::Map` 就是 `BTreeMap` ——
/// **键在结构内部已自动排序**，`to_string()` 输出的键序天然规范。
///
/// 换言之：这里**本来就没有键序问题**，显式的 `canonical_json`
/// 解决的是一个不存在的问题。
///
/// ## 那为什么保留这段注释
///
/// 这是个**易复发的脆弱依赖**：一旦有人为了别的目的给 `serde_json`
/// 打开 `preserve_order`（它会改变 `Map` 的内部类型为 `IndexMap`，
/// 从而保留插入顺序），键序问题会**立刻出现**且极难定位 ——
/// 表现只是「缓存好像不太命中」，没有任何报错。
///
/// 故在此显式记录该依赖，使后来者不必重新推演一遍。
/// 若将来确实需要显式归一化，参考同 crate 内
/// `script::bridge::ScriptTools::record` 的做法（它对
/// `(工具名, 参数)` 做去重时用的是 `serde_json::to_string(&args)`，
/// 口径与此处一致）。
fn args_hash(args: &serde_json::Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // 依赖 serde_json 的 `Map = BTreeMap`（键自动排序）—— 见上方说明
    args.to_string().hash(&mut hasher);
    hasher.finish()
}

/// 计算"归一化目标"的哈希（用于 Doom Loop 检测）。
///
/// 与 `args_hash`（原样 JSON 字符串）不同，此处把常见路径参数
/// （`file_path`/`path`/`directory`，其次 `command`）做归一化后再哈希，
/// 使同一逻辑目标的不同书写形式（正/反斜杠、相对/绝对、盘符大小写、
/// `.`/`..` 冗余段、尾部斜杠）得到相同哈希。否则模型反复以轻微变体
/// 尝试同一（可能不存在的）路径时，Doom Loop 因每次 hash 不同而无法识别
/// 连续重复，导致无限空转烧 token（见 1.0.225 防幻觉路径失速检测）。
fn normalized_target_hash(tool_name: &str, args: &serde_json::Value, working_dir: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let key = normalize_tool_identity(tool_name, args, working_dir);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// 生成"识别同一逻辑操作"的稳定标识（工具名 + 归一化目标 + 区分参数指纹）。
///
/// 供 Agent 层的防幻觉失速检测与 Executor 层的 Doom Loop 检测共用，保持两个
/// 检测层对"同一操作"的判断一致。
///
/// 键结构：`<tool>:<归一化目标>[:<其余参数指纹>]`
/// - 归一化目标：路径类字段（`file_path`/`path`/`directory`）做正/反斜杠、
///   相对/绝对、盘符大小写、`.`/`..` 冗余段归一化，使同一文件的不同书写形式
///   收敛（防止模型靠路径书写变体绕过 Doom Loop 检测）；
///   `command` 按原文做空白折叠（命令本身即语义本体，不能当路径归一）。
/// - 其余参数指纹：除目标字段外的**全部**参数（read_file 的 offset/limit、
///   edit_file 的 old_str/new_str/intent、write_file 的 content 等）按键排序
///   后哈希。**这些参数决定操作语义，绝不能丢弃**——历史上本函数只取路径，
///   导致"读同一文件的不同区段""对同一文件的不同编辑"被误判成相同调用连续
///   3 次而拒绝（实测一个长会话中 11 次 read_file/edit_file 拒绝全部是此类
///   误判：参数完全不同，工具本身完全正常）。
/// - 没有其余参数时省略指纹段，保持 `tool:target` 的简洁形式。
pub fn normalize_tool_identity(
    tool_name: &str,
    args: &serde_json::Value,
    working_dir: &str,
) -> String {
    /// 工具参数中表示"操作目标路径"的字段（按优先级）
    const PATH_FIELDS: &[&str] = &["file_path", "path", "directory"];

    let path_field = PATH_FIELDS
        .iter()
        .copied()
        .find(|k| args.get(*k).and_then(|v| v.as_str()).is_some());

    let (target, excluded): (String, &'static [&'static str]) = if let Some(field) = path_field {
        let raw = args.get(field).and_then(|v| v.as_str()).unwrap_or("");
        // 静态切片：仅排除实际命中的那一个路径字段
        let excluded: &'static [&'static str] = match field {
            "file_path" => &["file_path"],
            "path" => &["path"],
            "directory" => &["directory"],
            _ => &[],
        };
        (normalize_path_for_identity(raw, working_dir), excluded)
    } else if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
        (normalize_command_for_identity(cmd), &["command"])
    } else {
        // 无路径/命令字段：目标留空占位，全部参数都进入区分指纹
        ("-".to_string(), &[])
    };

    match discriminating_args_hash(args, excluded) {
        0 => format!("{}:{}", tool_name, target),
        h => format!("{}:{}:{:016x}", tool_name, target, h),
    }
}

/// 折叠命令行的多余空白：trim 首尾、合并连续空白。
///
/// 同一条命令的多次空转调用（Doom Loop 真正要抓的场景）文本完全一致；
/// 尾部换行/缩进、连续空格不改变语义，应收敛。注意**不**做路径归一化——
/// 命令参数里的路径差异（如 `cargo test foo` vs `cargo test bar`）是真实
/// 不同的操作，必须保持区分。
fn normalize_command_for_identity(cmd: &str) -> String {
    cmd.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 计算"区分参数"指纹：除已被归一化目标吸收的字段外，其余参数的稳定哈希。
///
/// - 对象参数：剔除目标字段与 null 值后，按键名排序（BTreeMap）序列化哈希，
///   键的书写顺序不同不会产生不同指纹；
/// - 非对象参数（数组/裸值，少见）：整体序列化哈希；
/// - 没有任何区分参数时返回 0，调用方据此省略指纹段。
fn discriminating_args_hash(args: &serde_json::Value, excluded: &[&str]) -> u64 {
    use std::collections::BTreeMap;
    use std::hash::{Hash, Hasher};

    let Some(obj) = args.as_object() else {
        if args.is_null() {
            return 0;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        args.to_string().hash(&mut hasher);
        return hasher.finish();
    };

    // BTreeMap 保证按键名排序，指纹不依赖模型给出的 JSON 键顺序
    let mut rest: BTreeMap<&str, &serde_json::Value> = BTreeMap::new();
    for (k, v) in obj {
        if excluded.contains(&k.as_str()) || v.is_null() {
            continue;
        }
        rest.insert(k.as_str(), v);
    }
    if rest.is_empty() {
        return 0;
    }
    let mut acc = String::new();
    for (k, v) in &rest {
        acc.push_str(k);
        acc.push('=');
        acc.push_str(&v.to_string());
        acc.push(';');
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    acc.hash(&mut hasher);
    hasher.finish()
}

/// 将路径参数归一化为稳定形式（用于身份判重，不涉及实际文件访问）。
fn normalize_path_for_identity(p: &str, working_dir: &str) -> String {
    let p = p.trim().replace('\\', "/");
    let parsed = std::path::Path::new(&p);
    let pb = if parsed.is_absolute() {
        parsed.to_path_buf()
    } else {
        std::path::Path::new(working_dir).join(parsed)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in pb.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // 词法回退上一级（越界时忽略，判重用途可容忍）
                parts.pop();
            }
            other => parts.push(other.as_os_str().to_string_lossy().replace('\\', "/")),
        }
    }
    let mut joined = parts.join("/");
    // 统一盘符小写（仅首字符）
    if joined.len() >= 2 && joined.as_bytes()[1] == b':' {
        if let Some(first) = joined.chars().next() {
            joined = format!(
                "{}{}",
                first.to_ascii_lowercase(),
                &joined[first.len_utf8()..]
            );
        }
    }
    joined.trim_end_matches('/').to_string()
}

// =============================================================================
// 子模块组织
// =============================================================================
//
// 拆分自原单文件（约 1.95 万行），按职责分组：
//   - impl_*：`impl ToolExecutor` 的方法分组
//   - 其余：自由函数按工具/职责分组
// 自由函数原同属 `executor` 命名空间；这里统一 glob 引入以保持相互可见。

pub mod approval;
mod args_truncate;
mod format_helpers;
mod impl_background;
mod impl_cache;
mod impl_core;
mod impl_mcp_undo;
mod impl_terminal;
mod job_snapshot;
mod job_tools;
mod list_grep;
mod misc_tools;
mod output_spool;
mod read_file;
mod run_command;
mod search_shell;
#[cfg(test)]
mod tests;
mod web;
mod write_edit;

use args_truncate::*;
use format_helpers::*;
use list_grep::*;
use misc_tools::*;
use read_file::*;
use run_command::*;
use search_shell::*;
use web::*;
use write_edit::*;

// 以下重导出保持原 `crate::executor::*` 公开路径不变。
pub use approval::{approval_threshold, ApprovalGrant};
pub use args_truncate::{
    extract_diagnostic_lines, format_tool_suggestion, suggest_tool_names, truncate_output_smart,
    truncate_output_smart_v2, TruncationResult, TRUNCATE_BODY_BYTES, TRUNCATE_DEFAULT_MAX_BYTES,
    TRUNCATE_DEFAULT_MAX_LINES,
};
pub use list_grep::{
    normalize_edit_file_write_args, normalize_goal_tool_args, normalize_todo_write_args,
    normalize_tool_args,
};
pub use misc_tools::fetch_url_for_context;
pub use read_file::SCRIPT_SCAN_MAX_LINES;
pub use search_shell::{
    classify_system_mutation, dangerous_command_reason, encoded_command_arg, is_dangerous_command,
    windows_shell_program, SystemMutationIntent,
};
pub use write_edit::{detect_binary_head_blocking, scan_lines_blocking, ScanStats};

pub(crate) use format_helpers::{resolve_path, resolve_read_path};
pub(crate) use read_file::MAX_READ_LINE_LEN;
pub(crate) use web::is_internal_address;
