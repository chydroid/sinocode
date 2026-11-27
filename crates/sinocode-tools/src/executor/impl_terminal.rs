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
                // 模型侧对称用户侧 `!!@`：include_in_context=false 时输出照常写入
                // 终端 scrollback（terminal_read 可按需取），但工具结果只给极简
                // 回执，避免长输出无谓进入模型上下文。默认 true，行为不变。
                let include_in_context = args
                    .get("include_in_context")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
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
                        let output_bytes = text.len();
                        let mut out = if include_in_context {
                            text
                        } else {
                            format!(
                                "已向终端 {} 写入输入（输出 {} 字节未纳入上下文；如需查看请用 terminal_read）",
                                id, output_bytes
                            )
                        };
                        if truncated && include_in_context {
                            out.push_str("\n[输出缓冲已淘汰部分旧内容]");
                        }
                        Ok(
                            ToolExecutionResult::success(tool_name, out).with_structured_content(
                                serde_json::json!({
                                    "id": id,
                                    "truncated": truncated,
                                    "include_in_context": include_in_context,
                                    "output_bytes": output_bytes,
                                }),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;
    use crate::types::ToolContext;

    fn executor() -> ToolExecutor {
        ToolExecutor::new(
            std::sync::Arc::new(ToolRegistry::new()),
            ToolContext::default(),
        )
    }

    /// 模型侧 `include_in_context=false` 与用户侧 `!!@` 对称：输出留在终端
    /// 缓冲里（terminal_read 可取），但工具结果正文不含该输出。
    #[tokio::test]
    async fn terminal_send_include_in_context_false_keeps_output_out_of_model_result() {
        let exec = executor();
        let opened = exec
            .execute("terminal_open", &serde_json::json!({"name": "ctx-sym"}))
            .await
            .expect("terminal_open 应成功");
        assert!(opened.success, "terminal_open 失败: {:?}", opened.error);
        let info = opened
            .structured_content
            .as_ref()
            .expect("terminal_open 应带结构化信息");
        let id = info["id"].as_str().expect("应有 id").to_string();

        let sent = exec
            .execute(
                "terminal_send",
                &serde_json::json!({
                    "id": id,
                    "input": "echo SINOCODE_CTX_MARKER\n",
                    "wait_ms": 800,
                    "include_in_context": false
                }),
            )
            .await
            .expect("terminal_send 应成功");
        assert!(sent.success, "terminal_send 失败: {:?}", sent.error);
        let content = sent.content.unwrap_or_default();
        assert!(
            !content.contains("SINOCODE_CTX_MARKER"),
            "输出不应进入模型结果: {content}"
        );
        let structured = sent.structured_content.expect("应有结构化回执");
        assert_eq!(structured["include_in_context"], false);
        assert!(structured["output_bytes"].as_u64().unwrap_or(0) > 0);
        // output_bytes>0 证明输出确实被 PTY 采集并留在 scrollback。terminal_send
        // 会推进 cursor，terminal_read 只读增量，故这里不重复断言读取。
    }
}
