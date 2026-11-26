// =============================================================================
// SinoCode Tools - 执行器：terminal_* 元工具分派
// =============================================================================
// 需要访问 ToolExecutor 的 PTY 会话表，因此和 list_mcp_servers 一样在 execute()
// 的特殊用例里分派。模型侧 owner 固定 "agent"（executor 本身按会话实例化）；
// TUI 用户直连使用独立 owner，二者互不干扰。
// =============================================================================

use super::*;

const TERMINAL_OWNER: &str = "agent";

impl ToolExecutor {
    pub(super) async fn execute_terminal_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let str_arg = |key: &str| {
            args.get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let id = str_arg("id");

        match tool_name {
            "terminal_open" => {
                let name = str_arg("name");
                let shell = str_arg("shell");
                let rows = args.get("rows").and_then(|v| v.as_u64()).unwrap_or(24) as u16;
                let cols = args.get("cols").and_then(|v| v.as_u64()).unwrap_or(80) as u16;
                let cwd = self.context.working_dir.clone();
                let terminals = Arc::clone(self.terminals());
                let shell_for_open = shell.clone();
                let result = tokio::task::spawn_blocking(move || {
                    terminals.lock().unwrap_or_else(|e| e.into_inner()).open(
                        TERMINAL_OWNER,
                        name,
                        &cwd,
                        shell_for_open.as_deref(),
                        rows,
                        cols,
                    )
                })
                .await
                .map_err(|e| ToolError::Internal(format!("PTY 任务 join 失败: {e}")))?;
                match result {
                    Ok(info) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!(
                            "已打开终端 {}（{}），cwd={}",
                            info.id,
                            shell.unwrap_or_default(),
                            info.cwd
                        ),
                    )
                    .with_structured_content(serde_json::to_value(&info).unwrap_or_default())),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            "terminal_send" => {
                let Some(id) = id else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "terminal_send 需要 id",
                    ));
                };
                let input = args.get("input").and_then(|v| v.as_str()).unwrap_or("");
                if input.is_empty() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "terminal_send 需要非空 input",
                    ));
                }
                let wait_ms = args.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(800);
                let input = input.to_string();
                let terminals = Arc::clone(self.terminals());
                let id_for_pty = id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    terminals.lock().unwrap_or_else(|e| e.into_inner()).send(
                        TERMINAL_OWNER,
                        &id_for_pty,
                        &input,
                        wait_ms,
                    )
                })
                .await
                .map_err(|e| ToolError::Internal(format!("PTY 任务 join 失败: {e}")))?;
                match result {
                    Ok((text, truncated)) => {
                        let mut out = text;
                        if truncated {
                            out.push_str("\n[输出缓冲已淘汰部分旧内容]");
                        }
                        Ok(
                            ToolExecutionResult::success(tool_name, out).with_structured_content(
                                serde_json::json!({ "id": id, "truncated": truncated }),
                            ),
                        )
                    }
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            "terminal_read" => {
                let Some(id) = id else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "terminal_read 需要 id",
                    ));
                };
                let limit = args
                    .get("limit_bytes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8_000) as usize;
                let terminals = Arc::clone(self.terminals());
                let id_for_pty = id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    terminals.lock().unwrap_or_else(|e| e.into_inner()).read(
                        TERMINAL_OWNER,
                        &id_for_pty,
                        limit,
                    )
                })
                .await
                .map_err(|e| ToolError::Internal(format!("PTY 任务 join 失败: {e}")))?;
                match result {
                    Ok((text, truncated)) => Ok(ToolExecutionResult::success(tool_name, text)
                        .with_structured_content(
                            serde_json::json!({ "id": id, "truncated": truncated }),
                        )),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            "terminal_close" => {
                let Some(id) = id else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "terminal_close 需要 id",
                    ));
                };
                let terminals = Arc::clone(self.terminals());
                let id_for_pty = id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    terminals
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .close(TERMINAL_OWNER, &id_for_pty)
                })
                .await
                .map_err(|e| ToolError::Internal(format!("PTY 任务 join 失败: {e}")))?;
                match result {
                    Ok(text) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("已关闭终端 {id}\n{text}"),
                    )),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            "terminal_list" => {
                let terminals = self.terminals().lock().unwrap_or_else(|e| e.into_inner());
                let sessions = terminals.list(TERMINAL_OWNER);
                let mut text = format!("持久终端会话 {} 个：\n", sessions.len());
                for s in &sessions {
                    text.push_str(&format!(
                        "- {} | {} | cwd={}\n",
                        s.id,
                        s.name.as_deref().unwrap_or("-"),
                        s.cwd
                    ));
                }
                Ok(ToolExecutionResult::success(tool_name, text)
                    .with_structured_content(serde_json::json!({ "terminals": sessions })))
            }
            "terminal_signal" => {
                let Some(id) = id else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "terminal_signal 需要 id",
                    ));
                };
                let signal = str_arg("signal").unwrap_or_else(|| "interrupt".to_string());
                if signal != "interrupt" && signal != "ctrl-c" {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!("暂不支持信号 {signal}（仅 interrupt/ctrl-c）"),
                    ));
                }
                let terminals = Arc::clone(self.terminals());
                let id_for_pty = id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    terminals
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .signal_interrupt(TERMINAL_OWNER, &id_for_pty)
                })
                .await
                .map_err(|e| ToolError::Internal(format!("PTY 任务 join 失败: {e}")))?;
                match result {
                    Ok(()) => Ok(ToolExecutionResult::success(
                        tool_name,
                        format!("已向终端 {id} 发送 Ctrl-C"),
                    )),
                    Err(e) => Ok(ToolExecutionResult::failure(tool_name, e)),
                }
            }
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的终端工具: {other}"),
            )),
        }
    }
}
