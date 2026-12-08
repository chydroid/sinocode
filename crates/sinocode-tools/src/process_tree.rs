// =============================================================================
// SinoCode Tools - 进程树隔离
// =============================================================================
// 为 run_command / run_python / run_javascript 等外部命令执行提供进程树级
// 超时回收能力，避免只杀掉直接子进程而留下孙子进程（如 cmd /C 派生的 powershell）
// 变成孤儿进程持续运行。
//
// 平台实现：
//   - Windows: Job Object + JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
//   - Unix:    setsid() 创建新会话 + kill(-pid, SIGKILL) 杀整个进程组
//              （
//               `setsid()` + `signal_detached_process_group`）
//              仅靠 kill_on_drop 只能杀直接子进程，对 `bash -c "sleep 1000"`
//              的 sleep 孙子进程无法回收。
// =============================================================================

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};
#[cfg(target_os = "windows")]
use tracing::debug;
use tracing::warn;

/// 解析实际要启动的程序路径。
///
/// Windows 上 `npm` / `npx` / `yarn` / `pnpm` 安装的是 `.cmd` 脚本，
/// `CreateProcess` 只会自动补 `.exe`，直接 spawn 会报 "program not found"。
/// 按 PATH 找到同名的 `.cmd` 完整路径；Rust 对 `.cmd` 会自动经 `cmd.exe` 执行。
/// 未命中 shim（或其他平台）时原样返回。
pub fn resolve_program(program: &str) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        const SHIMS: [&str; 4] = ["npm", "npx", "yarn", "pnpm"];
        if SHIMS.contains(&program) {
            if let Some(path) = std::env::var_os("PATH") {
                if let Some(candidate) = std::env::split_paths(&path)
                    .map(|dir| dir.join(format!("{}.cmd", program)))
                    .find(|candidate| candidate.is_file())
                {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(program)
}

/// 持有进程树隔离状态的子进程句柄。
///
/// 该结构体在 Windows 上额外持有 Job Object 句柄；当句柄关闭时，所有仍属于
/// 该 Job 的进程（包括孙子进程）会被系统强制终止。由于需要跨 await 边界传递，
/// 内部裸 HANDLE 被包装为 Send 安全的 `SendHandle`。
///
/// Unix 上通过 `setsid()` 让子进程成为新会话 leader，`terminate_tree` 调用
/// `kill(-pid, SIGKILL)` 杀死整个进程组（含孙子进程）。
pub struct ProcessTreeChild {
    child: Child,
    #[cfg(target_os = "windows")]
    _job: JobObject,
}

impl ProcessTreeChild {
    pub fn stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    pub fn stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.stderr.take()
    }

    pub fn stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.stdin.take()
    }

    pub async fn wait_with_output(self) -> std::io::Result<std::process::Output> {
        self.child.wait_with_output().await
    }

    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    pub fn start_kill(&mut self) -> std::io::Result<()> {
        self.child.start_kill()
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// 终止整个进程树。
    ///
    /// Windows 上先调用 Job Object 终止整树（包括孙子进程），再 start_kill 兜底；
    /// Unix 上调用 `kill(-pid, SIGKILL)` 杀死整个进程组（含孙子进程），
    /// 再 start_kill 兜底（防止 setsid 失败时进程组 kill 不生效）。
    pub fn terminate_tree(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self._job.terminate(1);
        }
        #[cfg(unix)]
        {
            if let Some(pid) = self.child.id() {
                // setsid() 让子进程成为新会话 leader，其 PID == PGID，
                // kill(-pid, SIGKILL) 会杀死整个进程组（含孙子进程）
                //
                // R5-BUG-002 修复：pid 为 u32，`pid as i32` 在 pid > i32::MAX 时
                // 产生负值（符号位扩展），`-(负值)` 取反后变成正值，
                // 被 kill 解释为"发送给 PID = 正值 的单个进程"而非进程组，
                // 可能杀死无关进程。极端情况下 `pid as i32 == i32::MIN` 时
                // 取反是 UB。这里显式校验范围，超限回退到 start_kill。
                if pid <= i32::MAX as u32 {
                    unsafe {
                        // libc::kill 第一个参数为负数表示发送给整个进程组
                        let _ = libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                } else {
                    warn!(
                        "PID {} 超出 i32::MAX，无法发送进程组信号，回退到 start_kill",
                        pid
                    );
                }
            }
        }
        let _ = self.child.start_kill();
    }
}

/// 以进程树隔离方式启动命令。
///
/// Windows 平台上会将子进程加入新创建的 Job Object；即使后续只 kill 直接子进程，
/// 在 `ProcessTreeChild` 被 drop 时关闭 Job 句柄也能回收所有后代进程。
///
/// Unix 平台上通过 `pre_exec(setsid)` 让子进程成为新会话 leader，
/// `terminate_tree` 调用 `kill(-pid, SIGKILL)` 杀死整个进程组。
///
/// 主要用于流式执行场景；非流式执行请使用 `run_command_with_process_tree`，
/// 它在 Windows 上使用 `WaitForSingleObject` 等待，可被超时可靠取消。
pub fn spawn_with_process_tree(cmd: &mut Command) -> std::io::Result<ProcessTreeChild> {
    // 必须先配置管道，否则 stdout/stderr 无法读取
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    // Unix 平台：在 fork 后、exec 前调用 setsid() 创建新会话
    // pre_exec(setsid)
    #[cfg(unix)]
    {
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(target_os = "windows")]
    {
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt;
        // 仅使用 CREATE_NO_WINDOW 隐藏控制台窗口。
        // 切勿叠加 DETACHED_PROCESS：实测它与管道重定向 stdio 组合会让 `cmd /C`
        // 等进程挂起（0 CPU、无子进程、永不退出），导致 run_command 全部超时。
        const NO_CONSOLE_FLAGS: u32 = 0x08000000;
        cmd.creation_flags(NO_CONSOLE_FLAGS);
    }

    let child = cmd.spawn()?;

    #[cfg(target_os = "windows")]
    {
        let job = JobObject::new()?;
        // 即使加入 Job 失败，也继续执行，只是降级为仅回收直接子进程
        if let Err(e) = job.assign_child(&child) {
            warn!("无法将子进程加入 Job Object: {}", e);
        } else {
            debug!("子进程已加入 Job Object (pid={:?})", child.id());
        }
        Ok(ProcessTreeChild { child, _job: job })
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(ProcessTreeChild { child })
    }
}

/// 以进程树隔离方式执行命令并等待完整输出，带可靠超时控制。
///
/// Windows 实现使用 `std::process::Command` 在 `spawn_blocking` 中同步等待，
/// 通过 `WaitForSingleObject` 在超时时立即返回，并借助 Job Object 终止整个
/// 进程树。这绕过了 `tokio::process::wait_with_output` 在 Windows 上无法被
/// `tokio::time::timeout` 及时取消的问题。
pub async fn run_command_with_process_tree(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[impl AsRef<std::ffi::OsStr>],
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    run_command_with_process_tree_raw(program, args, None, cwd, timeout).await
}

/// 同 [`run_command_with_process_tree`]，但允许在 Windows 上追加一段**原样传递**
/// 的命令行尾（不经过 argv 转义）。
///
/// 用于 `cmd.exe /D /S /C "<命令>"`：cmd 不认 `\"`，若把带引号的命令当作普通
/// argv 传入，Rust 的转义会让 cmd 把 `\"ping ...\"` 整段当成程序名。非 Windows
/// 平台忽略该参数（仅 Windows 的 cmd 方言路由会用到）。
pub async fn run_command_with_process_tree_raw(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[impl AsRef<std::ffi::OsStr>],
    raw_tail: Option<&str>,
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    #[cfg(target_os = "windows")]
    {
        run_command_windows(program, args, raw_tail, cwd, timeout).await
    }

    #[cfg(not(target_os = "windows"))]
    {
        debug_assert!(
            raw_tail.is_none(),
            "raw_tail 仅 Windows 支持（cmd 方言路由）"
        );
        run_command_unix(program, args, cwd, timeout).await
    }
}

#[cfg(not(target_os = "windows"))]
async fn run_command_unix(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[impl AsRef<std::ffi::OsStr>],
    cwd: &Path,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd).kill_on_drop(true);

    // 先获取 pid 用于超时后杀整个进程组（wait_with_output 会消费 child，
    // 无法在超时后再调用 child.terminate_tree()）
    let child = spawn_with_process_tree(&mut cmd)?;
    let pid = child.id();

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(result) => result,
        Err(_) => {
            // 超时：杀整个进程组（含孙子进程）
            // setsid 让子进程成为
            // 新会话 leader，kill(-pid, SIGKILL) 杀死整个进程组
            //
            // R5-BUG-002 修复：同 terminate_tree，校验 pid <= i32::MAX 后再转换。
            if let Some(pid) = pid {
                if pid <= i32::MAX as u32 {
                    unsafe {
                        let _ = libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                } else {
                    warn!(
                        "PID {} 超出 i32::MAX，跳过进程组 kill，依赖 kill_on_drop 回收",
                        pid
                    );
                }
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "命令执行超时",
            ))
        }
    }
}

