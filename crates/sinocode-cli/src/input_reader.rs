// =============================================================================
// SinoCode CLI - REPL 输入线程
// =============================================================================
// REPL 主循环要一边等输入、一边被定时器唤醒（到点的定时任务与 ambient 轮次）。
// rustyline 的 `readline` 是阻塞调用，直接在 async 任务里调用会把整个任务卡住，
// 于是没有任何唤醒点——定时任务登记了就永远不跑。这里把编辑器交给专用线程独占，
// 主循环只通过两条 channel 与它通信：
//
//   主循环 --cmd--> 读线程：Readline(prompt) / AddHistory / SaveHistory
//   主循环 <--ev-- 读线程：Line / Interrupted / Eof / Failed / Unavailable
//
// 同一时刻最多只有一条 Readline 在飞行中（由主循环保证）：两条 readline 会从同一个
// 控制台输入缓冲抢按键。channel 是 FIFO，因此「先 AddHistory 再 Readline」的调用
// 顺序即生效顺序，主循环不必等回执。
//
// 编辑器与补全器都在线程内部构造，不跨线程移动，`SlashCommandCompleter` 因此
// 不需要是 `Send`（它内部是 `RefCell`）。
// =============================================================================

use crate::completer::SlashCommandCompleter;
use rustyline::config::Configurer as _;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::Editor;
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Instant;
use tokio::sync::mpsc;

/// 交给输入线程执行的指令
pub(crate) enum ReadCmd {
    /// 显示提示符并读取一行（同一时刻只允许一条在飞行中）
    Readline(String),
    /// 追加到历史缓冲区
    AddHistory(String),
    /// 把历史落盘
    SaveHistory(PathBuf),
}

/// 输入线程送回的事件
pub(crate) enum ReadEv {
    /// 读到一行（未做 trim）
    Line(String),
    /// Ctrl+C
    Interrupted,
    /// Ctrl+D 或输入流结束
    Eof,
    /// 本次 readline 失败（控制台异常、非 UTF-8 转换失败等），可重试
    Failed(String),
    /// 输入线程无法提供服务（编辑器初始化失败），会话无法继续
    Unavailable(String),
}

