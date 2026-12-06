//! MCP 客户端协议一致性套件（离线、可回归）
//!
//! # 为什么是自建套件，而不是直接跑官方 `@modelcontextprotocol/conformance`
//!
//! 官方套件的 `server` 子命令只接受 `--url`（HTTP MCP **server**），而本项目
//! 的 `--mcp-server` 是 stdio NDJSON；官方 `client` 子命令要求被测 client 完成
//! 2025-03-26 及以后版本的握手与 OAuth 回环，而本项目 OAuth 明确挂起
//! （见 `docs/mcp-oauth-assessment.md`）。直接搬运等于先做一轮协议大升级，
//! 且绝大多数场景只能登记为「预期失败」，挡不住真实回归。
//!
//! 因此这里用**与官方套件同形**的门禁：本地起一个 scenario HTTP server，
//! 驱动**真实的** `McpHttpClient`，把每条断言记成 check，再用提交的
//! `mcp_conformance_baseline.json` 判定「基线通过项退化/消失即失败」。
//! 全程不联网、不依赖 node/POSIX shell，Windows 与 CI 都能跑。
//!
//! 升级基线（必须先人工复核输出）：
//! `SINOCODE_UPDATE_MCP_BASELINE=1 cargo test -p sinocode-tools --test mcp_conformance`
//!
//! 判定口径与 Pi 的 `test/mcp-conformance/run.ts` 一致：
//! - baseline 中 `passing` 的 check 缺失或变 fail → 回归，测试失败；
//! - 新出现的 fail（未登记在 `failing`）→ 回归，测试失败；
//! - 变好（fail → pass）只报告，不阻断。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sinocode_tools::mcp::{McpHttpClient, CLIENT_PROTOCOL_VERSION};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const CONFORMANCE_ID: &str = "sinocode-inhouse/1";
const SESSION_ID: &str = "sess-42";

// =============================================================================
// 检查结果与基线
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Check {
    id: String,
    pass: bool,
    message: String,
}

fn check(id: &str, pass: bool, message: impl Into<String>) -> Check {
    Check {
        id: id.to_string(),
        pass,
        message: message.into(),
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ScenarioBaseline {
    passing: Vec<String>,
    failing: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Baseline {
    conformance: String,
    scenarios: BTreeMap<String, ScenarioBaseline>,
}

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_conformance_baseline.json")
}

fn to_baseline(results: &BTreeMap<String, Vec<Check>>) -> Baseline {
    let scenarios = results
        .iter()
        .map(|(name, checks)| {
            (
                name.clone(),
                ScenarioBaseline {
                    passing: checks
                        .iter()
                        .filter(|c| c.pass)
                        .map(|c| c.id.clone())
                        .collect(),
                    failing: checks
                        .iter()
                        .filter(|c| !c.pass)
                        .map(|c| c.id.clone())
                        .collect(),
                },
            )
        })
        .collect();
    Baseline {
        conformance: CONFORMANCE_ID.to_string(),
        scenarios,
    }
}

/// 返回所有回归项；空向量表示门禁通过。
fn evaluate(results: &BTreeMap<String, Vec<Check>>, baseline: &Baseline) -> Vec<String> {
    let mut regressions = Vec::new();

    for (scenario, expected) in &baseline.scenarios {
        let Some(checks) = results.get(scenario) else {
            regressions.push(format!("{scenario}: 场景未执行"));
            continue;
        };
        for id in &expected.passing {
            match checks.iter().find(|c| &c.id == id) {
                None => regressions.push(format!("{scenario}/{id}: 基线通过项未上报")),
                Some(c) if !c.pass => {
                    regressions.push(format!("{scenario}/{id}: 退化为失败 — {}", c.message))
                }
                _ => {}
            }
        }
    }

    for (scenario, checks) in results {
        let expected = baseline.scenarios.get(scenario);
        for c in checks {
            let known_failure = expected.map(|e| e.failing.contains(&c.id)).unwrap_or(false);
            if !c.pass && !known_failure {
                regressions.push(format!("{scenario}/{}: 失败且未登记 — {}", c.id, c.message));
            }
        }
    }

    regressions
}

// =============================================================================
// 极简 HTTP/1.1 scenario server（无额外依赖）
// =============================================================================

#[derive(Debug, Clone)]
struct CapturedRequest {
    /// 小写化的 header 名 → 值
    headers: HashMap<String, String>,
    body: Value,
}

impl CapturedRequest {
    fn method(&self) -> &str {
        self.body
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    fn is_notification(&self) -> bool {
        self.body.get("id").is_none()
    }
}

struct ResponseSpec {
    status: u16,
    content_type: &'static str,
    extra_headers: Vec<(String, String)>,
    body: String,
    /// 把响应体拆成两段写出（中间 yield），用于模拟事件/字符被 TCP 拆包
    split_at: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerMode {
    Standard,
    Downgrade,
    UnknownVersion,
    MissingVersion,
    NoSessionId,
    SseToolsList,
    /// SSE 流里先推 `notifications/tools/list_changed`，再推 tools/list 结果
    SseToolListChanged,
    /// SSE 结果含多字节字符，且响应体被拆在多字节字符中间写出
    SseSplitUtf8,
    /// SSE 事件流结束时没有以空行收尾（最后一条事件仍须被解析）
    SseEofWithoutTrailingBlank,
    ErrorOnCall,
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "echo",
                "description": "回显输入",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
            },
            {
                "name": "add_numbers",
                "description": "两数相加",
                "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}}}
            }
        ]
    })
}

