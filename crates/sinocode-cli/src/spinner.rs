// =============================================================================
// SinoCode CLI - 思考进度指示器
// =============================================================================
// 在 Agent 推理期间显示旋转进度指示器，让用户知道系统正在工作。
// 思考进度动画。
// =============================================================================

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// 旋转动画帧
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 简单文本旋转动画帧
const TEXT_SPINNER: &[&str] = &["|", "/", "-", "\\"];

/// spinner 与主协程（以及测试）共享的输出端。
/// 所有写入都必须持有这把锁：`stop()` 在锁内同步清行，后台任务在锁内检查
/// 停止标志后才写帧，从而保证「清行之后不会再有任何 spinner 字节」。
type SharedOutput = Arc<Mutex<Box<dyn Write + Send>>>;

/// 进度指示器
///
/// 在后台任务中运行，显示旋转动画，直到被停止。
/// 显示格式: `<message> ⠋`（例如 `🤖 思考中... ⠋` / `命令执行中 ⠋`）
/// 每次重绘前清整行，避免文案长度变化（如「执行工具 read_file 中」→「思考中」）
/// 留下上一帧的尾字符。
pub struct Spinner {
    /// 停止标志
    stopped: Arc<AtomicBool>,
    /// 通知停止的信号
    notify: Arc<Notify>,
    /// 共享输出端（stdout 或测试注入的缓冲）
    output: SharedOutput,
}

impl Spinner {
    /// 创建并启动新的旋转指示器
    ///
    /// # 参数
    /// - `message`: 显示的消息前缀
    /// - `use_unicode`: 是否使用 Unicode 字符（终端不支持时使用 ASCII）
    pub fn start(message: &str, use_unicode: bool) -> Self {
        let output: SharedOutput = Arc::new(Mutex::new(Box::new(std::io::stdout())));
        Self::start_with_output(message, use_unicode, output)
    }

    fn start_with_output(message: &str, use_unicode: bool, output: SharedOutput) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let stopped_clone = stopped.clone();
        let notify_clone = notify.clone();
        let output_clone = output.clone();
        let msg = message.to_string();
        let frames: &'static [&str] = if use_unicode {
            SPINNER_FRAMES
        } else {
            TEXT_SPINNER
        };

        tokio::spawn(async move {
            let mut frame_idx = 0;
            loop {
                {
                    let mut out = output_clone.lock().unwrap_or_else(|e| e.into_inner());
                    // 检查与写入在同一临界区：stop() 在锁内清行后，后台任务
                    // 即使被唤醒也只会看到 stopped=true 并退出，不会再写一帧。
                    if stopped_clone.load(Ordering::SeqCst) {
                        break;
                    }
                    let frame = frames[frame_idx % frames.len()];
                    let _ = write!(out, "\r\x1b[2K\x1b[2m{}\x1b[0m {} ", msg, frame);
                    let _ = out.flush();
                }
                frame_idx += 1;

                // 使用 tokio::time::sleep 等待 80ms 后继续
                // 同时监听 notify 信号以提前退出
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(80)) => {}
                    _ = notify_clone.notified() => {
                        break;
                    }
                }
            }
        });

        Self {
            stopped,
            notify,
            output,
        }
    }

    /// 停止旋转指示器并同步清除动画行
    ///
    /// 修复 #10：旧实现只置标志 + notify 就返回，清行由后台任务异步完成；
    /// 调用方紧接着 `println!` 下一行时，后台的 `\r\x1b[K` 可能晚到并擦掉
    /// 下一行首字符。现在「置停止标志 + 清行」在输出锁内同步完成，后台任务
    /// 在写任何一帧前都必须在同一把锁内检查停止标志，因此 stop 返回后不会
    /// 再有 spinner 输出。重复调用为 no-op（避免 Drop 二次清行擦掉新内容）。
    pub fn stop(&self) {
        let mut out = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = write!(out, "\r\x1b[K");
        let _ = out.flush();
        drop(out);
        self.notify.notify_one();
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Clone)]
    struct SharedBuf(Arc<StdMutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// 回归（2026-12-22 审计 #10）：`stop()` 必须在返回前同步清除 spinner 行，
    /// 且返回后后台任务不得再写任何字节（包括迟到的 `\r\x1b[K`）。
    #[tokio::test]
    async fn stop_clears_line_synchronously_before_next_output() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let writer: SharedOutput = Arc::new(Mutex::new(Box::new(SharedBuf(buf.clone()))));

        let spinner = Spinner::start_with_output("思考中", false, writer.clone());
        tokio::time::sleep(Duration::from_millis(20)).await;

        spinner.stop();

        // 调用方紧接着输出下一行（真实场景：println! 工具结果/正文）
        {
            let mut out = writer.lock().unwrap_or_else(|e| e.into_inner());
            writeln!(out, "NEXT").unwrap();
            let _ = out.flush();
        }

        // 超过一帧周期，确认后台没有迟到的清行/重绘写进 NEXT 之后
        tokio::time::sleep(Duration::from_millis(200)).await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let clear_pos = text.rfind("\r\x1b[K").expect("stop 应清除 spinner 行");
        let next_pos = text.find("NEXT").expect("下一行应已输出");
        assert!(
            clear_pos < next_pos,
            "清行必须发生在下一行输出之前，实际: {:?}",
            text
        );
        assert!(
            text.ends_with("NEXT\n"),
            "stop 返回后后台任务不得再写任何字节，实际: {:?}",
            text
        );
    }
}
