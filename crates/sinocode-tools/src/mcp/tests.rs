// mcp 模块测试（从 mcp.rs 内嵌测试抽离，逻辑无变更）。

use super::*;

fn diag_client() -> StdioMcpClient {
    StdioMcpClient::new(McpServerConfig {
        name: "diag-probe".to_string(),
        command: "npx".to_string(),
        args: vec!["-y".to_string(), "tavily-mcp".to_string()],
        env: std::collections::HashMap::new(),
        auto_connect: false,
    })
}

#[test]
fn test_client_initialize_capabilities_only_logging() {
    let params = client_initialize_params();
    let caps = params
        .get("capabilities")
        .expect("initialize 必须携带 capabilities");
    assert_eq!(
        caps,
        &serde_json::json!({"logging": {}}),
        "客户端只实现了 logging 通知，不得声明 sampling/roots"
    );
    assert_eq!(params["protocolVersion"], CLIENT_PROTOCOL_VERSION);
}

#[tokio::test]
async fn test_failure_diagnostic_without_start_reports_missing_child() {
    let mut client = diag_client();
    let d = client.failure_diagnostic().await;
    // 从未 spawn：child=None 映射为退出码 -1，stderr 为空
    assert!(d.contains("退出码 -1"), "诊断: {d}");
    assert!(d.contains("stderr 无输出"), "诊断: {d}");
}

#[tokio::test]
async fn test_failure_diagnostic_detects_npm_404_and_hint() {
    let mut client = diag_client();
    client.stderr_output = Some(Arc::new(Mutex::new(
        "npm error 404 Not Found - GET https://registry/xxx/@tavily%2fmcp".to_string(),
    )));
    let d = client.failure_diagnostic().await;
    assert!(d.contains("npm error 404"), "诊断: {d}");
    assert!(d.contains("tavily-mcp"), "应给出正确包名建议，诊断: {d}");
}

#[tokio::test]
async fn test_failure_diagnostic_truncates_long_multibyte_stderr() {
    let mut client = diag_client();
    // 800 个中文字符（多字节），截断必须按字符边界、不 panic、不劈开 UTF-8
    let long = "错".repeat(800);
    client.stderr_output = Some(Arc::new(Mutex::new(long)));
    let d = client.failure_diagnostic().await;
    // 600 字符上限 + 前缀文案
    assert!(
        d.chars().count() < 700,
        "诊断应被限长，实际 {} 字符",
        d.chars().count()
    );
    assert!(d.contains("错"), "诊断: {d}");
    // 能成功按 UTF-8 收集即说明没有产生非法字符串
    let _ = d.len();
}

#[test]
fn test_mcp_schema_cache_set_get() {
    let mut cache = McpSchemaCache::default();
    let tools = vec![
        McpTool {
            name: "tool1".to_string(),
            description: "测试工具1".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        },
        McpTool {
            name: "tool2".to_string(),
            description: "测试工具2".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        },
    ];
    cache.set("test-server", tools.clone());

    let retrieved = cache.get("test-server");
    assert!(retrieved.is_some(), "应能获取刚设置的缓存");
    let retrieved = retrieved.unwrap();
    assert_eq!(retrieved.len(), 2);
    assert_eq!(retrieved[0].name, "tool1");
    assert_eq!(retrieved[1].name, "tool2");
}

#[test]
fn test_mcp_schema_cache_miss() {
    let cache = McpSchemaCache::default();
    assert!(
        cache.get("nonexistent").is_none(),
        "不存在的缓存应返回 None"
    );
}

#[test]
fn test_mcp_schema_cache_remove() {
    let mut cache = McpSchemaCache::default();
    cache.set("server1", vec![]);
    assert!(cache.get("server1").is_some());

    cache.remove("server1");
    assert!(cache.get("server1").is_none(), "移除后应返回 None");
}

#[test]
fn test_mcp_schema_cache_clear() {
    let mut cache = McpSchemaCache::default();
    cache.set("server1", vec![]);
    cache.set("server2", vec![]);
    assert_eq!(cache.schemas.len(), 2);

    cache.clear();
    assert!(cache.schemas.is_empty(), "清空后应无缓存");
}

#[test]
fn test_mcp_schema_cache_serialization() {
    let mut cache = McpSchemaCache::default();
    cache.set(
        "server1",
        vec![McpTool {
            name: "tool1".to_string(),
            description: "desc".to_string(),
            input_schema: serde_json::json!({}),
        }],
    );

    let json = serde_json::to_string(&cache).unwrap();
    let deserialized: McpSchemaCache = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.version, 1);
    assert_eq!(deserialized.schemas.len(), 1);
    assert!(deserialized.get("server1").is_some());
}

#[test]
fn test_mcp_schema_cache_expired() {
    let mut cache = McpSchemaCache::default();
    // 手动构造过期缓存（25小时前）
    let expired_time = chrono::Utc::now() - chrono::Duration::hours(25);
    cache.schemas.insert(
        "expired-server".to_string(),
        CachedMcpSchema {
            tools: vec![],
            cached_at: expired_time.to_rfc3339(),
            config_fingerprint: None,
        },
    );

    // 过期缓存应返回 None
    assert!(cache.get("expired-server").is_none(), "过期缓存应返回 None");
}

#[test]
fn test_mcp_schema_cache_not_expired() {
    let mut cache = McpSchemaCache::default();
    // 1小时前的缓存（未过期）
    let recent_time = chrono::Utc::now() - chrono::Duration::hours(1);
    cache.schemas.insert(
        "recent-server".to_string(),
        CachedMcpSchema {
            tools: vec![McpTool {
                name: "tool1".to_string(),
                description: "desc".to_string(),
                input_schema: serde_json::json!({}),
            }],
            cached_at: recent_time.to_rfc3339(),
            config_fingerprint: None,
        },
    );

    let retrieved = cache.get("recent-server");
    assert!(retrieved.is_some(), "未过期缓存应返回 Some");
    assert_eq!(retrieved.unwrap().len(), 1);
}