fn call_result() -> Value {
    json!({
        "content": [{"type": "text", "text": "pong-from-scenario"}],
        "isError": false
    })
}

fn call_result_with_text(text: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": false
    })
}

fn json_response(id: Value, result: Value, extra_headers: Vec<(String, String)>) -> ResponseSpec {
    ResponseSpec {
        status: 200,
        content_type: "application/json",
        extra_headers,
        body: json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        split_at: None,
    }
}

fn respond(mode: ServerMode, req: &CapturedRequest) -> ResponseSpec {
    // JSON-RPC 通知不期待响应体；返回 202 且不写 content-type: application/json
    // 之外的东西，客户端只检查连接是否成功。
    if req.is_notification() {
        return ResponseSpec {
            status: 202,
            content_type: "application/json",
            extra_headers: vec![],
            body: String::new(),
            split_at: None,
        };
    }

    let id = req.body.get("id").cloned().unwrap_or(json!(1));
    let session_headers = || -> Vec<(String, String)> {
        if mode == ServerMode::NoSessionId {
            vec![]
        } else {
            vec![("Mcp-Session-Id".to_string(), SESSION_ID.to_string())]
        }
    };

    match req.method() {
        "initialize" => {
            let version = match mode {
                ServerMode::Downgrade => "2024-11-05",
                ServerMode::UnknownVersion => "1999-01-01",
                ServerMode::MissingVersion => "",
                _ => "2025-06-18",
            };
            let mut result = json!({
                "capabilities": {
                    "tools": {"listChanged": mode == ServerMode::SseToolListChanged}
                },
                "serverInfo": {"name": "scenario-server", "version": "1.0.0"}
            });
            if mode != ServerMode::MissingVersion {
                result["protocolVersion"] = json!(version);
            }
            json_response(id, result, session_headers())
        }
        "tools/list" => {
            if mode == ServerMode::SseToolsList {
                ResponseSpec {
                    status: 200,
                    content_type: "text/event-stream",
                    extra_headers: vec![],
                    body: format!(
                        "data: {}\n\n",
                        json!({"jsonrpc": "2.0", "id": id, "result": tool_definitions()})
                    ),
                    split_at: None,
                }
            } else if mode == ServerMode::SseToolListChanged {
                // 服务端在同一事件流里先推通知、再给响应：客户端不能把通知
                // 当成 result/error 吞掉，也不能因此丢掉随后到来的真实结果。
                let notification = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed",
                    "params": {}
                });
                ResponseSpec {
                    status: 200,
                    content_type: "text/event-stream",
                    extra_headers: vec![],
                    body: format!(
                        "data: {notification}\n\ndata: {}\n\n",
                        json!({"jsonrpc": "2.0", "id": id, "result": tool_definitions()})
                    ),
                    split_at: None,
                }
            } else {
                json_response(id, tool_definitions(), vec![])
            }
        }
        "tools/call" => {
            if mode == ServerMode::ErrorOnCall {
                ResponseSpec {
                    status: 200,
                    content_type: "application/json",
                    extra_headers: vec![],
                    body: json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32603, "message": "scenario-error-marker"}
                    })
                    .to_string(),
                    split_at: None,
                }
            } else if mode == ServerMode::SseSplitUtf8 {
                // 「中」是多字节字符：让响应体在这个字符的 UTF-8 序列中间被拆包。
                let body = format!(
                    "data: {}

",
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": call_result_with_text("中文😀pong")
                    })
                );
                let split = body.find('中').map(|i| i + 1);
                ResponseSpec {
                    status: 200,
                    content_type: "text/event-stream",
                    extra_headers: vec![],
                    body,
                    split_at: split,
                }
            } else if mode == ServerMode::SseEofWithoutTrailingBlank {
                // 最后一条事件不以空行收尾：流关闭时仍必须把它当有效事件解析。
                ResponseSpec {
                    status: 200,
                    content_type: "text/event-stream",
                    extra_headers: vec![],
                    body: format!(
                        "data: {}",
                        json!({"jsonrpc": "2.0", "id": id, "result": call_result()})
                    ),
                    split_at: None,
                }
            } else {
                json_response(id, call_result(), vec![])
            }
        }
        other => ResponseSpec {
            status: 200,
            content_type: "application/json",
            extra_headers: vec![],
            body: json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("unexpected method {other}")}
            })
            .to_string(),
            split_at: None,
        },
    }
}

