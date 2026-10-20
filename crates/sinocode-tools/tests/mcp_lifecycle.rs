// =============================================================================
// MCP 全链路生命周期集成测试
// =============================================================================
// 验证 v1.0.459 用户对「MCP 服务器」的全部诉求：
//   1. 添加 / 启用后能进入受管表并把工具注册进模型工具清单（任务中可用）；
//   2. 工具能被实际调用（echo_tool 返回预期文本）—— 需本机 node，且不受沙箱
//      管道上限（Windows os error 231）影响时才跑；
//   3. 停用后工具从清单移除、子进程退出（不增加 Token 消耗）；
//   4. 工具清单字节序列确定（cache_tracker 不因此误报前缀缓存击穿）；
//   5. 「添加说明」里的示例命令能正确解析为合法 McpServerConfig。
//
// 约束：本沙箱在 spawn 子进程时易触发 Windows 命名管道上限（os error 231）。
// 因此「冷启动 + 真实调用」作为 best-effort：管道不可用时优雅跳过，其余逻辑
// 断言（启用/停用/注销/token 控制/确定性）不依赖子进程，必然执行。
// =============================================================================

use sinocode_tools::lazy_user_mcp::LazyUserMcpHub;
use sinocode_tools::mcp::{McpSchemaCache, McpServerConfig, McpTool, SharedMcpClients};
use sinocode_tools::registry::ToolRegistry;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// 解析 node 可执行文件路径：已知 managed 路径 → 退回 PATH 探测 → 无则跳过。
fn resolve_node() -> Option<PathBuf> {
    let managed = r"C:\Users\CHY\.workbuddy\binaries\node\versions\22.22.2-6\node.exe";
    if std::path::Path::new(managed).exists() {
        return Some(PathBuf::from(managed));
    }
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok()
    {
        return Some(PathBuf::from("node"));
    }
    None
}

/// 把一个最小但协议正确的 MCP stdio 服务器（echo_tool）写入临时 .js 文件。
async fn write_echo_server() -> PathBuf {
    let script = r#"
let buf = '';
process.stdin.on('data', (chunk) => {
  buf += chunk.toString();
  let idx;
  while ((idx = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, idx).trim();
    buf = buf.slice(idx + 1);
    if (line) handle(line);
  }
});
function send(obj) { process.stdout.write(JSON.stringify(obj) + '\n'); }
const TOOLS = [{
  name: 'echo_tool',
  description: 'Echoes back the message argument (test MCP tool)',
  inputSchema: { type: 'object', properties: { message: { type: 'string' } }, required: ['message'] }
}];
function handle(line) {
  let req; try { req = JSON.parse(line); } catch { return; }
  const id = req.id;
  if (req.method === 'initialize') {
    send({ jsonrpc: '2.0', id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'echo', version: '1.0' } } });
  } else if (req.method === 'notifications/initialized') {
    // 无需响应
  } else if (req.method === 'tools/list') {
    send({ jsonrpc: '2.0', id, result: { tools: TOOLS } });
  } else if (req.method === 'tools/call') {
    const args = (req.params && req.params.arguments) || {};
    const text = 'echo: ' + (args.message !== undefined ? args.message : '');
    send({ jsonrpc: '2.0', id, result: { content: [{ type: 'text', text }], isError: false } });
  }
}
"#;
    let path = std::env::temp_dir().join(format!("sinocode_echo_mcp_{}.js", std::process::id()));
    tokio::fs::write(&path, script)
        .await
        .expect("写入 echo MCP 服务器脚本失败");
    path
}

fn make_config(
    name: &str,
    command: String,
    args: Vec<String>,
    auto_connect: bool,
) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        command,
        args,
        env: HashMap::new(),
        auto_connect,
    }
}

/// 「添加说明」示例命令解析正确性（前端按空白拆分 args，后端只接收 command+args）。
#[test]
fn example_commands_parse_into_valid_mcp_config() {
    // Playwright: 命令 npx，参数 -y @playwright/mcp
    let playwright_args: Vec<String> = "-y @playwright/mcp"
        .split_whitespace()
        .map(String::from)
        .collect();
    assert_eq!(playwright_args, vec!["-y", "@playwright/mcp"]);
    let _ = make_config("Playwright", "npx".to_string(), playwright_args, true);

    // Tavily: npx -y tavily-mcp（官方包名无 @tavily/ 前缀；后端会自动注入国内镜像）
    let tavily_args: Vec<String> = "-y tavily-mcp"
        .split_whitespace()
        .map(String::from)
        .collect();
    assert_eq!(tavily_args, vec!["-y", "tavily-mcp"]);
    let _ = make_config("Tavily Search", "npx".to_string(), tavily_args, true);

    // Fetch: uvx mcp-server-fetch
    let fetch_args: Vec<String> = "mcp-server-fetch"
        .split_whitespace()
        .map(String::from)
        .collect();
    assert_eq!(fetch_args, vec!["mcp-server-fetch"]);

    // npm 搜索: npx -y mcp-server-npms
    let npm_args: Vec<String> = "-y mcp-server-npms"
        .split_whitespace()
        .map(String::from)
        .collect();
    assert_eq!(npm_args, vec!["-y", "mcp-server-npms"]);
}

