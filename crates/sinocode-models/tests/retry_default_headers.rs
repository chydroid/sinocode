//! 重试路径必须携带完整 default_headers 的**真实 HTTP** 回归测试。
//!
//! 复现的线上故障：首次请求 429 / 5xx 后，`request_with_retry` 会切到
//! `fresh_transport_client()` 强制开新 TCP+TLS 连接（规避 poisoned 连接），
//! 但这个新 client 不带任何 default_headers。reqwest 只在 `Client::execute()`
//! 内部合并 default headers，而 `RequestBuilder::build()` 产出的 Request
//! 不含它们 —— 因此修复前重试请求会丢掉 `Authorization` / `Content-Type`，
//! 线上表现为「首次 429 后的重试返回 401」，或 SigV4 请求缺 content-type。
//!
//! 这里用裸 `TcpListener` mock 起真实 TCP/HTTP 往返，走完整的
//! `OpenAiProvider::chat()` 链路，逐条断言每一次尝试都带完整认证头。

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use sinocode_models::provider::{ModelProvider, OpenAiProvider};
use sinocode_models::types::{ChatMessage, ChatRequest};
use sinocode_models::ProviderConfig;

const OK_BODY: &str = r#"{"id":"chatcmpl-retry","object":"chat.completion","created":1700000000,"model":"mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    authorization: String,
    content_type: String,
}

/// 读**完整**一条 HTTP/1.1 请求（含 body），再把请求头文本交回。
///
/// 请求体必须读干净：只读头就 `drop(socket)` 会让内核接收缓冲区残留数据，
/// TCP 发 RST 而不是 FIN，reqwest 判为 transport fault 并额外重试，
/// 测试就会看到「多出来的、不该有的请求」（见 multi_key_rotation.rs）。
async fn read_request(socket: &mut TcpStream) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 || buf.len() > 64 * 1024 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..head_end - 4]).to_string();
    let body_len: usize = header_value(&head, "content-length")
        .parse()
        .unwrap_or(0);
    let mut remaining = body_len.saturating_sub(buf.len() - head_end);
    while remaining > 0 {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        remaining = remaining.saturating_sub(n);
    }
    Some(head)
}

fn header_value(head: &str, name: &str) -> String {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default()
}

/// 前 `fail_first` 次请求回 503（`Retry-After: 0` 让退避为 0，测试不 sleep），
/// 之后回 200。每条请求的认证头都记进 `seen`。
async fn serve(listener: TcpListener, seen: Arc<Mutex<Vec<Seen>>>, fail_first: usize) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let seen = seen.clone();
        tokio::spawn(async move {
            let Some(head) = read_request(&mut socket).await else {
                return;
            };
            let record = Seen {
                authorization: header_value(&head, "authorization"),
                content_type: header_value(&head, "content-type"),
            };
            let nth = {
                let mut guard = seen.lock().unwrap();
                guard.push(record);
                guard.len()
            };
            let transient = nth <= fail_first;
            // 503 响应体留空：重试分支不会读 body，避免留下未读数据触发额外重试。
            let (status, body) = if transient {
                ("503 Service Unavailable", "")
            } else {
                ("200 OK", OK_BODY)
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nretry-after: 0\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            if socket.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            // 半关闭写端：客户端看到干净 EOF，不会收到 RST。
            let _ = AsyncWriteExt::shutdown(&mut socket).await;
        });
    }
}

async fn spawn_mock(fail_first: usize) -> (String, Arc<Mutex<Vec<Seen>>>) {
    // reqwest 默认读环境代理变量，会把 127.0.0.1 也交给代理 → 直连本地 mock
    std::env::set_var("NO_PROXY", "*");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定本地端口");
    let addr = listener.local_addr().expect("本地地址");
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(serve(listener, seen.clone(), fail_first));
    (format!("http://{addr}/v1"), seen)
}

fn provider(base_url: &str) -> OpenAiProvider {
    let mut config = ProviderConfig::openai("retry-key");
    config.base_url = base_url.to_string();
    config.default_model = "mock-model".to_string();
    OpenAiProvider::new(config).expect("构造 OpenAI provider")
}

fn ping_request() -> ChatRequest {
    ChatRequest::new("mock-model", vec![ChatMessage::user("ping")])
}

fn assert_all_attempts_authenticated(seen: &[Seen], expected_len: usize) {
    assert_eq!(
        seen.len(),
        expected_len,
        "应恰好 {expected_len} 次请求，实际: {seen:?}"
    );
    assert!(
        seen.iter().all(|s| s.authorization == "Bearer retry-key"),
        "每一次尝试（含 fresh client 重试）都必须带 Authorization；\
         空头说明 default_headers 没被烘焙进 Request: {seen:?}"
    );
    assert!(
        seen.iter().all(|s| s.content_type == "application/json"),
        "每一次尝试都必须带 Content-Type: {seen:?}"
    );
}

#[tokio::test]
async fn retry_on_5xx_keeps_default_headers_on_every_attempt() {
    let (base_url, seen) = spawn_mock(1).await;
    let provider = provider(&base_url);

    let response = provider
        .chat(ping_request())
        .await
        .expect("首次 503 后重试应成功");
    assert_eq!(response.choices[0].message.content.as_text(), "pong");

    let got = seen.lock().unwrap().clone();
    assert_all_attempts_authenticated(&got, 2);
}

#[tokio::test]
async fn consecutive_retries_keep_default_headers_across_fresh_clients() {
    // 连续两次 503 → 第三次才成功，验证 attempt 2（又一台 fresh client）
    // 上的头同样完整，而不是只有第一次重试碰巧正确。
    let (base_url, seen) = spawn_mock(2).await;
    let provider = provider(&base_url);

    let response = provider
        .chat(ping_request())
        .await
        .expect("两次 503 后第三次应成功");
    assert_eq!(response.choices[0].message.content.as_text(), "pong");

    let got = seen.lock().unwrap().clone();
    assert_all_attempts_authenticated(&got, 3);
}
