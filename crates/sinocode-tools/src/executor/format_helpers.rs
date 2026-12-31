// =============================================================================
// SinoCode Tools - 工具执行器：工具分发、结果读取与路径解析
// =============================================================================

use super::*;

/// 将 ToolCategory 转换为字符串表示
pub(super) fn category_to_string(category: &ToolCategory) -> &'static str {
    match category {
        ToolCategory::FileSystem => "FileSystem",
        ToolCategory::Command => "Command",
        ToolCategory::CodeAnalysis => "CodeAnalysis",
        ToolCategory::Git => "Git",
        ToolCategory::Network => "Network",
        ToolCategory::ProjectManagement => "ProjectManagement",
        ToolCategory::UserInteraction => "UserInteraction",
        ToolCategory::System => "System",
        ToolCategory::Mcp => "Mcp",
        ToolCategory::Custom(_) => "Custom",
    }
}

/// 检查工具类别是否匹配指定的字符串（不区分大小写）
pub(super) fn category_matches(category: &ToolCategory, filter: &str) -> bool {
    let filter_lower = filter.to_lowercase();
    match category {
        ToolCategory::Custom(name) => name.to_lowercase() == filter_lower,
        other => category_to_string(other).to_lowercase() == filter_lower,
    }
}

/// 格式化参数 JSON Schema 为简洁摘要
///
/// 提取 properties 中的参数名、类型和是否必填，格式如:
/// `file_path(string,必填), offset(integer,可选)`
pub(super) fn format_parameters_summary(parameters: &serde_json::Value) -> String {
    let empty = String::from("无");
    let Some(props) = parameters.get("properties").and_then(|p| p.as_object()) else {
        return empty;
    };
    if props.is_empty() {
        return empty;
    }
    let required: Vec<&str> = parameters
        .get("required")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let parts: Vec<String> = props
        .iter()
        .map(|(name, schema)| {
            let typ = schema.get("type").and_then(|t| t.as_str()).unwrap_or("any");
            let req = if required.contains(&name.as_str()) {
                "必填"
            } else {
                "可选"
            };
            format!("{}({},{})", name, typ, req)
        })
        .collect();
    parts.join(", ")
}

// =============================================================================
// 工具分发与执行
// =============================================================================

/// 根据工具名称分发到对应的执行函数
/// 分发 + 后续处理（then_run 链）
///
/// # R13-P3：此处必须 `Box::pin`（因类型递归，与栈无关）
///
/// `script` 工具会回调 `ToolExecutor::execute`，构成**类型层面**的递归：
/// `match_tool_and_execute` → `inner` → `execute` → `match_tool_and_execute`。
/// Rust 要求递归的 async fn 必须 boxing，否则 future 类型大小无法确定。
///
/// 只需 boxing 这一层（内层 `_inner` 与 `execute` 各自也已 boxing）。
///
/// 注：早期注释把此处 boxing 归因为「状态机在栈上展开过深导致爆栈」，
/// 该归因已被实测推翻（`execute_inner` future 仅 3,664 字节）；
/// 真正的爆栈根因是 `resolve_path` 无限递归（R13-DEEP-004）。
pub(super) fn match_tool_and_execute<'a>(
    tool_name: &'a str,
    args: &'a serde_json::Value,
    context: &'a ToolContext,
    executor: &'a ToolExecutor,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>>
{
    Box::pin(async move {
        let result = match_tool_and_execute_inner(tool_name, args, context, executor).await;

        // then_run：edit_file / write_file 成功后自动执行 args.then_run 中的跟进命令，
        // 合并到同一 observation，省一个 round-trip（编辑后常需跑测试/构建）。
        match result {
            Ok(mut res) if res.success => {
                if matches!(tool_name, "edit_file" | "apply_patch")
                    && args.get("then_run").is_some()
                {
                    if let Some(then_result) = run_then_run(args, context, executor).await {
                        let existing = res.content.clone().unwrap_or_default();
                        let separator = if existing.ends_with('\n') { "" } else { "\n" };
                        let then_output = then_result.content.unwrap_or_default();
                        res.content = Some(format!("{}{}{}", existing, separator, then_output));
                        if !then_result.success {
                            res.success = false;
                            res.error = then_result.error.or(res.error);
                        }
                    }
                }
                Ok(res)
            }
            other => other,
        }
    })
}