#[test]
fn test_mcp_server_config_serialization() {
    let config = McpServerConfig {
        name: "test-server".to_string(),
        command: "node".to_string(),
        args: vec!["server.js".to_string()],
        env: {
            let mut env = HashMap::new();
            env.insert("API_KEY".to_string(), "secret".to_string());
            env
        },
        auto_connect: false,
    };

    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("test-server"));
    assert!(json.contains("node"));
    assert!(json.contains("server.js"));
    assert!(json.contains("API_KEY"));
    assert!(json.contains("\"auto_connect\":false"));

    let deserialized: McpServerConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "test-server");
    assert_eq!(deserialized.command, "node");
    assert_eq!(deserialized.args, vec!["server.js"]);
    assert_eq!(deserialized.env.get("API_KEY").unwrap(), "secret");
    assert!(!deserialized.auto_connect);
}

#[test]
fn test_mcp_server_config_auto_connect_defaults_true() {
    // 旧版配置文件没有 auto_connect 字段：缺省必须视为自动连接（向后兼容）
    let legacy = r#"{"name":"old","command":"npx","args":[],"env":{}}"#;
    let parsed: McpServerConfig = serde_json::from_str(legacy).unwrap();
    assert!(parsed.auto_connect);

    // 显式停用必须能被解析出来
    let disabled = r#"{"name":"pw","command":"npx","args":[],"env":{},"auto_connect":false}"#;
    let parsed: McpServerConfig = serde_json::from_str(disabled).unwrap();
    assert!(!parsed.auto_connect);
}

#[test]
fn test_mcp_server_config_minimal() {
    let config = McpServerConfig {
        name: "minimal".to_string(),
        command: "echo".to_string(),
        args: vec![],
        env: HashMap::new(),
        auto_connect: true,
    };

    let json = serde_json::to_string(&config).unwrap();
    let deserialized: McpServerConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "minimal");
    assert!(deserialized.args.is_empty());
    assert!(deserialized.env.is_empty());
    assert!(deserialized.auto_connect);
}

#[test]
fn test_mcp_transport_config_stdio() {
    let config = McpTransportConfig::Stdio {
        command: "node".to_string(),
        args: vec!["server.js".to_string()],
        env: HashMap::new(),
    };

    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("\"type\":\"stdio\""));
    assert!(json.contains("node"));

    let deserialized: McpTransportConfig = serde_json::from_str(&json).unwrap();
    match deserialized {
        McpTransportConfig::Stdio { command, .. } => {
            assert_eq!(command, "node");
        }
        _ => panic!("期望 Stdio 变体"),
    }
}

#[test]
fn test_mcp_transport_config_http() {
    let config = McpTransportConfig::Http {
        url: "http://localhost:3000/mcp".to_string(),
        headers: {
            let mut h = HashMap::new();
            h.insert("Authorization".to_string(), "Bearer token123".to_string());
            h
        },
    };

    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("\"type\":\"http\""));
    assert!(json.contains("http://localhost:3000/mcp"));

    let deserialized: McpTransportConfig = serde_json::from_str(&json).unwrap();
    match deserialized {
        McpTransportConfig::Http { url, headers } => {
            assert_eq!(url, "http://localhost:3000/mcp");
            assert_eq!(headers.get("Authorization").unwrap(), "Bearer token123");
        }
        _ => panic!("期望 Http 变体"),
    }
}

#[test]
fn test_mcp_transport_config_http_minimal() {
    let json = r#"{"type":"http","url":"http://localhost:8080/mcp"}"#;
    let config: McpTransportConfig = serde_json::from_str(json).unwrap();
    match config {
        McpTransportConfig::Http { url, headers } => {
            assert_eq!(url, "http://localhost:8080/mcp");
            assert!(headers.is_empty());
        }
        _ => panic!("期望 Http 变体"),
    }
}

#[test]
fn test_mcp_server_config_to_transport_config() {
    let config = McpServerConfig {
        name: "test".to_string(),
        command: "node".to_string(),
        args: vec!["server.js".to_string()],
        env: HashMap::new(),
        auto_connect: true,
    };

    let transport = config.to_transport_config();
    match transport {
        McpTransportConfig::Stdio { command, args, .. } => {
            assert_eq!(command, "node");
            assert_eq!(args, vec!["server.js"]);
        }
        _ => panic!("期望 Stdio 变体"),
    }
}

#[test]
fn test_mcp_tool_serialization() {
    let tool = McpTool {
        name: "read_file".to_string(),
        description: "读取文件内容".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "文件路径"}
            },
            "required": ["path"]
        }),
    };

    let json = serde_json::to_string(&tool).unwrap();
    let deserialized: McpTool = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "read_file");
    assert_eq!(deserialized.description, "读取文件内容");
    assert_eq!(
        deserialized
            .input_schema
            .get("type")
            .unwrap()
            .as_str()
            .unwrap(),
        "object"
    );
}

#[test]
fn test_mcp_client_new() {
    let config = McpServerConfig {
        name: "test".to_string(),
        command: "echo".to_string(),
        args: vec![],
        env: HashMap::new(),
        auto_connect: true,
    };

    let client = McpClient::new(config);
    match client.inner {
        McpClientInner::Stdio(_) => {} // 预期
        McpClientInner::Http(_) => panic!("期望 Stdio 传输"),
    }
}

#[test]
fn test_mcp_client_from_http_config() {
    let config = McpTransportConfig::Http {
        url: "http://1.1.1.1/mcp".to_string(),
        headers: HashMap::new(),
    };

    let client = McpClient::from_transport_config(&config).unwrap();
    match client.inner {
        McpClientInner::Http(_) => {} // 预期
        McpClientInner::Stdio(_) => panic!("期望 Http 传输"),
    }
}

#[test]
fn test_extract_tool_result_text() {
    let result = serde_json::json!({
        "content": [
            {"type": "text", "text": "hello"},
            {"type": "text", "text": "world"}
        ]
    });
    assert_eq!(extract_tool_result_text(&result), "hello\nworld");

    let result = serde_json::json!({
        "content": [
            {"type": "text", "text": "single"}
        ]
    });
    assert_eq!(extract_tool_result_text(&result), "single");

    let result = serde_json::json!({
        "content": []
    });
    assert_eq!(
        extract_tool_result_text(&result),
        "(MCP 工具执行完成，未返回文本内容)"
    );

    let result = serde_json::json!({"status": "ok"});
    assert!(extract_tool_result_text(&result).contains("ok"));
}

