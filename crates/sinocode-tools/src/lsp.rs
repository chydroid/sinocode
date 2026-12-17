// =============================================================================
// SinoCode Tools - LSP 代码导航（延迟池工具 `lsp`）
// =============================================================================
//
// 实现载体选择：**手写 JSON-RPC over stdio**，不引入 `tower-lsp` / `lsp-types`。
// 理由：
//   1. 只做四个只读请求（definition / references / implementation / hover），
//      `tower-lsp` 是 server 侧框架，client 侧收益低；
//   2. 依赖增量：`tower-lsp` 会带 tokio-util/crossbeam/async-trait 等一整套，
//      而 LSP framing（`Content-Length` 头 + JSON body）手写只有几十行；
//   3. 结果形状用 `serde_json::Value` 解析，避免 `lsp-types` 版本漂移。
//
// 安全与治理：
//   - 子进程经 `process_tree::spawn_with_process_tree` 启动（Windows Job Object /
//     Unix setsid），结束时 `terminate_tree()` 回收整棵进程树；
//   - 整体超时由 `lsp.timeout_secs` 控制，超时即终止进程树（fail-closed）；
//   - 只读工具：不写任何文件，输出走既有双限截断（位置数 ≤100、正文字符 ≤16000）；
//   - 默认关闭（`[lsp] enabled = false`），未配置时返回 `LSP_UNAVAILABLE`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

use crate::error::ToolResult;
use crate::process_tree::{resolve_program, spawn_with_process_tree, ProcessTreeChild};
use crate::types::{ToolContext, ToolExecutionResult};

/// 单次返回的位置条数上限（与 `maxResultChars` 双限之一）。
pub const MAX_LOCATIONS: usize = 100;
/// 单次返回正文的字符上限。
pub const MAX_RESULT_CHARS: usize = 16_000;
/// 单条 LSP 消息体上限，防御畸形 `Content-Length`。
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// `[lsp]` 配置段（对应 TOML 的 `[lsp]`）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LspConfig {
    /// 是否启用 `lsp` 工具。默认关闭：未配置语言服务器时调用一律返回 `LSP_UNAVAILABLE`。
    pub enabled: bool,
    /// 单次调用整体超时（秒），超时即终止整棵进程树。
    pub timeout_secs: u64,
    /// 语言服务器列表（每个语言一条）。
    pub servers: Vec<LspServerConfig>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_secs: 30,
            servers: Vec::new(),
        }
    }
}

/// 单个语言服务器的启动配置。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LspServerConfig {
    /// 语言标识（如 `rust` / `typescript`），也用于在报错信息中区分服务器。
    pub language: String,
    /// 可执行文件名或路径（如 `rust-analyzer`、`typescript-language-server`）。
    pub command: String,
    /// 传给服务器的参数（如 `["--stdio"]`）。
    pub args: Vec<String>,
    /// 工作区根目录；相对路径按 `working_dir` 解析，缺省即 `working_dir`。
    pub root: Option<String>,
    /// 该服务器负责的文件扩展名（不带点，如 `rs` / `ts`），用于按文件推断服务器。
    pub extensions: Vec<String>,
}

impl LspServerConfig {
    fn label(&self) -> &str {
        if self.language.is_empty() {
            &self.command
        } else {
            &self.language
        }
    }
}

/// 内部错误：只用于把失败映射到稳定错误码。
#[derive(Debug)]
enum LspError {
    Unavailable(String),
    Protocol(String),
    Io(String),
}

impl LspError {
    fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "LSP_UNAVAILABLE",
            Self::Protocol(_) | Self::Io(_) => "EXECUTION_FAILED",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Unavailable(m) | Self::Protocol(m) | Self::Io(m) => m.clone(),
        }
    }
}