// =============================================================================
// Windows: Job Object 实现 + 带超时的同步等待
// =============================================================================

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use std::io::{Read, Result as IoResult};
    use std::os::windows::process::CommandExt;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    /// Windows HANDLE 的 Send 包装器。
    ///
    /// Windows 句柄是进程级资源，在同一进程内可安全跨线程使用；但 `HANDLE` 内部含
    /// 裸指针导致默认 `!Send`，这里显式声明 `Send` 以便其跨越 await 边界。
    pub struct SendHandle(pub HANDLE);

    unsafe impl Send for SendHandle {}
    // HANDLE 仅用于 TerminateJobObject/CloseHandle，且 Drop 与 terminate 调用有明确的时序关系，
    // 跨线程共享句柄不会导致数据竞争。
    unsafe impl Sync for SendHandle {}

    impl Drop for SendHandle {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    pub struct JobObject(SendHandle);

    impl JobObject {
        pub fn new() -> IoResult<Self> {
            let handle = unsafe { CreateJobObjectW(None, None) }
                .map_err(|e| std::io::Error::other(format!("CreateJobObjectW 失败: {}", e)))?;

            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .map_err(|e| std::io::Error::other(format!("SetInformationJobObject 失败: {}", e)))?;

            Ok(Self(SendHandle(handle)))
        }

        pub fn assign_child(&self, child: &Child) -> IoResult<()> {
            let Some(pid) = child.id() else {
                return Ok(());
            };
            self.assign_pid(pid)
        }

        pub fn assign_pid(&self, pid: u32) -> IoResult<()> {
            let handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
                .map_err(|e| std::io::Error::other(format!("OpenProcess 失败: {}", e)))?;
            let res = unsafe { AssignProcessToJobObject(self.0 .0, handle) };
            let _ = unsafe { CloseHandle(handle) };
            res.map_err(|e| {
                std::io::Error::other(format!("AssignProcessToJobObject 失败: {}", e))
            })?;
            Ok(())
        }

        pub fn terminate(&self, exit_code: u32) {
            let _ = unsafe { TerminateJobObject(self.0 .0, exit_code) };
        }
    }

    /// 单个流在非流式路径里的驻留上限。
    ///
    /// 超限后**继续读取但不再缓存**（必须继续读，否则子进程写满管道又会阻塞，
    /// 正是本函数要修的死锁），并在末尾追加一行说明，让模型知道输出不完整。
    const MAX_SYNC_CAPTURE_BYTES: usize = 32 * 1024 * 1024;

    /// 把子进程的一条管道读空并返回字节（带驻留上限）。
    fn drain_capped<R: Read>(mut src: R) -> Vec<u8> {
        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        let mut chunk = [0u8; 64 * 1024];
        let mut dropped: u64 = 0;
        loop {
            match src.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() + n <= MAX_SYNC_CAPTURE_BYTES {
                        buf.extend_from_slice(&chunk[..n]);
                    } else {
                        let room = MAX_SYNC_CAPTURE_BYTES - buf.len();
                        buf.extend_from_slice(&chunk[..room]);
                        dropped += (n - room) as u64;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                // R17-DEEP-007: 读取错误不静默丢弃（意味着输出不完整）
                Err(e) => {
                    tracing::warn!("[run_cmd_win] 管道读取失败: {}", e);
                    break;
                }
            }
        }
        if dropped > 0 {
            buf.extend_from_slice(
                format!(
                    "\n...[输出超过 {} 字节上限，另有 {} 字节未捕获]...\n",
                    MAX_SYNC_CAPTURE_BYTES, dropped
                )
                .as_bytes(),
            );
        }
        buf
    }

    pub async fn run_command_windows(
        program: impl AsRef<std::ffi::OsStr>,
        args: &[impl AsRef<std::ffi::OsStr>],
        raw_tail: Option<&str>,
        cwd: &Path,
        timeout: Duration,
    ) -> IoResult<std::process::Output> {
        let program = program.as_ref().to_owned();
        let args: Vec<std::ffi::OsString> = args.iter().map(|a| a.as_ref().to_owned()).collect();
        let raw_tail = raw_tail.map(str::to_owned);
        let cwd = cwd.to_path_buf();

        tokio::task::spawn_blocking(move || {
            let t0 = std::time::Instant::now();
            debug!("[run_cmd_win] start");
            let mut cmd = std::process::Command::new(&program);
            cmd.args(&args)
                .current_dir(&cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(raw) = raw_tail {
                cmd.raw_arg(raw);
            }
            // 仅使用 CREATE_NO_WINDOW，勿叠加 DETACHED_PROCESS（会与管道 stdio
            // 组合导致 cmd /C 挂起，见 R19）。
            const NO_CONSOLE_FLAGS: u32 = 0x08000000;
            cmd.creation_flags(NO_CONSOLE_FLAGS);

            // 创建 Job Object
            let job = JobObject::new()?;

            // 启动子进程
            let mut child = cmd.spawn()?;
            let pid = child.id();
            debug!(
                "[run_cmd_win] spawned pid={} elapsed={:?}",
                pid,
                t0.elapsed()
            );

            // 将子进程加入 Job Object
            if let Err(e) = job.assign_pid(pid) {
                warn!("无法将子进程 {} 加入 Job Object: {}", pid, e);
            } else {
                debug!("子进程 {} 已加入 Job Object", pid);
            }

            // 【顺序即修复本身】必须**先起读线程，再等待进程退出**。
            //
            // 此前实现等 `WaitForSingleObject` 返回之后才 `read_to_end`。Windows
            // 匿名管道缓冲只有约 64KB，子进程写满即永久阻塞在 WriteFile，而等待方
            // 正在等它退出 —— 双向死锁：命令到超时被 Job 终止，**已产出的输出全部丢失**。
            // 实测无 output_callback 的路径（headless CLI / sinocode-server）只要命令
            // 输出 >64KB 就必然触发，且表现为「命令执行超时」而非截断，极难归因。
            //
            // 读线程持有了管道句柄（take 走的是所有权，不是借用），因此超时分支
            // 直接返回 Err 也不会与后续 drop 竞争；Job 终止后写端关闭，线程随即 EOF。
            let stdout_reader = child.stdout.take().map(|out| {
                let (tx, rx) = std::sync::mpsc::channel();
                let handle = std::thread::spawn(move || {
                    let _ = tx.send(drain_capped(out));
                });
                (handle, rx)
            });
            let stderr_reader = child.stderr.take().map(|err| {
                let (tx, rx) = std::sync::mpsc::channel();
                let handle = std::thread::spawn(move || {
                    let _ = tx.send(drain_capped(err));
                });
                (handle, rx)
            });
            // 获取用于等待的同步句柄
            let sync_handle = unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                )
            }
            .map_err(|e| {
                std::io::Error::other(format!("OpenProcess(PROCESS_SYNCHRONIZE) 失败: {}", e))
            })?;

            // 等待进程退出或超时
            let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            debug!("[run_cmd_win] waiting timeout_ms={}", timeout_ms);
            let wait_result = unsafe { WaitForSingleObject(sync_handle, timeout_ms) };
            debug!(
                "[run_cmd_win] wait_result={:?} elapsed={:?}",
                wait_result.0,
                t0.elapsed()
            );

            if wait_result == WAIT_TIMEOUT {
                // 超时：终止整个 Job（包括孙子进程）
                warn!("命令超时 ({} ms)，终止 Job Object 进程树", timeout_ms);
                job.terminate(1);
                // 给进程短暂时间退出，避免后续 wait 阻塞过久
                let _ = unsafe { WaitForSingleObject(sync_handle, 3000) };
                let _ = unsafe { CloseHandle(sync_handle) };
                debug!("[run_cmd_win] timeout return elapsed={:?}", t0.elapsed());
                // 读线程随管道关闭自然结束（JoinHandle 被丢弃即分离）
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "命令执行超时",
                ));
            }

            if wait_result != WAIT_OBJECT_0 {
                let _ = unsafe { CloseHandle(sync_handle) };
                return Err(std::io::Error::other(format!(
                    "WaitForSingleObject 返回意外结果: {:?}",
                    wait_result.0
                )));
            }

            let _ = unsafe { CloseHandle(sync_handle) };

            // 进程已退出 → 管道写端通常全部关闭，读线程随即 EOF。
            //
            // 但 Windows 下子进程创建的孙进程会继承管道写端句柄：子进程退出后
            // 管道仍有写端存活，读线程的 `read` 不会返回 0，直接 `join` 会**永久
            // 挂起**（整条 run_command 永不返回）。因此改为带超时的 channel 收集：
            // 超时后终止整个 Job（捞出孙进程 → 写端关闭），再短暂等待一次；
            // 仍拿不到就放弃已收集内容，读线程分离，不阻塞调用方。
            const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
            let drain_with_timeout = |rx: std::sync::mpsc::Receiver<Vec<u8>>, label: &str| match rx
                .recv_timeout(DRAIN_GRACE)
            {
                Ok(v) => v,
                Err(_) => {
                    warn!(
                        "[run_cmd_win] {} 读线程 {:?} 内未结束（孙进程仍持有管道写端），终止 Job",
                        label, DRAIN_GRACE
                    );
                    job.terminate(1);
                    rx.recv_timeout(std::time::Duration::from_millis(1000))
                        .unwrap_or_default()
                }
            };
            let (stdout, stdout_handle) = match stdout_reader {
                Some((handle, rx)) => (drain_with_timeout(rx, "stdout"), Some(handle)),
                None => (Vec::new(), None),
            };
            let (stderr, stderr_handle) = match stderr_reader {
                Some((handle, rx)) => (drain_with_timeout(rx, "stderr"), Some(handle)),
                None => (Vec::new(), None),
            };
            // 读线程已通过 channel 交出结果，join 句柄无需等待（线程可能仍卡在
            // 已终止进程的残留管道上，分离即可，不为此阻塞调用方）。
            drop((stdout_handle, stderr_handle));

            let status = child.wait()?;
            debug!("[run_cmd_win] success elapsed={:?}", t0.elapsed());
            Ok(std::process::Output {
                status,
                stdout,
                stderr,
            })
        })
        .await
        .map_err(|e| std::io::Error::other(format!("spawn_blocking 失败: {}", e)))?
    }

    /// Windows 平台检查 PID 是否存活
    ///
    /// 使用 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` 检查进程是否存在。
    /// 若调用失败（返回 None 或错误），认为进程不存在。
    pub fn is_pid_alive_windows(pid: u32) -> bool {
        // SAFETY: OpenProcess 是线程安全的 Win32 API，PROCESS_QUERY_LIMITED_INFORMATION
        // 是只读查询权限，不会修改进程状态
        match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => {
                // 进程存在，关闭句柄
                let _ = unsafe { CloseHandle(handle) };
                true
            }
            Err(_) => {
                // OpenProcess 失败通常意味着进程不存在（ERROR_INVALID_PARAMETER）
                // 或权限不足（ERROR_ACCESS_DENIED，但进程存在）
                // 对于后者，我们保守返回 false（在 RestartSnapshot 场景下，
                // 即使误判为不存在也只是触发恢复，不会造成数据损坏）
                false
            }
        }
    }
}