/// v1.0.457：`read_tool_result` 未命中时的**分情况**文案。
///
/// 抽成纯函数是为了两个分支都能被直接测试 —— 本模块用例并行执行，而
/// `tool_result_store` 是**进程级全局**，在用例里 store/clear 真实条目会
/// 与其它用例 racing（首次实现时就是把 3 条既有用例跑红了才发现）。
pub(super) fn read_tool_result_missing_message(
    tool_call_id: &str,
    reason: crate::tool_result_store::MissReason,
) -> String {
    use crate::tool_result_store::MissReason;
    match reason {
        MissReason::NeverStored => format!(
            "未找到 id={} 的保留结果：本会话**从未**以该 id 保留过任何内容，\
             即这不是「被清理」，而是 id 本身取错了。\n\
             合法的 id 有三类：①被截断的工具回执里明确写出的 tool_call_id；\
             ②子代理结论提示里的 id=...；\
             ③run_subagents_parallel 回执中的「批次 <uuid>」——\
             用它可查询批次进度（运行中返回 k/N）或完成后的聚合结果。\n\
             注意 \"run_subagents_parallel\" 这串字面量不是 id，\
             也不要凭序号/用途猜测 id（如 explore-2、自造 UUID）；\
             若确需查批次进度，请照回执抄写完整的批次 UUID。\n\
             不确定时就重新调用原始工具（或按需重新派发子代理）。",
            tool_call_id
        ),
        MissReason::ClearedAfterStore => format!(
            "未找到 id={} 的保留结果：它**曾经**保留过，但已失效。\
             可能原因：①上下文压缩后的清理；②容量淘汰（最多 64 条 / 总 32MB，\
             单条上限 1MB）；③上下文重建时该 tool_call_id 已不在消息里。\n\
             这类丢失不可恢复，只能重新调用原始工具获取。\
             命令类输出建议先重定向到文件（如 `命令 > out.log`）再 read_file 分段读取；\
             文件读取类建议直接 read_file 的 offset/limit 定位目标区段，\
             避免再次依赖保留副本。",
            tool_call_id
        ),
    }
}

/// 分页渲染一条已取回的完整结果（read_tool_result 正常命中 / 批次聚合结果共用）。
///
/// 抽出纯函数：v1.0.462 起 read_tool_result 的内容来源有两个（主保留 store、
/// 完成批次的聚合文本），分页口径必须完全一致。
pub(super) fn render_tool_result_page(
    full: &str,
    tool_call_id: &str,
    page: usize,
    page_size: usize,
) -> ToolExecutionResult {
    let total = full.chars().count();
    let pages = if page_size == 0 {
        0
    } else {
        total.div_ceil(page_size)
    };
    let start_char = page.saturating_mul(page_size);
    if start_char >= total {
        return ToolExecutionResult::success(
            "read_tool_result",
            format!(
                "[read_tool_result: tool_call_id={} 共 {} 字符, 页 {} 超出范围（共 {} 页，最大页码 {}）。请改用 0..{} 内的页码重试。",
                tool_call_id,
                total,
                page,
                pages.max(1),
                pages.saturating_sub(1),
                pages.saturating_sub(1)
            ),
        );
    }
    let end_char = (start_char + page_size).min(total);
    // 按字符边界分页，不切断 UTF-8 多字节字符
    let page_text: String = full
        .chars()
        .skip(start_char)
        .take(end_char - start_char)
        .collect();

    ToolExecutionResult::success(
        "read_tool_result",
        format!(
            "[read_tool_result: tool_call_id={}, 页 {}/{}（每页 {} 字符, 共 {} 字符）]\n{}",
            tool_call_id,
            page,
            pages.max(1),
            page_size,
            total,
            page_text
        ),
    )
}

/// v1.0.462：把查询键解析为「批次进度 / 批次聚合结果」。
///
/// - 直接给批次 UUID → 查该批次；
/// - 给字面量 "run_subagents_parallel" → 查最近登记的批次
///   （会话实证：模型在等待期会用工具名当 id 轮询，把它引导到最近批次即可）。
pub(super) fn lookup_batch_for_read(
    tool_call_id: &str,
) -> Option<crate::tool_result_store::BatchSnapshot> {
    if tool_call_id.eq_ignore_ascii_case("run_subagents_parallel") {
        crate::tool_result_store::latest_batch_id()
            .and_then(|id| crate::tool_result_store::get_batch(&id))
    } else {
        crate::tool_result_store::get_batch(tool_call_id)
    }
}