#[test]
fn test_extract_tool_result_text_keeps_image_as_placeholder() {
    let png_b64 = "iVBORw0KGgo=";
    let result = serde_json::json!({
        "content": [
            {"type": "text", "text": "screenshot taken"},
            {"type": "image", "mimeType": "image/png", "data": png_b64}
        ]
    });
    let out = extract_tool_result_text(&result);
    assert!(out.contains("screenshot taken"), "文本项必须保留: {out}");
    assert!(out.contains("图片已省略"), "图片项必须显式占位: {out}");
    assert!(out.contains("image/png"), "占位应带 MIME: {out}");
    assert!(!out.contains(png_b64), "占位不得包含 base64 原文: {out}");
}

#[test]
fn test_extract_tool_result_text_image_only_does_not_dump_base64() {
    let big = "A".repeat(100_000);
    let result = serde_json::json!({
        "content": [{"type": "image", "mimeType": "image/png", "data": big}]
    });
    let out = extract_tool_result_text(&result);
    assert!(
        out.chars().count() < 200,
        "只有图片时不得回退原始 base64，实际长度 {}",
        out.chars().count()
    );
    assert!(out.contains("图片已省略"), "应给出占位说明: {out}");
}

#[test]
fn test_extract_tool_result_text_binary_resource_placeholder() {
    let result = serde_json::json!({
        "content": [{
            "type": "resource",
            "resource": {
                "uri": "file:///tmp/a.pdf",
                "mimeType": "application/pdf",
                "blob": "JVBERi0="
            }
        }]
    });
    let out = extract_tool_result_text(&result);
    assert!(out.contains("资源内容已省略"), "二进制资源应占位: {out}");
    assert!(out.contains("file:///tmp/a.pdf"), "应保留资源 URI: {out}");
    assert!(!out.contains("JVBERi0"), "不得包含 blob 原文: {out}");
}

#[test]
fn test_json_rpc_request_serialization() {
    let request = JsonRpcRequest {
        jsonrpc: "2.0",
        id: 1,
        method: "initialize".to_string(),
        params: Some(serde_json::json!({"key": "value"})),
    };

    let json = serde_json::to_string(&request).unwrap();
    assert!(json.contains("\"jsonrpc\":\"2.0\""));
    assert!(json.contains("\"id\":1"));
    assert!(json.contains("\"method\":\"initialize\""));
    assert!(json.contains("\"params\""));
}

#[test]
fn test_json_rpc_notification_serialization() {
    let notification = JsonRpcNotification {
        jsonrpc: "2.0",
        method: "notifications/initialized".to_string(),
        params: None,
    };

    let json = serde_json::to_string(&notification).unwrap();
    assert!(json.contains("\"jsonrpc\":\"2.0\""));
    assert!(json.contains("\"method\":\"notifications/initialized\""));
    assert!(!json.contains("\"params\""));
}

#[test]
fn test_json_rpc_response_deserialization() {
    let json = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#;
    let response: JsonRpcResponse = serde_json::from_str(json).unwrap();
    assert!(response.result.is_some());
    assert!(response.error.is_none());

    let json = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"Invalid Request"}}"#;
    let response: JsonRpcResponse = serde_json::from_str(json).unwrap();
    assert!(response.result.is_none());
    assert!(response.error.is_some());
    assert_eq!(response.error.unwrap().message, "Invalid Request");
}

#[test]
fn test_mcp_http_client_new() {
    let client = McpHttpClient::new("http://1.1.1.1/mcp".to_string()).unwrap();
    assert_eq!(client.server_url, "http://1.1.1.1/mcp");
    assert!(client.session_id.is_none());
    assert_eq!(client.next_id, 1);
}

#[test]
fn test_mcp_http_client_with_headers() {
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer token".to_string());
    let client = McpHttpClient::with_headers("http://1.1.1.1/mcp".to_string(), headers).unwrap();
    assert_eq!(client.headers.len(), 1);
    assert_eq!(client.headers.get("Authorization").unwrap(), "Bearer token");
}

#[test]
fn test_validate_mcp_url_rejects_internal() {
    assert!(validate_mcp_url("http://localhost:3000/mcp", false).is_err());
    assert!(validate_mcp_url("http://169.254.169.254/", false).is_err());
    assert!(validate_mcp_url("http://1.1.1.1/mcp", false).is_ok());
}

#[test]
fn test_validate_mcp_url_trusted_allows_loopback() {
    // 用户显式配置（如本机 OpenViking）：放行回环/内网，但仍拒绝非 HTTP 协议
    assert!(validate_mcp_url("http://127.0.0.1:1933/mcp", true).is_ok());
    assert!(validate_mcp_url("http://localhost:3000/mcp", true).is_ok());
    assert!(validate_mcp_url("ftp://127.0.0.1/x", true).is_err());
    // 默认（非可信）仍然拦截
    assert!(validate_mcp_url("http://127.0.0.1:1933/mcp", false).is_err());
}

/// G2 回归测试：cancel_request 对不存在的 id 返回 RequestNotFound
///
/// 验证：当 pending_requests 中不存在指定 id 时，
/// cancel_request 应返回 Err(ToolError::RequestNotFound)。
/// 此测试不依赖子进程启动，仅验证错误路径。
#[tokio::test]
async fn test_cancel_request_not_found() {
    let config = McpServerConfig {
        name: "test-cancel".to_string(),
        command: "echo".to_string(),
        args: vec![],
        env: HashMap::new(),
        auto_connect: true,
    };
    let client = McpClient::new(config);
    // 未启动任何请求，cancel 一个不存在的 id 应返回 Err
    let result = client.cancel_request(9999).await;
    assert!(
        result.is_err(),
        "cancel 不存在的 id 应返回 Err，实际: {:?}",
        result
    );
    match result.unwrap_err() {
        ToolError::RequestNotFound(msg) => {
            assert!(
                msg.contains("9999"),
                "错误信息应包含 id 9999，实际: {}",
                msg
            );
        }
        other => panic!("期望 RequestNotFound，实际: {:?}", other),
    }
}

