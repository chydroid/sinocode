//! MCP **Server** 侧协议门禁（离线、真实 NDJSON 流）
//!
//! 与 `mcp_conformance.rs`（client 侧、HTTP scenario server）互补：这里驱动
//! `McpServer::serve()` 的**生产协议循环**，用 `tokio::io::duplex` 作 stdio，
//! 在真实逐行 JSON-RPC 流上断言 `notifications/tools/list_changed` 的能力
//! 声明、触发时机与时序。不是另写一份协议实现来自证。
//!
//! 断言刻意不用「超时即无输出」：取消 `read_line` 有 cancel-safety 隐患，
//! 会让偶发丢字节伪装成通过。改为「再发一条请求，收到的下一行必须是它的
//! 响应」——若服务端多推、提前推或重复推通知，下一行就会是通知，测试必红。
//!
//! `McpServer` 含非 `Send` 的执行器回调，因此用 `LocalSet` + `spawn_local`
//! 驱动，而不是 `tokio::spawn`。

use serde_json::{json, Value};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp_server::{McpServer, McpServerRunConfig};
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::{RiskLevel, Tool, ToolCategory};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::task::JoinHandle;
use tokio::time::Duration;

type ServeResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Harness {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    registry: Arc<ToolRegistry>,
    server_task: JoinHandle<ServeResult>,
}

impl Harness {
    /// 必须在 `LocalSet::run_until` 内调用。
    fn start() -> Self {
        let config = McpServerRunConfig::default();
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(
            registry.clone(),
            config.tool_context.clone(),
        ));
        let mut server = McpServer::with_executor(config, registry.clone(), executor);

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, writer) = tokio::io::split(client_io);
        let (server_read, server_writer) = tokio::io::split(server_io);
        let server_task = tokio::task::spawn_local(async move {
            server
                .serve(BufReader::new(server_read), server_writer)
                .await
        });

        Self {
            reader: BufReader::new(client_read),
            writer,
            registry,
            server_task,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_string(&message).expect("序列化请求");
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("写入 server stdin");
        self.writer.flush().await.expect("flush server stdin");
    }

    async fn recv(&mut self) -> Value {
        let mut line = String::new();
        // 只在「本该有输出」时等：超时是防错误实现把套件挂死，不是用来
        // 断言「没有输出」（那种断言靠下一条请求的响应抢占，见文件头）。
        let n = tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut line))
            .await
            .expect("等待 server 输出超时（5s）：协议循环可能漏发了预期消息")
            .expect("读取 server stdout");
        assert!(n > 0, "server 提前关闭了 stdout");
        serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("server 输出不是合法 JSON: {e} (原始: {line:?})"))
    }

    fn add_tool(&self, name: &str) {
        self.registry
            .register(Tool::new(
                name,
                "会话中途上线的工具",
                ToolCategory::Custom("test".to_string()),
                RiskLevel::Low,
            ))
            .expect("注册新工具");
    }

    fn stop(self) {
        self.server_task.abort();
    }
}

fn initialize(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "protocol-gate", "version": "1" }
        }
    })
}

fn initialized() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} })
}

fn ping(id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "ping", "params": {} })
}

fn assert_list_changed(msg: &Value, context: &str) {
    assert_eq!(
        msg["method"], "notifications/tools/list_changed",
        "{context}: 期望工具表变更通知，实际 {msg}"
    );
    assert!(
        msg.get("id").is_none(),
        "{context}: 通知不得带 id，否则客户端会当响应匹配: {msg}"
    );
    assert_eq!(msg["jsonrpc"], "2.0", "{context}: 必须是 JSON-RPC 2.0");
}