/// 工具入口：`lsp` 工具的唯一生产实现。
pub async fn execute_lsp(args: &Value, context: &ToolContext) -> ToolResult<ToolExecutionResult> {
    let op = match args.get("operation").and_then(|v| v.as_str()) {
        Some(op) => op.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure_with_code(
                "lsp",
                "缺少必需参数: operation（goToDefinition | findReferences | goToImplementation | hover）",
                "INVALID_ARGS",
            ))
        }
    };
    let request = match LspOperation::parse(&op) {
        Some(r) => r,
        None => {
            return Ok(ToolExecutionResult::failure_with_code(
                "lsp",
                format!(
                    "未知 operation: {}（可选 goToDefinition | findReferences | goToImplementation | hover）",
                    op
                ),
                "INVALID_ARGS",
            ))
        }
    };
    let file_path = match args.get("file_path").and_then(|v| v.as_str()) {
        Some(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ => {
            return Ok(ToolExecutionResult::failure_with_code(
                "lsp",
                "缺少必需参数: file_path（文件绝对路径）",
                "INVALID_ARGS",
            ))
        }
    };
    // 1-based（与 read_file 的行号口径一致），缺省行 1、列 1。
    let line = args
        .get("line")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let column = args
        .get("column")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let language = args
        .get("language")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let cfg = &context.lsp;
    if !cfg.enabled {
        return Ok(ToolExecutionResult::failure_with_code(
            "lsp",
            "LSP 未启用：在 config.toml 的 [lsp] 段设置 enabled = true 并配置 servers 后重试",
            "LSP_UNAVAILABLE",
        ));
    }
    if cfg.servers.is_empty() {
        return Ok(ToolExecutionResult::failure_with_code(
            "lsp",
            "未配置语言服务器：在 config.toml 的 [[lsp.servers]] 中配置 command / language",
            "LSP_UNAVAILABLE",
        ));
    }
    if context.cancellation_token.is_cancelled() {
        return Ok(ToolExecutionResult::failure_with_code(
            "lsp",
            "请求已取消",
            "CANCELLED",
        ));
    }

    let file = PathBuf::from(&file_path);
    if !file.is_file() {
        return Ok(ToolExecutionResult::failure_with_code(
            "lsp",
            format!("文件不存在: {}", file_path),
            "NOT_FOUND",
        ));
    }
    let file = match std::fs::canonicalize(&file) {
        Ok(p) => p,
        Err(e) => {
            return Ok(ToolExecutionResult::failure_with_code(
                "lsp",
                format!("无法解析文件路径 {}: {}", file_path, e),
                "NOT_FOUND",
            ))
        }
    };

    let server = match select_server(cfg, language.as_deref(), &file) {
        Ok(s) => s.clone(),
        Err(msg) => {
            return Ok(ToolExecutionResult::failure_with_code(
                "lsp",
                msg,
                "LSP_UNAVAILABLE",
            ))
        }
    };

    let root = match &server.root {
        Some(r) if Path::new(r).is_absolute() => PathBuf::from(r),
        Some(r) => Path::new(&context.working_dir).join(r),
        None => PathBuf::from(&context.working_dir),
    };
    let root = std::fs::canonicalize(&root).unwrap_or(root);

    let timeout = Duration::from_secs(cfg.timeout_secs.max(1));
    let kill: Arc<Mutex<Option<ProcessTreeChild>>> = Arc::new(Mutex::new(None));
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        timeout,
        run_session(&server, &request, &root, &file, line, column, kill.clone()),
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;

    match outcome {
        Ok(Ok(body)) => {
            let body = crate::executor::truncate_output_smart(&body, MAX_RESULT_CHARS * 4);
            let mut result = ToolExecutionResult::success("lsp", body);
            result.duration_ms = elapsed_ms;
            result
                .metadata
                .insert("operation".to_string(), request.method().to_string());
            result
                .metadata
                .insert("language".to_string(), server.label().to_string());
            Ok(result)
        }
        Ok(Err(err)) => {
            let mut result =
                ToolExecutionResult::failure_with_code("lsp", err.message(), err.code());
            result.duration_ms = elapsed_ms;
            Ok(result)
        }
        Err(_) => {
            // 超时：future 已被丢弃，从 kill 句柄回收整棵进程树。
            if let Some(mut child) = kill.lock().await.take() {
                child.terminate_tree();
            }
            let mut result = ToolExecutionResult::failure_with_code(
                "lsp",
                format!(
                    "LSP 请求超时（{}s，已终止 {} 进程树）",
                    timeout.as_secs(),
                    server.label()
                ),
                "TIMEOUT",
            );
            result.duration_ms = elapsed_ms;
            Ok(result)
        }
    }
}

