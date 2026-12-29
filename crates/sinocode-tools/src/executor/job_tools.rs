// =============================================================================
// SinoCode Tools - 后台作业控制工具（job_list / job_output / job_kill）
// =============================================================================
//
// 背景：`run_command` 早已支持 `run_in_background` / `timeout_to_background`，
// 执行器内部也有 `list_background_processes` / `check_background_process` /
// `kill_background_process`，但模型只能靠回执里的 PID + 日志路径自己
// `read_file` + `taskkill`。本模块把已有能力暴露成三个结构化工具，
// 对齐 DSH 的 `job_list` / `job_output` / `job_kill`。
//
// 边界：
// - 作业表属于 `ToolExecutor` 实例；GUI 每个会话一个 executor，
//   因此不会跨会话杀别人的进程；
// - 同进程子代理若共享父 executor，可以看到/管理父作业（有意为之：
//   委派的工作要能被父代理收尾）；
// - 不做跨进程/跨会话发现；应用入口调用 `enable_job_persistence` 后，
//   作业元数据落盘 `.sinocode/background/jobs.json`，重启后 `job_list`
//   仍列出历史作业（上一进程遗留且未确认终态的标记 missing）、
//   `job_output` 可读历史日志 `bg-<id>.log`；`job_kill` 只作用于活表。

use super::*;
use crate::types::BackgroundProcessInfo;

/// `job_output` 单次返回的默认字节上限（stdout/stderr 各自独立计算）
const DEFAULT_JOB_OUTPUT_BYTES: usize = 64 * 1024;

/// 取出 `id` 参数（u64）
fn job_id(args: &serde_json::Value) -> ToolResult<u64> {
    args.get("id")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "job".to_string(),
            message: "需要整数参数 id（可用 job_list 查看当前作业 id）".to_string(),
        })
}

/// 读取可选的无符号整数参数
fn optional_usize(args: &serde_json::Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|v| v as usize)
}

/// 在 UTF-8 边界上截取字节窗口，返回（片段、是否还有后续、下一次 offset）
fn byte_window(text: &str, offset: usize, max_bytes: usize) -> (String, bool, Option<usize>) {
    let bytes = text.as_bytes();
    if offset >= bytes.len() || max_bytes == 0 {
        return (String::new(), false, None);
    }
    let mut end = (offset + max_bytes).min(bytes.len());
    while end > offset && !text.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset {
        // 窗口小于当前字符宽度（或 offset 落在字符中间）：至少推进到下一个
        // 字符边界，否则 next_offset == offset，调用方按 next_offset 翻页会
        // 原地打转。
        end = (offset + 1).min(bytes.len());
        while end < bytes.len() && !text.is_char_boundary(end) {
            end += 1;
        }
    }
    let has_more = end < bytes.len();
    (
        String::from_utf8_lossy(&bytes[offset..end]).to_string(),
        has_more,
        if has_more { Some(end) } else { None },
    )
}

/// `job_list`：列出当前 executor 下的后台作业
pub(super) async fn execute_job_list(executor: &ToolExecutor) -> ToolResult<ToolExecutionResult> {
    let jobs = executor.list_background_processes().await;
    // 持久化开启时合并历史作业（活表没有的 id 才列出；missing 表示
    // 上一进程遗留且未确认终态，只有历史日志可读，不能 kill）。
    let history: Vec<super::job_snapshot::PersistedJob> = {
        let guard = executor.job_persistence.lock().await;
        match guard.as_ref() {
            Some(persistence) => {
                let live: std::collections::HashSet<u64> = jobs.iter().map(|j| j.id).collect();
                persistence
                    .history()
                    .into_iter()
                    .filter(|job| !live.contains(&job.id))
                    .collect()
            }
            None => Vec::new(),
        }
    };
    if jobs.is_empty() && history.is_empty() {
        return Ok(ToolExecutionResult::success(
            "job_list",
            "当前没有后台作业。用 run_command 的 run_in_background=true 启动。",
        )
        .with_structured_content(serde_json::json!({ "jobs": [] })));
    }

    let mut text = format!(
        "后台作业 {} 个（id / pid / 状态 / 退出码 / 命令）：\n",
        jobs.len() + history.len()
    );
    for job in &jobs {
        let state = if job.running {
            "running".to_string()
        } else {
            format!("exited({:?})", job.exit_code)
        };
        text.push_str(&format!(
            "- #{} pid={} {} {}\n",
            job.id,
            job.pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string()),
            state,
            job.command
        ));
    }
    for job in &history {
        let state = if job.missing {
            "missing(上一进程，仅日志可读)".to_string()
        } else {
            format!("exited({:?})", job.exit_code)
        };
        text.push_str(&format!(
            "- #{} pid={} [历史] {} {}\n",
            job.id,
            job.pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string()),
            state,
            job.command
        ));
    }
    text.push_str("\n查看输出用 job_output(id=...)，终止用 job_kill(id=...)。");

    // 只回传元数据：`BackgroundProcessInfo` 自带完整 stdout/stderr，
    // 直接序列化会让一次 job_list 把每个作业的全部输出灌进上下文。
    let mut summaries: Vec<serde_json::Value> = jobs.iter().map(job_summary).collect();
    summaries.extend(history.iter().map(persisted_job_summary));

    Ok(ToolExecutionResult::success("job_list", text)
        .with_structured_content(serde_json::json!({ "jobs": summaries })))
}

