// =============================================================================
// SinoCode Tools - 工具执行器：后台进程与工具清单
// =============================================================================

use super::*;

impl ToolExecutor {
    /// 启用后台作业元数据的**跨进程持久化**（对标 DSH durable job 表）。
    ///
    /// 开启后作业元数据落盘 `.sinocode/background/jobs.json`：启动/转后台
    /// 登记、终态回写；重启加载时上一进程的非终态作业标记 `missing`，
    /// `job_list` 仍列出、`job_output` 仍可读历史日志（`bg-<id>.log`）。
    /// id 计数器从快照最大 id 续起，避免新作业覆盖旧日志。
    ///
    /// 与 `enable_script_store_persistence` 同口径：落盘是应用层决策，
    /// 由应用入口（CLI / GUI / server / headless）显式调用一次；
    /// 库构造函数与测试不默认开启。同步接口：加载是一次性小文件读，
    /// 且 CLI 的 executor 工厂是同步函数（与 script store 同点位）。
    pub fn enable_job_persistence(&mut self) {
        let (persistence, max_id) =
            super::job_snapshot::JobPersistence::load(&self.context.working_dir);
        if max_id > 0 {
            // 从历史最大 id 之后续起（fetch_add 语义：下一个返回值 > max_id）
            let counter = Arc::new(AtomicU64::new(max_id + 1));
            self.background_process_counter = counter;
        }
        // 只在装配期（executor 尚未 Clone/Arc 共享）调用，Arc 独占可免锁写入；
        // 共享后调用属于装配错误，直接 panic 而非静默丢失持久化。
        let slot = Arc::get_mut(&mut self.job_persistence)
            .expect("enable_job_persistence 必须在 executor 被共享前调用")
            .get_mut();
        *slot = Some(persistence);
    }

    /// 登记作业元数据（best-effort，未开启持久化时为空操作）
    pub(super) async fn record_job_metadata(
        &self,
        id: u64,
        pid: Option<u32>,
        command: &str,
        cwd: &str,
    ) {
        let mut guard = self.job_persistence.lock().await;
        if let Some(persistence) = guard.as_mut() {
            persistence.record(super::job_snapshot::PersistedJob {
                id,
                pid,
                command: command.to_string(),
                cwd: cwd.to_string(),
                started_at: chrono::Local::now().to_rfc3339(),
                finished: false,
                exit_code: None,
                missing: false,
            });
        }
    }

    /// 回写作业终态（best-effort，未开启持久化时为空操作）
    pub(super) async fn record_job_finished(&self, id: u64, exit_code: Option<i32>) {
        let mut guard = self.job_persistence.lock().await;
        if let Some(persistence) = guard.as_mut() {
            persistence.mark_finished(id, exit_code);
        }
    }

