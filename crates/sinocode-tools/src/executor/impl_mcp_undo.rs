// =============================================================================
// SinoCode Tools - 工具执行器：MCP / 自定义工具与撤销重做
// =============================================================================

use super::*;
use crate::types::ShellKind;

impl ToolExecutor {
    /// 执行 MCP 工具
    ///
    /// 解析 `mcp__{server_name}__{tool_name}` 格式的工具名，
    /// 找到对应的 MCP 客户端并调用工具。
    pub(super) async fn execute_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        // 解析工具名: mcp__server_name__tool_name
        let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
        if parts.len() != 3 {
            return Err(ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!(
                    "无效的 MCP 工具名格式: '{}', 期望格式: mcp__server_name__tool_name",
                    tool_name
                ),
            });
        }
        let server_name = parts[1];
        // 远端工具名以注册表登记的 mcp_remote_name 为唯一权威：注册名经过清洗，
        // 真冲突时还带 hash 后缀，按 `__` 反推会把清洗结果/后缀当成远端工具名。
        let actual_tool_name = self
            .registry
            .get(tool_name)
            .and_then(|t| t.mcp_remote_name.clone())
            .unwrap_or_else(|| parts[2].to_string());

        // v1.0.477（方案 A）：盲调自动展开 —— 模型跳过 search_tools 直接按名
        // 调 MCP 工具时（如上个会话记住的工具名、或从服务器清单推断），
        // 该工具可能还停在按需目录（schema 未加载）。这里把服务器整体展开
        // 并继续执行 —— 与延迟工具「盲调即装载」同款体验，不判不存在。
        let _ = self.registry.expand_mcp_server(server_name);

        // 内置 MCP 已移除，提示用户安装外部 MCP 服务器
        if server_name.starts_with("builtin_") {
            return Ok(ToolExecutionResult {
                success: false,
                tool_name: actual_tool_name.to_string(),
                content: None,
                error: Some(format!(
                    "内置 MCP 服务器 {} 已被移除，请通过 MCP 配置文件自行安装外部替代方案。",
                    server_name
                )),
                error_code: Some("NOT_FOUND".to_string()),
                duration_ms: 0,
                metadata: HashMap::new(),
                details: None,
                structured_content: None,
                terminate: false,
                title: None,
                images: Vec::new(),
                background_id: None,
                async_pending: None,
            });
        }
        let mcp_clients = {
            let guard = self.mcp_clients.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        if let Some(ref clients_arc) = mcp_clients {
            debug!(
                "execute_mcp_tool: 获取 mcp_clients 锁，工具名='{}'，服务器='{}'",
                tool_name, server_name
            );

            // 用户按需 MCP：该服务器由 LazyUserMcpHub 受管但共享列表中尚无存活
            // 连接（应用启动不连接 / 空闲已被自动停用）时，先冷启动再分发。
            // 冷启动失败直接把错误返回给模型（不 latch，下次调用会重试）。
            let lazy_hub = self.lazy_user_mcp_hub();
            if let Some(hub) = lazy_hub {
                if hub.contains(server_name).await {
                    let already_live = {
                        let snapshot: Vec<SharedMcpClient> =
                            clients_arc.lock().await.iter().cloned().collect();
                        snapshot.iter().any(|c| {
                            c.try_lock()
                                // 共享列表中的 client 存原始名（如 "Tavily Search"），
                                // server_name 是 mcp__ 前缀里的规范化名，需规范化后比较。
                                .map(|g| {
                                    crate::types::sanitize_tool_name(g.server_name()) == server_name
                                })
                                .unwrap_or(false)
                        })
                    };
                    if !already_live {
                        let activated = tokio::time::timeout(
                            std::time::Duration::from_secs(40),
                            hub.ensure_active(server_name, &self.registry, clients_arc),
                        )
                        .await;
                        match activated {
                            Ok(Ok(())) => {
                                tracing::info!(
                                    "按需 MCP '{}' 已为工具调用 '{}' 冷启动",
                                    server_name,
                                    tool_name
                                );
                            }
                            Ok(Err(e)) => {
                                return Err(ToolError::ExecutionFailed {
                                    tool: tool_name.to_string(),
                                    message: format!(
                                        "按需 MCP 服务器 '{}' 冷启动失败: {}",
                                        server_name, e
                                    ),
                                });
                            }
                            Err(_) => {
                                return Err(ToolError::ExecutionFailed {
                                    tool: tool_name.to_string(),
                                    message: format!(
                                        "按需 MCP 服务器 '{}' 冷启动超时（40s）",
                                        server_name
                                    ),
                                });
                            }
                        }
                    }
                    // 无论冷启动还是复用：刷新最近使用时间，空闲回收计时重新开始
                    hub.touch(server_name).await;
                }
            }

            // 先 clone 所有 client Arc 副本并释放全局锁，避免持全局锁等待 per-client 锁
            let target_arc = {
                let client_arcs: Vec<SharedMcpClient> = {
                    let clients = clients_arc.lock().await;
                    debug!(
                        "execute_mcp_tool: 已获取锁，当前共 {} 个 MCP 客户端",
                        clients.len()
                    );
                    clients.iter().cloned().collect()
                };
                // 全局锁已释放，在锁外匹配 server_name
                // 快路径：try_lock 优先（常见情况：服务器空闲，立即命中）
                let mut found: Option<SharedMcpClient> = None;
                let mut need_slow_path = false;
                for client_arc in client_arcs.iter() {
                    match client_arc.try_lock() {
                        Ok(guard) => {
                            // client 存原始名（可能含空格），与 mcp__ 前缀里的规范化名比较
                            if crate::types::sanitize_tool_name(guard.server_name()) == server_name
                            {
                                found = Some(client_arc.clone());
                                break;
                            }
                        }
                        Err(_) => {
                            // 锁被占用：目标服务器可能正忙，需走慢路径等待确认
                            need_slow_path = true;
                        }
                    }
                }
                // 慢路径：快路径未命中且有服务器忙碌，逐个 .lock().await 匹配
                // 每个锁加 5 秒超时：目标服务器可能正被其他调用占用，避免无限等待无关忙服务器
                if found.is_none() && need_slow_path {
                    for client_arc in client_arcs.iter() {
                        let lock_ok = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            client_arc.lock(),
                        )
                        .await;
                        let guard = match lock_ok {
                            Ok(g) => g,
                            Err(_) => {
                                warn!(
                                    "execute_mcp_tool: 慢路径匹配 '{}' 时锁获取超时（5秒），跳过该服务器",
                                    server_name
                                );
                                continue;
                            }
                        };
                        if crate::types::sanitize_tool_name(guard.server_name()) == server_name {
                            found = Some(client_arc.clone());
                            break;
                        }
                    }
                }
                found
            };
            // 全局锁已释放

            if let Some(client_arc) = target_arc {
                // MCP 工具调用超时（秒）：优先 tool_timeouts["mcp_timeout_secs"] 或
                // tool_timeouts["mcp"] 或 tool_timeouts[具体工具名] 覆盖，默认 120s。
                // 60s 对慢 MCP 服务器（如 Playwright 导航加载慢页面）偏短，易误杀正常调用；
                // 前端工具卡片对超过 150s 的 running 状态有超时兜底，双层保障不显示永久"运行中"。
                let mcp_timeout_secs = self
                    .context
                    .tool_timeouts
                    .get("mcp_timeout_secs")
                    .or_else(|| self.context.tool_timeouts.get("mcp"))
                    .or_else(|| self.context.tool_timeouts.get(tool_name))
                    .copied()
                    .unwrap_or(120)
                    .max(1);
                debug!(
                    "execute_mcp_tool: 找到匹配服务器 '{}'，调用工具 '{}'（{}秒超时）",
                    server_name, actual_tool_name, mcp_timeout_secs
                );
                // 单独 lock 目标 client 调用 call_tool（不阻塞其他 MCP 操作）
                // 加锁设超时，避免前一个调用持锁(hang)导致本调用无限等待，最终前端永久"运行中"。
                let mut client = match tokio::time::timeout(
                    std::time::Duration::from_secs(mcp_timeout_secs),
                    client_arc.lock(),
                )
                .await
                {
                    Ok(guard) => guard,
                    Err(_elapsed) => {
                        warn!(
                            "execute_mcp_tool: MCP 服务器 '{}' 忙，获取调用锁超时（{}秒），跳过本次调用",
                            server_name, mcp_timeout_secs
                        );
                        return Err(ToolError::ExecutionFailed {
                            tool: tool_name.to_string(),
                            message: format!(
                                "MCP 服务器 '{}' 忙，获取调用锁超时（{}秒）",
                                server_name, mcp_timeout_secs
                            ),
                        });
                    }
                };

                // 健康检查：如果进程已死亡，尝试自动重启（最多 1 次）
                // 避免 MCP 服务器崩溃后调用直接报 ToolNotFound
                // R16-DEEP-042: 添加 10 秒超时，防止 health_check 网络挂起导致锁永久持有
                // （与同文件第 1340 行 spawn 重启路径的超时保持一致）
                if !client.is_alive() {
                    tracing::warn!(
                        "execute_mcp_tool: MCP 服务器 '{}' 进程已死亡，尝试健康检查重启",
                        server_name
                    );
                    let health_ok = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        client.health_check(),
                    )
                    .await;
                    let healthy = match health_ok {
                        Ok(true) => true,
                        Ok(false) => false,
                        Err(_) => {
                            tracing::error!(
                                "execute_mcp_tool: MCP 服务器 '{}' 健康检查超时（10s），放弃重启",
                                server_name
                            );
                            false
                        }
                    };
                    if !healthy {
                        return Err(ToolError::ExecutionFailed {
                            tool: tool_name.to_string(),
                            message: format!(
                                "MCP 服务器 '{}' 已死亡且重启失败，请检查配置或手动 reload",
                                server_name
                            ),
                        });
                    }
                }

                // M6 加固：两分支 select!（超时/完成）
                //
                // 取消不由这里监听：call_tool_with_cancel 内部已监听同一个外部
                // cancellation_token，取消时向 server 发送 notifications/cancelled、
                // 返回 Err(ToolError::Cancelled) 并执行统一清理（pending_requests /
                // router 注册表）。
                //
                // 旧实现把「取消」放在外层 biased select! 的第一位：取消就绪时外层
                // 先返回，整个 call_tool_with_cancel future 被 drop，内部取消分支
                // 根本不会执行——notifications/cancelled 发不出去，pending_requests
                // 与 router 注册表各泄漏一条。取消交给内层统一处理后，通知与清理
                // 才与契约一致。
                //
                // - 超时分支：server 无响应，mark_unhealthy + stop + spawn 重启
                // - 完成分支：正常处理 Ok/Err（含内层返回的 Cancelled）
                //
                // 使用 McpCallOutcome 枚举避免借用冲突：
                // select! 完成后 client 借用才释放，可在 match 中安全访问 client。
                // Done 载荷 Box 化：Timeout 为单元变体，而
                // ToolResult<ToolExecutionResult> 体积大，Box 使枚举整体保持小尺寸
                // （clippy large_enum_variant）。
                let call_start = std::time::Instant::now();
                let mcp_timeout = std::time::Duration::from_secs(mcp_timeout_secs);
                let outcome = race_mcp_call(
                    client.call_tool_with_cancel(
                        &actual_tool_name,
                        args.clone(),
                        Some(&self.context.cancellation_token),
                    ),
                    mcp_timeout,
                )
                .await;
                let call_elapsed = call_start.elapsed();

                match outcome {
                    McpCallOutcome::Timeout => {
                        warn!(
                            "execute_mcp_tool: 工具 '{}' 调用超时（{}秒），服务器 '{}' 无响应，标记不健康并终止进程树",
                            actual_tool_name, mcp_timeout_secs, server_name
                        );
                        // Bug M2 修复：超时后主动标记不健康并调度重启，
                        // 避免后续调用持续失败（health_check 内含指数退避 3 次重连）
                        // 1. 标记不健康，让 watchdog 跳过 is_alive 短路
                        client.mark_unhealthy();
                        // 2. stop 加 5 秒超时，避免 stop 本身无限阻塞
                        // R15-DEEP-033: 错误需记录日志，否则子进程泄漏无法感知
                        match tokio::time::timeout(std::time::Duration::from_secs(5), client.stop())
                            .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                warn!(
                                    "MCP 服务器 '{}' stop 失败（子进程可能泄漏）: {}",
                                    server_name, e
                                );
                            }
                            Err(_elapsed) => {
                                warn!(
                                    "MCP 服务器 '{}' stop 超时（5秒），子进程可能泄漏，需手动清理",
                                    server_name
                                );
                            }
                        }
                        // 3. 释放锁：drop(client) 后才能在 spawn 中再次获取
                        drop(client);
                        // 4. 立即异步尝试重启（不阻塞当前调用返回错误）
                        //    health_check 内含指数退避 3 次重试，失败时仅记录错误日志
                        let client_arc_clone = client_arc.clone();
                        let server_name_clone = server_name.to_string();
                        tokio::spawn(async move {
                            // R15-DEEP-038: 添加 10 秒超时，避免 health_check 因网络问题
                            // 挂起导致锁被永久持有，阻塞该 MCP 客户端的所有后续调用。
                            // 对比 agent/ 的同类逻辑已使用 10s timeout。
                            let health_ok =
                                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                                    let mut guard = client_arc_clone.lock().await;
                                    guard.health_check().await
                                })
                                .await;
                            match health_ok {
                                Ok(true) => tracing::info!(
                                    "MCP 服务器 '{}' 超时后自动重启成功",
                                    server_name_clone
                                ),
                                Ok(false) => tracing::error!(
                                    "MCP 服务器 '{}' 超时后自动重启失败，需手动 reload",
                                    server_name_clone
                                ),
                                Err(_elapsed) => tracing::error!(
                                    "MCP 服务器 '{}' 超时后自动重启超时（10秒），可能死锁，需手动 reload",
                                    server_name_clone
                                ),
                            }
                        });
                        return Err(ToolError::ExecutionFailed {
                            tool: tool_name.to_string(),
                            message: format!(
                                "MCP 工具调用超时 ({}秒) (服务器: '{}', 工具: '{}')，服务器已调度重启",
                                mcp_timeout_secs, server_name, actual_tool_name
                            ),
                        });
                    }
                    McpCallOutcome::Done(call_result) => match *call_result {
                        Ok(result) => {
                            debug!(
                                "execute_mcp_tool: 工具 '{}' 调用成功，耗时 {:?}",
                                actual_tool_name, call_elapsed
                            );
                            return Ok(result);
                        }
                        Err(ToolError::Cancelled) => {
                            warn!(
                                "execute_mcp_tool: 工具 '{}' 调用被用户取消（服务器 '{}'，耗时 {:?}）",
                                actual_tool_name, server_name, call_elapsed
                            );
                            // 不调用 mark_unhealthy（取消是用户行为，不是 server 错误）；
                            // notifications/cancelled 与 pending_requests/router 清理
                            // 由 call_tool_with_cancel 内部完成。
                            return Err(ToolError::ExecutionFailed {
                                tool: tool_name.to_string(),
                                message: format!(
                                    "MCP 工具调用被用户取消 (服务器: '{}', 工具: '{}')",
                                    server_name, actual_tool_name
                                ),
                            });
                        }
                        Err(e) => {
                            warn!(
                                "execute_mcp_tool: 工具 '{}' 调用失败（耗时 {:?}），错误: {}",
                                actual_tool_name, call_elapsed, e
                            );
                            return Err(ToolError::ExecutionFailed {
                                tool: tool_name.to_string(),
                                message: format!(
                                    "MCP 工具调用失败 (服务器: '{}', 工具: '{}'): {}",
                                    server_name, actual_tool_name, e
                                ),
                            });
                        }
                    },
                }
            } else {
                warn!(
                    "execute_mcp_tool: 未找到匹配的 MCP 服务器 '{}'",
                    server_name
                );
            }
        } else {
            warn!("execute_mcp_tool: mcp_clients 未初始化，无法执行 MCP 工具");
        }

        Err(ToolError::ToolNotFound(format!(
            "MCP 工具 '{}' 未找到（服务器: '{}'）",
            actual_tool_name, server_name
        )))
    }

    /// 执行自定义工具
    ///
    /// 根据工具定义中的 `custom_command` 和 `custom_args` 执行外部命令。
    /// 参数模板中的 `{{param}}` 占位符会从工具调用参数中替换。
    pub(super) async fn execute_custom_tool(
        tool_name: &str,
        args: &serde_json::Value,
        tool_def: &Tool,
        context: &ToolContext,
    ) -> ToolResult<ToolExecutionResult> {
        let command =
            tool_def
                .custom_command
                .as_ref()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: tool_name.to_string(),
                    message: format!("自定义工具 '{}' 未配置 command", tool_name),
                })?;

        // 构建命令参数，替换 {{param}} 占位符
        let arg_templates = tool_def.custom_args.clone().unwrap_or_default();
        let mut final_args: Vec<String> = Vec::with_capacity(arg_templates.len());

        for template in &arg_templates {
            let mut rendered = template.clone();
            // 替换所有 {{key}} 占位符为对应的参数值
            if let Some(obj) = args.as_object() {
                for (key, value) in obj {
                    let placeholder = format!("{{{{{}}}}}", key);
                    let replacement = match value {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Number(n) => n.to_string(),
                        serde_json::Value::Bool(b) => b.to_string(),
                        serde_json::Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    rendered = rendered.replace(&placeholder, &replacement);
                }
            }
            final_args.push(rendered);
        }

        // 安全检查：命令不能为空
        if command.is_empty() {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                format!("自定义工具 '{}' 的 command 为空", tool_name),
            ));
        }

        // 检查危险命令黑名单
        let full_command = if final_args.is_empty() {
            command.clone()
        } else {
            format!("{} {}", command, final_args.join(" "))
        };
        if let Some(reason) = dangerous_command_reason_for_context(&full_command, context) {
            return Ok(ToolExecutionResult::failure(tool_name, reason));
        }

        let cwd = PathBuf::from(&context.working_dir);

        tracing::info!("执行自定义工具: {}", tool_name);
        tracing::debug!("自定义工具命令: {} {}", command, final_args.join(" "));

        // 执行命令
        let mut cmd = command_no_window(command);
        cmd.args(&final_args)
            .current_dir(&cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let timeout_duration = Duration::from_secs(tool_def.default_timeout_secs);

        // M6 加固：select! 三分支（取消/超时/完成）
        //
        // 此前仅 `tokio::time::timeout(timeout, cmd.output())` 处理超时，
        // 无法响应 ToolContext.cancellation_token 取消信号。
        // 改造为三分支 select!：取消优先（biased），用户取消时立即返回 failure
        enum CustomToolOutcome {
            Cancelled,
            Timeout,
            Done(std::io::Result<std::process::Output>),
        }

        let outcome = tokio::select! {
            biased;
            _ = context.cancellation_token.cancelled() => CustomToolOutcome::Cancelled,
            _ = tokio::time::sleep(timeout_duration) => CustomToolOutcome::Timeout,
            r = cmd.output() => CustomToolOutcome::Done(r),
        };

        let output = match outcome {
            CustomToolOutcome::Cancelled => {
                return Ok(ToolExecutionResult::failure(
                    tool_name,
                    format!("自定义工具 '{}' 被用户取消", tool_name),
                ));
            }
            CustomToolOutcome::Timeout => {
                return Err(ToolError::TimeoutError(format!(
                    "自定义工具 '{}' 执行超时 ({}秒)",
                    tool_name, tool_def.default_timeout_secs
                )));
            }
            CustomToolOutcome::Done(r) => r.map_err(|e| ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!("执行自定义工具命令失败: {}", e),
            })?,
        };

        // #3 使用 Pi 式双维度截断（行数 2000 + 字节 50KB）
        // 先尝试诊断行提取，不够再回退到 v2 smart truncate
        let decoded_stdout = crate::strip_ansi_escapes(&crate::decode_output(&output.stdout));
        let diagnostic = extract_diagnostic_lines(&decoded_stdout, TRUNCATE_DEFAULT_MAX_BYTES);
        let stdout = if diagnostic.len() > TRUNCATE_DEFAULT_MAX_BYTES {
            truncate_output_smart_v2(
                &diagnostic,
                TRUNCATE_DEFAULT_MAX_LINES,
                TRUNCATE_DEFAULT_MAX_BYTES,
            )
            .content
        } else {
            diagnostic
        };
        let stderr = truncate_output_smart(
            &crate::strip_ansi_escapes(&crate::decode_output(&output.stderr)),
            10000,
        );
        let exit_code = output.status.code().unwrap_or(-1);

        let result_content = if output.status.success() {
            if stderr.is_empty() {
                stdout
            } else {
                format!("{}\n[stderr] {}", stdout, stderr)
            }
        } else {
            format!(
                "命令退出码: {}\n[stdout] {}\n[stderr] {}",
                exit_code, stdout, stderr
            )
        };

        // v1.0.225：Windows 语法误用提示——命令体系混用会报"不是内部或外部命令"。
        // 实测该类错误让模型反复尝试不同 shell 变体、徒增多轮迭代与失败重试。
        // v1.0.227：失败纠错提示按实际 OS 动态生成（不再写死 Windows）。
        // Windows 默认 shell 已是 Git Bash（设置可切 PowerShell），故提示按当前
        // ToolContext 的 shell 生成，避免默认 bash 下还引导用 PowerShell 语法。
        let os_is_windows = std::env::consts::OS == "windows";
        let result_content = if !output.status.success()
            && (os_is_windows
                || stderr.contains("不是内部或外部命令")
                || stderr.contains("not recognized as an internal || external command"))
        {
            if os_is_windows {
                let hint = if context.shell_kind() == ShellKind::PowerShell {
                    "[环境纠错] 当前为 Windows + PowerShell 环境：上述报错通常来自使用了 bash/Unix 语法（ls/mv/cp/rm/cat）。\
                     请改用 PowerShell（Get-ChildItem / Move-Item / Copy-Item / Remove-Item / Set-Content），\
                     文件内容修改用 edit_file 专用工具；删除/移动/复制文件目录直接用上述 PowerShell 命令。"
                } else {
                    "[环境纠错] 当前为 Windows + Git Bash 环境：上述报错通常来自使用了 PowerShell 专有语法（Get-ChildItem / Set-Content / $null 等）。\
                     请改用 POSIX 语法（ls / mv / cp / rm / grep / find），\
                     文件内容修改用 edit_file 专用工具；删除/移动/复制文件目录直接用上述 POSIX 命令。"
                };
                format!("{}\n{}", result_content, hint)
            } else {
                format!(
                    "{}\n[环境纠错] 当前为 POSIX/Linux/macOS 环境：上述报错通常来自 shell 语法混用。\
                     请改用标准 POSIX 命令（ls / mv / cp / rm / grep / find），\
                     文件内容修改用 edit_file 专用工具；删除/移动/复制文件目录直接用上述 POSIX 命令。",
                    result_content
                )
            }
        } else {
            result_content
        };

        Ok(ToolExecutionResult::success(tool_name, result_content))
    }

    // =========================================================================
    // 细粒度撤销/重做
    // =========================================================================

    /// 写操作执行前捕获「操作前字节快照」（**不入栈**）
    ///
    /// 返回的条目由调用方在写操作**成功后**交给 [`commit_undo_action`] 入栈：
    /// 旧实现在执行前就压栈并清空 redo 栈，写操作失败会留下「什么都没发生」
    /// 的幻影条目，还会毁掉合法的 redo 历史（2026-12-15 审计 r3）。
    ///
    /// 路径口径与 `execute_edit_file` 一致（`path` > `file_path` > `file`）：旧
    /// 实现只读 `file_path`，按 schema 声明以 `path` 调用时写入成功却没有撤销
    /// 条目。读取操作前内容失败（非 NotFound）时放弃捕获——绝不能把读失败
    /// 当成「文件不存在」，否则撤销会走删除分支删掉既有文件（2026-11-21 同型）。
    pub(super) async fn prepare_undo_action(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<UndoAction> {
        // v1.0.405 专项清理：delete_file/create_directory/move_file/copy_file 的捕获臂
        // 随对应工具下线移除——这些工具名在 execute() 入口已被
        // resolve_tool_name 改写到 run_command（不可逆，不入撤销栈）。
        if tool_name != "edit_file" {
            return None;
        }
        let file_path = get_optional_path_arg(args)?;
        match self.read_file_for_undo(file_path).await {
            Ok(before) => Some(UndoAction::FileSnapshot {
                file_path: file_path.to_string(),
                before,
                after: None,
            }),
            Err(e) => {
                tracing::warn!(
                    "撤销: 读取操作前快照 '{}' 失败，本次写操作不记录撤销条目: {}",
                    file_path,
                    e
                );
                None
            }
        }
    }

    /// 写操作成功后提交撤销条目：补齐操作后字节快照、入栈并清空 redo 历史
    pub(super) async fn commit_undo_action(&self, action: UndoAction) {
        let UndoAction::FileSnapshot {
            file_path, before, ..
        } = action;
        let after = match self.read_file_for_undo(&file_path).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(
                    "撤销: 读取操作后快照 '{}' 失败，该条目只能撤销不能重做: {}",
                    file_path,
                    e
                );
                None
            }
        };
        let action = UndoAction::FileSnapshot {
            file_path,
            before,
            after,
        };
        // R12-DEEP-011: 修复嵌套锁。原实现在持有 undo_stack 锁的同时获取
        // redo_stack 锁，若其他代码以相反顺序获取这两把锁会导致死锁。
        // 修复：先完成 undo_stack 操作并释放锁，再获取 redo_stack 锁。
        {
            let mut stack = self.undo_stack.lock().await;
            stack.push(action);
            // M1 修复：undo_stack 大小限制，避免长期运行内存无限增长
            // 超过上限时淘汰最旧的操作（FIFO 淘汰）
            const MAX_UNDO_STACK_SIZE: usize = 100;
            while stack.len() > MAX_UNDO_STACK_SIZE {
                stack.remove(0);
            }
        }
        // undo_stack 锁已释放
        // C1: 新写操作成功时清空 redo 栈（标准 undo/redo 行为：新操作后 redo 历史失效）
        self.redo_stack.lock().await.clear();
    }

    /// 读取文件字节快照用于撤销/重做（通过 resolve_path 解析路径）
    ///
    /// R11-F8: 改为 async 避免在 async 上下文中阻塞 tokio runtime。
    /// `Ok(None)` 只表示文件不存在（NotFound）；其它读取失败返回 `Err`——
    /// 调用方绝不能把非 NotFound 失败当成「文件不存在」。
    pub(super) async fn read_file_for_undo(&self, file_path: &str) -> ToolResult<Option<Vec<u8>>> {
        let full_path = resolve_path(file_path, &self.context)?;
        // 读**字节**而不是 `read_to_string`：GBK 等非 UTF-8 文件解码会失败，
        // 旧实现把这种失败与 NotFound 同等对待（都返回 None），于是撤销时
        // 走「删除新创建的文件」分支，把用户既有文件删掉（2026-11-21 实测）。
        // 字节快照同时天然保住 BOM 与原编码。
        match tokio::fs::read(&full_path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ToolError::Internal(format!(
                "读取文件 '{}' 失败: {}",
                full_path.display(),
                e
            ))),
        }
    }

    /// 撤销最近一次写操作
    ///
    /// 从撤销栈弹出最近的操作并执行反向操作。
    /// C1: 弹出的操作同时压入重做栈，支持 /redo 重新应用。
    /// 返回撤销操作的描述信息。
    pub async fn undo_last(&self) -> ToolResult<String> {
        let action = {
            let mut stack = self.undo_stack.lock().await;
            stack.pop()
        };

        match action {
            None => Err(ToolError::Internal(
                "撤销栈为空，没有可撤销的操作".to_string(),
            )),
            Some(action) => {
                // C1: 执行撤销前先克隆一份压入 redo 栈
                let redo_action = action.clone();
                let result = self.execute_undo_action(action).await;
                if result.is_ok() {
                    let mut redo = self.redo_stack.lock().await;
                    redo.push(redo_action);
                    // M1 修复：redo_stack 大小限制
                    const MAX_REDO_STACK_SIZE: usize = 100;
                    while redo.len() > MAX_REDO_STACK_SIZE {
                        redo.remove(0);
                    }
                }
                result
            }
        }
    }

    /// C1: 重做最近一次被撤销的写操作
    ///
    /// 从重做栈弹出最近的操作并重新应用（执行正向操作）。
    /// 重做成功后将其逆操作压回撤销栈，支持再次 /undo。
    /// 返回重做操作的描述信息。
    pub async fn redo_last(&self) -> ToolResult<String> {
        let action = {
            let mut stack = self.redo_stack.lock().await;
            stack.pop()
        };

        match action {
            None => Err(ToolError::Internal(
                "重做栈为空，没有可重做的操作".to_string(),
            )),
            Some(action) => {
                // C1: 执行重做（正向操作），成功后压回 undo 栈
                let undo_action = action.clone();
                let result = self.execute_redo_action(action).await;
                if result.is_ok() {
                    let mut undo = self.undo_stack.lock().await;
                    undo.push(undo_action);
                    // M1 修复：undo_stack 大小限制
                    const MAX_UNDO_STACK_SIZE: usize = 100;
                    while undo.len() > MAX_UNDO_STACK_SIZE {
                        undo.remove(0);
                    }
                }
                result
            }
        }
    }

    /// 执行撤销操作：按字节快照恢复操作前内容
    pub(super) async fn execute_undo_action(&self, action: UndoAction) -> ToolResult<String> {
        let UndoAction::FileSnapshot {
            file_path, before, ..
        } = action;
        let full_path = resolve_path(&file_path, &self.context)?;
        match before {
            Some(bytes) => {
                // 原样写回字节快照：编码/BOM/EOL 全部保真，不做任何转换。
                crate::atomic_write_file(&full_path, &bytes)
                    .await
                    .map_err(|e| ToolError::Internal(format!("恢复文件失败: {}", e)))?;
                Ok(format!("已撤销 edit_file: {} (恢复原始内容)", file_path))
            }
            None => {
                // 操作前文件不存在 → 本次是新建，撤销 = 删除。
                match tokio::fs::remove_file(&full_path).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(ToolError::Internal(format!("删除文件失败: {}", e))),
                }
                Ok(format!(
                    "已撤销 edit_file: {} (删除新创建的文件)",
                    file_path
                ))
            }
        }
    }

    /// 执行重做操作：按字节快照重新写入操作后内容
    pub(super) async fn execute_redo_action(&self, action: UndoAction) -> ToolResult<String> {
        let UndoAction::FileSnapshot {
            file_path, after, ..
        } = action;
        let Some(bytes) = after else {
            return Err(ToolError::Internal(
                "无法重做 edit_file: 未记录操作后内容快照（写入成功后读取失败），请重新执行原始操作"
                    .to_string(),
            ));
        };
        let full_path = resolve_path(&file_path, &self.context)?;
        crate::atomic_write_file(&full_path, &bytes)
            .await
            .map_err(|e| ToolError::Internal(format!("重做写入失败: {}", e)))?;
        Ok(format!("已重做 edit_file: {} (重新应用编辑)", file_path))
    }

    /// 获取撤销栈大小
    pub async fn undo_stack_size(&self) -> usize {
        self.undo_stack.lock().await.len()
    }

    /// C1: 获取重做栈大小
    pub async fn redo_stack_size(&self) -> usize {
        self.redo_stack.lock().await.len()
    }

    /// 清空撤销栈
    pub async fn clear_undo_stack(&self) {
        self.undo_stack.lock().await.clear();
        // C1: 清空 undo 时也清空 redo（redo 依赖 undo 的历史）
        self.redo_stack.lock().await.clear();
    }

    /// 执行 list_available_tools 工具：列出所有可用的工具及其描述
    ///
    /// 需要访问 ToolRegistry 来列出工具，因此作为 execute() 的特殊用例处理。
    /// 支持 category 参数按类别筛选，include_mcp 参数控制是否包含 MCP 工具。
    pub(super) async fn execute_list_available_tools(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let category_filter = get_optional_string_arg(args, "category");
        let include_mcp = get_optional_bool_arg(args, "include_mcp").unwrap_or(true);

        let all_tools = self.registry.all();

        // 按条件筛选
        let filtered: Vec<&Tool> = all_tools
            .iter()
            .filter(|t| {
                // 按类别筛选
                if let Some(cat) = category_filter {
                    if !category_matches(&t.category, cat) {
                        return false;
                    }
                }
                // 按 include_mcp 筛选
                include_mcp || t.category != ToolCategory::Mcp
            })
            .collect();

        // 构建可读输出
        let mut output = if let Some(cat) = category_filter {
            format!("工具列表 - 类别: {} (共 {} 个)\n\n", cat, filtered.len())
        } else {
            format!("可用工具列表 (共 {} 个)\n\n", filtered.len())
        };

        if filtered.is_empty() {
            output.push_str("（没有匹配的工具）");
        } else {
            for tool in &filtered {
                output.push_str(&format!(
                    "• {} [{}|{:?}]\n",
                    tool.name,
                    category_to_string(&tool.category),
                    tool.risk_level
                ));
                output.push_str(&format!("  描述: {}\n", tool.description));
                // 参数摘要
                let params_summary = format_parameters_summary(&tool.parameters);
                output.push_str(&format!("  参数: {}\n", params_summary));
                output.push('\n');
            }
        }

        Ok(ToolExecutionResult::success("list_available_tools", output))
    }

    /// 执行 list_mcp_servers 工具：列出已连接的 MCP 服务器及其工具
    ///
    /// 需要访问 self.mcp_clients，因此作为 execute() 的特殊用例处理。
    /// 从 mcp_clients 获取服务器列表，从注册表查找各服务器已注册的工具。
    pub(super) async fn execute_list_mcp_servers(&self) -> ToolResult<ToolExecutionResult> {
        // clone Arc 后立即释放 RwLockReadGuard，避免 guard 跨 await 持有（非 Send）
        let mcp_clients = {
            let guard = self.mcp_clients.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let servers = if let Some(clients) = mcp_clients {
            let clients_guard = clients.lock().await;
            let mut servers = Vec::new();
            for client_arc in clients_guard.iter() {
                // 用 try_lock 读取 server_name（不阻塞，失败则跳过该 client）
                let server_name = match client_arc.try_lock() {
                    Ok(guard) => guard.server_name().to_string(),
                    Err(_) => continue,
                };
                // 从注册表查找该服务器的已注册工具（名称前缀为 mcp__{server_name}__）
                // v1.0.477：未展开的服务器工具停在按需目录，计数也要覆盖目录
                let prefix = format!("mcp__{}__", server_name);
                let mut tools: Vec<String> = self
                    .registry
                    .all()
                    .iter()
                    .filter(|t| t.name.starts_with(&prefix))
                    .map(|t| t.name.clone())
                    .collect();
                for name in self.registry.mcp_catalog_tool_names() {
                    if name.starts_with(&prefix) && !tools.contains(&name) {
                        tools.push(name);
                    }
                }
                servers.push(McpServerInfo {
                    name: server_name,
                    connected: true,
                    tool_count: tools.len(),
                    tools,
                });
            }
            servers
        } else {
            Vec::new()
        };

        let mut output = format!("MCP 服务器列表 (共 {} 个):\n\n", servers.len());
        if servers.is_empty() {
            output.push_str("（没有已连接的 MCP 服务器）");
        } else {
            for server in &servers {
                output.push_str(&format!(
                    "• {} (connected: {}, tools: {})\n",
                    server.name, server.connected, server.tool_count
                ));
                if server.tool_count > 0 {
                    for tool_name in &server.tools {
                        output.push_str(&format!("    - {}\n", tool_name));
                    }
                }
                output.push('\n');
            }
        }

        Ok(ToolExecutionResult::success("list_mcp_servers", output))
    }

    /// 列出已连接 MCP 服务器暴露的资源。
    ///
    /// 对标 DSH `list_mcp_resources`：客户端 `list_resources` 此前零模型调用；
    /// 这里把结果同时给模型可读文本与结构化数组。只读，失败逐服务器降级。
    pub(super) async fn execute_list_mcp_resources(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let server_filter = args
            .get("server")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let cursor = args
            .get("cursor")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        // cursor 属于单个服务器的分页上下文，多服务器时无从判定归属。
        if cursor.is_some() && server_filter.is_none() {
            return Ok(ToolExecutionResult::failure(
                "list_mcp_resources",
                "cursor 需要配合 server 参数使用：nextCursor 只对返回它的那个 MCP 服务器有效",
            ));
        }
        let mcp_clients = {
            let guard = self.mcp_clients.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(clients) = mcp_clients else {
            return Ok(ToolExecutionResult::success(
                "list_mcp_resources",
                "当前没有已连接的 MCP 服务器，因此没有可用资源。",
            )
            .with_structured_content(serde_json::json!({ "resources": [] })));
        };

        // 先快照客户端列表再释放全局锁：下面逐服务器是网络往返，
        // 持锁等待会让其它 MCP 工具（含服务器增删）排队等同一把锁。
        let client_list: Vec<_> = clients.lock().await.clone();
        let mut entries: Vec<serde_json::Value> = Vec::new();
        let mut text = String::new();
        let mut next_cursors = serde_json::Map::new();
        for client_arc in client_list.iter() {
            let server_name = match client_arc.try_lock() {
                Ok(guard) => guard.server_name().to_string(),
                Err(_) => continue,
            };
            if server_filter.is_some_and(|filter| filter != server_name) {
                continue;
            }
            let mut client = client_arc.lock().await;
            match client.list_resources_page(cursor).await {
                Ok(page) => {
                    for resource in page.items {
                        text.push_str(&format!(
                            "- {server_name} | {} | {}\n",
                            resource.uri, resource.name
                        ));
                        entries.push(serde_json::to_value(&resource).unwrap_or_default());
                    }
                    if let Some(next) = page.next_cursor {
                        text.push_str(&format!(
                            "- {server_name} | 还有更多资源：再次调用并传 server={server_name} cursor={next}\n"
                        ));
                        next_cursors.insert(server_name.clone(), serde_json::Value::String(next));
                    }
                }
                Err(e) => {
                    // 某服务器不支持 resources/list 时不拖垮整次列举。
                    text.push_str(&format!("- {server_name} | 资源列表读取失败: {e}\n"));
                }
            }
        }

        if text.is_empty() {
            text.push_str("当前没有可用的 MCP 资源。");
        }
        let output = format!("MCP 资源列表（{} 项）：\n{}", entries.len(), text);
        Ok(
            ToolExecutionResult::success("list_mcp_resources", output).with_structured_content(
                serde_json::json!({
                    "resources": entries,
                    "nextCursors": next_cursors
                }),
            ),
        )
    }

    /// 列出已连接 MCP 服务器暴露的资源 URI 模板（`resources/templates/list`）。
    ///
    /// 对标 DSH `list_mcp_resource_templates`：模板含 RFC 6570 形式的
    /// `uriTemplate`，模型据此填参数构造资源 uri；同样支持 cursor 分页。
    pub(super) async fn execute_list_mcp_resource_templates(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let server_filter = args
            .get("server")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let cursor = args
            .get("cursor")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        if cursor.is_some() && server_filter.is_none() {
            return Ok(ToolExecutionResult::failure(
                "list_mcp_resource_templates",
                "cursor 需要配合 server 参数使用：nextCursor 只对返回它的那个 MCP 服务器有效",
            ));
        }
        let mcp_clients = {
            let guard = self.mcp_clients.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(clients) = mcp_clients else {
            return Ok(ToolExecutionResult::success(
                "list_mcp_resource_templates",
                "当前没有已连接的 MCP 服务器，因此没有可用资源模板。",
            )
            .with_structured_content(serde_json::json!({ "resourceTemplates": [] })));
        };

        // 先快照客户端列表再释放全局锁（同 list_mcp_resources）。
        let client_list: Vec<_> = clients.lock().await.clone();
        let mut entries: Vec<serde_json::Value> = Vec::new();
        let mut text = String::new();
        let mut next_cursors = serde_json::Map::new();
        for client_arc in client_list.iter() {
            let server_name = match client_arc.try_lock() {
                Ok(guard) => guard.server_name().to_string(),
                Err(_) => continue,
            };
            if server_filter.is_some_and(|filter| filter != server_name) {
                continue;
            }
            let mut client = client_arc.lock().await;
            match client.list_resource_templates_page(cursor).await {
                Ok(page) => {
                    for template in page.items {
                        text.push_str(&format!(
                            "- {server_name} | {} | {} | {}\n",
                            template.uri_template,
                            template.name,
                            template.mime_type.as_deref().unwrap_or("-")
                        ));
                        entries.push(serde_json::to_value(&template).unwrap_or_default());
                    }
                    if let Some(next) = page.next_cursor {
                        text.push_str(&format!(
                            "- {server_name} | 还有更多模板：再次调用并传 server={server_name} cursor={next}\n"
                        ));
                        next_cursors.insert(server_name.clone(), serde_json::Value::String(next));
                    }
                }
                Err(e) => {
                    // 某服务器未声明 resources 或未实现 templates/list 时逐服务器降级。
                    text.push_str(&format!("- {server_name} | 资源模板读取失败: {e}\n"));
                }
            }
        }

        if text.is_empty() {
            text.push_str("当前没有可用的 MCP 资源模板。");
        }
        let output = format!("MCP 资源模板（{} 项）：\n{}", entries.len(), text);
        Ok(
            ToolExecutionResult::success("list_mcp_resource_templates", output)
                .with_structured_content(serde_json::json!({
                    "resourceTemplates": entries,
                    "nextCursors": next_cursors
                })),
        )
    }

    /// 按 uri 读取 MCP 资源内容。
    ///
    /// 对标 DSH `read_mcp_resource`：找不到时明确失败，不返回空成功让模型
    /// 误以为资源为空；多服务器按可选 server 收窄，逐个尝试直到命中。
    pub(super) async fn execute_read_mcp_resource(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let uri = args.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        if uri.trim().is_empty() {
            return Ok(ToolExecutionResult::failure(
                "read_mcp_resource",
                "read_mcp_resource 需要非空 uri（来自 list_mcp_resources）",
            ));
        }
        let server_filter = args
            .get("server")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let mcp_clients = {
            let guard = self.mcp_clients.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(clients) = mcp_clients else {
            return Ok(ToolExecutionResult::failure(
                "read_mcp_resource",
                "当前没有已连接的 MCP 服务器，无法读取资源",
            ));
        };

        // 先快照客户端列表再释放全局锁（同 list_mcp_resources）。
        let client_list: Vec<_> = clients.lock().await.clone();
        let mut contents: Vec<serde_json::Value> = Vec::new();
        let mut text = String::new();
        let mut matched_server = String::new();
        for client_arc in client_list.iter() {
            let server_name = match client_arc.try_lock() {
                Ok(guard) => guard.server_name().to_string(),
                Err(_) => continue,
            };
            if server_filter.is_some_and(|filter| filter != server_name) {
                continue;
            }
            let mut client = client_arc.lock().await;
            if let Ok(items) = client.read_resource(uri).await {
                for item in items {
                    if let Some(t) = item.text.as_deref() {
                        text.push_str(t);
                    } else if let Some(blob) = item.blob.as_deref() {
                        // 与 tools/call 的非文本降级同口径：原始 base64 仍留在
                        // structured_content.contents，模型可见文本只给体积占位，
                        // 避免大二进制资源直接撑爆上下文。
                        let mime = item.mime_type.as_deref().unwrap_or("未知类型");
                        let approx_bytes = (blob.len() / 4).saturating_mul(3);
                        text.push_str(&format!(
                            "[资源内容已省略：{mime}，约 {approx_bytes} 字节；原始内容见结构化结果]"
                        ));
                    }
                    contents.push(serde_json::to_value(&item).unwrap_or_default());
                }
                if !contents.is_empty() {
                    matched_server = server_name;
                    break;
                }
            }
        }

        if contents.is_empty() {
            return Ok(ToolExecutionResult::failure(
                "read_mcp_resource",
                format!("未找到 MCP 资源 {uri}；请先用 list_mcp_resources 确认可用 uri"),
            ));
        }
        Ok(
            ToolExecutionResult::success("read_mcp_resource", text).with_structured_content(
                serde_json::json!({ "uri": uri, "server": matched_server, "contents": contents }),
            ),
        )
    }

    /// 执行 search_tools 工具（v1.0.477 方案 A：MCP 工具按需加载）
    ///
    /// MCP 工具默认停在 ToolRegistry 的服务器目录里，schema 不占每轮输入 token；
    /// 本工具按关键词检索目录、把命中的服务器**整体展开**进活跃表
    /// （append-only 尾部追加，保 prompt cache 前缀），下一轮推理模型即可见
    /// 其完整 schema 并直接调用。展开态整个会话内保持，重复展开为 no-op。
    pub(super) fn execute_search_tools(
        &self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let query = get_optional_string_arg(args, "query");
        let server_arg = get_optional_string_arg(args, "server");
        let catalog = self.registry.mcp_catalog_snapshot();

        // ── 1. 直接指定服务器：跳过检索，直接展开 ──
        if let Some(server) = server_arg.filter(|s| !s.trim().is_empty()) {
            return match self.registry.expand_mcp_server(server) {
                Some(activated) => {
                    let entry = catalog.iter().find(|e| {
                        crate::types::sanitize_tool_name(&e.raw_name)
                            == crate::types::sanitize_tool_name(server)
                    });
                    let mut output = if activated.is_empty() {
                        format!(
                            "服务器 '{}' 已在本会话展开（工具 schema 已在模型工具清单中，可直接调用）。\n\n",
                            server
                        )
                    } else {
                        format!(
                            "已展开服务器 '{}' 的 {} 个工具；其 schema 将在下一轮自动加载，\
                             本轮可先按下方名称规划调用：\n\n",
                            server,
                            activated.len()
                        )
                    };
                    if let Some(entry) = entry {
                        for t in &entry.tools {
                            output.push_str(&format!(
                                "- {}: {}\n  参数: {}\n",
                                t.name,
                                t.description,
                                format_parameters_summary(&t.parameters)
                            ));
                        }
                    }
                    Ok(ToolExecutionResult::success("search_tools", output))
                }
                None => {
                    // 【会话实证 2026-10-27】模型把内置工具名当服务器名传入
                    // （server=run_subagents_parallel），得到「目录中没有 MCP 服务器」
                    // 的失败 + 无信息量建议，白丢一轮。内置工具本来就在工具清单里，
                    // 这里直接告知「无需检索、直接调用」并返回成功。
                    if self.registry.contains(server) {
                        return Ok(ToolExecutionResult::success(
                            "search_tools",
                            format!(
                                "'{}' 是内置工具（不是 MCP 服务器），已在本轮工具清单中，\
                                 直接调用即可，无需 search_tools 检索。",
                                server
                            ),
                        ));
                    }
                    Ok(ToolExecutionResult::failure(
                        "search_tools",
                        format!(
                            "目录中没有 MCP 服务器 '{}'。当前可用服务器：{}。\
                             若要按能力检索，请改用 search_tools({{\"query\": \"能力关键词\"}})；\
                             内置工具（run_command/read_file/edit_file/todo_write/run_subagents_parallel 等）无需检索。",
                            server,
                            if catalog.is_empty() {
                                "（无）".to_string()
                            } else {
                                catalog
                                    .iter()
                                    .map(|e| e.raw_name.as_str())
                                    .collect::<Vec<_>>()
                                    .join("、")
                            }
                        ),
                    ))
                }
            };
        }

        // ── 2. 无参：列出全部服务器与工具 ──
        let query = query.map(|q| q.trim().to_lowercase()).unwrap_or_default();
        if query.is_empty() {
            if catalog.is_empty() {
                return Ok(ToolExecutionResult::success(
                    "search_tools",
                    "当前没有已启用的 MCP 服务器，无需展开外部工具。".to_string(),
                ));
            }
            let mut output = String::from("MCP 服务器与工具目录：\n\n");
            for entry in &catalog {
                output.push_str(&format!(
                    "■ {}（{} 个工具，{}）\n",
                    entry.raw_name,
                    entry.tools.len(),
                    if self.registry.is_mcp_expanded(&entry.raw_name) {
                        "已展开"
                    } else {
                        "未展开"
                    }
                ));
                for t in &entry.tools {
                    output.push_str(&format!("  - {}: {}\n", t.name, t.description));
                }
                output.push('\n');
            }
            output.push_str(
                "用法：search_tools({\"query\": \"能力关键词\"}) 检索并展开；\
                 或 search_tools({\"server\": \"服务器名\"}) 直接展开某服务器。",
            );
            return Ok(ToolExecutionResult::success("search_tools", output));
        }

        // ── 3. 关键词检索：命中的服务器整体展开 ──
        if catalog.is_empty() {
            return Ok(ToolExecutionResult::success(
                "search_tools",
                format!("没有已启用的 MCP 服务器，检索 '{}' 无命中。", query),
            ));
        }
        let tokens: Vec<&str> = query.split_whitespace().filter(|t| !t.is_empty()).collect();
        let mut scored: Vec<(usize, usize)> = Vec::new(); // (命中数, 目录序)
        for (idx, entry) in catalog.iter().enumerate() {
            let mut hits = 0usize;
            for t in &entry.tools {
                let hay = format!("{} {}", t.name, t.description).to_lowercase();
                for tok in &tokens {
                    if hay.contains(tok) {
                        hits += 1;
                    }
                }
            }
            // 服务器名本身也参与匹配（如 "Tavily" / "Playwright"）
            let server_hay = entry.raw_name.to_lowercase();
            for tok in &tokens {
                if server_hay.contains(tok) {
                    hits += 1;
                }
            }
            if hits > 0 {
                scored.push((hits, idx));
            }
        }
        if scored.is_empty() {
            return Ok(ToolExecutionResult::success(
                "search_tools",
                format!(
                    "检索 '{}' 没有命中任何 MCP 工具。当前目录服务器：{}。\
                     注意：search_tools 只检索 MCP 工具，内置工具（如 run_command、read_file、\
                     edit_file、todo_write、run_subagents_parallel）无需检索，直接调用即可。\
                     可换关键词重试，或用 {{\"server\": \"服务器名\"}} 直接展开。",
                    query,
                    catalog
                        .iter()
                        .map(|e| e.raw_name.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ),
            ));
        }
        // 命中数降序、目录序稳定（字节序确定）
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut output = format!("检索 '{}' 命中如下（已展开对应服务器）：\n\n", query);
        let mut expanded_any = false;
        for (_hits, idx) in &scored {
            let entry = &catalog[*idx];
            let activated = self.registry.expand_mcp_server(&entry.raw_name);
            let already = activated.map(|a| a.is_empty()).unwrap_or(false);
            if !already {
                expanded_any = true;
            }
            output.push_str(&format!(
                "■ {}（{}{}）\n",
                entry.raw_name,
                entry.tools.len(),
                if already {
                    " 个工具，此前已展开"
                } else {
                    " 个工具，本次已展开"
                }
            ));
            for t in &entry.tools {
                output.push_str(&format!(
                    "- {}: {}\n  参数: {}\n",
                    t.name,
                    t.description,
                    format_parameters_summary(&t.parameters)
                ));
            }
            output.push('\n');
        }
        if expanded_any {
            output.push_str(
                "已展开工具的完整 schema 会在下一轮自动加载；本轮先按上述名称与参数规划调用，\
                 下一轮直接按工具名调用即可（同服务器无需再次展开）。",
            );
        }
        Ok(ToolExecutionResult::success("search_tools", output))
    }
}

/// MCP 调用 race 结果。
///
/// 取消不单独建模：外部取消由 `call_tool_with_cancel` 内部处理并返回
/// `Err(ToolError::Cancelled)`，最终归入 `Done`。
enum McpCallOutcome {
    Timeout,
    Done(Box<ToolResult<ToolExecutionResult>>),
}

/// 等待 MCP 调用完成，超时返回 `Timeout`。
///
/// 刻意不监听取消令牌：调用 future 内部已监听同一个令牌，取消时必须让它被
/// poll 并自然返回，才能执行 `notifications/cancelled` 与注册表清理。
/// 旧实现把取消分支放在 `biased` 首位，取消就绪时 future 被 drop，内部清理
/// 永远不执行。
async fn race_mcp_call<F>(call: F, timeout: std::time::Duration) -> McpCallOutcome
where
    F: std::future::Future<Output = ToolResult<ToolExecutionResult>>,
{
    tokio::select! {
        biased;
        _ = tokio::time::sleep(timeout) => McpCallOutcome::Timeout,
        r = call => McpCallOutcome::Done(Box::new(r)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 回归：外部取消就绪时，调用 future 必须被 poll 并执行内部收尾。
    ///
    /// 旧实现在外层 `biased` select! 首位监听取消令牌：取消就绪即返回，
    /// `call_tool_with_cancel` future 被 drop，内部的 `notifications/cancelled`
    /// 与 `pending_requests` / router 清理都不会执行。这里用「取消后置位」的
    /// 模拟 future 钉死该时序。
    #[tokio::test]
    async fn race_mcp_call_polls_inner_future_on_cancellation() {
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let cleaned = std::sync::Arc::new(AtomicBool::new(false));
        let cleaned_inner = cleaned.clone();
        let call = async move {
            cancel.cancelled().await;
            cleaned_inner.store(true, Ordering::SeqCst);
            Err::<ToolExecutionResult, _>(ToolError::Cancelled)
        };

        let outcome = race_mcp_call(call, std::time::Duration::from_secs(5)).await;

        match outcome {
            McpCallOutcome::Done(result) => {
                assert!(matches!(*result, Err(ToolError::Cancelled)));
            }
            McpCallOutcome::Timeout => panic!("已取消的调用不应超时"),
        }
        assert!(
            cleaned.load(Ordering::SeqCst),
            "取消就绪时调用 future 必须被 poll；旧 biased-select 会直接 drop，导致取消通知与清理不执行"
        );
    }
}
