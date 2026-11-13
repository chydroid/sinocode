//! 多把 API Key 轮换的**真实 HTTP 层**验证。
//!
//! `provider/multi_key.rs` 的单元测试用脚本化成员证明了轮换算法本身；这里补上它
//! 够不着的那一段：请求真的穿过 transport，429 响应真的被识别成「该换一把」，
//! 且换下一把之前**没有**在同一把 key 上退避重试（拖慢「无缝切换」的正是那三次等待）。
//!
//! 用裸 `TcpListener` 起 mock，是不给 dev-dependencies 再加一个 HTTP 框架。

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::TcpStream;

use sinocode_models::failover::classify_failover_error_message;
use sinocode_models::provider::{ModelProvider, MultiKeyProvider};
use sinocode_models::types::{ChatMessage, ChatRequest};
use sinocode_models::ProviderConfig;

const QUOTA_BODY: &str = r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota"}}"#;
const OK_BODY: &str = r#"{"id":"chatcmpl-mock","object":"chat.completion","created":1700000000,"model":"mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

/// 读**完整**一条 HTTP/1.1 请求：先读到头部结束（`\r\n\r\n`），再按
/// `Content-Length` 把请求体也读干净。
///
/// 请求体必须读干净：只读头部就 `drop(socket)` 时，内核接收缓冲区里还有
/// 未读数据，TCP 会发 RST 而不是 FIN；reqwest 把这当成 transport fault 并
/// 触发自动重试，测试就会看到一条「多出来的、没有 Authorization 头」的请求。
/// 这是本 mock 之前间歇性失败的根因，不是轮换算法的问题。
async fn read_request(socket: &mut TcpStream) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    // `buf` 累积所有已读字节，因此 `\r\n\r\n` 跨 TCP 分包也能正确识别。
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
    // 头部之后可能已经顺带读到了一部分/全部 body。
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

/// `keys_exhausted` 为 true 时所有 key 都回 429，用于验证「来回两轮后才放弃本提供商」。
async fn serve(listener: TcpListener, requests: Arc<Mutex<Vec<String>>>, keys_exhausted: bool) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let requests = requests.clone();
        tokio::spawn(async move {
            let Some(head) = read_request(&mut socket).await else {
                return;
            };
            let auth = header_value(&head, "authorization");
            requests.lock().unwrap().push(auth.clone());
            // 第一把恒 429（配额耗尽）；第二把默认成功，全耗尽模式下也 429
            let overloaded = auth.ends_with("key-1") || keys_exhausted;
            let (status, body) = if overloaded {
                ("429 Too Many Requests", QUOTA_BODY)
            } else {
                ("200 OK", OK_BODY)
            };
            let response = format!(
                "HTTP/1.1 {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                status,
                body.len(),
                body
            );
            if socket.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            // 半关闭写端：接收缓冲区已读空，客户端读完响应体后看到干净的 EOF，
            // 不会收到 RST，也就不会触发 reqwest 的 transport 重试。
            let _ = AsyncWriteExt::shutdown(&mut socket).await;
        });
    }
}

/// 起 mock 服务并返回 `(base_url, 收到的 Authorization 头列表)`
async fn spawn_mock(keys_exhausted: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    // reqwest 默认读环境代理变量，会把 127.0.0.1 也交给代理 → 直连本地 mock
    std::env::set_var("NO_PROXY", "*");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定本地端口");
    let addr = listener.local_addr().expect("本地地址");
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(serve(listener, requests.clone(), keys_exhausted));
    (format!("http://{}/v1", addr), requests)
}

fn pooled_provider(base_url: &str) -> MultiKeyProvider {
    let mut base = ProviderConfig::openai("key-1");
    base.base_url = base_url.to_string();
    base.default_model = "mock-model".to_string();
    MultiKeyProvider::new("mock", base, &["key-1".to_string(), "key-2".to_string()])
        .expect("两把 key 应构造出轮换池")
}

fn ping_request() -> ChatRequest {
    ChatRequest::new("mock-model", vec![ChatMessage::user("ping")])
}

#[tokio::test]
async fn rotates_to_next_key_on_real_http_429() {
    let (base_url, requests) = spawn_mock(false).await;
    let pooled = pooled_provider(&base_url);

    let response = pooled
        .chat(ping_request())
        .await
        .expect("第一把 429 后应无缝换第二把并成功");

    assert_eq!(
        response.choices[0].message.content.as_text(),
        "pong",
        "换 key 后应拿到第二把的真实响应"
    );
    let seen = requests.lock().unwrap().clone();
    assert_eq!(
        seen.as_slice(),
        &["Bearer key-1".to_string(), "Bearer key-2".to_string()],
        "应恰好两次请求：第一把 429 后立刻换第二把，不在同一把上退避重试"
    );
    assert!(
        seen.iter().all(|a| a.starts_with("Bearer key-")),
        "每条请求都必须带 Authorization；空头说明请求体没读干净导致 RST，\
         并触发了不带 default_headers 的重试: {seen:?}"
    );
}

#[tokio::test]
async fn gives_up_to_the_provider_failover_chain_after_two_passes() {
    // 两把 key 都超额：来回两轮（共 4 次）后上抛，且错误文案仍要让 ModelRouter
    // 认得出「该把这个提供商标成不可用」—— 这正是用户要求的「再换别的提供商」。
    let (base_url, requests) = spawn_mock(true).await;
    let pooled = pooled_provider(&base_url);

    let error = pooled
        .chat(ping_request())
        .await
        .expect_err("两把 key 均超额时应报错");
    let message = format!("{}", error);

    let seen = requests.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        4,
        "2 把 key 来回两轮共 4 次请求，实际: {seen:?}"
    );
    assert!(
        seen.iter().all(|a| a.starts_with("Bearer key-")),
        "4 次请求都必须带 Authorization；空头说明 mock 提前关连接触发了额外重试: {seen:?}"
    );
    assert!(
        classify_failover_error_message(&message).should_mark_unavailable(),
        "轮换耗尽后的文案仍须触发提供商级降级，实有: {}",
        message
    );
    assert!(
        message.contains("API Key"),
        "文案要说明轮换过几把 key，实有: {}",
        message
    );
}