    /// 超时转后台执行 run_command
    ///
    /// 启动命令为后台进程，在超时时间内轮询检查是否完成：
    /// - 若在超时前完成，读取输出并返回（与普通 run_command 一致）
    /// - 若超时，不终止进程，返回成功结果告知用户命令已转后台
    ///   （包含后台进程 ID，用户可用 check_command 查询后续输出）
    pub async fn execute_run_command_timeout_to_background(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let started = std::time::Instant::now();
        let command = match get_string_arg(args, "command") {
            Ok(cmd) => cmd,
            Err(_) => {
                return Ok(ToolExecutionResult::failure(
                    "run_command",
                    "缺少必需参数 command",
                ));
            }
        };

        // 检查危险命令（破坏性命令硬拦截，绝不弹窗）
        if let Some(reason) = dangerous_command_reason_for_context(command, &self.context) {
            return Ok(ToolExecutionResult::failure("run_command", reason));
        }

        // 白名单门（与前台路径一致）：未放行则走用户审批，绝不硬失败
        if let Err(reason) = is_command_allowed(&self.context, command) {
            return Err(ToolError::RequiresApproval(reason));
        }

        // 2027-01-02 审计：OS 沙箱启用时 timeout_to_background 路径直接 spawn，
        // 不经过 execute_in_sandbox → 绕过隔离。显式拒绝并给可行动提示。
        if let Some(cfg) = &self.context.os_sandbox_config {
            if cfg.enabled {
                return Ok(ToolExecutionResult::failure(
                    "run_command",
                    "OS 沙箱启用时暂不支持 timeout_to_background（后台进程无法套用沙箱隔离）。\
                     请去掉 timeout_to_background 以前台方式执行，或关闭 os_sandbox 后重试。",
                ));
            }
        }

        let cwd = match get_optional_string_arg(args, "cwd") {
            Some(p) => match resolve_path(p, &self.context) {
                Ok(path) => path,
                Err(e) => return Err(e),
            },
            None => PathBuf::from(&self.context.working_dir),
        };

        // 计算超时（与 execute_run_command 一致的优先级）
        let explicit_timeout_ms = get_optional_u64_arg(args, "timeout_ms");
        // R15-DEEP-024: 同 execute_run_command，拒绝 timeout_ms=0
        if let Some(0) = explicit_timeout_ms {
            return Ok(ToolExecutionResult::failure(
                "run_command",
                "timeout_ms=0 不合法（0 表示立即超时，命令不会执行）。\
                 请省略该参数使用默认超时，或传入大于 0 的毫秒数。"
                    .to_string(),
            ));
        }
        // 与前台路径同一上限：8 小时，超出部分钳制而非报错。
        let explicit_timeout_ms =
            explicit_timeout_ms.map(|ms| ms.min(super::run_command::MAX_RUN_COMMAND_TIMEOUT_MS));
        // 未显式声明 timeout_ms 时同样以 8 小时为默认窗口：
        // 否则 context 的 120s 默认会让 `timeout_to_background` 在 2 分钟就转后台，
        // 与 run_command 的 8 小时执行上限不一致。
        let effective_timeout = match explicit_timeout_ms {
            Some(ms) => std::time::Duration::from_millis(ms),
            None => {
                std::time::Duration::from_millis(super::run_command::MAX_RUN_COMMAND_TIMEOUT_MS)
            }
        };

        // 启动为后台进程
        let bg_id = match self.spawn_background_process(command, &cwd).await {
            Ok(launch) => launch.id,
            Err(e) => {
                return Ok(ToolExecutionResult::failure(
                    "run_command",
                    format!("启动命令失败: {}", e),
                ));
            }
        };

        // 在超时时间内轮询检查进程是否完成
        // 每 200ms 检查一次，避免过于频繁的锁竞争
        let poll_interval = std::time::Duration::from_millis(200);
        let deadline = std::time::Instant::now() + effective_timeout;

        loop {
            // 检查取消信号
            if self.context.cancellation_token.is_cancelled() {
                return Ok(super::run_command::attach_command_contract(
                    ToolExecutionResult::success(
                        "run_command",
                        format!(
                            "命令被用户取消，但后台进程仍在运行 (ID: {})\n\
                             命令仍在后台继续执行。\n命令: {}",
                            bg_id, command
                        ),
                    ),
                    None,
                    started.elapsed().as_millis() as u64,
                    false,
                    self.background_log_path(bg_id).as_deref(),
                    true,
                ));
            }

            // 检查是否超时
            let now = std::time::Instant::now();
            if now >= deadline {
                // 超时：进程仍在后台运行，返回转后台消息
                let partial_output = match self.check_background_process(bg_id).await {
                    Ok(info) => {
                        let mut out = String::new();
                        if !info.stdout.is_empty() {
                            out.push_str("--- 已收集的 stdout ---\n");
                            out.push_str(&truncate_output_smart(&info.stdout, 25000));
                        }
                        if !info.stderr.is_empty() {
                            out.push_str("\n--- 已收集的 stderr ---\n");
                            out.push_str(&truncate_output_smart(&info.stderr, 10000));
                        }
                        out
                    }
                    Err(_) => String::new(),
                };

                // v1.0.439：这句原先写「使用 check_command 工具…或
                // kill_background_command 终止」，而这两个工具已移除 ——
                // 属于引导模型去调不存在工具的断链提示。改为直接给出 PID 与
                // 日志路径，让模型用系统命令 / read_file 完成同样的事。
                let bg_pid = self
                    .check_background_process(bg_id)
                    .await
                    .ok()
                    .and_then(|i| i.pid);
                let bg_log = self.background_log_path(bg_id);
                let howto = match (bg_pid, bg_log) {
                    (Some(pid), Some(log)) => format!(
                        "\nPID: {}\n输出日志: {}\n\
                         查看进度: 首选 job_output(id={})；read_file 读日志为兜底\n\
                         查看存活: tasklist /FI \"PID eq {}\"（Windows）或 ps -p {}（Unix）\n\
                         终止进程: taskkill /PID {} /T（Windows）或 kill -TERM -{}（Unix）",
                        pid,
                        log.display(),
                        bg_id,
                        pid,
                        pid,
                        pid,
                        pid
                    ),
                    (Some(pid), None) => format!(
                        "\nPID: {}\n终止进程: taskkill /PID {} /T（Windows）或 kill -TERM -{}（Unix）",
                        pid, pid, pid
                    ),
                    _ => String::new(),
                };
                let msg = format!(
                    "命令超时（{:?}），已自动转为后台执行\n\
                     后台进程 ID: {}\n\
                     命令: {}\n\
                     目录: {}{}\n\n{}",
                    effective_timeout,
                    bg_id,
                    command,
                    cwd.display(),
                    howto,
                    partial_output
                );
                return Ok(super::run_command::attach_command_contract(
                    ToolExecutionResult::success("run_command", msg),
                    None,
                    started.elapsed().as_millis() as u64,
                    false,
                    self.background_log_path(bg_id).as_deref(),
                    true,
                ));
            }

            // 检查进程是否已完成
            match self.check_background_process(bg_id).await {
                Ok(info) => {
                    if !info.running {
                        // 进程已完成，返回完整输出
                        let mut content = String::new();
                        if let Some(code) = info.exit_code {
                            if code == 0 {
                                content.push_str(&info.stdout);
                                if !info.stderr.is_empty() {
                                    content.push_str(&format!("\n[stderr] {}", info.stderr));
                                }
                            } else {
                                content.push_str(&format!(
                                    "命令退出码: {}\n[stdout] {}\n[stderr] {}",
                                    code,
                                    truncate_output_smart(&info.stdout, 50000),
                                    truncate_output_smart(&info.stderr, 10000)
                                ));
                            }
                        } else {
                            // 未拿到退出码：常见于进程被任务对象/系统强制结束。
                            // 此前只回填 stdout 且标记 success，模型会把「只有一行 banner」
                            // 误当成完整结果继续推进（实测让 qsort_test.py 从未生成）。
                            content.push_str(&info.stdout);
                            if !info.stderr.is_empty() {
                                content.push_str(&format!("\n[stderr] {}", info.stderr));
                            }
                            content.push_str(
                                "\n[警告] 未获取到进程退出码：进程可能已被强制结束，\
                                 以上仅为被终止前捕获的输出，不能视为命令完整执行成功。",
                            );
                        }
                        // 清理已完成后台进程记录
                        // R13-DEEP-008: 不再静默丢弃清理失败，避免注册表残留导致
                        // list_background_processes 返回已死进程。
                        if let Err(e) = self.remove_background_process(bg_id).await {
                            tracing::warn!("清理后台进程注册条目失败: bg_id={}, err={}", bg_id, e);
                        }
                        let truncated = info.exit_code.is_some_and(|c| c != 0)
                            && (info.stdout.len() > 50_000 || info.stderr.len() > 10_000);
                        return Ok(super::run_command::attach_command_contract(
                            ToolExecutionResult::success("run_command", content),
                            info.exit_code,
                            started.elapsed().as_millis() as u64,
                            truncated,
                            self.background_log_path(bg_id).as_deref(),
                            true,
                        ));
                    }
                }
                Err(_) => {
                    // 查询失败（进程可能已被回收），返回转后台消息
                    return Ok(super::run_command::attach_command_contract(
                        ToolExecutionResult::success(
                            "run_command",
                            format!(
                                "命令已转后台执行 (ID: {})\n用 job_list 查看作业，job_output(id={}) 查询状态与输出。\n命令: {}",
                                bg_id, bg_id, command
                            ),
                        ),
                        None,
                        started.elapsed().as_millis() as u64,
                        false,
                        self.background_log_path(bg_id).as_deref(),
                        true,
                    ));
                }
            }

            // 等待下一次轮询或超时
            let remaining = deadline - now;
            let wait = std::cmp::min(poll_interval, remaining);
            tokio::time::sleep(wait).await;
        }
    }