/// 读取本地保留的完整工具结果（B1，对齐 Reasonix `session_tool_result`）
///
/// 工具输出写入消息流前若被截断，完整原始内容仍保存在全局
/// `tool_result_store` 中；模型可通过 `read_tool_result` 按 tool_call_id
/// 分页读取，避免为恢复被截断的大文件读取 / 命令输出而重新调用原始工具。
pub(super) async fn execute_read_tool_result(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // v1.0.445 修复：兼容 `id` 别名。
    //
    // 背景：子代理的单条结论以**自身 UUID** 为键写入 tool_result_store
    // （subagent/ store_result(&id, &result.output)），而父代理收到的子代理结论
    // 取回提示写的是「用 read_tool_result 工具按 id=\"<uuid>\" 取回」。但本工具的参数名
    // 是 `tool_call_id`，schema 又（Strict 模式强制）`additionalProperties:false` ——
    // 模型照提示传 `id` 会被参数校验直接拒掉。2026-10-08 会话实证：模型连发 4 次
    // `read_tool_result({"id": "<uuid>"})` 全部失败（"tool_call_id is a required property"），
    // 于是「子代理结论完成即落盘、可随时取回」这条等效回流链路**完全走不通**。
    //
    // store 本身只按字符串键索引（tool_call_id 只是历史命名），故直接接受 `id` 别名即可，
    // 与 tool_call_id 完全等价，且向后兼容既有调用。
    let tool_call_id =
        match get_string_arg(args, "tool_call_id").or_else(|_| get_string_arg(args, "id")) {
            Ok(v) => v,
            Err(_) => {
                return Ok(ToolExecutionResult::failure(
                    "read_tool_result",
                    "缺少参数：请提供 tool_call_id（或等价别名 id）—— 即截断/压缩提示中给出的\
                 标识符（工具调用 ID，或子代理结论的 UUID）。"
                        .to_string(),
                ));
            }
        };
    let page = get_optional_u64_arg(args, "page").unwrap_or(0) as usize;
    let page_size = get_optional_u64_arg(args, "page_size").unwrap_or(4000) as usize;
    let page_size = page_size.clamp(200, 20_000);

    // ① 主保留 store 命中（被截断的工具结果 / 子代理单条结论）；
    //    内存未命中时回读 `.sinocode/tool-results/` 落盘副本 ——
    //    单条超 1MB 与容量淘汰出内存的大结果都完整存在那里。
    if let Some(full) = crate::tool_result_store::read_result(tool_call_id) {
        return Ok(render_tool_result_page(
            &full,
            tool_call_id,
            page,
            page_size,
        ));
    }

    // ② v1.0.462 批次通道：批次 UUID 查进度/聚合结果；
    //    字面量 "run_subagents_parallel" 查最近批次。
    //
    //    【会话实证】等待后台批次（2~5 分钟）时模型有真实的查进度需求，
    //    旧实现一律报「id 取错」，模型便接连猜测 run_subagents_parallel /
    //    explore-2 / 批次 UUID —— 4 起失败同源。把查询变成合法且有正收益的
    //    成功调用，是这一类失败的根治。
    if let Some(batch) = lookup_batch_for_read(tool_call_id) {
        if batch.running {
            return Ok(ToolExecutionResult::success(
                "read_tool_result",
                batch.render_running(),
            ));
        }
        if let Some(aggregate) = &batch.result {
            // 抬头用真实批次 UUID（查询键可能是字面量 "run_subagents_parallel"）
            return Ok(render_tool_result_page(
                aggregate,
                &batch.batch_id,
                page,
                page_size,
            ));
        }
    }

    // ③ 未命中：按**真实**原因给建议（v1.0.457）；
    //    若此刻恰有运行中的批次，把它的进度附在报错之后 —— 专门兜住
    //    explore-2 这类自造 id，让模型第一眼就看到合法通道而不是再猜一次。
    let reason = crate::tool_result_store::diagnose_missing(tool_call_id);
    let mut message = read_tool_result_missing_message(tool_call_id, reason);
    if let Some(running) = crate::tool_result_store::latest_running_batch() {
        message.push_str("\n\n");
        message.push_str(&running.render_running());
    }
    Ok(ToolExecutionResult::failure("read_tool_result", message))
}

