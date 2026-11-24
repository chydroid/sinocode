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
// - 不做跨进程/跨会话发现，也不持久化作业表（进程退出即失效）。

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
    if jobs.is_empty() {
        return Ok(ToolExecutionResult::success(
            "job_list",
            "当前没有后台作业。用 run_command 的 run_in_background=true 启动。",
        )
        .with_structured_content(serde_json::json!({ "jobs": [] })));
    }

    let mut text = format!(
        "后台作业 {} 个（id / pid / 状态 / 退出码 / 命令）：\n",
        jobs.len()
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
    text.push_str("\n查看输出用 job_output(id=...)，终止用 job_kill(id=...)。");

    // 只回传元数据：`BackgroundProcessInfo` 自带完整 stdout/stderr，
    // 直接序列化会让一次 job_list 把每个作业的全部输出灌进上下文。
    let summaries: Vec<serde_json::Value> = jobs.iter().map(job_summary).collect();

    Ok(ToolExecutionResult::success("job_list", text)
        .with_structured_content(serde_json::json!({ "jobs": summaries })))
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

    let job = executor.check_background_process(id).await?;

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
}