/// 四个只读操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LspOperation {
    Definition,
    References,
    Implementation,
    Hover,
}

impl LspOperation {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "goToDefinition" | "definition" => Some(Self::Definition),
            "findReferences" | "references" => Some(Self::References),
            "goToImplementation" | "implementation" => Some(Self::Implementation),
            "hover" => Some(Self::Hover),
            _ => None,
        }
    }

    fn method(&self) -> &'static str {
        match self {
            Self::Definition => "textDocument/definition",
            Self::References => "textDocument/references",
            Self::Implementation => "textDocument/implementation",
            Self::Hover => "textDocument/hover",
        }
    }
}

/// 按 `language` 或扩展名挑选服务器；未指定时唯一服务器直接命中。
fn select_server<'a>(
    cfg: &'a LspConfig,
    language: Option<&str>,
    file: &Path,
) -> Result<&'a LspServerConfig, String> {
    if let Some(lang) = language {
        return cfg
            .servers
            .iter()
            .find(|s| s.language.eq_ignore_ascii_case(lang))
            .ok_or_else(|| {
                format!(
                    "未找到 language = {} 的语言服务器（已配置: {}）",
                    lang,
                    cfg.servers
                        .iter()
                        .map(|s| s.label())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            });
    }
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ext.is_empty() {
        if let Some(found) = cfg.servers.iter().find(|s| {
            s.extensions
                .iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
        }) {
            return Ok(found);
        }
    }
    if cfg.servers.len() == 1 {
        return Ok(&cfg.servers[0]);
    }
    Err(format!(
        "无法从扩展名 .{} 推断语言服务器，请显式传 language（已配置: {}）",
        ext,
        cfg.servers
            .iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// 会话主体：启动服务器 → initialize → 请求 → 格式化结果 → 回收进程树。
async fn run_session(
    server: &LspServerConfig,
    request: &LspOperation,
    root: &Path,
    file: &Path,
    line: u64,
    column: u64,
    kill: Arc<Mutex<Option<ProcessTreeChild>>>,
) -> Result<String, LspError> {
    if server.command.trim().is_empty() {
        return Err(LspError::Unavailable(format!(
            "语言服务器 {} 缺少 command",
            server.label()
        )));
    }

    let mut cmd = tokio::process::Command::new(resolve_program(&server.command));
    cmd.args(&server.args)
        .current_dir(root)
        .stdin(std::process::Stdio::piped());
    let mut child = spawn_with_process_tree(&mut cmd)
        .map_err(|e| LspError::Unavailable(format!("启动 {} 失败: {}", server.label(), e)))?;
    let stdin = child
        .stdin()
        .ok_or_else(|| LspError::Io("无法获取语言服务器 stdin".to_string()))?;
    let stdout = child
        .stdout()
        .ok_or_else(|| LspError::Io("无法获取语言服务器 stdout".to_string()))?;
    let stderr = child.stderr();
    let stderr_tail = drain_stderr(stderr);
    // 先交出进程句柄：超时被丢弃时由调用方经该句柄回收整棵进程树。
    *kill.lock().await = Some(child);

    let result = session_inner(
        stdin,
        stdout,
        request,
        root,
        file,
        line,
        column,
        stderr_tail,
    )
    .await;

    if let Some(mut child) = kill.lock().await.take() {
        child.terminate_tree();
    }
    result
}

/// 把 stderr 排空到环形尾部缓冲：不读走会让服务器在管道写满时阻塞。
fn drain_stderr(stderr: Option<ChildStderr>) -> Arc<Mutex<Vec<String>>> {
    let tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let mut guard = tail.lock().await;
                        guard.push(line.trim_end().to_string());
                        if guard.len() > 20 {
                            guard.remove(0);
                        }
                    }
                }
            }
        });
    }
    tail
}