/// 工具分发（内部实现）
///
/// # R13-P3：必须 `Box::pin`（因类型递归，与栈无关）
///
/// `script` 分支会回调 `ToolExecutor::execute`，构成**类型层面**的递归：
/// `inner` → `execute_script` → `execute` → `match_tool_and_execute` → `inner`。
/// Rust 要求递归的 async fn 必须 boxing。
///
/// 注：早期注释称「实测直接调 execute 正常，经 script 调则溢出」并归因于
/// 状态机爆栈 —— 该归因已被推翻。真实根因是 `resolve_path` 无限递归
/// （R13-DEEP-004），它在**任何**调用路径下都会触发，与本函数 boxing 无关。
pub(super) fn match_tool_and_execute_inner<'a>(
    tool_name: &'a str,
    args: &'a serde_json::Value,
    context: &'a ToolContext,
    executor: &'a ToolExecutor,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>>
{
    Box::pin(async move {
        // v1.0.419：写工具按文件串行。同一文件的写-改-写整段互斥（防跨子代理
        // 静默丢更新），不同文件互不阻塞。语义与设计见 `ToolExecutor::file_queue`
        // 字段注释。放在分发之前，保证覆盖所有到达写实现的路径。
        let _file_guards = executor.lock_affected_files(tool_name, args).await;

        match tool_name {
            // 只保留「注册表中真实存在的工具」+ 保留的兜底实现对应的分支。
            // v1.0.405 专项：未注册家族的约 60 个死分支已清理（执行实现一并删除，
            // 旧名经 types::resolve_tool_name 改写到存活工具）。可达性论证：
            // ① execute() 入口 sanitize_tool_name 先做旧名改写；
            // ② 非 MCP/非自定义工具强制过 registry 查找（未注册即 ToolNotFound）；
            // ③ task/ask_user 由 AgentLoop 元工具层直接处理，不经过本分发。
            "read_file" => execute_read_file(args, context).await,
            "read_tool_result" => execute_read_tool_result(args, context).await,
            "edit_file" => execute_edit_file(args, context).await,
            "search_files" => execute_search_files(args, context).await,
            "run_command" => execute_run_command(args, context, executor).await,
            "job_list" => crate::executor::job_tools::execute_job_list(executor).await,
            "job_output" => crate::executor::job_tools::execute_job_output(args, executor).await,
            "job_kill" => crate::executor::job_tools::execute_job_kill(args, executor).await,
            "read_attachment" => execute_read_attachment(args).await,
            "run_subagents_parallel" => execute_run_subagents_parallel(args, context).await,
            "web_search" => execute_web_search(args, context).await,
            "web_fetch" => execute_web_fetch(args, context).await,
            "list_directory" => execute_list_directory(args, context).await,
            "todo_write" => execute_todo_write(args, context).await,
            // script 工具：受限脚本，可批量调其他工具并在沙箱内过滤输出。
            // R13-P3: 唯一需要 executor 的分支 —— 因为它要回调 execute。
            // 安全底线：内部走同一个 match_tool_and_execute 链路，权限/审批不绕过。
            "script" => crate::script::host::execute_script(args, context, executor).await,
            // 会话历史工具（GUI 入口按需注册，见 registry::register_session_tools）
            "read_session_history" => execute_read_session_history(args, context).await,
            "list_sessions" => execute_list_sessions(args, context).await,
            "lsp" => crate::lsp::execute_lsp(args, context).await,
            // 目标工具由主代理 AgentLoop 拦截分派（会话级状态）；子代理/脚本
            // 路径到达这里说明越权调用，给出明确拒绝而非「尚未实现」误导。
            "create_goal" | "get_goal" | "update_goal" => Ok(ToolExecutionResult::failure(
                tool_name,
                "目标工具仅主代理可用（目标是会话级状态，由主对话管理）；\
                 子代理请把目标相关结论写进任务结果，由主代理决定目标变更。",
            )),
            _ => Err(ToolError::ExecutionFailed {
                tool: tool_name.to_string(),
                message: format!("工具 '{}' 尚未实现执行逻辑", tool_name),
            }),
        }
    })
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 规范化路径，解析 `.` 和 `..` 组件
pub(super) fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !components.is_empty() {
                    components.pop();
                }
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// 去除 Windows verbatim 路径前缀（\\?\），使路径比较正常工作。
///
/// 当配置文件中的 project_root 经过 tokio::fs::canonicalize 后变为 UNC/verbatim 路径时，
/// 模型提供的工具参数（如 read_file("E:\\develop\\...")）可能不含此前缀，
/// 导致 `starts_with` 比较失败，所有文件操作都返回 PermissionDenied。
pub(super) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    // `canonicalize` 对网络共享路径返回 `\\?\UNC\srv\share\…`。只剥 `\\?\`
    // 会得到 `UNC\srv\share\…`——既不是 UNC 也不是盘符路径，与模型传入的
    // `\\srv\share\…` 永远比不上，项目内文件被误判越界（PermissionDenied）。
    // 必须先按更长的 `\\?\UNC\` 前缀剥，再还原成 `\\srv\share\…`。
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// 判断 `full` 是否词法上位于 `root` 之内（或相等），用于路径沙箱边界校验。
///
/// 相比原生 `Path::starts_with` 的两点增强：
/// 1. 先去除 Windows verbatim 前缀（`\\?\`），避免 `starts_with` 因前缀差异误判；
/// 2. Windows 上按组件逐段不区分大小写比较。用户/模型传入的路径大小写可能与
///    配置或磁盘实际大小写不同（如 `E:\develop\SinoCode` vs `E:\develop\sinocode`），
///    Windows 文件系统大小写不敏感，这些路径实际指向项目内文件；
///    原实现直接 `starts_with` 会因大小写不一致返回 false → 误报 PermissionDenied，
///    导致本应成功的读文件/写文件/列表操作反复失败。
///
/// # R13-DEEP-004：root 为空时**刻意**返回 `true`（空真），但调用方有硬约束
///
/// ## 为什么 root 为空要「空真」
///
/// `working_dir = "."`（[`ToolContext::default`] 的默认值；GUI 侧
/// `lib.rs:1062` 在 `project_root` 未配置时同样回退为 `"."`）经
/// `normalize_path` 过滤掉 `CurDir` 后会得到**空路径**。
///
/// 此时相对路径分支算出的 `full_path` 形如 `"notes.txt"`、`root` 为 `""`。
/// 若这里返回 `false`，`resolve_path` 会把**一切相对路径**都误判为
/// 「路径超出项目范围」—— 而它明明就在当前目录内。
/// 空真才能让「未配置项目根」这一常见首启状态正常工作。
///
/// ## 那曾经的无限递归是怎么来的
///
/// 空真本身无害，危险的是它与 `resolve_path` 的**自递归**组合：
///
/// 1. `working_dir = "."` → `normalize_path(".")` → 空 root；
/// 2. 传入**绝对**路径时，`path_lexically_within(abs, "")` 空真返回 `true`；
/// 3. 随后 `abs.strip_prefix("")` **成功**，且结果仍是**同一个绝对路径**
///    （空 root 没有任何组件可剥）；
/// 4. `resolve_path` 带着**完全相同的参数**递归调用自己 → 永不终止 → 爆栈
///    （实测 STATUS_STACK_OVERFLOW，整个进程崩溃）。
///
/// 真正的修复在 [`resolve_path`]：递归前显式断言「strip 后的路径不再是
/// 绝对路径」，否则直接报错。见该函数内 R13-DEEP-004 注释。
///
/// ## 调用方硬约束
///
/// 若 `root` 为空，**不要**把一个绝对路径传给本函数并据此放行 ——
/// 空真会让它返回 `true`。`resolve_path` 的绝对路径分支已由上述断言守住。
pub(super) fn path_lexically_within(full: &Path, root: &Path) -> bool {
    let full = strip_verbatim_prefix(full);
    let root = strip_verbatim_prefix(root);

    use std::path::Component;
    let root_comps: Vec<Component<'_>> = root.components().collect();
    let full_comps: Vec<Component<'_>> = full.components().collect();
    if full_comps.len() < root_comps.len() {
        return false;
    }
    for (r, f) in root_comps.iter().zip(full_comps.iter()) {
        match (r, f) {
            (Component::Normal(rn), Component::Normal(fn_)) => {
                #[cfg(windows)]
                {
                    if !rn
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&fn_.to_string_lossy())
                    {
                        return false;
                    }
                }
                #[cfg(not(windows))]
                {
                    if rn != fn_ {
                        return false;
                    }
                }
            }
            _ => {
                // v1.0.662 修复：判别式只保证「都是 Prefix」，不比较盘符/UNC
                // 内容。Windows 上 root=C:、full=D:\x 会被判「在项目根内」，
                // strip_prefix_compat 再按组件位置裁出相对路径，静默指向工作
                // 目录里同构路径的另一份文件（并绕过沙箱外审批分支）。
                // Component 实现了 PartialEq（Prefix 按盘符内容比较），用完整相等。
                if r != f {
                    return false;
                }
            }
        }
    }
    true
}