    /// 在后台启动一个命令
    ///
    /// 命令会异步执行，不阻塞当前调用。
    /// 启动后会派生异步任务持续读取 stdout/stderr 管道到共享缓冲区，
    /// 避免管道缓冲区写满导致子进程死锁。
    /// 返回后台进程 ID，可用于后续查询状态。
    pub async fn spawn_background_process(
        &self,
        command: &str,
        cwd: &Path,
    ) -> ToolResult<BackgroundLaunch> {
        // v1.0.439：原先「顺带回收已结束进程」是 list_background_commands 工具的
        // 副作用，工具移除后必须在这里补上，否则后台进程表会一直累积已退出的
        // 条目（持有 Child 句柄与输出缓冲）。每次启动新后台命令时回收一次即可，
        // 后台命令本身低频，开销可忽略。
        let _ = self.list_background_processes().await;

        let mut child_cmd = command_invocation(&self.context, command).to_tokio_command();
        child_cmd
            .current_dir(cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        // Windows 下隐藏控制台窗口（仅 CREATE_NO_WINDOW，勿叠加 DETACHED_PROCESS）
        // 注：command_no_window 已应用正确 flags，此处无需重复设置。

        // R14-DEEP-001: 使用 spawn_with_process_tree 以进程树隔离启动，
        // 确保 drop 时能回收整个进程树（含孙子进程），避免孤儿进程。
        let mut child =
            spawn_with_process_tree(&mut child_cmd).map_err(|e| ToolError::ExecutionFailed {
                tool: "run_command".to_string(),
                message: format!("启动后台命令失败: {}", e),
            })?;

        // v1.0.439：先把 ID / PID / 日志路径定下来，再启动读取任务。
        // 输出同时落盘到 .sinocode/background/bg-<id>.log —— 该目录已被 gitignore，
        // 不会污染工作区；模型用 read_file 即可查看，且不受内存缓冲 1MB 截断
        // 丢开头的影响。
        let pid = child.id();
        let id = self
            .background_process_counter
            .fetch_add(1, Ordering::Relaxed);
        let log_path = self.background_log_path(id);
        let log_file: Option<Arc<Mutex<std::fs::File>>> = log_path.as_ref().and_then(|p| {
            // 2026-10-23 实证：此前用 append 打开同名 bg-<id>.log（计数器每个进程
            // 都从 0 开始，跨运行复用同一文件），新会话读到的是**上一次**运行残留
            // 的失败输出（protoc 缺失），据此误判本次构建环境有问题。现在每次启动
            // 都清空并写入本次命令头，日志只反映本次运行。
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(p)
                .ok()
                .map(|mut f| {
                    use std::io::Write;
                    let _ = writeln!(
                        f,
                        "# bg-{} started_at={} cwd={}",
                        id,
                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                        cwd.display()
                    );
                    let _ = writeln!(f, "# command: {}", command);
                    let _ = f.flush();
                    Arc::new(Mutex::new(f))
                })
        });

        // 取出管道句柄，启动后台读取任务
        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        // 读取任务计数器：进程退出后仍要等读取任务收尾，输出才完整（见 OutputDrain）
        let drain = OutputDrain::default();

        if let Some(stdout) = child.stdout() {
            let buf = stdout_buf.clone();
            let log = log_file.clone();
            drain.reader_started();
            let drain_guard = OutputDrainGuard(drain.clone());
            tokio::spawn(async move {
                let _drain_guard = drain_guard;
                let mut reader = tokio::io::BufReader::new(stdout);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    // 不能按 UTF-8 行读取：GBK/cp936 输出会返回 InvalidData
                    // 并被当作“流结束”，后续输出全部丢失。
                    match reader.read_until(b'\n', &mut raw).await {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            let text = crate::strip_ansi_escapes(&crate::decode_output(&raw));
                            // v1.0.439：同步落盘（忽略失败，落盘只是增强手段）
                            if let Some(lf) = &log {
                                use std::io::Write;
                                let mut f = lf.lock().await;
                                let _ = f.write_all(text.as_bytes());
                                let _ = f.flush();
                            }
                            let mut guard = buf.lock().await;
                            guard.push_str(&text);
                            // 限制缓冲区大小，防止无限增长（最多 1MB）
                            if guard.len() > 1_048_576 {
                                // R5-BUG-010 修复：原实现截断到 1MB，截断后缓冲区
                                // 仍然 >= 1MB（含 "[...输出已截断...]\n" 标记），
                                // 导致下一行 push_str 后立即再次触发截断，
                                // 每行 O(n) 的 drain+insert_str 累积为 O(n²)。
                                // 现截断到 900KB，预留 ~100KB 余量避免每行触发。
                                const TARGET_SIZE: usize = 900_000;
                                let mut truncate_at = guard.len().saturating_sub(TARGET_SIZE);
                                // 确保 truncate_at 在字符边界上，避免 panic
                                while truncate_at < guard.len()
                                    && !guard.is_char_boundary(truncate_at)
                                {
                                    truncate_at += 1;
                                }
                                // v1.0.421：再对齐到**行首**。此前只对齐字符边界，
                                // 缓冲区可能以半行开头——流式输出被后续 read_tool_result
                                // 读回时，模型会看到一行缺头的代码（与 v1.0.420 修的
                                // 静态截断是同一类缺陷，只是发生在流式路径）。
                                if truncate_at < guard.len() {
                                    match guard[truncate_at..].find('\n') {
                                        Some(p) => truncate_at += p + 1,
                                        None => truncate_at = guard.len(),
                                    }
                                }
                                if truncate_at < guard.len() {
                                    let _ = guard.drain(..truncate_at);
                                    guard.insert_str(0, "...[output truncated]...\n");
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr() {
            let buf = stderr_buf.clone();
            let log = log_file.clone();
            drain.reader_started();
            let drain_guard = OutputDrainGuard(drain.clone());
            tokio::spawn(async move {
                let _drain_guard = drain_guard;
                let mut reader = tokio::io::BufReader::new(stderr);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    match reader.read_until(b'\n', &mut raw).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let text = crate::strip_ansi_escapes(&crate::decode_output(&raw));
                            // v1.0.439：同步落盘
                            if let Some(lf) = &log {
                                use std::io::Write;
                                let mut f = lf.lock().await;
                                let _ = f.write_all(text.as_bytes());
                                let _ = f.flush();
                            }
                            let mut guard = buf.lock().await;
                            guard.push_str(&text);
                            if guard.len() > 1_048_576 {
                                // R5-BUG-010 修复：同上，截断到 900KB 预留余量
                                const TARGET_SIZE: usize = 900_000;
                                let mut truncate_at = guard.len().saturating_sub(TARGET_SIZE);
                                while truncate_at < guard.len()
                                    && !guard.is_char_boundary(truncate_at)
                                {
                                    truncate_at += 1;
                                }
                                // v1.0.421：再对齐到行首（同上，避免半行开头）
                                if truncate_at < guard.len() {
                                    match guard[truncate_at..].find('\n') {
                                        Some(p) => truncate_at += p + 1,
                                        None => truncate_at = guard.len(),
                                    }
                                }
                                if truncate_at < guard.len() {
                                    let _ = guard.drain(..truncate_at);
                                    guard.insert_str(0, "...[output truncated]...\n");
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        let handle = BackgroundProcessHandle {
            child,
            pid,
            command: command.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            started_at: Instant::now(),
            stdout: stdout_buf,
            stderr: stderr_buf,
            drain,
            finished: false,
            finished_at: None,
            exit_code: None,
        };

        self.background_processes.lock().await.insert(id, handle);
        // 元数据落盘（对标 DSH durable job 表；未开启持久化时为空操作）
        self.record_job_metadata(id, pid, command, &cwd.to_string_lossy())
            .await;
        Ok(BackgroundLaunch { id, pid, log_path })
    }

    /// 后台命令日志文件路径（v1.0.439）
    ///
    /// 放在 `.sinocode/background/`：该目录已被 .gitignore 忽略，不会污染工作区，
    /// 同时位于项目根之内，使 `read_file` 无需越权即可读取。
    /// 建目录失败时返回 None（退化为仅内存缓冲，不阻断启动）。
    pub(super) fn background_log_path(&self, id: u64) -> Option<PathBuf> {
        let dir = PathBuf::from(&self.context.working_dir)
            .join(".sinocode")
            .join("background");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join(format!("bg-{}.log", id)))
    }

    /// 向后台命令输出缓冲区追加一行，超上限时截断（保留最新输出）。
    ///
    /// 与 `spawn_background_process`/`register_converted_to_background` 的读取任务共用，
    /// 直接采用 R5-BUG-010 的修正版本（截断到 900KB 预留余量，避免每行 O(n²)）。
    pub(super) fn append_bg_line(buf: &mut String, text: &str) {
        buf.push_str(text);
        buf.push('\n');
        if buf.len() > 1_048_576 {
            const TARGET_SIZE: usize = 900_000;
            let mut truncate_at = buf.len().saturating_sub(TARGET_SIZE);
            while truncate_at < buf.len() && !buf.is_char_boundary(truncate_at) {
                truncate_at += 1;
            }
            // v1.0.421：再对齐到行首（同上，避免半行开头）
            if truncate_at < buf.len() {
                match buf[truncate_at..].find('\n') {
                    Some(p) => truncate_at += p + 1,
                    None => truncate_at = buf.len(),
                }
            }
            if truncate_at < buf.len() {
                let _ = buf.drain(..truncate_at);
                buf.insert_str(0, "...[output truncated]...\n");
            }
        }
    }

    /// 把运行中的子进程（原前台流式执行）转为后台进程，继续读取剩余输出。
    ///
    /// 用于"空闲超时自动转后台"：命令静默超过 `command_idle_timeout` 秒但进程仍存活时，
    /// 将运行中的子进程移交进 `background_processes` 表，返回新的后台 ID；
    /// **不终止进程**。移交时保留同一个 `BufReader`（含其已缓冲未消费字节）并继续读取，
    /// 保证不丢字节；agent 层可据返回的 ID 挂接后台看护轮询。
    #[allow(clippy::too_many_arguments)] // 移交现场参数彼此独立（进程/命令/目录/双流读写缓冲），拆结构体无收益
    pub(super) async fn register_converted_to_background(
        &self,
        child: ProcessTreeChild,
        command: String,
        cwd: String,
        stdout_reader: tokio::io::BufReader<tokio::process::ChildStdout>,
        stderr_reader: tokio::io::BufReader<tokio::process::ChildStderr>,
        stdout_content: String,
        stderr_content: String,
    ) -> BackgroundLaunch {
        // v1.0.439：与 spawn_background_process 一致，记录 OS PID 并落盘输出。
        // 超时转后台的路径同样要能用 taskkill / kill 终止、用 read_file 看输出。
        let pid = child.id();
        let id = self
            .background_process_counter
            .fetch_add(1, Ordering::Relaxed);
        let log_path = self.background_log_path(id);
        // 先落盘头部 + 已捕获输出，再把同一个文件句柄交给读任务继续追加。
        // 此前只写一次种子，移交后台后的新输出只进内存缓冲、日志不再增长，
        // 而超时提示却让模型「read_file 读日志（实时追加）」——引导到了空文件。
        // 与 spawn_background_process 一致：truncate 而非 append，防止同名
        // 日志跨运行复用时旧内容被误读为本次输出（2026-10-23 实证）。
        let log_file: Option<Arc<Mutex<std::fs::File>>> = log_path.as_ref().and_then(|lp| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(lp)
                .ok()?;
            let _ = writeln!(
                f,
                "# bg-{} started_at={} cwd={}",
                id,
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                cwd
            );
            let _ = writeln!(f, "# command: {}", command);
            let _ = f.write_all(stdout_content.as_bytes());
            if !stdout_content.is_empty() && !stdout_content.ends_with('\n') {
                let _ = f.write_all(b"\n");
            }
            let _ = f.write_all(stderr_content.as_bytes());
            let _ = f.flush();
            Some(Arc::new(Mutex::new(f)))
        });

        let stdout_buf: OutputBuffer = Arc::new(Mutex::new(stdout_content));
        let stderr_buf: OutputBuffer = Arc::new(Mutex::new(stderr_content));
        // 读取任务计数器：进程退出后仍要等读取任务收尾，输出才完整（见 OutputDrain）
        let drain = OutputDrain::default();

        // 继续把 stdout/stderr 的剩余输出读进已移交的缓冲区（保留 BufReader 已缓冲字节），
        // 同时追加到日志文件，保证 read_file 看到的是持续增长的真实输出。
        {
            let out = stdout_buf.clone();
            let log = log_file.clone();
            drain.reader_started();
            let drain_guard = OutputDrainGuard(drain.clone());
            tokio::spawn(async move {
                let _drain_guard = drain_guard;
                let mut buf = Vec::new();
                let mut reader = stdout_reader;
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line_bytes = if buf.last() == Some(&b'\n') {
                                &buf[..buf.len() - 1]
                            } else {
                                &buf[..]
                            };
                            let text = crate::strip_ansi_escapes(&crate::decode_output(line_bytes));
                            if let Some(lf) = &log {
                                use std::io::Write;
                                let mut f = lf.lock().await;
                                let _ = f.write_all(text.as_bytes());
                                let _ = f.write_all(b"\n");
                                let _ = f.flush();
                            }
                            let mut guard = out.lock().await;
                            Self::append_bg_line(&mut guard, &text);
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        {
            let out = stderr_buf.clone();
            let log = log_file.clone();
            drain.reader_started();
            let drain_guard = OutputDrainGuard(drain.clone());
            tokio::spawn(async move {
                let _drain_guard = drain_guard;
                let mut buf = Vec::new();
                let mut reader = stderr_reader;
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line_bytes = if buf.last() == Some(&b'\n') {
                                &buf[..buf.len() - 1]
                            } else {
                                &buf[..]
                            };
                            let text = crate::strip_ansi_escapes(&crate::decode_output(line_bytes));
                            if let Some(lf) = &log {
                                use std::io::Write;
                                let mut f = lf.lock().await;
                                let _ = f.write_all(text.as_bytes());
                                let _ = f.write_all(b"\n");
                                let _ = f.flush();
                            }
                            let mut guard = out.lock().await;
                            Self::append_bg_line(&mut guard, &text);
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        let handle = BackgroundProcessHandle {
            child,
            pid,
            command: command.clone(),
            cwd: cwd.clone(),
            started_at: Instant::now(),
            stdout: stdout_buf,
            stderr: stderr_buf,
            drain,
            finished: false,
            finished_at: None,
            exit_code: None,
        };
        self.background_processes.lock().await.insert(id, handle);
        // 超时转后台同样登记元数据（与 spawn_background_process 一致）
        self.record_job_metadata(id, pid, &command, &cwd).await;
        BackgroundLaunch { id, pid, log_path }
    }

    /// 查询单个后台进程的状态与输出
    ///
    /// v1.0.437：`processes` 里找不到时的报错**带上诊断信息**。
    ///
    /// 此前只报「后台进程 N 不存在」，模型无从判断成因，只能反复用同一个
    /// 失效 ID 重试（2026-10-06 会话实证：查 flutter build apk 的后台进程
    /// 报「后台进程 55 不存在」，模型无法知道该换 ID 还是重新启动命令）。
    ///
    /// 现在额外返回：当前仍存活的 ID 列表 + 三种可能成因 + 明确处理方式，
    /// 让模型能立刻自我纠正（改用有效 ID，或重新 run_command 并用新 ID）。
    ///
    /// 注意：分两阶段执行以避免死锁 —— 阶段一持 `background_processes` 锁仅做
    /// 同步操作（try_wait、更新状态、构造快照）；阶段二释放锁后再 await
    /// 获取 stdout/stderr 缓冲区内容。
    pub async fn check_background_process(&self, id: u64) -> ToolResult<BackgroundProcessInfo> {
        // 阶段一：持锁做同步操作，收集构造 info 所需的快照字段
        let snapshot: Option<BackgroundProcessSnapshot> = {
            let mut processes = self.background_processes.lock().await;
            // v1.0.437：不再用 ok_or_else 提前 return —— 那会导致拿不到
            // 「当前有哪些 ID 有效」这一诊断信息。改为 None 兜底，释放锁后再组装。
            match processes.get_mut(&id) {
                None => None,
                Some(handle) => {
                    if !handle.finished {
                        match handle.child.try_wait() {
                            Ok(Some(status)) => {
                                handle.finished = true;
                                handle.finished_at = Some(Instant::now());
                                handle.exit_code = status.code();
                            }
                            Ok(None) => {}
                            Err(e) => {
                                handle.finished = true;
                                handle.finished_at = Some(Instant::now());
                                handle.exit_code = None;
                                // 错误信息稍后在释放锁后写入 stderr，避免在此 await
                                let stderr_buf = handle.stderr.clone();
                                tokio::spawn(async move {
                                    let mut s = stderr_buf.lock().await;
                                    s.push_str(&format!("\n[检查状态失败: {}]", e));
                                });
                            }
                        }
                    }

                    Some(BackgroundProcessSnapshot {
                        pid: handle.pid,
                        command: handle.command.clone(),
                        cwd: handle.cwd.clone(),
                        elapsed: handle.started_at.elapsed().as_secs(),
                        running: !handle.finished,
                        exit_code: handle.exit_code,
                        stdout: handle.stdout.clone(),
                        stderr: handle.stderr.clone(),
                        drain: handle.drain.clone(),
                        drain_grace: handle
                            .finished_at
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5)),
                    })
                }
            }
        };

        // 阶段二：已释放 processes 锁，安全 await 获取 buffer 内容
        let snap = match snapshot {
            Some(s) => s,
            None => {
                // 收集诊断信息：当前有哪些 ID 有效
                let live: Vec<u64> = {
                    let processes = self.background_processes.lock().await;
                    let mut ids: Vec<u64> = processes.keys().copied().collect();
                    ids.sort_unstable();
                    ids
                };
                let id_hint = if live.is_empty() {
                    "当前**没有任何**存活的后台进程（可能尚未用 run_command 启动过，\
                     或此前启动的都已结束并被自动清理）。"
                        .to_string()
                } else {
                    format!("当前存活的后台进程 ID: {:?}。", live)
                };
                return Err(ToolError::Internal(format!(
                    "后台进程 {} 不存在。{}\
                     原因可能是：①该 ID 从未通过 run_command 获得；\
                     ②进程已结束且超过 60 秒保留期被自动清理；③ID 填写有误。\
                     处理方式：若要查新进程，请先用 run_command 启动并使用其返回的 ID；\
                     若只是想确认上一个命令是否完成，可改用 run_command 重跑一次。",
                    id, id_hint
                )));
            }
        };
        // 进程刚退出时，读取任务可能还在把管道剩余字节写进缓冲区；
        // 直接读会得到不完整（甚至空）的输出，因此有界等它收尾。
        // 结束已久仍等不到 EOF 的是孙进程长期占用管道（如 `start app.exe`），
        // 再等也等不到，直接返回已收集内容。
        if !snap.running && snap.drain_grace {
            snap.drain
                .wait_drained(std::time::Duration::from_secs(1))
                .await;
        }
        if !snap.running {
            self.record_job_finished(id, snap.exit_code).await;
        }
        let stdout_content = snap.stdout.lock().await.clone();
        let stderr_content = snap.stderr.lock().await.clone();

        Ok(BackgroundProcessInfo {
            id,
            pid: snap.pid,
            command: snap.command,
            cwd: snap.cwd,
            started_at: snap.elapsed,
            running: snap.running,
            exit_code: snap.exit_code,
            stdout: stdout_content,
            stderr: stderr_content,
        })
    }

    /// 列出所有后台进程
    ///
    /// 已完成且超过保留期限（60 秒）的进程会自动清理，避免内存泄漏。
    ///
    /// 注意：分两阶段执行以避免死锁 ——
    /// 阶段一持锁做同步操作（try_wait、更新状态、收集快照、清理过期项）；
    /// 阶段二释放锁后逐个 await 获取 stdout/stderr 内容构造 info。
    pub async fn list_background_processes(&self) -> Vec<BackgroundProcessInfo> {
        // 阶段一：持锁做同步操作，收集快照
        let (snapshots, _removed): (Vec<(u64, BackgroundProcessSnapshot)>, Vec<u64>) = {
            let mut processes = self.background_processes.lock().await;
            let ids: Vec<u64> = processes.keys().cloned().collect();
            let mut to_remove = Vec::new();
            let mut snaps = Vec::new();

            for id in ids {
                if let Some(handle) = processes.get_mut(&id) {
                    if !handle.finished {
                        match handle.child.try_wait() {
                            Ok(Some(status)) => {
                                handle.finished = true;
                                handle.finished_at = Some(Instant::now());
                                handle.exit_code = status.code();
                            }
                            Ok(None) => {}
                            Err(e) => {
                                handle.finished = true;
                                handle.finished_at = Some(Instant::now());
                                handle.exit_code = None;
                                let stderr_buf = handle.stderr.clone();
                                tokio::spawn(async move {
                                    let mut s = stderr_buf.lock().await;
                                    s.push_str(&format!("\n[检查状态失败: {}]", e));
                                });
                            }
                        }
                    }
                    // 保留期按「完成时刻」起算：若按启动时刻，长任务一结束
                    // 就因已运行 >60 秒被立即清理，模型再也查不到终态。
                    let expired = handle
                        .finished_at
                        .map(|t| t.elapsed().as_secs() > 60)
                        .unwrap_or(false);
                    if handle.finished && expired {
                        to_remove.push(id);
                    } else {
                        snaps.push((
                            id,
                            BackgroundProcessSnapshot {
                                pid: handle.pid,
                                command: handle.command.clone(),
                                cwd: handle.cwd.clone(),
                                elapsed: handle.started_at.elapsed().as_secs(),
                                running: !handle.finished,
                                exit_code: handle.exit_code,
                                stdout: handle.stdout.clone(),
                                stderr: handle.stderr.clone(),
                                drain: handle.drain.clone(),
                                drain_grace: handle.finished_at.is_some_and(|t| {
                                    t.elapsed() < std::time::Duration::from_secs(5)
                                }),
                            },
                        ));
                    }
                }
            }

            for id in &to_remove {
                processes.remove(id);
            }

            (snaps, to_remove)
        };

        // 阶段二：已释放 processes 锁，安全 await 获取 buffer 内容
        let mut result = Vec::with_capacity(snapshots.len());
        for (id, snap) in snapshots {
            // 同 check_background_process：进程刚退出时先等读取任务收尾再取输出。
            // 这里只等很短：list 也被「启动新后台命令前回收旧句柄」复用，
            // 不能拖慢启动。
            if !snap.running && snap.drain_grace {
                snap.drain
                    .wait_drained(std::time::Duration::from_millis(200))
                    .await;
            }
            if !snap.running {
                self.record_job_finished(id, snap.exit_code).await;
            }
            let stdout_content = snap.stdout.lock().await.clone();
            let stderr_content = snap.stderr.lock().await.clone();
            result.push(BackgroundProcessInfo {
                id,
                pid: snap.pid,
                command: snap.command,
                cwd: snap.cwd,
                started_at: snap.elapsed,
                running: snap.running,
                exit_code: snap.exit_code,
                stdout: stdout_content,
                stderr: stderr_content,
            });
        }

        result
    }

    /// 终止后台进程
    ///
    /// v1.0.596 修正：先用 `try_wait` 刷新 `finished`（此前只有 `check/list`
    /// 会刷新），否则「已退出但未被轮询过」的作业会被误判为运行中——既杀不掉
    /// 进程、回不了退出码，又因提前 `remove` 让 60s 输出保留期内的
    /// `job_output(id)` 直接失败。已结束的句柄**留在表里**。
    pub async fn kill_background_process(&self, id: u64) -> ToolResult<String> {
        // 阶段一：持锁做同步 try_wait 刷新状态。运行中的作业才移除句柄，
        // 已结束的保留（其输出仍在 60s 保留期内，job_output 要能读到）。
        let (already_finished, exit_code, running_handle) = {
            let mut processes = self.background_processes.lock().await;
            let Some(handle) = processes.get_mut(&id) else {
                let mut ids: Vec<u64> = processes.keys().copied().collect();
                ids.sort_unstable();
                let live = if ids.is_empty() {
                    "当前没有任何后台作业。".to_string()
                } else {
                    format!("当前存活的作业 ID: {:?}。", ids)
                };
                return Err(ToolError::Internal(format!(
                    "后台进程 {} 不存在。{}请先用 job_list 确认 id。",
                    id, live
                )));
            };

            if !handle.finished {
                match handle.child.try_wait() {
                    Ok(Some(status)) => {
                        handle.finished = true;
                        handle.finished_at = Some(Instant::now());
                        handle.exit_code = status.code();
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!("查询后台进程 {} 状态失败: {}", id, e);
                    }
                }
            }

            let finished = handle.finished;
            let code = handle.exit_code;
            if finished {
                (true, code, None)
            } else {
                (
                    false,
                    None,
                    Some(processes.remove(&id).expect("handle just borrowed")),
                )
            }
        };

        if already_finished {
            self.record_job_finished(id, exit_code).await;
            return Ok(format!(
                "进程 {} 已结束（退出码: {:?}），作业记录与输出仍保留，可用 job_output 读取。",
                id, exit_code
            ));
        }

        let mut handle = running_handle.expect("running 分支必然带 handle");
        // 终止进程树（此时已不持全局锁）
        // R14-DEEP-001: 使用 terminate_tree 杀死整个进程树（含孙子进程），
        // 而非仅 kill 直接子进程。
        handle.child.terminate_tree();

        // 等待子进程退出，回收资源（防止僵尸进程）
        // R15-DEEP-034: 错误需记录日志，否则僵尸进程/回收失败无法感知
        // R15-DEEP-035: 添加 5 秒超时，防止进程不响应 terminate_tree 时永久挂起
        match tokio::time::timeout(Duration::from_secs(5), handle.child.wait()).await {
            Ok(Ok(status)) => {
                // 2026-12-13 审计：终止成功后按「已结束」重新插回表，与自然结束
                // 路径一致走 60s 输出保留期；旧实现直接 drop 句柄，kill 前的
                // 输出永久丢失，job_output/check 立刻报「不存在」。
                handle.finished = true;
                handle.finished_at = Some(Instant::now());
                handle.exit_code = status.code();
                self.background_processes.lock().await.insert(id, handle);
                self.record_job_finished(id, status.code()).await;
                Ok(format!("已终止后台进程 {}", id))
            }
            Ok(Err(e)) => {
                // 2026-12-13 审计：回收失败时进程状态未知，不能谎报「已终止」。
                // 句柄插回表里，用户仍可 job_list/job_output 追踪真实状态。
                warn!("等待后台进程 {} 退出失败（可能是已被外部回收）: {}", id, e);
                self.background_processes.lock().await.insert(id, handle);
                Err(ToolError::Internal(format!(
                    "已向后台进程 {} 发送终止信号，但回收失败（{}），无法确认进程是否已退出；\
                     请用 job_output/check_command 复查，必要时重试终止。",
                    id, e
                )))
            }
            Err(_) => {
                // 同上：5 秒内未确认退出，进程可能仍存活，必须如实返回失败。
                self.background_processes.lock().await.insert(id, handle);
                Err(ToolError::Internal(format!(
                    "已向后台进程 {} 发送终止信号，但 5 秒内未确认退出；\
                     进程可能仍在运行，请用 job_output/check_command 复查后再决定是否重试。",
                    id
                )))
            }
        }
    }

    /// 从后台进程表中移除已完成的进程记录（不终止进程）
    ///
    /// 用于 `timeout_to_background` 场景：命令在超时前完成时，清理后台进程记录。
    pub async fn remove_background_process(&self, id: u64) -> ToolResult<()> {
        let mut processes = self.background_processes.lock().await;
        processes.remove(&id);
        Ok(())
    }
}
