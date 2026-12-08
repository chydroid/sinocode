//! OpenAI 可选增强字段 400 探测的**真实 HTTP** 回归测试。
//!
//! 复现的故障（v1.0.640 修复）：流式 400 探测把 `stream_options` 与
//! `prompt_cache_key` 一起剥、一起永久禁用。网关只是不认 `stream_options` 时，
//! 会话稳定路由键被连带误杀，同会话请求散列到不同缓存区。
//!
//! 这里用裸 `TcpListener` mock（范式见 `retry_default_headers.rs`），逐条记录
//! 真实请求体，断言每次探测只让**一个**字段缺席，且只禁用确实导致 400 的那个。

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use sinocode_models::provider::{ModelProvider, OpenAiProvider};
use sinocode_models::types::{ChatMessage, ChatRequest};
use sinocode_models::ProviderConfig;

const OK_BODY: &str = r#"{"id":"chatcmpl-probe","object":"chat.completion","created":1700000000,"model":"mock-model","choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#;

/// mock 的拒绝策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reject {
    /// 只拒绝 `stream_options`（生产上最常见的方向）。
    StreamOptions,
    /// 只拒绝 `prompt_cache_key`。
    PromptCacheKey,
    /// 只在两个字段同时出现时拒绝（用于验证错误文案提示优先）。
    Combination,
    /// 任何请求都 400（与可选字段无关的 400）。
    All,
}

/// 读完整一条 HTTP/1.1 请求，返回 `(头文本, body 文本)`。
///
/// body 必须读干净：只读头就 drop socket 会让接收缓冲区残留数据触发 RST，
/// reqwest 会当成 transport fault 额外重试，测试就会看到「多出来的请求」。
async fn read_request(socket: &mut TcpStream) -> Option<(String, String)> {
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
    let body_len: usize = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0);
    let mut body_bytes = buf[head_end..].to_vec();
    let mut remaining = body_len.saturating_sub(body_bytes.len());
    while remaining > 0 {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
        remaining = remaining.saturating_sub(n);
    }
    Some((head, String::from_utf8_lossy(&body_bytes).to_string()))
}

async fn serve(listener: TcpListener, seen: Arc<Mutex<Vec<String>>>, reject: Reject) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let seen = seen.clone();
        tokio::spawn(async move {
            let Some((_head, body)) = read_request(&mut socket).await else {
                return;
            };
            {
                let mut guard = seen.lock().unwrap();
                guard.push(body.clone());
            }
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let has_so = parsed.get("stream_options").is_some();
            let has_ck = parsed.get("prompt_cache_key").is_some();
            let (status, payload) = match reject {
                Reject::StreamOptions if has_so => (
                    "400 Bad Request",
                    r#"{"error":{"message":"Unrecognized request argument supplied: stream_options"}}"#
                        .to_string(),
                ),
                Reject::PromptCacheKey if has_ck => (
                    "400 Bad Request",
                    r#"{"error":{"message":"Unknown argument: prompt_cache_key"}}"#.to_string(),
                ),
                Reject::Combination if has_so && has_ck => (
                    "400 Bad Request",
                    r#"{"error":{"message":"prompt_cache_key 不支持与其它参数同时使用"}}"#
                        .to_string(),
                ),
                Reject::All => (
                    "400 Bad Request",
                    r#"{"error":{"message":"Invalid prompt: context length exceeded"}}"#.to_string(),
                ),
                _ => ("200 OK", OK_BODY.to_string()),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            if socket.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            let _ = AsyncWriteExt::shutdown(&mut socket).await;
        });
    }
}

async fn spawn_mock(reject: Reject) -> (String, Arc<Mutex<Vec<String>>>) {
    // reqwest 默认读环境代理变量，会把 127.0.0.1 也交给代理 → 直连本地 mock
    std::env::set_var("NO_PROXY", "*");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定本地端口");
    let addr = listener.local_addr().expect("本地地址");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(serve(listener, seen.clone(), reject));
    (format!("http://{addr}/v1"), seen)
}

fn provider(base_url: &str) -> OpenAiProvider {
    let mut config = ProviderConfig::openai("probe-key");
    config.base_url = base_url.to_string();
    config.default_model = "mock-model".to_string();
    // 非白名单 host：显式开启 stream_options，才能构造「两个字段同时出现」的场景
    config.send_stream_options = true;
    OpenAiProvider::new(config).expect("构造 OpenAI provider")
}

fn request() -> ChatRequest {
    ChatRequest::new("mock-model", vec![ChatMessage::user("ping")])
        .with_prompt_cache_key("sinocode-session-abc")
}

fn bodies(seen: &Arc<Mutex<Vec<String>>>) -> Vec<serde_json::Value> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|s| serde_json::from_str(s).expect("请求体应为合法 JSON"))
        .collect()
}

fn has(body: &serde_json::Value, key: &str) -> bool {
    body.get(key).is_some()
}