/// REPL 的输入端：持有一条读线程和它与主循环之间的 channel
pub(crate) struct InputReader {
    /// `None` = 通道已关闭（`shutdown` 收尾后），读线程会把队列里剩余指令处理完再退出
    cmd_tx: Option<mpsc::UnboundedSender<ReadCmd>>,
    ev_rx: mpsc::UnboundedReceiver<ReadEv>,
    /// 读线程句柄：退出时 join，保证最后一次历史落盘不丢
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InputReader {
    /// 启动读线程。
    ///
    /// `history_path` 不存在时视为首次使用（空历史）；目录需调用方保证可创建。
    pub(crate) fn spawn(history_path: PathBuf, custom_commands: Vec<String>) -> Self {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ReadCmd>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<ReadEv>();

        // 阻塞式 readline 必须离开 async 执行上下文；用普通线程而非 spawn_blocking，
        // 是因为这条线程要一直活到会话结束（阻塞池线程被占满时会排队等待空闲，
        // 而审批读取等其它 spawn_blocking 正是要和它并发的）。
        // 线程起不来（资源耗尽）时 closure 连同 channel 端点一起被丢弃，主循环
        // 随后的 recv() 拿到 None，按「读线程已退出」处理。
        let thread = std::thread::Builder::new()
            .name("sinocode-input".to_string())
            .spawn(move || {
                let mut rl = match Editor::<SlashCommandCompleter, DefaultHistory>::new() {
                    Ok(rl) => rl,
                    Err(e) => {
                        let _ = ev_tx.send(ReadEv::Unavailable(format!("初始化行编辑器失败: {e}")));
                        return;
                    }
                };
                // 与 CLI 统一的颜色判定对齐（NO_COLOR / TERM=dumb / 非 TTY）：
                // rustyline 默认只认平台能力，不认 NO_COLOR。关闭颜色时连
                // highlight_prompt / highlight_hint 一并停用，提示符与 hint
                // 都退化为纯文本，与横幅等输出的无色行为保持一致。
                if !crate::terminal::cli_colors_enabled() {
                    rl.set_color_mode(rustyline::ColorMode::Disabled);
                }
                // Windows rustyline 没有 bracketed paste：用「上一次刷新时间」
                // 识别粘贴突发，把粘贴文本里的 Enter 改成插入换行（见
                // `PasteAwareEnter`）。时钟与补全器共享。
                #[cfg(windows)]
                let paste_clock = Arc::new(Mutex::new(Instant::now()));
                let completer = SlashCommandCompleter::new();
                #[cfg(windows)]
                let completer = completer.with_paste_clock(paste_clock.clone());
                if !custom_commands.is_empty() {
                    completer.set_custom_commands(custom_commands);
                }
                rl.set_helper(Some(completer));
                #[cfg(windows)]
                rl.bind_sequence(
                    rustyline::KeyEvent(rustyline::KeyCode::Enter, rustyline::Modifiers::NONE),
                    rustyline::EventHandler::Conditional(Box::new(
                        crate::completer::PasteAwareEnter::new(paste_clock),
                    )),
                );
                if let Some(parent) = history_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if rl.load_history(&history_path).is_err() {
                    // 首次使用，历史文件不存在是正常情况
                    tracing::debug!("无历史命令文件可加载: {:?}", history_path);
                }

                while let Some(cmd) = cmd_rx.blocking_recv() {
                    match cmd {
                        ReadCmd::Readline(prompt) => {
                            let ev = match rl.readline(&prompt) {
                                Ok(mut line) => {
                                    // 粘贴突发的最后一个换行：吞掉，避免每次粘贴都在
                                    // 末尾多一个空行（与 TUI handle_paste 同口径）。
                                    if line.ends_with('\n') {
                                        line.pop();
                                    }
                                    // 与 TUI 下拉对齐：用户只输入了命令前缀（`/`、`/h`）
                                    // 就回车时，直接执行第一项匹配命令；精确命令、带参数
                                    // 的行（`/model gpt`）和普通输入原样提交。
                                    if let Some(expanded) =
                                        rl.helper().and_then(|h| h.first_match(&line))
                                    {
                                        line = expanded;
                                    }
                                    ReadEv::Line(line)
                                }
                                Err(ReadlineError::Interrupted) => ReadEv::Interrupted,
                                Err(ReadlineError::Eof) => ReadEv::Eof,
                                Err(err) => ReadEv::Failed(format!("{:?}", err)),
                            };
                            if ev_tx.send(ev).is_err() {
                                // 主循环已退出
                                return;
                            }
                        }
                        ReadCmd::AddHistory(line) => {
                            let _ = rl.add_history_entry(line);
                        }
                        ReadCmd::SaveHistory(path) => {
                            let _ = rl.save_history(&path);
                        }
                    }
                }
            });

        Self {
            cmd_tx: Some(cmd_tx),
            ev_rx,
            thread: thread.ok(),
        }
    }

    fn send(&self, cmd: ReadCmd) {
        // channel 断开只可能是读线程已退出或已在收尾；主循环随后 recv() 会拿到
        // None 并按「读线程已退出」处理，这里不必重复报错
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    pub(crate) fn readline(&self, prompt: String) {
        self.send(ReadCmd::Readline(prompt));
    }

    pub(crate) fn add_history(&self, line: &str) {
        self.send(ReadCmd::AddHistory(line.to_string()));
    }

    pub(crate) fn save_history(&self, path: &std::path::Path) {
        self.send(ReadCmd::SaveHistory(path.to_path_buf()));
    }

    /// 取下一个输入事件；`None` 表示读线程已经退出（会话无法继续）
    pub(crate) async fn next_event(&mut self) -> Option<ReadEv> {
        self.ev_rx.recv().await
    }

    /// 会话收尾：最后一次历史落盘 → 关闭指令通道 → 等读线程退出。
    ///
    /// 主循环里的 `add_history`/`save_history` 是异步投递，进程退出可能抢在写盘
    /// 之前；join 保证队列里最后那条 `/exit` 也进了历史文件。调用点都在 readline
    /// 已返回之后，读线程不会卡在控制台读取上。
    pub(crate) fn shutdown(mut self, history_path: &std::path::Path) {
        self.send(ReadCmd::SaveHistory(history_path.to_path_buf()));
        // 丢弃发送端：读线程处理完队列里的指令后阻塞读返回 None，循环结束
        self.cmd_tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