async fn read_http_request(stream: &mut TcpStream) -> std::io::Result<CapturedRequest> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "请求头未读完即断开",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "请求头过大",
            ));
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut headers = HashMap::new();
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let end = (header_end + len).min(buf.len());
    let body = serde_json::from_slice(&buf[header_end..end]).unwrap_or(Value::Null);
    Ok(CapturedRequest { headers, body })
}

async fn write_http_response(stream: &mut TcpStream, spec: ResponseSpec) -> std::io::Result<()> {
    let reason = match spec.status {
        202 => "Accepted",
        400 => "Bad Request",
        _ => "OK",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        spec.status,
        reason,
        spec.content_type,
        spec.body.len()
    );
    for (k, v) in &spec.extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    match spec.split_at {
        Some(at) if at < spec.body.len() => {
            // 拆成两个 TCP 写出，中间让出执行权，确保客户端看到两个 chunk
            stream.write_all(&spec.body.as_bytes()[..at]).await?;
            stream.flush().await?;
            tokio::time::sleep(Duration::from_millis(30)).await;
            stream.write_all(&spec.body.as_bytes()[at..]).await?;
        }
        _ => stream.write_all(spec.body.as_bytes()).await?,
    }
    stream.flush().await
}

async fn run_server(
    listener: TcpListener,
    mode: ServerMode,
    tx: mpsc::UnboundedSender<CapturedRequest>,
) {
    loop {
        let accepted = tokio::time::timeout(Duration::from_secs(15), listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accepted else {
            break;
        };
        let req = match read_http_request(&mut stream).await {
            Ok(r) => r,
            Err(_) => break,
        };
        let spec = respond(mode, &req);
        let _ = tx.send(req);
        if write_http_response(&mut stream, spec).await.is_err() {
            break;
        }
    }
}

struct Scenario {
    client: McpHttpClient,
    rx: mpsc::UnboundedReceiver<CapturedRequest>,
    server: tokio::task::JoinHandle<()>,
}

impl Scenario {
    async fn start(mode: ServerMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定本地回环端口");
        let addr = listener.local_addr().expect("读取监听地址");
        let (tx, rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(run_server(listener, mode, tx));
        let client =
            McpHttpClient::with_headers_trusted(format!("http://{addr}/mcp"), HashMap::new())
                .expect("创建 MCP HTTP 客户端");
        Self { client, rx, server }
    }

    fn finish(mut self) -> Vec<CapturedRequest> {
        self.server.abort();
        let mut out = Vec::new();
        while let Ok(req) = self.rx.try_recv() {
            out.push(req);
        }
        out
    }
}

fn find<'a>(requests: &'a [CapturedRequest], method: &str) -> Option<&'a CapturedRequest> {
    requests.iter().find(|r| r.method() == method)
}

