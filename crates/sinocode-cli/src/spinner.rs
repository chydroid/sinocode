// =============================================================================
// SinoCode CLI - 思考进度指示器
// =============================================================================
// 在 Agent 推理期间显示旋转进度指示器，让用户知道系统正在工作。
// 思考进度动画。
// =============================================================================

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// 旋转动画帧
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 简单文本旋转动画帧
const TEXT_SPINNER: &[&str] = &["|", "/", "-", "\\"];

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
}

impl Spinner {
    /// 创建并启动新的旋转指示器
    ///
    /// # 参数
    /// - `message`: 显示的消息前缀
    /// - `use_unicode`: 是否使用 Unicode 字符（终端不支持时使用 ASCII）
    pub fn start(message: &str, use_unicode: bool) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let stopped_clone = stopped.clone();
        let notify_clone = notify.clone();
        let msg = message.to_string();
        let frames: &'static [&str] = if use_unicode {
            SPINNER_FRAMES
        } else {
            TEXT_SPINNER
        };

        tokio::spawn(async move {
            let mut frame_idx = 0;
            while !stopped_clone.load(Ordering::Relaxed) {
                let frame = frames[frame_idx % frames.len()];
                print!("\r\x1b[2K\x1b[2m{}\x1b[0m {} ", msg, frame);
                let _ = std::io::stdout().flush();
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
            // 清除 spinner 行
            print!("\r\x1b[K");
            let _ = std::io::stdout().flush();
        });

        Self { stopped, notify }
    }

    /// 停止旋转指示器并清除动画
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.notify.notify_one();
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop();
    }
}
