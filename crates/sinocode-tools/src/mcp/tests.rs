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
