// =============================================================================
// stdio 常驻 reader + 请求/响应分发器
// =============================================================================
// 旧实现里每个 `send_request_with_id` 自己持 stdout 锁逐行读：读到别的请求的
// 响应要按 id 暂存到 `early_responses`，读到通知则顺手处理。两个后果：
//
// 1. **空闲期没有人在读 stdout**：服务器在完全没有在途请求时推送
//    `notifications/tools/list_changed`，要等下一次请求才被看到；
// 2. 并发请求必须靠 stdout 锁 + 暂存表协作，任一响应还可能被「读错行」的
//    请求误判，需要 MAX_MISMATCH 之类的兜底。
//
// 这里改成 Pi 之外的更直接做法：**一个常驻任务独占 stdout**，按 JSON-RPC id
// 把响应投递给各自的 oneshot；通知就地回调宿主处理。请求侧只负责注册、写
// stdin、等待自己的 receiver，不再持有 stdout 锁。空闲期推送因此能实时到达。
//
// 语义保持：
// - 服务器取消通知仍由宿主的 `on_notification` 处理（它持有取消令牌表）；
// - stdout EOF / 读错误会广播给全部在途请求，并把 router 标记为已关闭，
//   之后新请求立即拿到错误而不是空等 300s；
// - 解析失败只投递给最早注册的一个在途请求（贴近旧实现「持锁的那个请求
//   返回解析错误」），其余请求继续等自己的响应。

use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::sync::{oneshot, Mutex};

/// reader 投递给请求侧的三种结果
#[derive(Debug, Clone)]
pub enum ReaderMessage {
    /// 正常的 JSON-RPC 响应（原始 Value，由请求侧解析为 `JsonRpcResponse`）
    Response(Value),
    /// stdout 已关闭（附带 stderr 诊断文本），不会再有任何响应
    Closed(String),
    /// 读到了无法解析为 JSON 的行
    ParseError(String),
}

/// 请求/响应分发器。
///
/// `pending` 由 id 索引；`closed` 一旦有值，后续 `register` 立即返回错误，
/// 避免进程已退出后新请求再等满 300s 超时。
#[derive(Debug, Clone, Default)]
pub struct ResponseRouter {
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<ReaderMessage>>>>,
    closed: Arc<Mutex<Option<String>>>,
}

impl ResponseRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个在途请求；返回它专属的响应接收端。
    pub async fn register(&self, id: u64) -> Result<oneshot::Receiver<ReaderMessage>, String> {
        // 全程持有 closed 锁，与 mark_closed 保持一致的锁顺序（closed → pending），
        // 消除 TOCTOU：旧实现先释放 closed 锁再取 pending 锁，reader 可能恰好在
        // 两者之间 mark_closed（设 closed + drain pending），使本次 insert 的 tx
        // 错过 Closed 广播、调用方空等 300s。这里把 closed 检查与 pending 插入
        // 放在同一临界区：若传输关闭则预先返回错误，绝不留下无主在途条目。
        let closed = self.closed.lock().await;
        if let Some(reason) = closed.as_ref() {
            return Err(reason.clone());
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        drop(closed);
        Ok(rx)
    }

    /// 请求结束（成功 / 超时 / 取消）后移除注册，避免表无限增长。
    pub async fn unregister(&self, id: u64) {
        self.pending.lock().await.remove(&id);
    }

    /// 把响应投给指定 id；返回 false 表示没有对应在途请求（已超时/取消或服务器乱发）。
    pub async fn deliver(&self, id: u64, msg: ReaderMessage) -> bool {
        let tx = self.pending.lock().await.remove(&id);
        match tx {
            Some(tx) => tx.send(msg).is_ok(),
            None => false,
        }
    }

    /// 把无法归因到某个 id 的错误投给最早注册的一个在途请求。
    pub async fn deliver_to_oldest(&self, msg: ReaderMessage) -> bool {
        let mut pending = self.pending.lock().await;
        let Some(oldest) = pending.keys().copied().min() else {
            return false;
        };
        match pending.remove(&oldest) {
            Some(tx) => tx.send(msg).is_ok(),
            None => false,
        }
    }

    /// 广播给全部在途请求（EOF / IO 错误时使用）。
    pub async fn broadcast(&self, msg: ReaderMessage) {
        let entries: Vec<_> = self.pending.lock().await.drain().collect();
        for (_, tx) in entries {
            let _ = tx.send(msg.clone());
        }
    }

    /// 标记传输已关闭，并让所有在途请求立即失败。
    pub async fn mark_closed(&self, reason: String) {
        *self.closed.lock().await = Some(reason.clone());
        self.broadcast(ReaderMessage::Closed(reason)).await;
    }

    /// 当前是否已被标记为关闭（测试与诊断用）。
    pub async fn is_closed(&self) -> bool {
        self.closed.lock().await.is_some()
    }

    /// 当前在途请求数（测试与诊断用）。
    pub async fn pending_count(&self) -> usize {
        self.pending.lock().await.len()
    }
}

#[derive(Debug)]
pub enum ReaderExit {
    /// stdout 正常 EOF
    Eof,
    /// 读取时发生 IO 错误
    Io(String),
}

