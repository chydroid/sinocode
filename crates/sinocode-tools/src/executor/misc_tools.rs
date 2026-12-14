// =============================================================================
// SinoCode Tools - 工具执行器：todo_write、@url 与 then_run
// =============================================================================

use super::*;
use crate::attachment_store::AttachmentStore;

/// v1.0.457：参数校验失败时附带的「正确形态」示例。
///
/// 裸 JSON Schema 文案（`"todos" is a required property`）只说「缺什么」，
/// 不说「长什么样」。实测模型拿到裸文案后会**原样重试同一个拍平形态**，
/// 连续失败多次才猜对。这里把 canonical 形态写出来，让它一次就能改对。
///
/// 目前只对历史上高频写错的工具提供；返回 `None` 表示维持原行为。
///
/// 【v1.0.511 会话实证】session_202610271017554360000：模型调 write_file 只传了
/// `{"file_path", "intent"}`（intent 是它习惯性附带的自由字段，run_command 等
/// 各工具 schema 均未定义该参数，JSON Schema 默认放行多余字段故从未被拦截），
/// 拿到的裸文案只有 `"content" is a required property` 一行——对比 todo_write
/// 带教学文案后一轮自愈的实测表现，write_file 同样值得给足「正确形态 + 参数
/// 混淆点破」。
pub(super) fn arg_shape_hint(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "todo_write" => Some(
            "正确形态: {\"todos\": [{\"content\": \"任务描述\", \"status\": \"pending\", \"priority\": \"high\"}], \"merge\": false}\n\
             注意: content / status / priority 必须写在 todos 数组的【元素对象】里，不能直接放在最外层。",
        ),
        "edit_file" => Some(
            "正确形态（查找替换）: {\"file_path\": \"...\", \"old_str\": \"旧片段\", \"new_str\": \"新片段\"}\n\
             正确形态（新建/全文覆盖）: {\"file_path\": \"...\", \"content\": \"完整文件内容\"}\n\
             注意: 本工具只接受 file_path / content / old_str / new_str / edits / start_line / replace_all / then_run 参数，\
             你额外传入的 intent（等字段）不是任何工具定义的参数，会被忽略——\
             「这次调用要做什么」写在正文里即可，不需要 intent 字段。\n\
             content 与 old_str/new_str/edits 互斥：全文覆盖只填 content，查找替换只填 old_str/new_str 或 edits[]。",
        ),
        "run_command" => Some(
            "正确形态: {\"command\": \"...\", \"cwd\": \"...\", \"timeout_ms\": 600000}\n\
             注意: 不要传 intent/reason 等描述字段（会被自动忽略）；\
             多行脚本先 edit_file（content 形态）写成脚本文件再执行（Windows 默认 Git Bash 用 .sh，PowerShell 模式用 .ps1），不要嵌套同壳调用。",
        ),
        _ => None,
    }
}

