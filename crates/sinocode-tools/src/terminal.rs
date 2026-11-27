// =============================================================================
// SinoCode Tools - 持久 PTY 终端会话（terminal_* 工具与 TUI !@/!!@ 共用）
// =============================================================================
//
// 每个会话是一个独立 shell 子进程 + PTY：cwd / 环境变量 / 交互式进程状态在
// 多次 send 之间保持，这是 `run_command` 一次性调用做不到的。
//
// 所有权：session id 由服务生成，owner 是调用方的稳定标识。工具层按 owner
// 精确匹配（对标 DSH），TUI 用户直连用 owner="user:<session>"。
// 输出缓冲有界（256 KiB），reader 线程独占读取，close 时杀进程树并停线程。
// =============================================================================

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

const MAX_SCROLLBACK: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: String,
    pub owner: String,
    pub name: Option<String>,
    pub cwd: String,
    pub running: bool,
}

struct TerminalSession {
    id: String,
    owner: String,
    name: Option<String>,
    cwd: String,
    writer: Mutex<Box<dyn Write + Send>>,
    _master: Mutex<Box<dyn MasterPty + Send>>,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    scrollback: Arc<Mutex<VecDeque<u8>>>,
    base_offset: Arc<Mutex<u64>>,
    cursor: u64,
    closed: bool,
}

impl TerminalSession {
    /// 读取自 `since` 之后的新输出，返回 (文本, 最新游标, 是否因缓冲淘汰丢字节)。
    fn read_since(&self, since: u64, limit_bytes: usize) -> (String, u64, bool) {
        let queue = self.scrollback.lock().unwrap_or_else(|e| e.into_inner());
        let base = *self.base_offset.lock().unwrap_or_else(|e| e.into_inner());
        let dropped = since < base;
        let start = since.saturating_sub(base) as usize;
        let bytes: Vec<u8> = queue
            .iter()
            .skip(start)
            .take(limit_bytes)
            .copied()
            .collect();
        let newest = base.saturating_add(queue.len() as u64);
        (
            String::from_utf8_lossy(&bytes).into_owned(),
            newest,
            dropped,
        )
    }
}

/// 终端会话注册表（挂在 ToolExecutor 上，跨任务共享）。
#[derive(Default)]
pub struct TerminalRegistry {
    sessions: Vec<TerminalSession>,
    next_id: u64,
}

fn default_shell() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string())
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string())
    }
}