/// G2 回归测试：Http 传输的 cancel_request 返回 RequestNotFound
///
/// 验证：HTTP 传输不支持取消，应返回 Err(ToolError::RequestNotFound)。
#[tokio::test]
async fn test_cancel_request_http_not_supported() {
    let config = McpTransportConfig::Http {
        url: "http://1.1.1.1/mcp".to_string(),
        headers: HashMap::new(),
    };
    let client = McpClient::from_transport_config(&config).unwrap();
    let result = client.cancel_request(1).await;
    assert!(result.is_err());
    match result.unwrap_err() {
        ToolError::RequestNotFound(_) => {} // 预期
        other => panic!("期望 RequestNotFound，实际: {:?}", other),
    }
}

/// Windows 上 npm 系命令必须解析到 `.cmd` shim：CreateProcess 不会按 PATHEXT 解析，
/// 直接 spawn `npx` 会 program not found（内置 Playwright/Tavily 插件即走此路径）。
#[cfg(target_os = "windows")]
#[test]
fn test_resolve_program_npm_shim_to_cmd() {
    let program = crate::process_tree::resolve_program("npx");
    if program.extension().and_then(|e| e.to_str()) == Some("cmd") {
        assert!(
            program
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with("npx.cmd"),
            "应解析到 npx.cmd，实际: {}",
            program.display()
        );
        assert!(program.is_file());
    } else {
        // 本机没装 Node 时不硬性要求解析结果
        assert_eq!(program.to_string_lossy(), "npx");
    }

    // 非 shim 命令与已带扩展名的路径原样返回
    for raw in ["cargo", "node.exe", r"C:\Program Files\nodejs\npx.cmd"] {
        assert_eq!(
            crate::process_tree::resolve_program(raw).to_string_lossy(),
            raw
        );
    }
}

// ============================================================================
// 协议版本协商（v1.0.574）
// ============================================================================

#[test]
fn accept_server_protocol_version_accepts_supported_versions() {
    for v in ["2025-06-18", "2025-03-26", "2024-11-05"] {
        assert_eq!(
            super::accept_server_protocol_version(&serde_json::json!({
                "protocolVersion": v
            })),
            Some(v)
        );
    }
}

#[test]
fn accept_server_protocol_version_rejects_unknown_or_missing() {
    for value in [
        serde_json::json!({}),
        serde_json::json!({"protocolVersion": null}),
        serde_json::json!({"protocolVersion": 42}),
        serde_json::json!({"protocolVersion": "2026-07-28"}),
        serde_json::json!({"protocolVersion": "2025-11-25"}),
    ] {
        assert_eq!(
            super::accept_server_protocol_version(&value),
            None,
            "不应把 {value} 当成协商成功"
        );
    }
}

#[test]
fn client_requests_a_version_it_supports() {
    assert!(
        super::SUPPORTED_PROTOCOL_VERSIONS.contains(&super::CLIENT_PROTOCOL_VERSION),
        "客户端请求的版本必须自己支持，否则协商永远失败"
    );
}

// ── notifications/tools/list_changed 代次 ──────────────────────────────────

#[test]
fn tool_list_generation_only_counts_list_changed() {
    let gen = ToolListGeneration::default();
    assert_eq!(gen.get(), 0);

    for method in [
        "notifications/initialized",
        "notifications/progress",
        "notifications/message",
        "notifications/resources/list_changed",
        "notifications/prompts/list_changed",
    ] {
        assert!(!gen.observe_notification(method), "{method} 不应触发刷新");
    }
    assert_eq!(gen.get(), 0, "无关通知不得推进代次");

    assert!(gen.observe_notification("notifications/tools/list_changed"));
    assert_eq!(gen.get(), 1);
    assert!(gen.observe_notification("notifications/tools/list_changed"));
    assert_eq!(gen.get(), 2, "连续两次变更都要被计入");
}

#[test]
fn tool_list_generation_clone_shares_counter() {
    let gen = ToolListGeneration::default();
    let shared = gen.clone();
    assert!(shared.observe_notification("notifications/tools/list_changed"));
    assert_eq!(gen.get(), 1, "clone 必须指向同一计数器");
}

#[test]
fn mcp_client_exposes_generation_for_both_transports() {
    let stdio = McpClient::new(McpServerConfig {
        name: "stdio".to_string(),
        command: "npx".to_string(),
        args: vec![],
        env: std::collections::HashMap::new(),
        auto_connect: false,
    });
    assert_eq!(stdio.tool_list_generation(), 0);

    let http = McpClient::from_transport_config(&McpTransportConfig::Http {
        url: "https://example.com/mcp".to_string(),
        headers: std::collections::HashMap::new(),
    })
    .expect("外部 HTTPS 地址应通过 SSRF 校验");
    assert_eq!(http.tool_list_generation(), 0);
}

// ── stdio 常驻 reader（空闲期通知 / 乱序响应 / EOF / 坏行隔离） ──────────────

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use tokio::io::AsyncWriteExt;

/// 旧实现的负向基线：没有任何在途请求时，没人读 stdout，空闲期推送要等
/// 下一次请求才会被解析。常驻 reader 必须在「不发任何请求」的前提下处理掉它。
#[tokio::test]
async fn stdio_reader_handles_idle_notification_without_any_request() {
    let (writer, reader) = tokio::io::duplex(4096);
    let router = super::stdio_reader::ResponseRouter::new();
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_in_task = seen.clone();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader(
        BufReader::new(reader),
        router.clone(),
        move |value| {
            let seen = seen_in_task.clone();
            async move {
                if value.get("method").and_then(|m| m.as_str())
                    == Some("notifications/tools/list_changed")
                {
                    seen.fetch_add(1, AtomicOrdering::SeqCst);
                }
            }
        },
        || "EOF".to_string(),
    ));

    let mut writer = writer;
    writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n")
        .await
        .unwrap();
    writer.flush().await.unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while seen.load(AtomicOrdering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("空闲期通知必须实时到达（不能等下一条请求）");

    assert_eq!(seen.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
        router.pending_count().await,
        0,
        "常驻 reader 不需要任何在途请求"
    );
    handle.abort();
}