// =============================================================================
// Scenarios
// =============================================================================

async fn scenario_initialize() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::Standard).await;
    let init = s.client.initialize().await;
    let requests = s.finish();

    let first = requests.first();
    let requested = first
        .and_then(|r| r.body.get("params"))
        .and_then(|p| p.get("protocolVersion"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let client_name = first
        .and_then(|r| r.body.get("params"))
        .and_then(|p| p.get("clientInfo"))
        .and_then(|c| c.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "requests-supported-version",
            requested == CLIENT_PROTOCOL_VERSION,
            format!("客户端请求了 {requested:?}，期望 {CLIENT_PROTOCOL_VERSION:?}"),
        ),
        check(
            "sends-initialized-notification",
            find(&requests, "notifications/initialized").is_some(),
            format!("共收到 {} 条请求", requests.len()),
        ),
        check(
            "declares-client-info",
            client_name == "sinocode",
            format!("clientInfo.name = {client_name:?}"),
        ),
    ]
}

async fn scenario_version_header() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::Standard).await;
    let init = s.client.initialize().await;
    let negotiated = s.client.negotiated_protocol_version().map(str::to_string);
    let list = s.client.list_tools().await;
    let requests = s.finish();

    let init_req = find(&requests, "initialize");
    let list_req = find(&requests, "tools/list");
    let notification = find(&requests, "notifications/initialized");

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "negotiated-version-exposed",
            negotiated.as_deref() == Some("2025-06-18"),
            format!("协商版本 = {negotiated:?}"),
        ),
        check(
            "no-header-on-initialize",
            init_req.is_some_and(|r| r.header("mcp-protocol-version").is_none()),
            "握手请求不应带协商后的版本头",
        ),
        check(
            "header-on-tools-list",
            list_req.and_then(|r| r.header("mcp-protocol-version")) == Some("2025-06-18"),
            format!(
                "tools/list 版本头 = {:?}",
                list_req.and_then(|r| r.header("mcp-protocol-version"))
            ),
        ),
        check(
            "header-on-notification",
            notification.and_then(|r| r.header("mcp-protocol-version")) == Some("2025-06-18"),
            "initialized 通知也应带版本头",
        ),
        check(
            "post-handshake-request-still-works",
            list.is_ok(),
            format!("tools/list 结果: {list:?}"),
        ),
    ]
}

async fn scenario_downgrade() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::Downgrade).await;
    let init = s.client.initialize().await;
    let negotiated = s.client.negotiated_protocol_version().map(str::to_string);
    let list = s.client.list_tools().await;
    let requests = s.finish();
    let header = find(&requests, "tools/list")
        .and_then(|r| r.header("mcp-protocol-version"))
        .map(str::to_string);

    vec![
        check(
            "downgrade-accepted",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "downgraded-version-exposed",
            negotiated.as_deref() == Some("2024-11-05"),
            format!("协商版本 = {negotiated:?}"),
        ),
        check(
            "header-uses-downgraded-version",
            header.as_deref() == Some("2024-11-05"),
            format!("版本头 = {header:?}"),
        ),
        check(
            "tools-still-usable-after-downgrade",
            list.is_ok_and(|t| t.len() == 2),
            "降级后 tools/list 仍应可用",
        ),
    ]
}

async fn scenario_unknown_version() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::UnknownVersion).await;
    let init = s.client.initialize().await;
    let negotiated = s.client.negotiated_protocol_version().map(str::to_string);
    let list = s.client.list_tools().await;
    let requests = s.finish();
    let header = find(&requests, "tools/list")
        .and_then(|r| r.header("mcp-protocol-version"))
        .map(str::to_string);

    vec![
        check(
            "handshake-still-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "unknown-version-not-adopted",
            negotiated.is_none(),
            format!("协商版本 = {negotiated:?}"),
        ),
        check(
            "no-header-when-unknown",
            header.is_none(),
            format!("版本头 = {header:?}"),
        ),
        check(
            "tools-still-usable",
            list.is_ok_and(|t| t.len() == 2),
            "不认识的版本不得让服务器不可用",
        ),
    ]
}