impl TerminalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 开启一个持久会话。shell 缺省取系统默认（Windows cmd/pwsh，Unix sh/bash）。
    pub fn open(
        &mut self,
        owner: &str,
        name: Option<String>,
        cwd: &str,
        shell: Option<&str>,
        rows: u16,
        cols: u16,
    ) -> Result<TerminalInfo, String> {
        if owner.trim().is_empty() {
            return Err("终端 owner 不能为空".to_string());
        }
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("创建 PTY 失败: {e}"))?;

        let shell = shell.map(str::to_string).unwrap_or_else(default_shell);
        let mut command = CommandBuilder::new(&shell);
        command.cwd(cwd);
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| format!("启动 shell 失败: {e}"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("克隆 PTY reader 失败: {e}"))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("获取 PTY writer 失败: {e}"))?;

        let scrollback = Arc::new(Mutex::new(VecDeque::<u8>::new()));
        let base_offset = Arc::new(Mutex::new(0u64));
        let reader_scrollback = scrollback.clone();
        let reader_base = base_offset.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut queue = reader_scrollback.lock().unwrap_or_else(|e| e.into_inner());
                        queue.extend(buf[..n].iter().copied());
                        let mut base = reader_base.lock().unwrap_or_else(|e| e.into_inner());
                        while queue.len() > MAX_SCROLLBACK {
                            if queue.pop_front().is_some() {
                                // base = 已从缓冲淘汰的字节数（全局偏移的队首）。
                                *base = base.saturating_add(1);
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Windows cmd.exe 启动时会发 DSR（`ESC[6n`）查询光标位置；PTY 没有终端
        // 应答就会卡在提示符前。这里自动回一个固定位置，首批输出才可用。
        // 最多等 500ms，Poll 到 DSR 就应答；单次 60ms 固定 sleep 在慢机器上
        // 经常早于 cmd 启动，导致应答错过、首批输出永远等不到。
        // 10ms 粒度轮询 20 次（总 200ms）：比原先单次 60ms 更能覆盖慢机器上的
        // cmd 启动，又不会像 500ms 版本那样久占全局 terminals 锁。逐个应答本
        // 窗口内出现的每一条 DSR（cmd 或提示工具可能发多次），避免只回一次后
        // 后续查询继续卡住提示符。
        let mut answered = 0usize;
        let mut grace_after_answer = 0u8;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let boot_bytes: Vec<u8> = {
                let queue = scrollback.lock().unwrap_or_else(|e| e.into_inner());
                queue.iter().copied().collect()
            };
            let dsr_count = String::from_utf8_lossy(&boot_bytes)
                .matches("\x1b[6n")
                .count();
            while answered < dsr_count {
                let _ = writer.write_all(b"\x1b[1;1R");
                answered += 1;
            }
            if answered > 0 {
                let _ = writer.flush();
                // 回答后再留 30ms 收集紧随其后的第二条 DSR，然后提前退出，
                // 避免每次 open 都固定占用 200ms 全局锁。
                grace_after_answer += 1;
                if grace_after_answer >= 3 {
                    break;
                }
            }
        }

        self.next_id += 1;
        let id = format!("term_{}", self.next_id);
        let session = TerminalSession {
            id: id.clone(),
            owner: owner.to_string(),
            name: name.clone(),
            cwd: cwd.to_string(),
            writer: Mutex::new(writer),
            _master: Mutex::new(pair.master),
            child: Mutex::new(child),
            scrollback,
            base_offset,
            cursor: 0,
            closed: false,
        };
        self.sessions.push(session);
        info!("PTY 会话已创建: {id} owner={owner}");
        Ok(TerminalInfo {
            id,
            owner: owner.to_string(),
            name,
            cwd: cwd.to_string(),
            running: true,
        })
    }

    fn find(&self, owner: &str, id: &str) -> Option<&TerminalSession> {
        self.sessions
            .iter()
            .find(|s| s.id == id && s.owner == owner && !s.closed)
    }

    fn find_mut(&mut self, owner: &str, id: &str) -> Option<&mut TerminalSession> {
        self.sessions
            .iter_mut()
            .find(|s| s.id == id && s.owner == owner && !s.closed)
    }

    /// 向会话写入一行/一段输入；返回当前可用的输出 delta。
    pub fn send(
        &mut self,
        owner: &str,
        id: &str,
        input: &str,
        wait_ms: u64,
    ) -> Result<(String, bool), String> {
        let before = {
            let session = self
                .find(owner, id)
                .ok_or_else(|| format!("未找到终端会话 {id}（或不属于当前 owner）"))?;
            let mut writer = session.writer.lock().unwrap_or_else(|e| e.into_inner());
            writer
                .write_all(input.as_bytes())
                .map_err(|e| format!("写入终端失败: {e}"))?;
            writer.flush().map_err(|e| format!("刷新终端失败: {e}"))?;
            session.cursor
        };
        let wait = std::time::Duration::from_millis(wait_ms.min(30_000));
        std::thread::sleep(wait);
        let session = self.find(owner, id).ok_or("终端会话已关闭")?;
        let (text, cursor, dropped) = session.read_since(before, MAX_SCROLLBACK);
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|s| s.id == id && s.owner == owner)
        {
            session.cursor = cursor;
        }
        Ok((text, dropped))
    }

    /// 读取自上次 send/read 以来的输出（不写 stdin）。
    pub fn read(
        &mut self,
        owner: &str,
        id: &str,
        limit_bytes: usize,
    ) -> Result<(String, bool), String> {
        let (since, session_pos) = {
            let session = self
                .sessions
                .iter()
                .position(|s| s.id == id && s.owner == owner && !s.closed)
                .ok_or_else(|| format!("未找到终端会话 {id}"))?;
            (self.sessions[session].cursor, session)
        };
        let (text, cursor, dropped) = self.sessions[session_pos].read_since(since, limit_bytes);
        self.sessions[session_pos].cursor = cursor;
        Ok((text, dropped))
    }

    /// 发送 Ctrl-C（等价于中断前台进程组；Windows ConPTY 与 Unix PTY 均可）。
    pub fn signal_interrupt(&mut self, owner: &str, id: &str) -> Result<(), String> {
        let session = self
            .find_mut(owner, id)
            .ok_or_else(|| format!("未找到终端会话 {id}"))?;
        let mut writer = session.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer
            .write_all(&[3u8])
            .map_err(|e| format!("发送中断失败: {e}"))?;
        writer.flush().map_err(|e| format!("发送中断失败: {e}"))?;
        Ok(())
    }

    /// 关闭会话：杀掉 shell 子进程并释放 PTY，输出缓冲保留给调用方最后读取。
    pub fn close(&mut self, owner: &str, id: &str) -> Result<String, String> {
        let pos = self
            .sessions
            .iter()
            .position(|s| s.id == id && s.owner == owner)
            .ok_or_else(|| format!("未找到终端会话 {id}"))?;
        let session = &mut self.sessions[pos];
        if !session.closed {
            let mut child = session.child.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = child.kill() {
                warn!("关闭 PTY 子进程失败: {e}");
            }
            let _ = child.wait();
            session.closed = true;
        }
        let text = session.read_since(session.cursor, MAX_SCROLLBACK).0;
        info!("PTY 会话已关闭: {id}");
        Ok(text)
    }

    pub fn list(&self, owner: &str) -> Vec<TerminalInfo> {
        self.sessions
            .iter()
            .filter(|s| s.owner == owner && !s.closed)
            .map(|s| TerminalInfo {
                id: s.id.clone(),
                owner: s.owner.clone(),
                name: s.name.clone(),
                cwd: s.cwd.clone(),
                running: true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_session_lifecycle_owner_isolation_and_close() {
        let mut registry = TerminalRegistry::new();
        let cwd = std::env::temp_dir().to_string_lossy().to_string();
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };

        let info = registry
            .open(
                "owner-a",
                Some("dev".to_string()),
                &cwd,
                Some(shell),
                24,
                80,
            )
            .expect("应能打开 PTY 会话");
        assert_eq!(info.owner, "owner-a");
        assert_eq!(registry.list("owner-a").len(), 1);
        assert!(registry.list("owner-b").is_empty(), "owner 必须隔离");

        let (output, _) = registry
            .send("owner-a", &info.id, "echo SINOCODE_PTY_OK\n", 1200)
            .expect("send 应成功");
        assert!(
            output.contains("SINOCODE_PTY_OK"),
            "应读到 shell 输出: {output:?}"
        );

        assert!(
            registry.send("owner-b", &info.id, "echo x\n", 50).is_err(),
            "跨 owner 不能写别人的会话"
        );

        let closed = registry.close("owner-a", &info.id).expect("close 应成功");
        let _ = closed;
        assert!(registry.list("owner-a").is_empty());
        assert!(registry.send("owner-a", &info.id, "x\n", 50).is_err());
    }
}