/// 单行响应的字节上限（16 MiB）。
///
/// `read_line` 会为一个**没有换行符**的输入流无限增长缓冲区：失控/恶意的
/// MCP 服务器往 stdout 猛吐数据（或吐一行超长 JSON）时，宿主进程会一路吃到
/// OOM。合法响应（含大文件内容的内联结果）远小于 16 MiB，超限即视为坏行。
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// 一次「读一行」的结果
enum LineRead {
    /// 读到完整一行（可能没有换行符就 EOF，最后一行仍要处理）
    Line(Vec<u8>),
    /// EOF（且没有剩余数据）
    Eof,
    /// 行超过上限，内容已被丢弃（已消费到行尾或 EOF）
    TooLong,
    /// IO 错误
    Io(String),
}

/// 有界读取一行：`fill_buf` 逐块消费，超过 `limit` 后丢弃到行尾。
async fn read_line_bounded<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> LineRead {
    let mut line: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) => chunk,
            Err(e) => return LineRead::Io(e.to_string()),
        };
        if chunk.is_empty() {
            return if too_long {
                LineRead::TooLong
            } else if line.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line(line)
            };
        }
        let newline = chunk.iter().position(|b| *b == b'\n');
        let take = newline.map(|i| i + 1).unwrap_or(chunk.len());
        if !too_long {
            if line.len() + take > limit {
                // 丢弃已读部分，继续消费到行尾，避免把半行当 JSON 解析
                too_long = true;
                line.clear();
                line.shrink_to_fit();
            } else {
                line.extend_from_slice(&chunk[..take]);
            }
        }
        let had_newline = newline.is_some();
        reader.consume(take);
        if had_newline {
            return if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line(line)
            };
        }
    }
}

/// 驱动常驻读取循环。
///
/// - `on_notification`：宿主处理服务器推送（进度 / 日志 / 取消 / 工具表变更等）。
///   用异步闭包以便宿主能 await 自己的取消令牌表与通道。
/// - `on_eof`：EOF 时构造带 stderr 诊断的错误文本（同步，宿主用 `try_lock` 读缓冲）。
pub async fn drive_stdio_reader<R, F, Fut, E>(
    reader: R,
    router: ResponseRouter,
    on_notification: F,
    on_eof: E,
) -> ReaderExit
where
    R: AsyncBufRead + Unpin,
    F: Fn(Value) -> Fut,
    Fut: Future<Output = ()>,
    E: FnOnce() -> String,
{
    drive_stdio_reader_with_limit(reader, router, on_notification, on_eof, MAX_LINE_BYTES).await
}

/// [`drive_stdio_reader`] 的可配置行上限版本（测试用小上限，生产用 [`MAX_LINE_BYTES`]）。
pub async fn drive_stdio_reader_with_limit<R, F, Fut, E>(
    reader: R,
    router: ResponseRouter,
    on_notification: F,
    on_eof: E,
    max_line_bytes: usize,
) -> ReaderExit
where
    R: AsyncBufRead + Unpin,
    F: Fn(Value) -> Fut,
    Fut: Future<Output = ()>,
    E: FnOnce() -> String,
{
    let mut reader = reader;
    loop {
        let line = match read_line_bounded(&mut reader, max_line_bytes).await {
            LineRead::Line(line) => line,
            LineRead::Eof => {
                router.mark_closed(on_eof()).await;
                return ReaderExit::Eof;
            }
            LineRead::TooLong => {
                let msg = format!(
                    "MCP 服务器响应行超过 {} 字节上限，已丢弃（协议要求每行一条 JSON-RPC 消息）",
                    max_line_bytes
                );
                router
                    .deliver_to_oldest(ReaderMessage::ParseError(msg))
                    .await;
                continue;
            }
            LineRead::Io(e) => {
                let reason = format!("读取 MCP 服务器 stdout 失败: {e}");
                router.mark_closed(reason.clone()).await;
                return ReaderExit::Io(reason);
            }
        };
        let line = String::from_utf8_lossy(&line);

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let value: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                // 原始内容截断进错误文本：坏行最长可达 MAX_LINE_BYTES，整段塞进
                // 错误消息会把诊断字符串撑到 MB 级。
                let preview: String = trimmed.chars().take(200).collect();
                let msg = format!("解析 MCP 服务器响应失败: {e} (原始内容: {preview:?})");
                router
                    .deliver_to_oldest(ReaderMessage::ParseError(msg))
                    .await;
                continue;
            }
        };

        // 通知：没有 id，或带 method（与旧读循环判定口径一致）
        if value.get("id").is_none() || value.get("method").is_some() {
            on_notification(value).await;
            continue;
        }

        let Some(id) = value.get("id").and_then(jsonrpc_id_u64) else {
            router
                .deliver_to_oldest(ReaderMessage::ParseError(format!(
                    "MCP 响应 id 无法路由: {value:?}"
                )))
                .await;
            continue;
        };

        if !router.deliver(id, ReaderMessage::Response(value)).await {
            tracing::warn!("MCP 响应没有对应的在途请求: id={}", id);
        }
    }
}

/// JSON-RPC 2.0 允许 id 为 number 或数字字符串，二者都映射到同一个 u64 键。
fn jsonrpc_id_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse::<u64>().ok(),
        _ => None,
    }
}

/// 在 tokio 运行时上装配常驻读取任务。
pub fn spawn_stdio_reader<R, F, Fut, E>(
    reader: R,
    router: ResponseRouter,
    on_notification: F,
    on_eof: E,
) -> tokio::task::JoinHandle<ReaderExit>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    F: Fn(Value) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
    E: FnOnce() -> String + Send + 'static,
{
    tokio::spawn(drive_stdio_reader(reader, router, on_notification, on_eof))
}