async fn scenario_missing_version() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::MissingVersion).await;
    let init = s.client.initialize().await;
    let list = s.client.list_tools().await;
    let requests = s.finish();
    let header = find(&requests, "tools/list")
        .and_then(|r| r.header("mcp-protocol-version"))
        .map(str::to_string);

    vec![
        check(
            "handshake-still-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "no-header-when-missing",
            header.is_none(),
            format!("版本头 = {header:?}"),
        ),
        check(
            "tools-still-usable",
            list.is_ok_and(|t| t.len() == 2),
            "老服务器不回 protocolVersion 时仍应可用",
        ),
    ]
}

async fn scenario_session_id() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::Standard).await;
    let init = s.client.initialize().await;
    let _ = s.client.list_tools().await;
    let requests = s.finish();

    let init_req = find(&requests, "initialize");
    let list_req = find(&requests, "tools/list");
    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "no-session-on-first-request",
            init_req.is_some_and(|r| r.header("mcp-session-id").is_none()),
            "第一次请求不应伪造会话 ID",
        ),
        check(
            "session-id-propagated",
            list_req.and_then(|r| r.header("mcp-session-id")) == Some(SESSION_ID),
            format!(
                "会话头 = {:?}",
                list_req.and_then(|r| r.header("mcp-session-id"))
            ),
        ),
    ]
}

async fn scenario_no_session_id() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::NoSessionId).await;
    let init = s.client.initialize().await;
    let list = s.client.list_tools().await;
    let requests = s.finish();

    vec![
        check(
            "handshake-without-session-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "no-fabricated-session-header",
            requests
                .iter()
                .all(|r| r.header("mcp-session-id").is_none()),
            "服务端未给会话 ID 时不得伪造",
        ),
        check(
            "tools-usable-without-session",
            list.is_ok_and(|t| t.len() == 2),
            "无会话也应能列工具",
        ),
    ]
}

async fn scenario_tools() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::Standard).await;
    let init = s.client.initialize().await;
    let list = s.client.list_tools().await;
    let call = s.client.call_tool("echo", json!({"text": "hi"})).await;
    let requests = s.finish();

    let names: Vec<String> = list
        .as_ref()
        .map(|tools| tools.iter().map(|t| t.name.clone()).collect())
        .unwrap_or_default();
    let call_text = call
        .as_ref()
        .ok()
        .and_then(|r| r.content.clone())
        .unwrap_or_default();
    let call_req = find(&requests, "tools/call");

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "lists-all-tools",
            names == vec!["echo", "add_numbers"],
            format!("工具列表 = {names:?}"),
        ),
        check(
            "sends-call-with-remote-name",
            call_req
                .and_then(|r| r.body.get("params"))
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
                == Some("echo"),
            "tools/call 应原样传远端工具名",
        ),
        check(
            "call-succeeds",
            call.as_ref().is_ok_and(|r| r.success),
            format!("调用结果: {call:?}"),
        ),
        check(
            "call-extracts-text-content",
            call_text.contains("pong-from-scenario"),
            format!("抽取的文本 = {call_text:?}"),
        ),
    ]
}

async fn scenario_sse() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::SseToolsList).await;
    let init = s.client.initialize().await;
    let list = s.client.list_tools().await;
    s.finish();

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "sse-tools-list-parsed",
            list.as_ref().is_ok_and(|t| t.len() == 2),
            format!("SSE 响应解析结果: {list:?}"),
        ),
    ]
}

async fn scenario_sse_tool_list_changed() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::SseToolListChanged).await;
    let before = s.client.tool_list_generation();
    let init = s.client.initialize().await;
    let list = s.client.list_tools().await;
    let after = s.client.tool_list_generation();
    s.finish();

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "generation-starts-at-zero",
            before == 0,
            format!("初始代次: {before}"),
        ),
        check(
            "list-changed-notification-recorded",
            after == before + 1,
            format!(
                "SSE 通知后代次应从 {before} 变 {}, 实际 {after}",
                before + 1
            ),
        ),
        check(
            "result-still-parsed-after-notification",
            list.as_ref().is_ok_and(|t| t.len() == 2),
            format!("通知之后的 tools/list 结果: {list:?}"),
        ),
    ]
}