/// 与 [`path_lexically_within`] 同口径的 `strip_prefix`：返回 `full` 相对 `root`
/// 的剩余路径（组件逐一比较，Windows 忽略大小写）。
///
/// 原生 `Path::strip_prefix` 是**大小写敏感**的，与 `path_lexically_within`
/// （Windows 忽略大小写）口径不一致：同一路径可能被判「在项目内」却 strip 失败。
/// 后果有二：① `resolve_path` 误报「路径转换失败」拒绝合法访问；
/// ② 受保护文件检查拿到绝对路径做相对比较 → `.env` 等敏感文件保护静默失效。
pub(super) fn strip_prefix_compat(full: &Path, root: &Path) -> Option<PathBuf> {
    let full = strip_verbatim_prefix(full);
    let root = strip_verbatim_prefix(root);
    if !path_lexically_within(&full, &root) {
        return None;
    }
    let root_len = root.components().count();
    Some(full.components().skip(root_len).collect())
}

/// 解析文件路径，将相对路径解析为基于工作目录的绝对路径，
/// 并验证路径不会逃逸出工作目录（防止路径遍历攻击）
///
/// 对于绝对路径：如果路径在 working_dir 内，自动转为相对路径处理；
/// 如果在 working_dir 外，拒绝访问。
///
/// 这是**写类工具**（edit_file 等）的围栏入口；只读工具（read_file /
/// list_directory / search_files）按 DSH `fs-sandbox` 语义走
/// [`resolve_read_path`]（读取不围项目根）。
pub(crate) fn resolve_path(file_path: &str, context: &ToolContext) -> ToolResult<PathBuf> {
    // 安全加固：拒绝包含 NUL 字节 (\0) 的文件名
    //
    // NUL 字节在 C 字符串中是终止符，某些 OS API（特别是 POSIX 系统的 C 接口）
    // 会在 NUL 处截断路径，导致"路径验证"与"实际访问"不一致的安全漏洞
    // （Null Byte Injection）。例如 "safe.txt\0.evil" 可能被验证为 safe.txt
    // 但实际写入 .evil 文件。Rust 标准库在 Windows 上会拒绝 NUL，但在
    // 某些 Unix 接口上可能不拒绝，统一在应用层拒绝以确保跨平台安全。
    if file_path.contains('\0') {
        return Err(ToolError::InvalidArguments {
            tool: "resolve_path".to_string(),
            message: format!("文件路径包含非法 NUL 字节: {:?}", file_path),
        });
    }

    // 运行时用户授权覆盖：仅当"当前正在执行的工具"被用户明确授权时，
    // 才跳过路径安全检查。避免集合非空时全局绕过的安全隐患。
    //
    // v1.0.709 B2：在飞计数 ≥2 时保守降级——此时 `current_tool_name` 单槽位
    // 可能属于**另一个并行执行的**工具（或嵌套调用残留），命中
    // `runtime_overrides` 无法证明是「当前这个工具」被授权，必须走严格
    // 分支（宁误拒不越权）。单条在飞时槽位可信，保持原宽松语义。
    let in_flight = context
        .tool_exec_inflight
        .load(std::sync::atomic::Ordering::Acquire);
    let single_tool_in_flight = in_flight <= 1;
    let current_tool = context
        .current_tool_name
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let is_current_tool_approved = current_tool
        .as_ref()
        .map(|name| {
            context
                .runtime_overrides
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains(name)
        })
        .unwrap_or(false)
        && single_tool_in_flight;
    if is_current_tool_approved {
        // 已授权工具仍保留路径遍历和受保护文件检查，防止安全绕过
        let path = Path::new(file_path);
        let working_dir = PathBuf::from(&context.working_dir);

        // 保留路径遍历检查（即使已授权，也不允许 .. 组件）
        if path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(ToolError::PermissionDenied(format!(
                "路径遍历不允许: {}",
                file_path
            )));
        }

        let full_path = if path.is_absolute() {
            normalize_path(path)
        } else {
            normalize_path(&working_dir.join(path))
        };

        // 保留受保护文件检查（防止授权工具读取 .env、.ssh 等敏感文件）
        // 已授权工具允许读取项目根目录外的文件，但项目根目录内的文件仍需检查受保护文件列表
        //
        // v1.0.437：全权（full）模式放行受保护文件检查 —— 用户已授权信任本项目环境，
        // 再拦 .env 只会让排查配置反复失败。路径遍历防护不受影响（见上方检查）。
        let full_permission = context
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";
        let root_normalized = strip_verbatim_prefix(&normalize_path(&working_dir));
        let full_path_normalized = strip_verbatim_prefix(&full_path);
        if let Some(relative_to_root) = strip_prefix_compat(&full_path_normalized, &root_normalized)
        {
            let relative_str = relative_to_root.to_string_lossy().replace('\\', "/");
            if ToolExecutor::is_protected_file_hit(
                full_permission,
                &context.protected_files,
                &relative_str,
            ) && !context.is_path_allowlisted(&full_path.to_string_lossy())
            {
                return Err(ToolError::PermissionDenied(format!(
                    "访问受保护文件被拒绝: {}",
                    file_path
                )));
            }
        }
        // 项目根目录外的文件不受保护文件限制，已授权工具可以访问

        return Ok(full_path);
    }

    let path = Path::new(file_path);
    let working_dir = PathBuf::from(&context.working_dir);

    // 全权（full）模式：允许访问项目根目录以外的文件（读/改沙箱外普通文件），
    // 但始终保留路径遍历与安全受保护文件检查，不因全权突破这两道底线。
    let is_full = context
        .permission_mode
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_str()
        == "full";

    // 处理绝对路径：如果在 working_dir 内，转为相对路径；否则拒绝（全权模式除外）
    // 使用 strip_verbatim_prefix 去除 Windows UNC 前缀（\\?\），
    // 解决 canonicalize 返回的 verbatim 路径与模型提供的普通绝对路径不匹配的问题
    if path.is_absolute() {
        let mut normalized_working = strip_verbatim_prefix(&normalize_path(&working_dir));
        // v1.0.540（TUI 实测「read_file 用绝对路径必失败」）：working_dir 为 "."/空
        // 时 normalize 后根退化为**空路径**——空根下 path_lexically_within 对一切
        // 绝对路径真空为真、strip_prefix 结果仍是绝对路径，随即命中下方 R13 防递归
        // 闸门（「工作目录配置异常」）被硬拒：项目内绝对路径读取无条件失败。相对
        // 路径分支对 "." 是按进程 cwd 解析的，绝对路径这里对齐同一基准：空根 →
        // 用进程 cwd 当根（GUI 在 project_root 未配置时同样回退 "."，一并修复）。
        // cwd 都拿不到时保持空根，让 R13 闸门继续兜底真正异常的配置。
        if normalized_working.as_os_str().is_empty() {
            normalized_working = strip_verbatim_prefix(&normalize_path(
                &std::env::current_dir().unwrap_or_default(),
            ));
        }
        let normalized_path = strip_verbatim_prefix(&normalize_path(path));
        if path_lexically_within(&normalized_path, &normalized_working) {
            // 绝对路径在项目根目录内，转为相对路径继续处理。
            // 必须用 strip_prefix_compat：原生 strip_prefix 大小写敏感，
            // 会与 path_lexically_within 的口径不一致而误报「路径转换失败」。
            let relative =
                strip_prefix_compat(&normalized_path, &normalized_working).ok_or_else(|| {
                    ToolError::PermissionDenied(format!("路径转换失败: {}", file_path))
                })?;
            // 用相对路径继续后续校验
            let relative_str = relative.to_string_lossy().to_string();

            // R13-DEEP-004：**本函数的终止条件**（务必保留）
            //
            // 下面这行 `resolve_path(&relative_str, context)` 是**自递归**：
            // 只有当 `relative_str` 不再是绝对路径时，第二轮才会走到
            // 本函数末尾的「相对路径分支」并真正返回。
            //
            // 崩溃机制（实测 STATUS_STACK_OVERFLOW，整个进程死）：
            //   working_dir = "."（ToolContext::default() 的默认值，
            //   GUI lib.rs:1062 在 project_root 未配置时同样回退为 "."）
            //   → normalize_path(".") 过滤掉 CurDir → root 退化为空路径
            //   → path_lexically_within(abs, "") 空真返回 true
            //   → abs.strip_prefix("") 成功，且结果仍是**同一个绝对路径**
            //   → 递归自调用，参数逐次完全相同 → 永不终止 → 爆栈。
            //
            // 所以「strip 后仍是绝对路径」这一情形必须显式拒绝：它既无法
            // 通过递归收敛，也不该被放行（配置已不可信）。
            if Path::new(&relative_str).is_absolute() {
                return Err(ToolError::PermissionDenied(format!(
                    "工作目录配置异常（规范化后为空），无法安全解析绝对路径: {}",
                    file_path
                )));
            }

            return resolve_path(&relative_str, context);
        } else if is_full {
            // 全权模式：放行项目根目录外的绝对路径，且（v1.0.437）
            // 项目根目录内的受保护文件检查同样放行 —— 用户已显式授权信任本环境，
            // 再拦 .env 只会让「排查配置」这类只读操作反复失败。
            // 但绝对路径的路径遍历（..）绝不因全权放开。
            if path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(ToolError::PermissionDenied(format!(
                    "路径遍历不允许: {}",
                    file_path
                )));
            }
            return Ok(normalize_path(path));
        } else {
            // v1.0.438：沙箱（项目根目录）外的路径**不是**直接失败。
            //
            // 用户诉求：「如果是沙箱外的文件，不管是读还是写，都不能直接失败，
            // 全权情况下要直接允许，其它情况下则弹出权限请求。」
            //
            // 本分支即「非全权」情形 —— 返回 `PermissionDenied` 会被 Agent 的
            // `is_permission_denial` 捕获 → `pending_permission_denied` 入队 →
            // 弹出权限对话框（不允许 / 本次允许 / 加入白名单）。用户批准后
            // 该工具名进入 `runtime_overrides`，重跑时走上面「已授权工具」分支，
            // 不再受项目根目录限制。
            //
            // 报错文案必须可行动 —— 用户要决定「放行这个文件还是整个工具」，
            // 含糊的「不允许」只会让人反复重试。
            return Err(ToolError::PermissionDenied(format!(
                "目标路径在项目根目录之外（沙箱外）: {}\n\
                 项目根目录: {}\n\
                 处理方式：请在权限对话框中选择「本次允许」或「加入白名单」后重试；\
                 若该路径是本任务的常规依赖（如项目引用的外部配置、日志、构建产物），\
                 建议用「加入白名单」并填入该路径，避免每次都要确认。",
                file_path,
                working_dir.display()
            )));
        }
    }

    // 拒绝路径遍历（.. 作为路径组件，而非文件名中的子串）
    // 跨平台：Path::components() 在 Windows 上也正确识别 .. 组件（含反斜杠路径）
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(ToolError::PermissionDenied(format!(
            "路径遍历不允许: {}",
            file_path
        )));
    }

    let mut full_path = normalize_path(&working_dir.join(path));
    let root_normalized = normalize_path(&working_dir);
    // normalize_path 会丢弃 CurDir：`working_dir="."` + `path="."` 会得到空路径，
    // 导致 list_directory 报 `无法访问路径 ''`（会话 B 事件日志实证）。
    // 只把空结果回退为 "."，不改动 root_normalized 的既有语义
    // （空根在 path_lexically_within 里是"真空真"的兜底，不能被替换成绝对 cwd）。
    if full_path.as_os_str().is_empty() {
        full_path = PathBuf::from(".");
    }

    // 验证解析后的路径仍在工作目录内
    if !path_lexically_within(&full_path, &root_normalized) {
        return Err(ToolError::PermissionDenied(format!(
            "路径超出项目范围: {}",
            file_path
        )));
    }

    // 二次校验：解析符号链接后确认路径仍在工作目录内
    // lexical starts_with 可被工作目录内的符号链接绕过（指向外部）
    match std::fs::canonicalize(&full_path) {
        Ok(canonical_full) => match std::fs::canonicalize(&root_normalized) {
            Ok(canonical_root) => {
                if !path_lexically_within(&canonical_full, &canonical_root) {
                    return Err(ToolError::PermissionDenied(format!(
                        "路径（经符号链接解析后）超出项目范围: {}",
                        file_path
                    )));
                }
            }
            Err(e) => {
                warn!(
                    "无法 canonicalize 工作目录 '{}': {}",
                    root_normalized.display(),
                    e
                );
            }
        },
        Err(e) => {
            // 目标尚不存在（新建文件/目录场景）：词法校验可被工作目录内指向外部的
            // 符号链接目录绕过（如 workdir/link -> /etc，写 link/sub/new.txt 会写到外部）。
            // 此时 canonicalize 无法直接解析目标，改为向上查找"最深存在的祖先"并解析，
            // 校验其真实路径仍位于工作目录内。working_dir 本身必然存在，故最终必能找到祖先。
            let mut ancestor = full_path.as_path();
            let mut found_existing = false;
            loop {
                match std::fs::canonicalize(ancestor) {
                    Ok(canon_ancestor) => {
                        if let Ok(canonical_root) = std::fs::canonicalize(&root_normalized) {
                            if !path_lexically_within(&canon_ancestor, &canonical_root) {
                                return Err(ToolError::PermissionDenied(format!(
                                    "路径（经符号链接解析后）超出项目范围: {}",
                                    file_path
                                )));
                            }
                        }
                        found_existing = true;
                        break;
                    }
                    Err(_) => match ancestor.parent() {
                        Some(parent) if parent != ancestor => ancestor = parent,
                        _ => break,
                    },
                }
            }
            if !found_existing {
                warn!(
                    "无法 canonicalize '{}'（路径及祖先均不存在）: {}",
                    full_path.display(),
                    e
                );
            }
        }
    }

    // 检查受保护文件列表（防止 AI 读取 .env、.ssh 等敏感文件）
    // v1.0.437：全权模式放行（见 is_protected_file_hit 的完整理由）
    let full_permission = context
        .permission_mode
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_str()
        == "full";
    let relative_to_root = strip_prefix_compat(&full_path, &root_normalized)
        .unwrap_or_else(|| full_path.clone())
        .to_string_lossy()
        .replace('\\', "/");
    if ToolExecutor::is_protected_file_hit(
        full_permission,
        &context.protected_files,
        &relative_to_root,
    ) && !context.is_path_allowlisted(&full_path.to_string_lossy())
    {
        return Err(ToolError::PermissionDenied(format!(
            "访问受保护文件被拒绝: {}",
            file_path
        )));
    }

    Ok(full_path)
}