#[allow(clippy::too_many_arguments)]
async fn session_inner(
    stdin: ChildStdin,
    stdout: ChildStdout,
    request: &LspOperation,
    root: &Path,
    file: &Path,
    line: u64,
    column: u64,
    stderr_tail: Arc<Mutex<Vec<String>>>,
) -> Result<String, LspError> {
    let mut session = Session {
        stdin,
        reader: BufReader::new(stdout),
        next_id: 1,
    };
    let uri = path_to_uri(file);
    let root_uri = path_to_uri(root);

    let init_params = json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "sinocode", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": root_uri,
        "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
        "capabilities": {
            "workspace": { "configuration": false, "workspaceFolders": true },
            "textDocument": {
                "definition": {},
                "references": {},
                "implementation": {},
                "hover": { "contentFormat": ["markdown", "plaintext"] }
            }
        }
    });
    session
        .request("initialize", init_params, &stderr_tail)
        .await
        .map_err(|e| with_stderr(e, &stderr_tail))?;
    session
        .notify("initialized", json!({}))
        .await
        .map_err(|e| with_stderr(e, &stderr_tail))?;

    let position = json!({
        "line": line - 1,
        "character": column.saturating_sub(1),
    });
    let params = match request {
        LspOperation::References => json!({
            "textDocument": { "uri": uri },
            "position": position,
            "context": { "includeDeclaration": true }
        }),
        _ => json!({
            "textDocument": { "uri": uri },
            "position": position,
        }),
    };

    let value = session
        .request(request.method(), params, &stderr_tail)
        .await
        .map_err(|e| with_stderr(e, &stderr_tail))?;

    Ok(match request {
        LspOperation::Hover => format_hover(&value),
        _ => format_locations(&value, MAX_LOCATIONS),
    })
}

/// 把服务器 stderr 尾部拼进错误消息，便于定位「服务器启动失败」类问题。
fn with_stderr(err: LspError, stderr_tail: &Arc<Mutex<Vec<String>>>) -> LspError {
    let tail = stderr_tail
        .try_lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if tail.is_empty() {
        return err;
    }
    let joined = tail.join("\n");
    match err {
        LspError::Unavailable(m) => {
            LspError::Unavailable(format!("{}\n服务器 stderr:\n{}", m, joined))
        }
        LspError::Protocol(m) => LspError::Protocol(format!("{}\n服务器 stderr:\n{}", m, joined)),
        other => other,
    }
}

struct Session {
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: i64,
}