pub(super) async fn execute_todo_write(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // 参数校验由**更上游的 JSON Schema 层**完成（`executor/` 步骤 3 里
    // `schema_validator` 先行），类型错在那里就被拦下并报出标准信息：
    // `/todos: "abc" is not of type "array"`。
    //
    // 【v1.0.430 的一次误判】我曾在这里加过一段「区分参数缺失与类型错」的
    // 校验，理由是「笼统报错会让模型反复重传错误参数」。实测发现那是
    // **死代码** —— schema 层已经先行拦截，这段永远走不到。
    // 故移除。**教训**：加防御性校验前必须先确认前面没有更早的拦截层，
    // 否则会写出永不执行的「假防御」。
    let todos = args
        .get("todos")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "todo_write".to_string(),
            message: "缺少必需参数 todos（数组）".to_string(),
        })?;

    // v1.0.442：回执必须讲清「这次调用到底做了什么」。
    //
    // 【实测事故】模型用 merge:true 只提交一项时，旧回执就只打印那一项，
    // 看起来像「任务列表只剩 1 项」，而框架侧其实是在 6 项列表上更新第 6 项。
    // 模型因此无法从回执推断持久全貌，转而反复重写同一状态（实测连写 8 次）。
    //
    // 【边界说明】本函数是**纯格式化**，拿不到持久状态（状态由
    // sinocode-core 的 sync_task_steps_from_todo_write 维护，且 core 依赖 tools，
    // 方向上无法反向调用）。故这里能做的是**把语义说准**，不假装回显全量：
    // merge 时明确告知「以下是本次提交的变更项，完整列表仍以任务进度为准」，
    // 避免把局部回执误读成全量。
    let merge = args.get("merge").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut output = if todos.is_empty() {
        if merge {
            "任务列表未变更（merge:true 且提交为空，无事可做）。\n".to_string()
        } else {
            "任务列表已清空（merge:false + 空数组 = 全量替换为空）。\n".to_string()
        }
    } else if merge {
        "任务列表已更新（merge 模式：以下为本次提交的变更项，完整列表以任务进度为准）:\n"
            .to_string()
    } else {
        "任务列表已更新:\n".to_string()
    };

    for todo in todos.iter() {
        // 兼容 description/content 两种字段名（模型输出可能用任意一种）
        let content = todo
            .get("content")
            .or_else(|| todo.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or("未命名任务");
        let status = todo
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("pending");
        let priority = todo
            .get("priority")
            .and_then(|v| v.as_str())
            .unwrap_or("medium");

        let icon = match status {
            "completed" => "[x]",
            "in_progress" => "[~]",
            _ => "[ ]",
        };
        let prio = match priority {
            "high" => "!",
            "low" => "-",
            _ => " ",
        };
        output.push_str(&format!(
            "{} {}{}. {}\n",
            icon,
            prio,
            priority.chars().next().unwrap_or(' '),
            content
        ));
    }

    Ok(ToolExecutionResult::success("todo_write", output))
}

// =============================================================================
// 辅助工具执行函数（note / output_style / release_notes / version）
// =============================================================================

// =============================================================================
// 质量检查工具（lint / format / check_dependencies）
// =============================================================================
// 注意：sinocode-tools 不能依赖 sinocode-core（sinocode-core 已依赖 sinocode-tools），
// 因此这里实现轻量版的项目类型检测，逻辑与 sinocode-core::post_edit 一致。

// =============================================================================
// F1: @url 引用上下文获取（公开 API，供 sinocode-core 调用）
// =============================================================================

/// 获取 URL 内容用于 @url 引用展开（F1）
///
/// 复用 `execute_web_fetch` 的 SSRF 防护、HTML→Markdown 转换、长度截断逻辑。
/// 供 `sinocode-core::context_reference::expand_url` 在用户消息预处理阶段调用，
/// 让 `@url:https://example.com/docs` 自动展开为实际网页内容注入对话上下文。
///
/// # 参数
/// - `url`: 目标 URL（必须 http/https）
/// - `max_length`: 最大字符数（默认 50000）
///
/// # 返回
/// - `Ok(String)`: 处理后的内容（markdown/text/raw）
/// - `Err(String)`: 错误信息（URL 无效 / SSRF 拦截 / 请求失败等）
pub async fn fetch_url_for_context(url: &str, max_length: usize) -> Result<String, String> {
    let args = serde_json::json!({
        "url": url,
        "format": "markdown",
        "max_length": max_length,
    });
    let context = ToolContext::default();
    match execute_web_fetch(&args, &context).await {
        Ok(result) if result.success => Ok(result.content.unwrap_or_default()),
        Ok(result) => Err(result.error.unwrap_or_else(|| "未知错误".to_string())),
        Err(e) => Err(format!("{}", e)),
    }
}

// =============================================================================
// Then-Run（SoL-Pi Action Fusion）—— 把 edit/write/apply_patch 后的 follow-up
// 命令合并成一个 observation，省一个模型 round-trip。
// =============================================================================