/// Windows + Git Bash 的 `/tmp` 路径映射（读取用；Unix 原样返回 `None`）。
///
/// Git Bash 把 `/tmp` 挂到 `%TEMP%`（实测 `C:\Users\<user>\AppData\Local\Temp`，
/// `cygpath -w /tmp` 同结果）。Rust 标准库在 Windows 上却会把 `/tmp/x` 解析到
/// **当前工作盘根** `D:\tmp\x`，导致 `run_command` 写入 `/tmp/x` 后
/// `read_file("/tmp/x")` 永远找不到（2026-12-19 13:15 会话反复踩中）。
/// 只做读取映射；写入/编辑仍走 [`resolve_path`] 的围栏与审批。
fn map_git_bash_tmp_path(file_path: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let trimmed = file_path.trim();
        let temp = std::env::temp_dir();
        if trimmed == "/tmp" || trimmed == "/tmp/" {
            return Some(temp);
        }
        if let Some(rest) = trimmed.strip_prefix("/tmp/") {
            if rest.is_empty() {
                return Some(temp);
            }
            // 保留子路径（`/tmp/a/b.log`），逐段 join 而非把 `/` 解释成根
            let mut mapped = temp;
            for part in rest.split('/').filter(|p| !p.is_empty()) {
                mapped.push(part);
            }
            return Some(mapped);
        }
        let _ = temp;
        None
    }
    #[cfg(not(windows))]
    {
        let _ = file_path;
        None
    }
}