async fn scenario_sse_split_utf8() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::SseSplitUtf8).await;
    let init = s.client.initialize().await;
    let call = s.client.call_tool("echo", json!({})).await;
    s.finish();
    let text = call
        .as_ref()
        .ok()
        .and_then(|r| r.content.clone())
        .unwrap_or_default();

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "split-multibyte-utf8-preserved",
            text.contains("中文😀pong"),
            format!("跨 chunk 多字节字符解析结果: {text:?}"),
        ),
    ]
}

async fn scenario_sse_eof_without_trailing_blank() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::SseEofWithoutTrailingBlank).await;
    let init = s.client.initialize().await;
    let call = s.client.call_tool("echo", json!({})).await;
    s.finish();
    let text = call
        .as_ref()
        .ok()
        .and_then(|r| r.content.clone())
        .unwrap_or_default();

    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "unterminated-final-event-parsed",
            text.contains("pong-from-scenario"),
            format!("流结束前未收尾事件的解析结果: {text:?}"),
        ),
    ]
}

async fn scenario_jsonrpc_error() -> Vec<Check> {
    let mut s = Scenario::start(ServerMode::ErrorOnCall).await;
    let init = s.client.initialize().await;
    let call = s.client.call_tool("echo", json!({})).await;
    s.finish();

    // 项目统一约定（stdio 与 HTTP 两侧一致）：JSON-RPC error 不变成 Rust `Err`，
    // 而是 `Ok(ToolExecutionResult { success: false, error: Some(..) })`，
    // 让模型看到「工具失败」而非「调用异常」。故这里守的是标记与消息不得丢失。
    let (succeeded, err_text) = match &call {
        Ok(r) => (r.success, r.error.clone().unwrap_or_default()),
        Err(e) => (false, e.to_string()),
    };
    vec![
        check(
            "handshake-succeeds",
            init.is_ok(),
            format!("initialize 结果: {init:?}"),
        ),
        check(
            "jsonrpc-error-marks-failure",
            !succeeded,
            format!("调用结果: {call:?}"),
        ),
        check(
            "server-message-preserved",
            err_text.contains("scenario-error-marker"),
            format!("错误应保留服务端消息，实际: {err_text:?}"),
        ),
    ]
}

// =============================================================================
// stdio 常驻 reader 时序契约
// =============================================================================