#[cfg(target_os = "windows")]
use windows_impl::{run_command_windows, JobObject};

// =============================================================================
// PID 存活检测
// =============================================================================
// 用于 RestartSnapshot 的崩溃恢复判断：
// - 保存上次进程的 PID 到快照
// - 启动时检查该 PID 是否仍存活
//   - 若不存活：上次进程已退出（可能是崩溃）
//   - 若存活：上次进程仍在运行（可能是多实例）
//
// 平台实现：
//   - Unix:    libc::kill(pid, 0) == 0 表示进程存在
//   - Windows: OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION) 成功表示进程存在

/// 检查指定 PID 的进程是否仍然存活。
///
/// 用于崩溃恢复判断。
/// 注意：PID 可能被复用，因此即使返回 true 也不一定是同一个进程。
/// 在 RestartSnapshot 场景下，由于快照通常在短时间内恢复，PID 复用风险较低。
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: libc::kill(pid, 0) 是安全的系统调用，信号 0 不实际发送信号
        unsafe {
            let result = libc::kill(pid as i32, 0);
            if result == 0 {
                return true;
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            // ESRCH: 进程不存在; EPERM: 进程存在但无权限
            errno == libc::EPERM
        }
    }
    #[cfg(target_os = "windows")]
    {
        windows_impl::is_pid_alive_windows(pid)
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        false
    }
}

/// 获取当前进程的 PID。
pub fn current_pid() -> u32 {
    std::process::id()
}