impl Session {
    async fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        write_message(
            &mut self.stdin,
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
        )
        .await
    }

    /// 发送请求并等待同 id 的响应；期间服务器发来的请求回 `null`、通知忽略。
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        stderr_tail: &Arc<Mutex<Vec<String>>>,
    ) -> Result<Value, LspError> {
        let id = self.next_id;
        self.next_id += 1;
        write_message(
            &mut self.stdin,
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        )
        .await?;
        loop {
            let msg = match read_message(&mut self.reader).await {
                Ok(m) => m,
                Err(err) => return Err(with_stderr(err, stderr_tail)),
            };
            let msg_id = msg.get("id");
            let has_method = msg.get("method").is_some();
            if has_method && msg_id.is_some() {
                // 服务器 → 客户端请求（如 workspace/configuration、window/workDoneProgress/create）
                let result = if msg.get("method").and_then(|m| m.as_str())
                    == Some("workspace/configuration")
                {
                    let n = msg["params"]["items"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0);
                    Value::Array(vec![Value::Null; n])
                } else {
                    Value::Null
                };
                write_message(
                    &mut self.stdin,
                    &json!({ "jsonrpc": "2.0", "id": msg_id.cloned().unwrap_or(Value::Null), "result": result }),
                )
                .await?;
                continue;
            }
            if let Some(server_id) = msg_id {
                if server_id.as_i64() != Some(id) {
                    continue;
                }
                if let Some(err) = msg.get("error") {
                    let text = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("未知错误");
                    return Err(LspError::Protocol(format!("{} 失败: {}", method, text)));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // 通知（如 $/progress、window/logMessage）：忽略
        }
    }
}

async fn write_message(stdin: &mut ChildStdin, value: &Value) -> Result<(), LspError> {
    let body = serde_json::to_vec(value)
        .map_err(|e| LspError::Protocol(format!("序列化 LSP 消息失败: {}", e)))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    stdin
        .write_all(header.as_bytes())
        .await
        .map_err(|e| LspError::Io(format!("写入语言服务器失败: {}", e)))?;
    stdin
        .write_all(&body)
        .await
        .map_err(|e| LspError::Io(format!("写入语言服务器失败: {}", e)))?;
    stdin
        .flush()
        .await
        .map_err(|e| LspError::Io(format!("刷新语言服务器 stdin 失败: {}", e)))?;
    Ok(())
}

async fn read_message(reader: &mut BufReader<ChildStdout>) -> Result<Value, LspError> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|e| LspError::Io(format!("读取语言服务器输出失败: {}", e)))?;
        if read == 0 {
            return Err(LspError::Protocol(
                "语言服务器提前关闭 stdout（可能启动失败或退出）".to_string(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            let _ = rest;
            content_length = trimmed
                .split_once(':')
                .and_then(|(_, v)| v.trim().parse::<usize>().ok());
        }
    }
    let len = content_length
        .ok_or_else(|| LspError::Protocol("LSP 消息缺少 Content-Length 头".to_string()))?;
    if len > MAX_MESSAGE_BYTES {
        return Err(LspError::Protocol(format!(
            "LSP 消息体过大（{} 字节，上限 {}）",
            len, MAX_MESSAGE_BYTES
        )));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| LspError::Io(format!("读取 LSP 消息体失败: {}", e)))?;
    serde_json::from_slice(&buf)
        .map_err(|e| LspError::Protocol(format!("解析 LSP 消息失败: {}", e)))
}

/// 位置结果 → `路径:行:列`（1-based）行列表，去重并限条数。
fn format_locations(value: &Value, limit: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total = 0usize;
    let items: Vec<&Value> = match value {
        Value::Array(arr) => arr.iter().collect(),
        Value::Null => Vec::new(),
        single => vec![single],
    };
    for item in items {
        let Some((uri, range)) = location_of(item) else {
            continue;
        };
        let Some(path) = uri_to_path(&uri) else {
            continue;
        };
        let line = range
            .get("start")
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            + 1;
        let col = range
            .get("start")
            .and_then(|s| s.get("character"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            + 1;
        let entry = format!("{}:{}:{}", path, line, col);
        if seen.insert(entry.clone()) {
            // 总数按**唯一**位置计：重复项不该让「共 N 处」虚高。
            total += 1;
            if lines.len() < limit {
                lines.push(entry);
            }
        }
    }
    if lines.is_empty() {
        return "LSP 未返回任何位置（该位置可能没有定义/引用）。".to_string();
    }
    let mut out = lines.join("\n");
    if total > lines.len() {
        out.push_str(&format!(
            "\n… 已截断：共 {} 处，仅显示前 {} 处",
            total,
            lines.len()
        ));
    }
    out
}

/// 兼容 `Location`（uri + range）与 `LocationLink`（targetUri + targetSelectionRange）。
fn location_of(item: &Value) -> Option<(String, Value)> {
    if let Some(uri) = item.get("uri").and_then(|v| v.as_str()) {
        let range = item.get("range").cloned().unwrap_or(Value::Null);
        return Some((uri.to_string(), range));
    }
    let uri = item.get("targetUri").and_then(|v| v.as_str())?;
    let range = item
        .get("targetSelectionRange")
        .or_else(|| item.get("targetRange"))
        .cloned()
        .unwrap_or(Value::Null);
    Some((uri.to_string(), range))
}

/// hover 结果：`contents` 可能是 `MarkupContent`、字符串或 `MarkedString[]`。
fn format_hover(value: &Value) -> String {
    let contents = value.get("contents").unwrap_or(value);
    let text = match contents {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .map(marked_string_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        other => marked_string_text(other),
    };
    let text = text.trim();
    if text.is_empty() {
        "LSP 未返回悬停信息。".to_string()
    } else {
        text.to_string()
    }
}

fn marked_string_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(map) => map
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

/// 路径 → `file://` URI（Windows 盘符转 `/D:/...`，其余字符百分号编码）。
fn path_to_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 8);
    for byte in raw.bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if keep {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{:02X}", byte));
        }
    }
    if encoded.starts_with('/') {
        format!("file://{}", encoded)
    } else {
        format!("file:///{}", encoded)
    }
}

/// `file://` URI → 本地路径（去百分号编码，Windows 去掉盘符前导 `/`）。
fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    let decoded = if cfg!(windows) {
        let stripped = decoded.strip_prefix('/').unwrap_or(&decoded);
        stripped.to_string()
    } else {
        decoded
    };
    Some(decoded.replace('/', if cfg!(windows) { "\\" } else { "/" }))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_to_uri_encodes_windows_path() {
        let uri = path_to_uri(Path::new("D:/develop/my proj/a.rs"));
        assert_eq!(uri, "file:///D:/develop/my%20proj/a.rs");
    }

    #[test]
    fn uri_to_path_roundtrips() {
        let uri = path_to_uri(Path::new("D:/develop/my proj/a.rs"));
        let back = uri_to_path(&uri).unwrap();
        assert!(back.ends_with("my proj\\a.rs") || back.ends_with("my proj/a.rs"));
    }

    #[test]
    fn format_locations_dedupes_and_caps() {
        let value = json!([
            {"uri": "file:///D:/p/a.rs", "range": {"start": {"line": 4, "character": 2}}},
            {"uri": "file:///D:/p/a.rs", "range": {"start": {"line": 4, "character": 2}}},
            {"uri": "file:///D:/p/b.rs", "range": {"start": {"line": 0, "character": 0}}}
        ]);
        let out = format_locations(&value, MAX_LOCATIONS);
        assert_eq!(out.lines().count(), 2, "重复位置应去重: {}", out);
        assert!(out.contains("a.rs:5:3"), "{}", out);
        assert!(out.contains("b.rs:1:1"), "{}", out);
    }

    #[test]
    fn format_locations_handles_location_link_and_truncation() {
        let value = json!([
            {"targetUri": "file:///D:/p/a.rs", "targetSelectionRange": {"start": {"line": 1, "character": 1}}},
            {"targetUri": "file:///D:/p/b.rs", "targetRange": {"start": {"line": 2, "character": 2}}}
        ]);
        let out = format_locations(&value, 1);
        assert!(out.contains("a.rs:2:2"), "{}", out);
        assert!(out.contains("已截断"), "{}", out);
    }

    #[test]
    fn format_locations_empty_is_explicit() {
        assert!(format_locations(&Value::Null, 10).contains("未返回任何位置"));
    }

    #[test]
    fn format_hover_reads_markup_content_and_array() {
        let markup = json!({"contents": {"kind": "markdown", "value": "`fn main()`"}});
        assert_eq!(format_hover(&markup), "`fn main()`");
        let array = json!({"contents": [{"language": "rust", "value": "let a = 1;"}, "plain"]});
        assert_eq!(format_hover(&array), "let a = 1;\n\nplain");
    }

    #[test]
    fn select_server_prefers_language_then_extension_then_single() {
        let cfg = LspConfig {
            enabled: true,
            timeout_secs: 30,
            servers: vec![
                LspServerConfig {
                    language: "rust".into(),
                    command: "rust-analyzer".into(),
                    extensions: vec!["rs".into()],
                    ..Default::default()
                },
                LspServerConfig {
                    language: "typescript".into(),
                    command: "typescript-language-server".into(),
                    extensions: vec!["ts".into()],
                    ..Default::default()
                },
            ],
        };
        assert_eq!(
            select_server(&cfg, Some("typescript"), Path::new("a.rs"))
                .unwrap()
                .language,
            "typescript"
        );
        assert_eq!(
            select_server(&cfg, None, Path::new("a.rs"))
                .unwrap()
                .language,
            "rust"
        );
        assert!(select_server(&cfg, None, Path::new("a.zig")).is_err());

        let single = LspConfig {
            servers: vec![LspServerConfig {
                language: "go".into(),
                command: "gopls".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            select_server(&single, None, Path::new("a.zig"))
                .unwrap()
                .language,
            "go"
        );
    }

    #[test]
    fn operation_parses_aliases() {
        assert_eq!(
            LspOperation::parse("goToDefinition"),
            Some(LspOperation::Definition)
        );
        assert_eq!(
            LspOperation::parse("findReferences"),
            Some(LspOperation::References)
        );
        assert_eq!(LspOperation::parse("hover"), Some(LspOperation::Hover));
        assert_eq!(LspOperation::parse("unknown"), None);
    }
}