/// 两个并发请求，服务器先回 id=2（数字）再回 id=1（字符串）：各自只收到自己
/// 的响应，且 router 表被清空。旧实现靠「读错行暂存」也能做到，这里证明
/// 分发器没有把它做回退。
#[tokio::test]
async fn stdio_reader_routes_out_of_order_responses_by_id() {
    let (writer, reader) = tokio::io::duplex(4096);
    let router = super::stdio_reader::ResponseRouter::new();
    let rx1 = router.register(1).await.unwrap();
    let rx2 = router.register(2).await.unwrap();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader(
        BufReader::new(reader),
        router.clone(),
        |_| async {},
        || "EOF".to_string(),
    ));

    let mut writer = writer;
    writer
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"v\":\"two\"}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":\"1\",\"result\":{\"v\":\"one\"}}\n",
        )
        .await
        .unwrap();
    writer.flush().await.unwrap();

    let got2 = tokio::time::timeout(std::time::Duration::from_secs(2), rx2)
        .await
        .unwrap()
        .unwrap();
    let got1 = tokio::time::timeout(std::time::Duration::from_secs(2), rx1)
        .await
        .unwrap()
        .unwrap();
    match got2 {
        super::stdio_reader::ReaderMessage::Response(v) => {
            assert_eq!(v["result"]["v"], "two")
        }
        other => panic!("id=2 应收到响应，实际 {:?}", other),
    }
    match got1 {
        super::stdio_reader::ReaderMessage::Response(v) => {
            assert_eq!(v["result"]["v"], "one", "字符串 id 必须映射到数字 1")
        }
        other => panic!("id=1 应收到响应，实际 {:?}", other),
    }
    assert_eq!(router.pending_count().await, 0);
    handle.abort();
}

/// stdout EOF：在途请求立即收到带 stderr 诊断的 Closed，之后新请求立即失败
/// （不能空等 300s 超时）。
#[tokio::test]
async fn stdio_reader_eof_closes_pending_and_future_requests() {
    let (writer, reader) = tokio::io::duplex(4096);
    let router = super::stdio_reader::ResponseRouter::new();
    let rx = router.register(7).await.unwrap();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader(
        BufReader::new(reader),
        router.clone(),
        |_| async {},
        || "MCP 服务器关闭了 stdout\nstderr 输出:\nboom".to_string(),
    ));

    drop(writer); // 触发 EOF

    let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap();
    match got {
        super::stdio_reader::ReaderMessage::Closed(reason) => {
            assert!(
                reason.contains("boom"),
                "Closed 必须带 stderr 诊断: {reason}"
            );
        }
        other => panic!("EOF 应让在途请求立即失败，实际 {:?}", other),
    }
    assert!(router.is_closed().await);
    assert!(
        router.register(8).await.is_err(),
        "EOF 后新请求必须立即拿到错误"
    );
    let exit = handle.await.unwrap();
    assert!(matches!(exit, super::stdio_reader::ReaderExit::Eof));
}

/// TOCTOU 回归：register 与 mark_closed 并发时，任何「注册成功」的请求都必须
/// 能收到 Closed 广播（或 register 直接失败），绝不能出现注册成功但 rx 永远
/// 收不到消息、空等 300s 的情形。旧实现 closed 检查与 pending insert 分处两把
/// 锁，reader 恰好在两者之间 mark_closed 时 insert 的 tx 会错过广播。
#[tokio::test]
async fn stdio_reader_register_close_race_never_strands_request() {
    for round in 0..200u64 {
        let router = super::stdio_reader::ResponseRouter::new();
        let id = round + 1;
        let r1 = router.clone();
        let reg = tokio::spawn(async move { r1.register(id).await });
        let r2 = router.clone();
        let close = tokio::spawn(async move {
            r2.mark_closed("EOF-race".to_string()).await;
        });
        let (reg_res, _) = tokio::join!(reg, close);
        match reg_res.unwrap() {
            Ok(rx) => {
                // 注册成功 → rx 必须很快收到 Closed，不能悬挂
                let got = tokio::time::timeout(std::time::Duration::from_secs(1), rx)
                    .await
                    .expect("register 成功但 rx 悬挂（TOCTOU：错过 Closed 广播）");
                assert!(
                    matches!(got, Ok(super::stdio_reader::ReaderMessage::Closed(_))),
                    "竞态下注册成功的请求应收到 Closed"
                );
            }
            Err(_) => {
                // register 直接失败也是合法结果（closed 检查命中）
            }
        }
        assert_eq!(
            router.pending_count().await,
            0,
            "竞态结束后不应残留在途请求"
        );
    }
}

/// 一行非 JSON 只让最早注册的那个请求失败，其余在途请求仍能收到自己的响应。
#[tokio::test]
async fn stdio_reader_parse_error_only_fails_oldest_request() {
    let (writer, reader) = tokio::io::duplex(4096);
    let router = super::stdio_reader::ResponseRouter::new();
    let rx1 = router.register(1).await.unwrap();
    let rx2 = router.register(2).await.unwrap();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader(
        BufReader::new(reader),
        router.clone(),
        |_| async {},
        || "EOF".to_string(),
    ));

    let mut writer = writer;
    writer
        .write_all(b"not-json\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n")
        .await
        .unwrap();
    writer.flush().await.unwrap();

    let got1 = tokio::time::timeout(std::time::Duration::from_secs(2), rx1)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(got1, super::stdio_reader::ReaderMessage::ParseError(_)),
        "坏行应投递给最老请求，实际 {:?}",
        got1
    );
    let got2 = tokio::time::timeout(std::time::Duration::from_secs(2), rx2)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(got2, super::stdio_reader::ReaderMessage::Response(_)),
        "其它请求不能被坏行连坐，实际 {:?}",
        got2
    );
    handle.abort();
}