/// 用 `tokio::io::duplex` 驱动**生产** `drive_stdio_reader`：不联网、不依赖
/// 子进程或 POSIX shell，Windows / CI 都能跑。守住传输层重构后容易退化的
/// 三件事：空闲期推送实时可达、乱序响应按 id 各归其主、EOF 后立即关单。
async fn scenario_stdio_idle_notifications() -> Vec<Check> {
    use sinocode_tools::mcp::stdio_reader::{drive_stdio_reader, ReaderMessage, ResponseRouter};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::BufReader;

    let router = ResponseRouter::new();
    let (writer, reader) = tokio::io::duplex(8192);
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_in_task = seen.clone();
    let router_in_task = router.clone();

    let handle = tokio::spawn(async move {
        drive_stdio_reader(
            BufReader::new(reader),
            router_in_task,
            move |value| {
                let seen = seen_in_task.clone();
                async move {
                    if value.get("method").and_then(|m| m.as_str())
                        == Some("notifications/tools/list_changed")
                    {
                        seen.fetch_add(1, Ordering::SeqCst);
                    }
                }
            },
            || "MCP 服务器关闭了 stdout".to_string(),
        )
        .await
    });

    let mut writer = writer;
    // 1) 完全没有在途请求时推送：旧实现要等下一条请求才会读到
    let idle_write_ok = writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n")
        .await
        .is_ok()
        && writer.flush().await.is_ok();
    let idle_observed = tokio::time::timeout(Duration::from_secs(2), async {
        while seen.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    let pending_after_idle = router.pending_count().await;

    // 2) 两个并发请求，先回 id=12，再回字符串 id="11"
    let rx11 = router.register(11).await;
    let rx12 = router.register(12).await;
    let responses_write_ok = writer
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":12,\"result\":{\"v\":\"twelve\"}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":\"11\",\"result\":{\"v\":\"eleven\"}}\n",
        )
        .await
        .is_ok()
        && writer.flush().await.is_ok();

    let mut routed_ok = rx11.is_ok() && rx12.is_ok();
    if let (Ok(rx11), Ok(rx12)) = (rx11, rx12) {
        let got12 = tokio::time::timeout(Duration::from_secs(2), rx12).await;
        let got11 = tokio::time::timeout(Duration::from_secs(2), rx11).await;
        routed_ok &= matches!(
            got12,
            Ok(Ok(ReaderMessage::Response(ref v))) if v["result"]["v"] == "twelve"
        );
        routed_ok &= matches!(
            got11,
            Ok(Ok(ReaderMessage::Response(ref v))) if v["result"]["v"] == "eleven"
        );
    }
    let pending_after_responses = router.pending_count().await;

    // 3) EOF：在途/后续请求立即失败，不等 300s
    drop(writer);
    let eof_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while !router.is_closed().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    let register_after_eof_fails = router.register(13).await.is_err();
    handle.abort();

    vec![
        check(
            "idle-notification-observed",
            idle_write_ok && idle_observed && seen.load(Ordering::SeqCst) == 1,
            format!("空闲期 list_changed 观测数={}", seen.load(Ordering::SeqCst)),
        ),
        check(
            "idle-notification-needs-no-request",
            pending_after_idle == 0,
            format!("空闲期在途请求数={pending_after_idle}（必须为 0）"),
        ),
        check(
            "out-of-order-responses-routed",
            responses_write_ok && routed_ok && pending_after_responses == 0,
            format!("乱序响应分发={routed_ok}，剩余在途={pending_after_responses}"),
        ),
        check(
            "eof-closes-future-requests",
            eof_closed && register_after_eof_fails,
            format!("EOF 关单={eof_closed}，EOF 后新请求立即失败={register_after_eof_fails}"),
        ),
    ]
}

// =============================================================================
// 门禁入口
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn mcp_client_conformance_regression_gate() {
    let mut results: BTreeMap<String, Vec<Check>> = BTreeMap::new();
    results.insert("initialize".into(), scenario_initialize().await);
    results.insert("version-header".into(), scenario_version_header().await);
    results.insert("downgrade".into(), scenario_downgrade().await);
    results.insert("unknown-version".into(), scenario_unknown_version().await);
    results.insert("missing-version".into(), scenario_missing_version().await);
    results.insert("session-id".into(), scenario_session_id().await);
    results.insert("no-session-id".into(), scenario_no_session_id().await);
    results.insert("tools".into(), scenario_tools().await);
    results.insert("sse".into(), scenario_sse().await);
    results.insert("sse-split-utf8".into(), scenario_sse_split_utf8().await);
    results.insert(
        "sse-eof-without-trailing-blank".into(),
        scenario_sse_eof_without_trailing_blank().await,
    );
    results.insert(
        "sse-tool-list-changed".into(),
        scenario_sse_tool_list_changed().await,
    );
    results.insert("jsonrpc-error".into(), scenario_jsonrpc_error().await);
    results.insert(
        "stdio-idle-notifications".into(),
        scenario_stdio_idle_notifications().await,
    );

    // 把本次结果写到 target/，便于失败时逐条查看（不进版本库）。
    let checks_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mcp-conformance-checks.json");
    if let Some(parent) = checks_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &checks_path,
        serde_json::to_string_pretty(&results).unwrap_or_default(),
    );

    let path = baseline_path();
    if std::env::var_os("SINOCODE_UPDATE_MCP_BASELINE").is_some() {
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::to_string_pretty(&to_baseline(&results)).unwrap()
            ),
        )
        .expect("写入 baseline");
        eprintln!("已更新 baseline: {}", path.display());
        return;
    }

    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读取 baseline 失败 {}: {e}", path.display()));
    let baseline: Baseline = serde_json::from_str(&raw).expect("baseline 不是合法 JSON");
    assert_eq!(
        baseline.conformance, CONFORMANCE_ID,
        "基线来自另一版套件，请复核后重新生成"
    );

    let regressions = evaluate(&results, &baseline);
    assert!(
        regressions.is_empty(),
        "MCP 协议一致性出现 {} 项回归：\n  - {}\n\n逐条结果见 {}",
        regressions.len(),
        regressions.join("\n  - "),
        checks_path.display()
    );
}