/// edit_file / write_file / apply_patch 成功后，如果 args.then_run 存在，
/// 自动执行其中的命令（复用 run_command 逻辑，继承危险命令黑名单/白名单检查）。
///
/// 跳过条件：then_run.command 缺失、工具本身失败、then_run 命令被拒绝（审批失败）。
/// 返回 Option<ToolExecutionResult>：None = 跳过（无 then_run 或 command 缺失），Some = 已执行结果。
pub(super) async fn run_then_run(
    args: &serde_json::Value,
    context: &ToolContext,
    executor: &ToolExecutor,
) -> Option<ToolExecutionResult> {
    let then_run = args.get("then_run")?;
    let command = then_run.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return Some(ToolExecutionResult::failure(
            "then_run",
            "[then_run:skipped] command 为空".to_string(),
        ));
    }

    let timeout_ms = then_run
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(30_000); // 默认 30 秒

    let mut run_args = serde_json::json!({
        "command": command,
        "timeout_ms": timeout_ms,
    });
    // 继承原 args 的 cwd（如果有）
    if let Some(cwd) = args.get("cwd").or_else(|| args.get("path")) {
        run_args["cwd"] = cwd.clone();
    }

    // 复用 run_command 的完整逻辑（黑名单/白名单/cwd fallback/超时等）
    match execute_run_command(&run_args, context, executor).await {
        Ok(mut res) => {
            let existing = res.content.unwrap_or_default();
            let tagged = if res.success {
                format!("[then_run:succeeded]\n{}", existing)
            } else {
                format!("[then_run:failed]\n{}", existing)
            };
            res.content = Some(tagged);
            Some(res)
        }
        Err(e) => {
            // run_command 返回 ToolError（审批被拒等）——降级为 skipped
            Some(ToolExecutionResult::failure(
                "then_run",
                format!("[then_run:skipped] then_run 命令未执行: {}", e),
            ))
        }
    }
}

/// 执行 read_attachment：按 attachment_id 取回被图片卸载移出上下文的原图。
///
/// 图片卸载（`agent/image_offload.rs`）先把原图写进内容寻址仓库，占位符里带
/// `read_attachment(attachment_id=...)`。本工具是仓库的唯一读取消费者，
/// 返回的图片以多模态内容重新进入上下文，而不是让模型去猜路径。
pub(super) async fn execute_read_attachment(
    args: &serde_json::Value,
) -> ToolResult<ToolExecutionResult> {
    let store = AttachmentStore::default_store();
    execute_read_attachment_with_store(args, &store).await
}

/// 与 [`execute_read_attachment`] 相同，但显式指定仓库（测试/嵌入式场景）。
pub(super) async fn execute_read_attachment_with_store(
    args: &serde_json::Value,
    store: &AttachmentStore,
) -> ToolResult<ToolExecutionResult> {
    let id = args
        .get("attachment_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "read_attachment".to_string(),
            message: "缺少 attachment_id（从卸载占位符或 read_file 回执里取）".to_string(),
        })?;

    match store.load_image(id) {
        Ok(image) => Ok(ToolExecutionResult::success(
            "read_attachment",
            format!(
                "[ATTACHMENT_META: id={}, media_type={}, bytes={}]\n\
                 附件已作为多模态内容随本次结果返回，可直接查看。",
                id,
                image.media_type,
                image.data.len()
            ),
        )
        .with_image(ToolImage::new(image.media_type, image.data))
        .with_details(serde_json::json!({
            "kind": "attachment",
            "id": id,
        }))),
        Err(e) => Ok(ToolExecutionResult::failure(
            "read_attachment",
            format!("读取附件失败: {e}"),
        )),
    }
}

#[cfg(test)]
mod attachment_tool_tests {
    use super::*;

    fn temp_store() -> (AttachmentStore, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "sinocode-read-attachment-{}-{nanos}",
            std::process::id()
        ));
        (AttachmentStore::with_dir(&dir), dir)
    }

    #[tokio::test]
    async fn read_attachment_returns_multimodal_image() {
        let (store, dir) = temp_store();
        let id = store.store_image("image/png", "QUJD").unwrap();

        let result =
            execute_read_attachment_with_store(&serde_json::json!({"attachment_id": id}), &store)
                .await
                .unwrap();

        assert!(result.success);
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].media_type, "image/png");
        assert_eq!(result.images[0].data, "QUJD");
        assert!(result.content.unwrap().contains("ATTACHMENT_META"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn missing_attachment_id_is_argument_error() {
        let (store, dir) = temp_store();
        let err = execute_read_attachment_with_store(&serde_json::json!({}), &store)
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("attachment_id"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unknown_attachment_id_is_structured_failure() {
        let (store, dir) = temp_store();
        let missing = "0".repeat(64);
        let result = execute_read_attachment_with_store(
            &serde_json::json!({"attachment_id": missing}),
            &store,
        )
        .await
        .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("附件不存在"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