/// 生产通知处理器：服务器取消通知要真的 cancel 对应 token；工具表变更要真的
/// 推进代次。防止 reader 把通知接进来却调了个空实现。
#[tokio::test]
async fn stdio_notification_handler_cancels_token_and_advances_generation() {
    let pending: Arc<RwLock<HashMap<u64, CancellationToken>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let token = CancellationToken::new();
    pending.write().await.insert(42, token.clone());
    let generation = ToolListGeneration::default();

    super::handle_stdio_notification(
        &serde_json::json!({
            "method": "notifications/cancelled",
            "params": { "requestId": 42 }
        }),
        &pending,
        &generation,
        None,
        "diag-probe",
        None::<&Arc<Mutex<tokio::io::DuplexStream>>>,
    )
    .await;
    assert!(token.is_cancelled(), "取消通知必须触发 CancellationToken");

    super::handle_stdio_notification(
        &serde_json::json!({ "method": "notifications/tools/list_changed" }),
        &pending,
        &generation,
        None,
        "diag-probe",
        None::<&Arc<Mutex<tokio::io::DuplexStream>>>,
    )
    .await;
    assert_eq!(generation.get(), 1, "工具表变更通知必须推进代次");
}

/// M1：服务器→客户端反向请求（id+method，如 ping）必须就地回写空 result 响应，
/// 不能被当通知吞掉（服务器侧会一直等到超时）；普通通知则不得写 stdin。
#[tokio::test]
async fn stdio_reverse_request_gets_empty_result_response() {
    use tokio::io::AsyncBufReadExt;
    let pending: Arc<RwLock<HashMap<u64, CancellationToken>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let generation = ToolListGeneration::default();
    let (client_end, server_end) = tokio::io::duplex(4096);
    let stdin = Arc::new(Mutex::new(client_end));

    super::handle_stdio_notification(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "ping",
            "params": {}
        }),
        &pending,
        &generation,
        None,
        "diag-probe",
        Some(&stdin),
    )
    .await;

    let mut server = BufReader::new(server_end);
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        server.read_line(&mut line),
    )
    .await
    .expect("反向请求应答应在 2s 内写出")
    .expect("读取应答失败");
    let resp: serde_json::Value = serde_json::from_str(line.trim()).expect("应答应为合法 JSON");
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["id"], 7, "id 必须原样回显");
    assert_eq!(resp["result"], serde_json::json!({}), "回写空 result");
    assert!(resp.get("method").is_none(), "响应不得带 method");
    assert!(resp.get("error").is_none(), "空 result 不是错误");

    // 普通通知不得产生任何写入
    super::handle_stdio_notification(
        &serde_json::json!({ "method": "notifications/message", "params": { "level": "info", "data": "hi" } }),
        &pending,
        &generation,
        None,
        "diag-probe",
        Some(&stdin),
    )
    .await;
    let mut extra = String::new();
    let unexpected = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        server.read_line(&mut extra),
    )
    .await;
    assert!(
        unexpected.is_err(),
        "通知不得写 stdin，实际读到 {:?}",
        extra
    );
}

/// 无换行符的超长输出不得让 reader 无界吃内存：超过行上限的内容被整行丢弃，
/// 后续正常行照常解析。`read_line` 旧实现会一路增长缓冲区直到 OOM。
#[tokio::test]
async fn stdio_reader_bounds_oversized_line_and_recovers() {
    let (writer, reader) = tokio::io::duplex(64 * 1024);
    let router = super::stdio_reader::ResponseRouter::new();
    // 超长行会作为 ParseError 投给最老请求（id 1），后续响应照常路由到 id 2
    let rx_oldest = router.register(1).await.unwrap();
    let rx_later = router.register(2).await.unwrap();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader_with_limit(
        BufReader::new(reader),
        router.clone(),
        |_| async {},
        || "EOF".to_string(),
        1024,
    ));

    let mut writer = writer;
    // 4 KiB 无换行超长行 + 换行，随后一条正常响应
    let mut flood = vec![b'x'; 4096];
    flood.push(b'\n');
    writer.write_all(&flood).await.unwrap();
    writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n")
        .await
        .unwrap();
    writer.flush().await.unwrap();

    let oldest = tokio::time::timeout(std::time::Duration::from_secs(2), rx_oldest)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(oldest, super::stdio_reader::ReaderMessage::ParseError(_)),
        "最老请求应收到超限 ParseError，实际 {:?}",
        oldest
    );

    let later = tokio::time::timeout(std::time::Duration::from_secs(2), rx_later)
        .await
        .unwrap()
        .unwrap();
    match later {
        super::stdio_reader::ReaderMessage::Response(v) => {
            assert_eq!(v["result"]["ok"], true, "超长行之后必须恢复解析")
        }
        other => panic!("超长行不应连坐后续响应，实际 {:?}", other),
    }
    handle.abort();
}

/// 超长行本身要作为 ParseError 投给最老请求（而不是被静默跳过导致请求空等）。
#[tokio::test]
async fn stdio_reader_oversized_line_reports_parse_error() {
    let (writer, reader) = tokio::io::duplex(64 * 1024);
    let router = super::stdio_reader::ResponseRouter::new();
    let rx = router.register(9).await.unwrap();

    let handle = tokio::spawn(super::stdio_reader::drive_stdio_reader_with_limit(
        BufReader::new(reader),
        router.clone(),
        |_| async {},
        || "EOF".to_string(),
        64,
    ));

    let mut writer = writer;
    let mut flood = vec![b'y'; 512];
    flood.push(b'\n');
    writer.write_all(&flood).await.unwrap();
    writer.flush().await.unwrap();

    let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap();
    match got {
        super::stdio_reader::ReaderMessage::ParseError(msg) => {
            assert!(msg.contains("上限"), "错误应说明超限: {msg}")
        }
        other => panic!("超长行应报 ParseError，实际 {:?}", other),
    }
    handle.abort();
}