/// 只读工具（read_file / list_directory / search_files）的路径解析。
///
/// 参考 DSH `dsh-fs-sandbox` / `dsh-tool-fs` 的权限模型（2026-12-19）：
/// **文件沙箱只约束写入类操作，读取保持不受项目根限制**（read-only 模式拒绝的是
/// 一切 mutation，读取/list/stat 照常工作；workspace-write 也只围写）。旧实现让
/// 读工具与 `edit_file` 共用 [`resolve_path`]，读到项目根外路径（或 Windows 下
/// `/tmp/...` 这种被解析到项目根外的路径）就返回 `PermissionDenied`，AgentLoop
/// 把它当「需要用户审批」弹窗——2026-12-19 13:15 会话实证：推荐模式下
/// `read_file "/tmp/ws_test.log"` 被「路径超出项目范围」拦下并弹出审批条，用户
/// 被迫点「始终允许」写入 trusted_tools.json。
///
/// 语义：
/// - 相对路径按 `context.working_dir` 解析；绝对路径原样规范化（去 verbatim 前缀）；
/// - 读路径**不**要求位于项目根内，也不再因 `..` 弹审批（与 DSH 读取不围栏一致）；
/// - 仍保留 NUL 拒绝与受保护文件（`.env` 等）底线；`full` 模式放行受保护文件
///   （与 `resolve_path` 的 v1.0.437 口径一致）；
/// - 写入/编辑仍走 [`resolve_path`]（保留项目根围栏与审批流）。
pub(crate) fn resolve_read_path(file_path: &str, context: &ToolContext) -> ToolResult<PathBuf> {
    if file_path.contains('\0') {
        return Err(ToolError::InvalidArguments {
            tool: "resolve_path".to_string(),
            message: format!("文件路径包含非法 NUL 字节: {:?}", file_path),
        });
    }

    let path = Path::new(file_path);
    let working_dir = PathBuf::from(&context.working_dir);
    let base = if working_dir.as_os_str().is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        working_dir.clone()
    };
    // Windows + Git Bash（默认 shell）：`run_command` 把 `/tmp/x.log` 写到 Git Bash 的
    // 临时目录（= `%TEMP%`），而 Rust `Path` 会把 `/tmp/x.log` 当成当前盘根下的
    // `D:\tmp\x.log`。2026-12-19 13:15 会话实证：模型用后台命令重定向
    // `> /tmp/ws_test.log`，再 `read_file("/tmp/ws_test.log")` 却拿到
    // `D:\tmp\ws_test.log` 不存在，反复用 bash 读日志。这里按 Git Bash 语义映射，
    // 让跨工具路径一致（DSH 的 fs 后端同样由同一执行世界解析路径）。
    let posix_temp = map_git_bash_tmp_path(file_path);
    let full_path = if let Some(temp_path) = posix_temp {
        strip_verbatim_prefix(&normalize_path(&temp_path))
    } else if path.is_absolute() {
        strip_verbatim_prefix(&normalize_path(path))
    } else {
        let joined = normalize_path(&base.join(path));
        if joined.as_os_str().is_empty() {
            base
        } else {
            strip_verbatim_prefix(&joined)
        }
    };

    // 受保护文件底线：与 resolve_path 同口径（按相对项目根的路径比较；full 放行）
    let full_permission = context
        .permission_mode
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_str()
        == "full";
    if !full_permission {
        let root_normalized = strip_verbatim_prefix(&normalize_path(&working_dir));
        let relative_to_root = strip_prefix_compat(&full_path, &root_normalized)
            .unwrap_or_else(|| full_path.clone())
            .to_string_lossy()
            .replace('\\', "/");
        if ToolExecutor::is_protected_file_hit(false, &context.protected_files, &relative_to_root)
            && !context.is_path_allowlisted(&full_path.to_string_lossy())
        {
            return Err(ToolError::PermissionDenied(format!(
                "访问受保护文件被拒绝: {}",
                file_path
            )));
        }
    }

    Ok(full_path)
}