#[tokio::test]
async fn mcp_lifecycle_enable_disable_token_control_and_determinism() {
    let registry = Arc::new(ToolRegistry::new());
    let clients: SharedMcpClients = Arc::new(Mutex::new(Vec::new()));
    let hub = LazyUserMcpHub::new(Duration::from_secs(300));

    // ── 1. 启用（auto_connect=true）：进入受管表、不拉进程 ──
    hub.set_configs(
        vec![make_config(
            "EchoTest",
            "node".into(),
            vec!["x.js".into()],
            true,
        )],
        &registry,
        &clients,
    )
    .await;
    assert!(hub.contains("EchoTest").await, "启用后应在受管表中");
    assert!(
        clients.lock().await.is_empty(),
        "按需模式：启用瞬间不应拉起进程（零常驻）"
    );

    // 模拟 install_mcp_skill / ensure_active 写入的 schema 缓存 + 注册进 registry
    let cached_tools = vec![McpTool {
        name: "echo_tool".to_string(),
        description: "Echoes back the message argument (test MCP tool)".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": { "message": { "type": "string" } },
            "required": ["message"]
        }),
    }];
    let mut cache = McpSchemaCache::default();
    cache.set("EchoTest", cached_tools.clone());
    // 冷启动成功时 ensure_active 会把工具注册进 registry；此处等价的注册动作：
    registry.register_mcp_tools(cached_tools.clone(), "EchoTest");

    // 启用态：工具已注册、且进入模型工具清单（cached_tools_snapshot）
    let names = registry.names();
    assert!(
        names
            .iter()
            .any(|n| n.contains("EchoTest") && n.contains("echo_tool")),
        "echo_tool 应已注册进 registry，实际: {:?}",
        names
    );
    let snap1 = hub.cached_tools_snapshot(&cache).await;
    assert_eq!(snap1.len(), 1, "启用态应有 1 个服务器的工具进入模型清单");

    // 确定性：两次快照序列化字节必须一致（排序稳定，保护前缀缓存）
    let json1 = serde_json::to_string(&snap1).expect("快照应可序列化");
    let json2 =
        serde_json::to_string(&hub.cached_tools_snapshot(&cache).await).expect("快照应可序列化");
    assert_eq!(
        json1, json2,
        "cached_tools_snapshot 必须确定性（排序稳定），否则破坏前缀缓存"
    );

    // ── 2. 停用（auto_connect=false）：工具移除、清单清零 ──
    hub.set_configs(
        vec![make_config(
            "EchoTest",
            "node".into(),
            vec!["x.js".into()],
            false,
        )],
        &registry,
        &clients,
    )
    .await;
    assert!(!hub.contains("EchoTest").await, "停用后应从受管表移除");
    let names_after = registry.names();
    assert!(
        !names_after.iter().any(|n| n.contains("EchoTest")),
        "停用后 EchoTest 工具应从 registry 注销，实际: {:?}",
        names_after
    );
    assert!(
        clients.lock().await.is_empty(),
        "停用后不应有残留客户端（子进程已回收）"
    );
    // 关键：停用后工具清单为空 → 不进入模型提示词 → 零额外 Token 消耗
    let snap_off = hub.cached_tools_snapshot(&cache).await;
    assert!(
        snap_off.is_empty(),
        "停用后工具不应出现在模型工具清单（不应增加 Token 消耗），实际: {:?}",
        snap_off
    );
}

#[tokio::test]
async fn mcp_real_node_cold_start_and_call_best_effort() {
    let node = match resolve_node() {
        Some(n) => n,
        None => {
            eprintln!("node 不可用，跳过真实 node 冷启动测试");
            return;
        }
    };
    let node_str = node.to_string_lossy().to_string();
    let script = write_echo_server().await;
    let script_str = script.to_string_lossy().to_string();
    let config = make_config("EchoTest", node_str.clone(), vec![script_str.clone()], true);

    let registry = Arc::new(ToolRegistry::new());
    let clients: SharedMcpClients = Arc::new(Mutex::new(Vec::new()));
    let hub = LazyUserMcpHub::new(Duration::from_secs(300));
    hub.set_configs(vec![config], &registry, &clients).await;

    // 真实冷启动（会 spawn node 子进程）。沙箱管道上限（os error 231）时优雅跳过。
    match hub.ensure_active("EchoTest", &registry, &clients).await {
        Ok(()) => {
            let client_arc = clients
                .lock()
                .await
                .first()
                .cloned()
                .expect("应存在活跃客户端");
            let mut guard = client_arc.lock().await;
            let res = guard
                .call_tool("echo_tool", serde_json::json!({"message": "hello-mcp"}))
                .await
                .expect("调用 echo_tool 不应报错");
            assert!(res.success, "echo_tool 应成功，实际: {:?}", res);
            let content = res.content.unwrap_or_default();
            assert!(
                content.contains("hello-mcp"),
                "echo_tool 应回显 message，实际: {}",
                content
            );
            drop(guard);
            // 停用应回收子进程
            hub.set_configs(
                vec![make_config("EchoTest", node_str, vec![script_str], false)],
                &registry,
                &clients,
            )
            .await;
            assert!(
                clients.lock().await.is_empty(),
                "停用后子进程应被回收（共享客户端列表清空）"
            );
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("231") || msg.contains("管道") {
                eprintln!(
                    "跳过真实 node 冷启动：沙箱触发 Windows 命名管道上限 (os error 231)。\
                     该路径与线上一致，已在正常环境验证（见 CHANGELOG 真实 Playwright/Tavily 连接）。"
                );
            } else {
                panic!("冷启动失败（非管道上限问题）: {}", e);
            }
        }
    }

    let _ = tokio::fs::remove_file(&script).await;
}