/// SSE 事件边界按「空行」判定，CRLF / CR / LF 任意组合都要认；
/// 单个行尾不能当边界（否则 `\r` 与 `\n` 分处两个 chunk 时会切出空事件）。
#[test]
fn take_sse_event_handles_mixed_line_endings() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"data: {\"a\":1}\n\n", b"data: {\"a\":1}"),
        (b"data: {\"a\":1}\r\n\r\n", b"data: {\"a\":1}"),
        (b"data: {\"a\":1}\r\r", b"data: {\"a\":1}"),
        (b"data: {\"a\":1}\r\n\n", b"data: {\"a\":1}"),
        (b"data: {\"a\":1}\n\r\n", b"data: {\"a\":1}"),
    ];
    for (input, want) in cases {
        let (event, consumed) = super::take_sse_event(input)
            .unwrap_or_else(|| panic!("应切出事件: {:?}", String::from_utf8_lossy(input)));
        assert_eq!(event, *want, "输入 {:?}", String::from_utf8_lossy(input));
        assert_eq!(consumed, input.len(), "必须消费完整边界");
    }
    // 没有空行 = 事件未结束
    assert!(super::take_sse_event(b"data: {\"a\":1}\n").is_none());
    assert!(super::take_sse_event(b"data: {\"a\":1}\r").is_none());
}

/// 跨 chunk 的多字节字符不得被 lossy 解码拆坏。
#[test]
fn sse_event_bytes_survive_split_utf8() {
    let text = "data: {\"v\":\"中文😀\"}\n\n";
    let bytes = text.as_bytes();
    // 在「中」字的 UTF-8 三字节中间切开
    let cut = text.find('中').unwrap() + 1;
    assert!(!text.is_char_boundary(cut));
    let mut buffer = Vec::new();
    buffer.extend_from_slice(&bytes[..cut]);
    // 第一个 chunk 里没有事件边界
    assert!(super::take_sse_event(&buffer).is_none());
    buffer.extend_from_slice(&bytes[cut..]);
    let (event, _) = super::take_sse_event(&buffer).expect("补齐后应切出事件");
    let decoded = String::from_utf8_lossy(&event);
    assert!(decoded.contains("中文😀"), "跨 chunk 字符被拆坏: {decoded}");
}

/// M2：事件内多行 `data:` 以 \n 拼接（EventSource 口径）后整体解析；
/// 此前按 \n 逐行各自解析把多行 JSON 拆碎、静默丢弃（工具返回 Ok(Null)）。
/// 事件内纯 \r 行边界同样要切；非规范服务器把多条 JSON 塞同一事件时退回逐行。
#[test]
fn sse_multiline_data_joined_and_parsed() {
    let client = super::McpHttpClient::build(
        "http://127.0.0.1:19331/mcp".to_string(),
        HashMap::new(),
        true,
    )
    .expect("构造 HTTP 客户端不应失败（不联网）");

    // 多行 data（\n 行尾）拼接成 pretty JSON 后整体解析
    let mut result = None;
    let event = "data: {\"jsonrpc\":\"2.0\",\ndata: \"id\":7,\ndata: \"result\":{\"ok\":true}}";
    let got = client.handle_sse_event(event, 7, &mut result).unwrap();
    assert_eq!(
        got,
        Some(serde_json::json!({"ok": true})),
        "多行 data 应拼接解析"
    );
    assert_eq!(result, Some(serde_json::json!({"ok": true})));

    // 事件内纯 \r 行尾同样要切行
    let mut result_cr = None;
    let event_cr =
        "data: {\"jsonrpc\":\"2.0\",\rdata: \"id\":7,\rdata: \"result\":{\"v\":\"中文\"}}";
    let got_cr = client
        .handle_sse_event(event_cr, 7, &mut result_cr)
        .unwrap();
    assert_eq!(
        got_cr,
        Some(serde_json::json!({"v": "中文"})),
        "\\r 行尾的多行 data 应拼接解析"
    );

    // 兼容旧口径：同一事件两行 data 各是独立 JSON-RPC 消息时逐行解析
    let mut result_multi = None;
    let event_multi = "data: {\"jsonrpc\":\"2.0\",\"id\":8,\"result\":{\"n\":1}}\n\
                       data: {\"jsonrpc\":\"2.0\",\"id\":8,\"result\":{\"n\":2}}";
    let got_multi = client
        .handle_sse_event(event_multi, 8, &mut result_multi)
        .unwrap();
    assert_eq!(
        got_multi,
        Some(serde_json::json!({"n": 1})),
        "整体拼接解析失败时应退回逐行取第一条命中"
    );

    // 单行 data 回归：行为不变
    let mut result_one = None;
    let event_one = "data: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"solo\":true}}";
    let got_one = client
        .handle_sse_event(event_one, 9, &mut result_one)
        .unwrap();
    assert_eq!(got_one, Some(serde_json::json!({"solo": true})));

    // 非 data 行（如 event:/id: 字段）不参与拼接
    let mut result_fields = None;
    let event_fields =
        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":10,\"result\":{\"f\":1}}\nid: 10";
    let got_fields = client
        .handle_sse_event(event_fields, 10, &mut result_fields)
        .unwrap();
    assert_eq!(got_fields, Some(serde_json::json!({"f": 1})));
}

/// HTTP JSON 响应必须校验 JSON-RPC id：错配/缺失不能被当成本次结果。
#[test]
fn http_json_response_id_must_match() {
    let matching = serde_json::json!({"jsonrpc": "2.0", "id": 7, "result": {"ok": true}});
    assert!(super::validate_jsonrpc_response_id(&matching, 7).is_ok());
    let mismatch = serde_json::json!({"jsonrpc": "2.0", "id": 8, "result": {}});
    assert!(super::validate_jsonrpc_response_id(&mismatch, 7).is_err());
    let missing = serde_json::json!({"jsonrpc": "2.0", "result": {}});
    assert!(super::validate_jsonrpc_response_id(&missing, 7).is_err());
    // 通知带 method 无 id，不属于本次响应，放行交给调用方处理
    let notification = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/tools/list_changed"
    });
    assert!(super::validate_jsonrpc_response_id(&notification, 7).is_ok());
}