/// 历史作业的元数据摘要（与活表摘要同字段集，另加 missing/history 标记）
fn persisted_job_summary(job: &super::job_snapshot::PersistedJob) -> serde_json::Value {
    serde_json::json!({
        "id": job.id,
        "pid": job.pid,
        "running": false,
        "missing": job.missing,
        "history": true,
        "exit_code": job.exit_code,
        "command": job.command,
        "cwd": job.cwd,
        "started_at": job.started_at,
    })
}

/// 作业的元数据摘要（**刻意不含** stdout/stderr 内容）
fn job_summary(job: &BackgroundProcessInfo) -> serde_json::Value {
    serde_json::json!({
        "id": job.id,
        "pid": job.pid,
        "running": job.running,
        "exit_code": job.exit_code,
        "command": job.command,
        "cwd": job.cwd,
        "elapsed_secs": job.started_at,
        "stdout_bytes": job.stdout.len(),
        "stderr_bytes": job.stderr.len(),
    })
}

/// `job_output`：读取某个后台作业的 stdout/stderr（可分页）
pub(super) async fn execute_job_output(
    args: &serde_json::Value,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let id = job_id(args)?;
    let offset = optional_usize(args, "offset").unwrap_or(0);
    let max_bytes = optional_usize(args, "max_bytes")
        .unwrap_or(DEFAULT_JOB_OUTPUT_BYTES)
        .clamp(1, 1024 * 1024);

    let job = match executor.check_background_process(id).await {
        Ok(job) => job,
        Err(err) => {
            // 活表查不到：回退读持久化的历史作业日志（重启后仍可追溯）
            if let Some(result) = historical_job_output(executor, id, offset, max_bytes).await? {
                return Ok(result);
            }
            return Err(err);
        }
    };

    let (stdout, out_more, next_offset) = byte_window(&job.stdout, offset, max_bytes);
    let (stderr, err_more, stderr_next_offset) = byte_window(&job.stderr, offset, max_bytes);

    let mut text = format!(
        "作业 #{} pid={} 状态={} 退出码={:?} 已运行={}s\n命令: {}\ncwd: {}\n",
        job.id,
        job.pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string()),
        if job.running { "running" } else { "exited" },
        job.exit_code,
        job.started_at,
        job.command,
        job.cwd
    );
    text.push_str(&format!(
        "\n--- stdout（offset {}，共 {} 字节）---\n{}",
        offset,
        job.stdout.len(),
        if stdout.is_empty() { "(空)" } else { &stdout }
    ));
    if out_more {
        text.push_str(&format!(
            "\n[stdout 未读完，下一次用 offset={} 继续]",
            next_offset.unwrap_or(offset)
        ));
    }
    text.push_str(&format!(
        "\n--- stderr（offset {}，共 {} 字节）---\n{}",
        offset,
        job.stderr.len(),
        if stderr.is_empty() { "(空)" } else { &stderr }
    ));
    if err_more {
        text.push_str(&format!(
            "\n[stderr 未读完，下一次用 offset={} 继续]",
            stderr_next_offset.unwrap_or(offset)
        ));
    }

    // 文本里已经带了窗口内的内容；结构化部分只放元数据，
    // 避免同一段输出写两遍（structured_content 会被拼进模型上下文）。
    Ok(
        ToolExecutionResult::success("job_output", text).with_structured_content(
            serde_json::json!({
                "id": job.id,
                "pid": job.pid,
                "running": job.running,
                "exit_code": job.exit_code,
                "command": job.command,
                "cwd": job.cwd,
                "stdout_has_more": out_more,
                "next_offset": next_offset,
                "stderr_has_more": err_more,
                "stderr_next_offset": stderr_next_offset,
                "stdout_total_bytes": job.stdout.len(),
                "stderr_total_bytes": job.stderr.len(),
            }),
        ),
    )
}