/// 握手能力声明 + 版本协商 + 握手前不发通知。
#[tokio::test]
async fn capabilities_and_no_notification_before_handshake() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut h = Harness::start();

            h.send(initialize(1)).await;
            let init = h.recv().await;
            assert_eq!(init["id"], 1);
            assert_eq!(
                init["result"]["protocolVersion"], "2025-06-18",
                "应按客户端请求回显受支持的版本"
            );
            assert_eq!(
                init["result"]["capabilities"]["tools"]["listChanged"], true,
                "动态 registry 必须声明 tools.listChanged"
            );

            // 握手尚未完成时工具表变了：ping 的下一条输出必须是 ping 响应，
            // 不能先蹦出通知（客户端还没声明自己能处理通知）。
            h.add_tool("before_handshake_tool");
            h.send(ping(2)).await;
            let pong = h.recv().await;
            assert_eq!(pong["id"], 2, "握手前不得下发通知，实际收到 {pong}");

            // 握手完成：变更在最近一个安全点下发。
            h.send(initialized()).await;
            let notification = h.recv().await;
            assert_list_changed(&notification, "握手完成后");

            // 代次已对齐，后续请求不得重复下发。
            h.send(ping(3)).await;
            let pong = h.recv().await;
            assert_eq!(pong["id"], 3, "通知不能重复下发，实际收到 {pong}");

            h.stop();
        })
        .await;
}

/// 通知必须在响应之后、只发一次，且客户端随后能拉到新工具。
#[tokio::test]
async fn list_changed_follows_response_and_is_not_repeated() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut h = Harness::start();

            h.send(initialize(1)).await;
            assert_eq!(h.recv().await["id"], 1);
            h.send(initialized()).await;
            // 握手完成时工具表没变：下一条请求的响应必须是它自己的，
            // 不能凭空多出一条通知。
            h.send(ping(2)).await;
            assert_eq!(h.recv().await["id"], 2, "启动时不得误报工具表变更");

            h.add_tool("late_tool");
            h.send(ping(3)).await;
            let pong = h.recv().await;
            assert_eq!(pong["id"], 3, "通知必须写在响应之后，先到的却是 {pong}");
            let notification = h.recv().await;
            assert_list_changed(&notification, "工具注册后");

            // 客户端按通知重新拉表：新工具必须在结果里，证明通知不是空的。
            h.send(json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}
            }))
            .await;
            let list = h.recv().await;
            assert_eq!(list["id"], 4);
            let names: Vec<&str> = list["result"]["tools"]
                .as_array()
                .expect("tools 应为数组")
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert!(
                names.contains(&"late_tool"),
                "tools/list 应包含通知所对应的新工具，实际 {} 个工具",
                names.len()
            );

            // 再来一轮请求，确认没有第二条通知滞留在流里。
            h.send(ping(5)).await;
            assert_eq!(h.recv().await["id"], 5);
            h.send(json!({
                "jsonrpc": "2.0", "id": 6, "method": "ping", "params": {}
            }))
            .await;
            let last = h.recv().await;
            assert_eq!(last["id"], 6, "发现重复/滞留的通知: {last}");

            h.stop();
        })
        .await;
}

/// 工具表连续多次变化只合并成一条通知（下一次请求时按代次对齐）。
#[tokio::test]
async fn multiple_mutations_are_coalesced() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut h = Harness::start();
            h.send(initialize(1)).await;
            assert_eq!(h.recv().await["id"], 1);
            h.send(initialized()).await;
            h.send(ping(2)).await;
            assert_eq!(h.recv().await["id"], 2);

            h.add_tool("coalesced_a");
            h.add_tool("coalesced_b");
            h.add_tool("coalesced_c");

            h.send(ping(3)).await;
            assert_eq!(h.recv().await["id"], 3);
            assert_list_changed(&h.recv().await, "多次变更后");

            // 三次注册只应触发一条通知；若每个变更各发一条，这里会先读到通知。
            h.send(ping(4)).await;
            let pong = h.recv().await;
            assert_eq!(pong["id"], 4, "多次变更应合并为一条通知，实际 {pong}");

            h.stop();
        })
        .await;
}