/// F1: HTTP JSON/SSE 响应缺少匹配的 result/error 时必须报错，不能返回 Ok(Null) 被当成功。
#[test]
fn http_missing_result_is_error() {
    let client =
        super::McpHttpClient::build("http://127.0.0.1:1/mcp".to_string(), HashMap::new(), true)
            .expect("构造 HTTP 客户端不应失败（不联网）");

    // 旧实现把 result 初始化为 Value::Null，流结束时无匹配响应会返回 Ok(Null)；
    // 现在 result 是 Option，通知/错配 id 都不能写入结果，handle_sse_response
    // 收尾的 `result.ok_or_else(...)` 因此必然报错而非静默返回 Null。
    for event in [
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}",
        "data: {\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{\"ok\":true}}",
    ] {
        let mut result = None;
        assert_eq!(
            client.handle_sse_event(event, 7, &mut result).unwrap(),
            None
        );
        assert_eq!(result, None, "无匹配 id 的响应不得产生结果");
    }

    // 匹配 id 的 result（含 null）仍应被正常识别
    let mut result = None;
    assert_eq!(
        client
            .handle_sse_event(
                "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":null}",
                7,
                &mut result,
            )
            .unwrap(),
        Some(serde_json::Value::Null)
    );
}

/// F2: MCP 规范要求 mimeType（camelCase），三种结构体都必须兼容。
#[test]
fn mime_type_alias_accepts_spec_field() {
    let prompt: super::PromptMessageContent = serde_json::from_value(serde_json::json!({
        "type": "image",
        "data": "AAAA",
        "mimeType": "image/png"
    }))
    .expect("prompts/get 图片消息应接受 mimeType");
    match prompt {
        super::PromptMessageContent::Image { mime_type, .. } => assert_eq!(mime_type, "image/png"),
        other => panic!("期望 Image，实际 {other:?}"),
    }

    let info: super::ResourceInfo = serde_json::from_value(serde_json::json!({
        "uri": "file:///a", "name": "a", "mimeType": "text/plain"
    }))
    .expect("ResourceInfo 应接受 mimeType");
    assert_eq!(info.mime_type.as_deref(), Some("text/plain"));

    let content: super::ResourceContent = serde_json::from_value(serde_json::json!({
        "uri": "file:///a", "mimeType": "application/octet-stream", "blob": "AAAA"
    }))
    .expect("ResourceContent 应接受 mimeType");
    assert_eq!(
        content.mime_type.as_deref(),
        Some("application/octet-stream")
    );
}

/// F3: notifications/cancelled 的 requestId 允许字符串形态。
#[test]
fn cancelled_notification_accepts_string_id() {
    assert_eq!(super::jsonrpc_id_u64(&serde_json::json!("12")), Some(12));
    assert_eq!(super::jsonrpc_id_u64(&serde_json::json!(12)), Some(12));
}

/// HTTP 通知的非 2xx 必须报错：4xx 拒绝 initialized 不能算握手成功。
#[test]
fn http_notification_non_success_status_is_error() {
    assert!(super::ensure_notification_accepted(
        "notifications/initialized",
        reqwest::StatusCode::BAD_REQUEST,
        "bad"
    )
    .is_err());
    assert!(super::ensure_notification_accepted(
        "notifications/initialized",
        reqwest::StatusCode::ACCEPTED,
        ""
    )
    .is_ok());
}

/// 传输层超时必须覆盖执行器默认 MCP 预算，且控制面请求更短。
#[test]
fn http_timeouts_are_layered() {
    // 编译期校验：常量关系错配无需等运行时才暴露。
    const { assert!(super::HTTP_TRANSPORT_TIMEOUT_SECS >= 120) };
    const { assert!(super::HTTP_CONTROL_TIMEOUT_SECS < super::HTTP_TRANSPORT_TIMEOUT_SECS) };
}

// ── 资源分页 / 资源模板（对标 DSH list_mcp_resources 的 cursor 透传） ──

/// 有 nextCursor 时必须原样带出，否则分页服务器只能看到第一页。
#[test]
fn resource_page_keeps_next_cursor() {
    let response = serde_json::json!({
        "resources": [
            {"uri": "file:///a.md", "name": "a", "mimeType": "text/markdown"}
        ],
        "nextCursor": " page-2 "
    });
    let page = super::parse_resource_page(&response).expect("应解析成功");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].uri, "file:///a.md");
    assert_eq!(page.next_cursor.as_deref(), Some("page-2"), "游标需去空白");
}

/// 无 nextCursor / 空串 / 缺 resources 字段都视为「没有下一页、零项」。
#[test]
fn resource_page_without_cursor_is_last_page() {
    for response in [
        serde_json::json!({"resources": []}),
        serde_json::json!({"resources": [], "nextCursor": ""}),
        serde_json::json!({}),
    ] {
        let page = super::parse_resource_page(&response).expect("应解析成功");
        assert!(page.items.is_empty());
        assert!(page.next_cursor.is_none(), "{response}");
    }
}

/// 资源模板按 MCP 字段名（uriTemplate / mimeType）解析，并同样带回游标。
#[test]
fn resource_template_page_parses_mcp_field_names() {
    let response = serde_json::json!({
        "resourceTemplates": [
            {
                "uriTemplate": "file:///{path}",
                "name": "files",
                "description": "任意文件",
                "mimeType": "text/plain"
            }
        ],
        "nextCursor": "tpl-2"
    });
    let page = super::parse_resource_template_page(&response).expect("应解析成功");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].uri_template, "file:///{path}");
    assert_eq!(page.items[0].mime_type.as_deref(), Some("text/plain"));
    assert_eq!(page.next_cursor.as_deref(), Some("tpl-2"));
}

/// cursor 只在非空时进入请求参数，空串必须退回 `{}` 以免服务端报参数错误。
#[test]
fn cursor_params_only_when_non_empty() {
    assert_eq!(super::cursor_params(None), serde_json::json!({}));
    assert_eq!(super::cursor_params(Some("   ")), serde_json::json!({}));
    assert_eq!(
        super::cursor_params(Some("abc")),
        serde_json::json!({"cursor": "abc"})
    );
}