/// `job_kill`：终止后台作业（含整个进程树）
pub(super) async fn execute_job_kill(
    args: &serde_json::Value,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let id = job_id(args)?;
    let message = executor.kill_background_process(id).await?;
    Ok(ToolExecutionResult::success("job_kill", message))
}

/// 历史作业输出：从持久化元数据 + `bg-<id>.log` 读取（活表查不到时的回退）。
///
/// 日志是 stdout/stderr 交错落盘的单一文件，无法分离两条流——如实声明，
/// 不伪造分流。返回 None 表示持久化里也没有该作业（调用方回传原始错误）。
async fn historical_job_output(
    executor: &ToolExecutor,
    id: u64,
    offset: usize,
    max_bytes: usize,
) -> ToolResult<Option<ToolExecutionResult>> {
    let guard = executor.job_persistence.lock().await;
    let Some(persistence) = guard.as_ref() else {
        return Ok(None);
    };
    let Some(job) = persistence.get(id) else {
        return Ok(None);
    };
    let state = if job.missing {
        "missing(上一进程遗留，未确认终态)"
    } else {
        "exited"
    };
    let mut text = format!(
        "作业 #{}（历史）pid={} 状态={} 退出码={:?}\n启动时间: {}\n命令: {}\ncwd: {}\n",
        job.id,
        job.pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string()),
        state,
        job.exit_code,
        job.started_at,
        job.command,
        job.cwd
    );
    let (log_text, next_offset, total) = match persistence.read_log_window(id, offset, max_bytes) {
        Some((chunk, total, next)) => (chunk, next, total),
        None => (String::new(), None, 0),
    };
    let has_more = next_offset.is_some();
    text.push_str(&format!(
        "\n--- 历史日志 bg-{}.log（stdout/stderr 交错，offset {}，共 {} 字节）---\n{}",
        id,
        offset,
        total,
        if log_text.is_empty() {
            "(日志不存在或为空)"
        } else {
            &log_text
        }
    ));
    if has_more {
        text.push_str(&format!(
            "\n[日志未读完，下一次用 offset={} 继续]",
            next_offset.unwrap_or(offset)
        ));
    }
    Ok(Some(
        ToolExecutionResult::success("job_output", text).with_structured_content(
            serde_json::json!({
                "id": job.id,
                "pid": job.pid,
                "running": false,
                "missing": job.missing,
                "history": true,
                "exit_code": job.exit_code,
                "command": job.command,
                "cwd": job.cwd,
                "log_total_bytes": total,
                "log_has_more": has_more,
                "next_offset": next_offset,
            }),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executor() -> ToolExecutor {
        ToolExecutor::new(
            std::sync::Arc::new(crate::registry::ToolRegistry::new()),
            ToolContext::default(),
        )
    }

    #[test]
    fn job_id_requires_integer() {
        let err = job_id(&serde_json::json!({})).unwrap_err();
        let text = format!("{}", err);
        assert!(text.contains("id"), "错误信息应提示 id 参数: {text}");
    }

    #[test]
    fn byte_window_respects_utf8_boundaries() {
        let text = "中文abc";
        // 从 0 取 4 字节：4 不是字符边界，应回退到 3（"中"）
        let (chunk, has_more, next) = byte_window(text, 0, 4);
        assert_eq!(chunk, "中");
        assert!(has_more);
        assert_eq!(next, Some(3));
    }

    #[test]
    fn byte_window_reports_end() {
        let (chunk, has_more, next) = byte_window("abc", 0, 10);
        assert_eq!(chunk, "abc");
        assert!(!has_more);
        assert_eq!(next, None);
    }

    #[test]
    fn byte_window_advances_when_max_bytes_is_smaller_than_one_char() {
        let text = "中文abc";
        // max_bytes=1 小于一个汉字宽度：必须完整吐出该字符并前进，
        // 不能返回 next == offset 让分页死循环。
        let (chunk, has_more, next) = byte_window(text, 0, 1);
        assert_eq!(chunk, "中");
        assert!(has_more);
        assert_eq!(next, Some(3));

        // offset 落在字符中间时也不能原地卡住。
        let (chunk, has_more, next) = byte_window(text, 1, 1);
        assert!(!chunk.is_empty());
        assert!(has_more);
        assert_eq!(next, Some(3));
    }

    #[test]
    fn job_summary_reports_sizes_without_leaking_output() {
        let job = BackgroundProcessInfo {
            id: 1,
            pid: Some(42),
            command: "echo hi".to_string(),
            cwd: "/tmp".to_string(),
            started_at: 3,
            running: true,
            exit_code: None,
            stdout: "secret-output\n".to_string(),
            stderr: "secret-err".to_string(),
        };
        let summary = job_summary(&job);
        let serialized = summary.to_string();
        assert!(
            !serialized.contains("secret-output") && !serialized.contains("secret-err"),
            "job_list 摘要不能包含作业输出: {serialized}"
        );
        assert_eq!(summary["stdout_bytes"], job.stdout.len());
        assert_eq!(summary["stderr_bytes"], job.stderr.len());
    }

    #[tokio::test]
    async fn job_list_empty_is_success() {
        let result = execute_job_list(&executor()).await.unwrap();
        assert!(result.success);
        assert!(result.content.unwrap().contains("没有后台作业"));
    }

    /// 端到端：注册 → 激活延迟工具 → executor 分派，证明不是只有单测函数能跑
    #[tokio::test]
    async fn job_list_dispatches_through_registry() {
        let registry = std::sync::Arc::new(crate::registry::ToolRegistry::new());
        registry.register_builtin_tools().unwrap();
        assert!(
            registry.is_deferred("job_list"),
            "job_list 必须在延迟池（避免占每轮输入 token）"
        );
        let activated = registry.take_deferred("job_list");
        assert!(activated.is_some(), "延迟工具应能按名激活");

        let executor = ToolExecutor::new(registry, ToolContext::default());
        let result = executor
            .execute("job_list", &serde_json::json!({}))
            .await
            .expect("job_list 应能经 executor 分派");
        assert!(result.success, "dispatch 失败: {:?}", result.error);
        assert!(result.content.unwrap().contains("后台作业"));
    }

    #[tokio::test]
    async fn job_output_missing_id_is_structured_error() {
        let err = execute_job_output(&serde_json::json!({"id": 999999}), &executor())
            .await
            .unwrap_err();
        let text = format!("{}", err);
        assert!(
            text.contains("999999") || text.contains("后台进程"),
            "错误应说明作业不存在: {text}"
        );
    }

    #[tokio::test]
    async fn job_kill_missing_job_is_error_not_panic() {
        assert!(
            execute_job_kill(&serde_json::json!({"id": 424242}), &executor())
                .await
                .is_err()
        );
    }

    /// 带临时工作目录的 executor（持久化测试不能写真实工作区）
    fn executor_in(dir: &std::path::Path) -> ToolExecutor {
        let context = ToolContext {
            working_dir: dir.to_string_lossy().to_string(),
            ..ToolContext::default()
        };
        ToolExecutor::new(
            std::sync::Arc::new(crate::registry::ToolRegistry::new()),
            context,
        )
    }

    /// 端到端：开启持久化 → 启动并完成作业 → 快照落盘；
    /// 「重启」（新 executor 重新 enable）后 job_list 仍列出历史作业、
    /// job_output 回退读 bg-<id>.log；id 计数器从历史最大 id 续起。
    #[tokio::test]
    async fn job_persistence_survives_restart_and_resumes_ids() {
        let temp = tempfile::tempdir().unwrap();
        let mut first = executor_in(temp.path());
        first.enable_job_persistence();
        let launch = first
            .spawn_background_process("echo persist-probe", temp.path())
            .await
            .expect("启动后台命令应成功");
        let id = launch.id;
        // 轮询到终态：check 路径会把终态回写进快照
        let mut finished = false;
        for _ in 0..100 {
            let info = first.check_background_process(id).await.unwrap();
            if !info.running {
                finished = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(finished, "echo 应在 10s 内结束");
        let snapshot = temp
            .path()
            .join(".sinocode")
            .join("background")
            .join("jobs.json");
        assert!(snapshot.exists(), "作业快照应已落盘");
        drop(first);

        // 模拟重启：全新 executor + enable（活表为空，只有持久化历史）
        let mut second = executor_in(temp.path());
        second.enable_job_persistence();
        let list = execute_job_list(&second).await.unwrap();
        let text = list.content.clone().unwrap();
        assert!(text.contains("[历史]"), "重启后应列出历史作业: {text}");
        assert!(text.contains("persist-probe"), "历史作业应带命令: {text}");
        let structured = list.structured_content.unwrap();
        assert_eq!(structured["jobs"][0]["history"], true);
        assert_eq!(structured["jobs"][0]["exit_code"], 0);

        // job_output 回退读历史日志（活表查不到该 id）
        let output = execute_job_output(&serde_json::json!({"id": id}), &second)
            .await
            .expect("历史作业输出应可读");
        let out_text = output.content.unwrap();
        assert!(out_text.contains("历史"), "应声明是历史日志: {out_text}");
        assert!(
            out_text.contains("persist-probe"),
            "历史日志应含作业输出: {out_text}"
        );

        // id 续起：新作业不得复用旧 id 覆盖旧日志
        let next = second
            .spawn_background_process("echo next-job", temp.path())
            .await
            .unwrap();
        assert!(next.id > id, "新作业 id 应从历史最大 id 之后续起");
    }

    /// 历史日志大于单次 max_bytes 时必须能按 next_offset 继续翻页，
    /// 不能把截断后的片段误判为日志末尾。
    #[tokio::test]
    async fn historical_job_output_paginates_until_end() {
        let temp = tempfile::tempdir().unwrap();
        let working = temp.path().to_string_lossy().to_string();
        let (mut persistence, _) = super::super::job_snapshot::JobPersistence::load(&working);
        persistence.record(super::super::job_snapshot::PersistedJob {
            id: 7,
            pid: None,
            command: "historical-log".to_string(),
            cwd: working.clone(),
            started_at: "2026-12-29T00:00:00+08:00".to_string(),
            finished: true,
            exit_code: Some(0),
            missing: false,
        });
        let log = "0123456789";
        std::fs::write(persistence.log_path(7), log).unwrap();
        drop(persistence);

        let mut executor = executor_in(temp.path());
        executor.enable_job_persistence();

        let mut collected = String::new();
        let mut offset = 0usize;
        let mut pages = 0usize;
        loop {
            pages += 1;
            let result = execute_job_output(
                &serde_json::json!({"id": 7, "offset": offset, "max_bytes": 4}),
                &executor,
            )
            .await
            .unwrap();
            let structured = result.structured_content.unwrap();
            let next = structured["next_offset"].as_u64();
            let has_more = structured["log_has_more"].as_bool().unwrap();
            assert_eq!(has_more, next.is_some());
            let text = result.content.unwrap();
            let start = text.find("---\n").unwrap() + 4;
            let end = text.find("\n[").unwrap_or(text.len());
            collected.push_str(&text[start..end]);
            match next {
                Some(value) => offset = value as usize,
                None => break,
            }
        }
        assert_eq!(collected, log);
        assert_eq!(pages, 3);
    }

    /// 上一进程遗留的运行中作业：重启后标记 missing（不猜活死），
    /// job_kill 不得对历史作业假装成功。
    #[tokio::test]
    async fn orphaned_running_job_is_marked_missing_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let mut first = executor_in(temp.path());
        first.enable_job_persistence();
        let launch = first
            .spawn_background_process("sleep 30", temp.path())
            .await
            .unwrap();
        let id = launch.id;
        drop(first); // kill_on_drop 终止子进程，但快照仍是非终态

        let mut second = executor_in(temp.path());
        second.enable_job_persistence();
        let list = execute_job_list(&second).await.unwrap();
        let text = list.content.clone().unwrap();
        assert!(text.contains("missing"), "遗留作业应标记 missing: {text}");
        let structured = list.structured_content.unwrap();
        assert_eq!(structured["jobs"][0]["missing"], true);
        assert_eq!(structured["jobs"][0]["running"], false);

        // kill 只作用于活表：历史作业必须报错而不是谎报已终止
        assert!(
            execute_job_kill(&serde_json::json!({"id": id}), &second)
                .await
                .is_err(),
            "job_kill 不得对不在活表的历史作业返回成功"
        );
    }

    /// kill 成功终止后终态必须回写快照（否则重启后误标 missing）
    #[tokio::test]
    async fn kill_writes_terminal_state_to_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let mut ex = executor_in(temp.path());
        ex.enable_job_persistence();
        let launch = ex
            .spawn_background_process("sleep 30", temp.path())
            .await
            .unwrap();
        ex.kill_background_process(launch.id)
            .await
            .expect("kill 应成功");
        drop(ex);

        let mut reloaded = executor_in(temp.path());
        reloaded.enable_job_persistence();
        let list = execute_job_list(&reloaded).await.unwrap();
        let structured = list.structured_content.unwrap();
        assert_eq!(
            structured["jobs"][0]["missing"], false,
            "被 kill 的作业已有终态，不应标 missing"
        );
        assert!(list.content.unwrap().contains("exited"));
    }
}