/// 只拒绝 `stream_options`：重试请求必须仍带会话路由键，且之后所有请求都保持
/// 「无 stream_options、有 prompt_cache_key」——绝不能把路由键一起禁用。
#[tokio::test]
async fn stream_options_rejection_preserves_session_cache_key() {
    let (base_url, seen) = spawn_mock(Reject::StreamOptions).await;
    let p = provider(&base_url);

    let _stream = p
        .chat_stream(request())
        .await
        .expect("剥掉 stream_options 后应成功");
    let got = bodies(&seen);
    assert_eq!(got.len(), 2, "应恰好 2 次请求: {got:?}");
    assert!(has(&got[0], "stream_options") && has(&got[0], "prompt_cache_key"));
    assert!(!has(&got[1], "stream_options"));
    assert_eq!(got[1]["prompt_cache_key"], "sinocode-session-abc");

    // 下一轮：冷却期内仍带路由键、仍不带 stream_options
    let _ = p.chat_stream(request()).await;
    let got = bodies(&seen);
    assert_eq!(got.len(), 3);
    assert!(!has(&got[2], "stream_options"));
    assert_eq!(got[2]["prompt_cache_key"], "sinocode-session-abc");
}

/// 只拒绝 `prompt_cache_key`：重试请求必须仍带 `stream_options`（用量统计不丢），
/// 且之后所有请求都保持该口径。
#[tokio::test]
async fn cache_key_rejection_preserves_stream_options() {
    let (base_url, seen) = spawn_mock(Reject::PromptCacheKey).await;
    let p = provider(&base_url);

    let _stream = p.chat_stream(request()).await.expect("剥掉路由键后应成功");
    let got = bodies(&seen);
    assert_eq!(
        got.len(),
        2,
        "错误文案点名 prompt_cache_key 时应一次命中: {got:?}"
    );
    assert!(has(&got[1], "stream_options"));
    assert!(!has(&got[1], "prompt_cache_key"));

    let _ = p.chat_stream(request()).await;
    let got = bodies(&seen);
    assert_eq!(got.len(), 3);
    assert!(has(&got[2], "stream_options"));
    assert!(!has(&got[2], "prompt_cache_key"));
}

/// 错误文案点名字段时必须优先试它：组合被拒时，若按默认顺序先剥 stream_options
/// 会误禁用用量统计；点名 prompt_cache_key 后应先剥路由键并保住 stream_options。
#[tokio::test]
async fn error_text_hint_choses_probe_order() {
    let (base_url, seen) = spawn_mock(Reject::Combination).await;
    let p = provider(&base_url);

    let _stream = p
        .chat_stream(request())
        .await
        .expect("按提示剥掉路由键后应成功");
    let got = bodies(&seen);
    assert_eq!(got.len(), 2);
    assert!(
        has(&got[1], "stream_options"),
        "stream_options 不应被连带误杀"
    );
    assert!(!has(&got[1], "prompt_cache_key"));
}

/// 与可选字段无关的 400：逐字段探测均失败后不得禁用任何字段，且上抛原始错误。
#[tokio::test]
async fn unrelated_400_does_not_disable_any_field() {
    let (base_url, seen) = spawn_mock(Reject::All).await;
    let p = provider(&base_url);

    let err = match p.chat_stream(request()).await {
        Ok(_) => panic!("上下文超长 400 不应被探测成成功"),
        Err(e) => e,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("context length exceeded"),
        "应保留原始错误: {msg}"
    );

    let got = bodies(&seen);
    assert_eq!(got.len(), 3, "应逐个试完两个字段: {got:?}");
    assert!(!has(&got[1], "stream_options") && has(&got[1], "prompt_cache_key"));
    assert!(has(&got[2], "stream_options") && !has(&got[2], "prompt_cache_key"));

    // 未 latch：非流式下一请求仍带路由键（非流式只有这一个候选，故 1 次原始 + 1 次探测）
    let _ = p.chat(request()).await;
    let got = bodies(&seen);
    assert_eq!(got.len(), 5);
    assert!(
        !has(&got[3], "stream_options"),
        "非流式本来就无 stream_options"
    );
    assert_eq!(
        got[3]["prompt_cache_key"], "sinocode-session-abc",
        "非流式首请求应带路由键: {got:?}"
    );
    assert!(
        !has(&got[4], "prompt_cache_key"),
        "探测请求才剥掉路由键: {got:?}"
    );
}

/// 非流式路径同样逐字段探测（候选只有 prompt_cache_key），与流式同口径。
#[tokio::test]
async fn non_stream_probe_only_touches_cache_key() {
    let (base_url, seen) = spawn_mock(Reject::PromptCacheKey).await;
    let p = provider(&base_url);

    p.chat(request()).await.expect("剥掉路由键后应成功");
    let got = bodies(&seen);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0]["prompt_cache_key"], "sinocode-session-abc");
    assert!(!has(&got[1], "prompt_cache_key"));
}
