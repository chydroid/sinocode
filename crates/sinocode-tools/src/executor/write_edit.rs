// =============================================================================
// SinoCode Tools - 工具执行器：write_file / edit_file 与编辑辅助
// =============================================================================

use super::*;

/// 执行 write_file 的**全文覆盖/新建**路径（v1.0.655 起并入 edit_file）。
///
/// 参数: file_path (必须), content (必须)
///
/// 本函数原为独立的 `write_file` 工具实现；v1.0.655 把 `write_file` 收编进
/// `edit_file` 后，成为 `execute_edit_file` 的参数形态分流里「有 content」
/// 分支的执行体。工具名统一为 `edit_file`，回执与错误信息里的工具名
/// 也随之归一。
pub(super) async fn execute_edit_file_full_content(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_path_arg(args, "edit_file")?;
    let content = get_string_arg(args, "content").map_err(|_| ToolError::InvalidArguments {
        tool: "edit_file".to_string(),
        message: "缺少必需参数 content（全文覆盖/新建路径）".to_string(),
    })?;

    let full_path = resolve_path(file_path, context)?;

    // 自动创建父目录
    //
    // v1.0.426：`create_dir_all` 的失败信息必须区分两种截然不同的情况。
    //
    // 【实测事故】模型想写 `E:/proj/testtemp/probe.php`，而 `testtemp` 是一个
    // **已存在的文件**（项目遗留物）。此时 `create_dir_all(testtemp)` 返回
    // `AlreadyExists`，经 `io_error_reason` 映射成「目标已存在」——
    // 这个措辞让模型完全无法定位：它以为目标文件已存在，于是换文件名重试，
    // 反复失败。真实语义是「父路径被一个同名文件占住了，建不了目录」。
    //
    // 故此处显式探测父路径是否被文件占用，给出可直接行动的诊断。
    if let Some(parent) = full_path.parent() {
        if let Ok(meta) = tokio::fs::metadata(parent).await {
            if !meta.is_dir() {
                return Err(ToolError::ExecutionFailed {
                    tool: "edit_file".to_string(),
                    message: format!(
                        "无法创建目录：路径 '{}' 已存在但它是一个**文件**，不是目录。\
                         请改用其他目录名（如{}_probe），或先删除/重命名该文件。",
                        parent.display(),
                        parent
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "tmp".to_string())
                    ),
                });
            }
        }
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: format!("创建目录 失败: {}", io_error_reason(&e)),
            })?;
    }

    // 写入文件（Bug High 修复：原子写入，避免崩溃时留下半截文件）
    //
    // v1.0.543：写前尽力读取旧内容，用于结果里附变更 diff。界面（TUI 工具
    // 卡片 / REPL 执行后输出）要像 Claude Code 那样直接显示改了什么，而
    // write_file 此前只回一句「成功写入文件」，界面拿不到任何变更信息。
    // 读取失败（新文件 / 无权限 / 超大文件）一律当作「无旧内容」，
    // 绝不影响写入本身——diff 只是展示，不是写入的前置条件。
    let (previous, mut encoding, mut has_bom) = read_previous_for_write(&full_path).await;
    // 新建文件的编码按扩展名默认：PowerShell 5.1 按 ANSI 解码无 BOM 的 UTF-8，
    // 含中文的 .ps1 会输出乱码（实测码点全错）。.ps1 默认带 BOM；.bat/.cmd 用 GBK。
    if previous.is_empty() {
        let (enc, bom) = default_encoding_for_new_file(&full_path, content);
        encoding = enc;
        has_bom = bom;
    }

    // 覆盖既有文件时沿用原编码与 BOM（与 edit_file 的 H2 编码对称修复一致）。
    //
    // 2026-11-21 实测缺陷：此前直接写 `content.as_bytes()`，于是
    // UTF-8 BOM 被静默丢弃、GBK 文件被转成 UTF-8——原编辑器/编译器再按 GBK
    // 打开就是乱码（「你好世界」→「浣犲ソ涓栫晫」）。新建文件仍按 UTF-8 无 BOM。
    let (bytes, encoding_lossless) = crate::encode_with_encoding(content, encoding, has_bom);
    crate::atomic_write_file(&full_path, &bytes)
        .await
        // v1.0.437：权限不足转 PermissionDenied → 触发用户授权对话框
        .map_err(|e| file_io_error("edit_file", "写入文件", &full_path.to_string_lossy(), &e))?;

    // 写入成功：更新文件内容指纹，避免后续 multi_edit 误报过期
    record_file_fingerprint(context, &full_path, content);

    let (diff, added, removed) = generate_edit_diff_with_stats(&previous, content, 30);
    let encoding_label = match encoding {
        crate::FileEncoding::Utf8 if has_bom => "UTF-8(BOM)",
        crate::FileEncoding::Utf8 => "UTF-8",
        crate::FileEncoding::Legacy(enc) => enc.name(),
    };
    let mut receipt = format!(
        "成功写入文件: {}\n{}\n编码: {}\n\n--- 变更 diff ---\n{}",
        full_path.display(),
        crate::diff_view::format_change_stats(added, removed),
        encoding_label,
        diff
    );
    if !encoding_lossless {
        // Legacy 编码无法表示内容中的部分字符：encoding_rs 已写成 `&#NNNN;`
        // 实体，文件内容与模型给的并不一致。必须显式告知，否则模型会基于
        // 「写入成功」继续，用户拿到的却是被转义的源码。
        receipt.push_str(
            "\n\n[编码警告] 文件原编码无法表示内容中的部分字符，这些字符已被写成 \
             `&#NNNN;` 数字实体，文本并非原样。如需保留原文，请把文件转为 UTF-8 后重写。",
        );
    }
    // 新建校验/探针脚本：轻量提示复用与清理，不做硬阻断。
    if previous.is_empty() {
        if let Some(note) = scratch_script_note(&full_path) {
            receipt.push_str(note);
        }
    }
    // 路径可见性提示：写进 AppData 等用户不易找到的目录时，明确告知实际落点。
    if let Some(note) = path_visibility_note(&full_path) {
        receipt.push_str(&note);
    }
    Ok(ToolExecutionResult::success("edit_file", receipt))
}

/// 写入用户不易找到的目录（如 AppData）时，附实际落点与桌面路径。
fn path_visibility_note(path: &std::path::Path) -> Option<String> {
    let lower = path.to_string_lossy().to_lowercase();
    if !lower.contains("\\appdata\\") && !lower.contains("/appdata/") {
        return None;
    }
    let desktop = dirs::desktop_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<无法确定>".to_string());
    Some(format!(
        "\n[路径提示] 文件实际位于 {}；用户桌面为 {}。\
         若让用户去桌面找，请改用桌面路径或明确告知实际位置。",
        path.display(),
        desktop
    ))
}

/// 新建的"校验/探针"脚本提示（会话 B 实证：check/validate/validate2 反复创建，
/// 真正的修复脚本从未执行）。只对新建文件、且文件名像临时脚本时提示。
fn scratch_script_note(path: &std::path::Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let stem_ok = [
        "check", "validate", "verify", "tmp", "test", "probe", "debug",
    ]
    .iter()
    .any(|p| name.starts_with(p));
    let ext_ok = [".ps1", ".bat", ".cmd", ".sh", ".py"]
        .iter()
        .any(|e| name.ends_with(e));
    if stem_ok && ext_ok {
        Some(
            "\n\n[临时脚本提示] 若这只是校验脚本，请复用同一个；\
             验证请用 `-File` 执行真实产物，结束前自行删除临时脚本。",
        )
    } else {
        None
    }
}

/// 变更 diff 的旧内容上限：超过就跳过 diff（避免把大文件读进内存再算 diff）。
const DIFF_PREVIOUS_CONTENT_LIMIT: u64 = 4 * 1024 * 1024;

/// 把被二次序列化成 JSON 字符串的 `edits` 归一为数组（必须在 schema 校验前生效）。
///
/// 【会话实证】session_202611060915358590001（2026-11-06 09:15）两次失败：模型把
/// `edits` 写成 `"[{\"old_str\":...}]"` 字符串，JSON Schema 直接报
/// `/edits: "..." is not of type "array"`，连 `parse_edit_requests` 都走不到。
/// 裸校验文案只说「不是数组」不说「你多包了一层引号」，模型据此反复重发。
/// 与 `normalize_edit_file_write_args` / `normalize_todo_write_args` 同口径：在
/// `execute_inner` 顶部的参数归一阶段就地拆包，不改变其它参数。
/// 只接受**能解析成数组**的字符串；其它形态原样交给 schema 报错。
pub fn normalize_edit_file_args(args: &serde_json::Value) -> Option<serde_json::Value> {
    let obj = args.as_object()?;
    let mut normalized = serde_json::Value::Object(obj.clone());
    let mut changed = false;

    // 1. edits 二次序列化成字符串时拆包回数组（见上方历史事故说明）。
    if let Some(s) = normalized.get("edits").and_then(|v| v.as_str()) {
        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(s) {
            normalized["edits"] = serde_json::Value::Array(arr);
            changed = true;
        }
    }

    // 2. 查找替换别名归一：old_string → old_str、new_string → new_str。
    //
    // v1.0.660 回归修复：schema 的 properties 与 anyOf 只声明标准名
    // （old_str + new_str）；v1.0.655 收编重写 edit_file schema 时丢掉了
    // 别名声明，`{"old_string":..,"new_string":..}` 既无法满足 anyOf、
    // 又会让执行器的 has_edit 漏判，从而被当成全文覆盖（数据丢失）。
    // 在归一阶段把别名就地改写成标准名后，schema 校验与执行器都只看到
    // 规范形态；get_old_str_arg 的别名兼容保留作脚本/嵌套调用的兜底。
    changed |= canonicalize_edit_aliases(&mut normalized);
    if let Some(items) = normalized.get_mut("edits").and_then(|v| v.as_array_mut()) {
        for item in items {
            changed |= canonicalize_edit_aliases(item);
        }
    }

    changed.then_some(normalized)
}

/// 把单个对象里的查找替换别名改写成标准名（就地）。
///
/// 只在存在 old 侧（old_str 或 old_string）时才处理，确保 `new_string` 单独
/// 出现时仍按「全文 content 别名」语义交给 `normalize_edit_file_write_args`，
/// 不被误当作查找替换的新内容。返回是否发生改写。
fn canonicalize_edit_aliases(value: &mut serde_json::Value) -> bool {
    let Some(map) = value.as_object_mut() else {
        return false;
    };
    if !map.contains_key("old_str") && !map.contains_key("old_string") {
        return false;
    }
    let mut changed = false;
    if !map.contains_key("old_str") {
        if let Some(v) = map.remove("old_string") {
            map.insert("old_str".to_string(), v);
            changed = true;
        }
    } else if map.remove("old_string").is_some() {
        changed = true;
    }
    if !map.contains_key("new_str") {
        if let Some(v) = map.remove("new_string") {
            map.insert("new_str".to_string(), v);
            changed = true;
        }
    } else if map.remove("new_string").is_some() {
        changed = true;
    }
    changed
}

/// 读取写入前的旧内容及其编码/BOM，供 diff 展示与**编码保真写回**共用。
///
/// 不存在/不可读/超大一律按「新文件」处理：空串 + UTF-8 + 无 BOM。
/// 超大文件不做编码探测是有意的：此时无法可靠判定原编码，宁可保持
/// 既有行为（UTF-8 直写），也不猜一个 Legacy 编码把整份文件写坏。
/// 新建文件时的默认编码（只对含非 ASCII 的内容生效）。
///
/// 实测：UTF-8 无 BOM 的中文 `.ps1` 被 PowerShell 5.1 按 GBK 解码，
/// 字符串字面量码点全错（4 个字变 6 个错误字符）。`.ps1` 默认 UTF-8+BOM；
/// `.bat/.cmd` 由 cmd.exe 按 OEM 代码页解析，默认 GBK。
fn default_encoding_for_new_file(
    path: &std::path::Path,
    content: &str,
) -> (crate::FileEncoding, bool) {
    if content.is_ascii() {
        return (crate::FileEncoding::Utf8, false);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "ps1" | "psm1" => (crate::FileEncoding::Utf8, true),
        "bat" | "cmd" => (crate::FileEncoding::Legacy(encoding_rs::GBK), false),
        _ => (crate::FileEncoding::Utf8, false),
    }
}

async fn read_previous_for_write(
    full_path: &std::path::Path,
) -> (String, crate::FileEncoding, bool) {
    let fresh = (String::new(), crate::FileEncoding::Utf8, false);
    match tokio::fs::metadata(full_path).await {
        Ok(meta) if meta.is_file() && meta.len() <= DIFF_PREVIOUS_CONTENT_LIMIT => {
            match tokio::fs::read(full_path).await {
                Ok(bytes) => crate::decode_with_encoding(&bytes),
                Err(_) => fresh,
            }
        }
        _ => fresh,
    }
}

/// edit_file：写文件统一入口（v1.0.655 合并 write_file 后）。
///
/// 参数形态分流：
/// - 有 `content` → 全文覆盖/新建路径（原 write_file 语义，自动 create_dir_all、
///   编码探测、BOM 保真、diff 生成）
/// - 有 `old_str`/`new_str` 或 `edits[]` → 查找替换路径（五层匹配、原子写盘、
///   patch metadata）
/// - 两者都传 → 报错（不静默取其一）
/// - 两者都未传 → 报错（教学正确形态）
///
/// 查找替换匹配优先级：① 逐字精确 ② 行尾容忍（LF/CRLF） ③ NFKC 模糊（全角字符/智能标点/
/// 行尾空白） ④ 整行空白容忍（区分大小写，保留命中行原缩进） ⑤ 字符级近似。
///
/// 批量语义对齐 Pi：所有编辑都对**原始内容**匹配（不是增量），每条必须唯一
/// （或显式 replace_all）、彼此不重叠；全部校验通过后才一次性原子写盘，
/// 避免「改了一半失败」的中间态。
/// 多处命中：start_line ±5 行窗口内取距离唯一最近的一处，或 replace_all=true 全换。
pub(super) async fn execute_edit_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // v1.0.655：参数形态分流。write_file 收编后，content 与 old_str/new_str/edits
    // 在同一工具下并存，按形态路由到各自执行体；两者混用即报错，不静默取其一。
    let has_content = args.get("content").is_some();
    // v1.0.660：别名 old_string 同样视为查找替换形态，否则 content 与
    // old_string/new_string 混用会被静默当成全文覆盖（应报错而非丢内容）
    // ——与 list_grep.rs 归一守卫的判定保持同一口径。
    let has_edit = args.get("old_str").is_some()
        || args.get("old_string").is_some()
        || args.get("new_str").is_some()
        || args.get("new_string").is_some()
        || args.get("edits").is_some();
    if has_content && has_edit {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: "不要同时传 content 与 old_str/new_str/edits：全文覆盖/新建只填 \
                      content（完整文件内容），查找替换只填 old_str + new_str（单编辑）\
                      或 edits[]（批量）。两者语义互斥，混用会导致结果不可预期。"
                .to_string(),
        });
    }
    if has_content {
        return execute_edit_file_full_content(args, context).await;
    }

    let file_path = get_path_arg(args, "edit_file")?;
    let requests = match parse_edit_requests(args) {
        Ok(v) => v,
        Err(e) => {
            let err = match (e, resolve_path(file_path, context)) {
                (ToolError::InvalidArguments { tool, message }, Ok(full_path))
                    if message.starts_with("缺少必需参数 old_str")
                        && !has_file_been_read(context, &full_path) =>
                {
                    ToolError::InvalidArguments {
                        tool,
                        message: format!("{}{}", message, read_first_hint(context, &full_path)),
                    }
                }
                (e, _) => e,
            };
            return Err(err);
        }
    };
    let multi = requests.len() > 1;

    let full_path = resolve_path(file_path, context)?;
    let (content, file_encoding, has_bom) = match read_file_for_edit(&full_path).await {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let suggestions = find_similar_files_deep(&full_path, &context.working_dir);
            let anchor = deepest_existing_ancestor(&full_path)
                .or_else(|| deepest_existing_ancestor(std::path::Path::new(&context.working_dir)))
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| context.working_dir.clone());
            let mut msg = if suggestions.is_empty() {
                format!(
                    "文件 '{}' 不存在，且未找到相似文件。请先用 list_directory 查看 '{}' 或 glob 搜索真实文件名，不要臆造路径。",
                    full_path.display(), anchor
                )
            } else {
                format!(
                    "文件 '{}' 不存在。你是否想找:\n{}\n若都不是，请 list_directory '{}' 或 glob 搜索后重试。",
                    full_path.display(),
                    suggestions.join("\n"),
                    anchor
                )
            };
            msg.push_str(&path_correction_hint(&full_path));
            return Err(ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: msg,
            });
        }
        Err(e) => {
            // v1.0.437：权限不足转 PermissionDenied → 触发用户授权对话框
            return Err(file_io_error(
                "edit_file",
                "读取文件",
                &full_path.to_string_lossy(),
                &e,
            ));
        }
    };

    let file_was_stale = is_file_content_stale(context, &full_path, &content);

    // 文件主流换行：CRLF 占多数时按 CRLF 匹配/写回
    let lf_total = content.bytes().filter(|b| *b == b'\n').count();
    let crlf_count = content.matches("\r\n").count();
    let use_crlf = crlf_count > 0 && crlf_count >= lf_total - crlf_count;

    let mut selected: Vec<SelectedEdit> = Vec::new();
    for (idx, req) in requests.iter().enumerate() {
        let prefix = if multi {
            format!("edits[{}] ", idx)
        } else {
            String::new()
        };
        let (spans, mode) = find_edit_matches(&content, &req.old_str, use_crlf);
        if spans.is_empty() {
            let mut msg = format!(
                "{}未找到 old_str（0 处匹配）。请先 read_file \"{}\" 获取最新内容，复制逐字一致的文本（含缩进、换行）后重试；多行片段换行符需与文件一致；也可用更长上下文或 start_line 定位。",
                prefix,
                full_path.display()
            );
            msg = append_not_found_hints(
                msg,
                &content,
                &req.old_str,
                &full_path,
                context,
                file_was_stale,
                req.start_line,
            );
            return Err(ToolError::ExecutionFailed {
                tool: "edit_file".to_string(),
                message: msg,
            });
        }
        match select_spans_for_request(&spans, req.start_line, req.replace_all) {
            Ok(chosen) => {
                for span in chosen {
                    selected.push(SelectedEdit {
                        request_index: idx,
                        span,
                        mode,
                        new_str: req.new_str.clone(),
                    });
                }
            }
            Err(detail) => {
                return Err(ToolError::InvalidArguments {
                    tool: "edit_file".to_string(),
                    message: format!("{prefix}{detail}"),
                });
            }
        }
    }

    // 批量编辑：按原文位置排序后校验互不重叠（同一处被两条编辑命中即视为重叠）。
    selected.sort_by(|a, b| {
        a.span
            .start
            .cmp(&b.span.start)
            .then(a.span.end.cmp(&b.span.end))
    });
    for pair in selected.windows(2) {
        if pair[0].span.end > pair[1].span.start {
            return Err(ToolError::InvalidArguments {
                tool: "edit_file".to_string(),
                message: format!(
                    "edits[{}] 与 edits[{}] 的匹配区间重叠（第 {} 行 / 第 {} 行）。每条编辑必须作用于互不重叠的片段；相邻改动请合并为一条编辑。",
                    pair[0].request_index,
                    pair[1].request_index,
                    pair[0].span.line,
                    pair[1].span.line
                ),
            });
        }
    }

    let mut new_content = String::with_capacity(content.len() + 64);
    let mut cursor = 0usize;
    for edit in &selected {
        new_content.push_str(&content[cursor..edit.span.start]);
        let repl = match edit.mode {
            MatchMode::LineTolerant => {
                build_line_tolerant_replacement(&content, &edit.span, &edit.new_str)
            }
            _ => edit.new_str.clone(),
        };
        // 换行符按**命中区间自身**的 EOL 决定，而不是全文件多数派：
        // 混合换行文件里把 LF 段落改成 CRLF 会凭空制造整段 diff，
        // 也会让「只改一行」的编辑污染同段其余行（2026-11-21 压测发现）。
        // 区间内没有换行（单行编辑）时才回落到全文件多数派。
        let repl_crlf = span_prefers_crlf(&content, &edit.span, use_crlf);
        new_content.push_str(&adapt_eol(&repl, repl_crlf));
        cursor = edit.span.end;
    }
    new_content.push_str(&content[cursor..]);

    if new_content == content {
        return Err(ToolError::ExecutionFailed {
            tool: "edit_file".to_string(),
            message: "编辑未产生任何变化：替换后的内容与原文完全相同。请核对 old_str/new_str 是否真的不同（可能只是空白或全角差异被归一化掉了）。".to_string(),
        });
    }

    let encoding_lossless = write_edit_file_with_encoding(
        "edit_file",
        &full_path,
        &new_content,
        file_encoding,
        has_bom,
        context,
    )?;

    let changed_lines = selected
        .iter()
        .map(|e| e.span.line.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut summary = format!("文件: {}\n替换: {} 处", full_path.display(), selected.len());
    if multi {
        summary.push_str(&format!("（{} 条编辑）", requests.len()));
    }
    // 统计行放在 diff 段之前：界面要显示「Added N lines, removed M lines」，
    // 而 diff 段本身有 30 行截断预算，不能靠数它反推真实改动量。
    let (diff, added, removed) = generate_edit_diff_with_stats(&content, &new_content, 30);
    summary.push_str(&format!(
        "\n编辑行: {}\n{}\n\n--- 变更 diff ---\n{}",
        changed_lines,
        crate::diff_view::format_change_stats(added, removed),
        diff
    ));

    let mut modes: Vec<MatchMode> = selected.iter().map(|e| e.mode).collect();
    modes.sort();
    modes.dedup();
    for mode in modes {
        match mode {
            MatchMode::Exact => {}
            MatchMode::Eol => summary.push_str("\n[容错匹配] 已自动兼容换行符差异（LF/CRLF）。"),
            MatchMode::Fuzzy => summary.push_str(
                "\n[容错匹配] 已按 NFKC 归一化（全角字符/智能标点/行尾空白）完成替换，匹配区间外的字节保持原样。",
            ),
            MatchMode::LineTolerant => summary.push_str(
                "\n[容错匹配] 已忽略整行首尾空白并保留原缩进完成替换，请以本结果为准。",
            ),
            MatchMode::NearMiss => summary.push_str(
                "\n[近似匹配] old_str 与文件仅有少量字符差异（逐行差异见上方 diff），已按文件真实内容定位并替换。若替换位置不符合预期，请立即核对 diff 并回改。",
            ),
        }
    }
    if let Some(first) = selected.first() {
        let start_ln = first.span.line;
        let end_ln = start_ln + replacement_line_count(first, &content).saturating_sub(1);
        let context_block = extract_edit_context(&new_content, start_ln, end_ln, 3);
        if !context_block.is_empty() {
            summary.push_str(&format!(
                "\n--- 编辑后上下文 (第 {} 行) ---\n{}",
                start_ln, context_block
            ));
        }
    }
    if file_was_stale {
        summary.push_str("\n[过期提示] 文件此前已被外部修改，本次基于磁盘最新内容编辑。");
    }
    if !encoding_lossless {
        summary.push_str(
            "\n[编码警告] 文件原编码无法表示新内容中的部分字符，这些字符已被写成 \
             `&#NNNN;` 数字实体，文本并非原样。如需保留原文，请把文件转为 UTF-8 后重写。",
        );
    }

    let mut result = ToolExecutionResult::success("edit_file", summary);
    // 结构化 patch 供 UI/审计/回滚使用（不进模型可见内容，避免重复占 token）
    result.metadata.insert(
        "patch".to_string(),
        generate_unified_patch(&full_path, &content, &new_content),
    );
    result.metadata.insert(
        "changed_lines".to_string(),
        selected
            .iter()
            .map(|e| e.span.line.to_string())
            .collect::<Vec<_>>()
            .join(","),
    );
    if let Some(pos) = first_diff_pos(&content, &new_content) {
        result.metadata.insert(
            "first_changed_line".to_string(),
            byte_pos_to_line(&content, pos).to_string(),
        );
    }
    Ok(result)
}

/// 单条编辑请求（单编辑参数或 `edits[]` 的一项）
struct EditRequest {
    old_str: String,
    new_str: String,
    start_line: Option<usize>,
    replace_all: bool,
}

/// 已选定、待应用的编辑（span 为原文坐标）
struct SelectedEdit {
    /// 来源请求下标（单编辑恒为 0，用于重叠报错定位）
    request_index: usize,
    span: EditSpan,
    mode: MatchMode,
    new_str: String,
}

/// 匹配方式（决定替换文本是否重排缩进，以及结果里的容错提示）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchMode {
    Exact,
    Eol,
    Fuzzy,
    LineTolerant,
    NearMiss,
}

/// 单次批量编辑的条数上限：防止模型一次塞入几百条把单次调用拖成批量重写。
const MAX_BATCH_EDITS: usize = 50;

/// 解析编辑请求：优先 `edits[]`，否则按单编辑参数读取。
fn parse_edit_requests(args: &serde_json::Value) -> ToolResult<Vec<EditRequest>> {
    let Some(edits_val) = args.get("edits") else {
        let request = EditRequest {
            old_str: get_old_str_arg(args, "edit_file")?.to_string(),
            new_str: get_new_str_arg(args, "edit_file")?.to_string(),
            start_line: get_optional_u64_arg(args, "start_line").map(|n| n as usize),
            replace_all: args
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        validate_edit_request(&request, None)?;
        return Ok(vec![request]);
    };

    // 两种形态混用时，若顶层 old_str/new_str 与 edits[0] **逐字一致**，属于模型把
    // 同一条单编辑重复写了两遍（2026-12-28 17:14 会话实证），语义毫无歧义，直接
    // 忽略冗余顶层字段执行 edits；若内容不一致（真有歧义）才明确报错。
    let top_old = args
        .get("old_str")
        .or_else(|| args.get("old_string"))
        .and_then(|v| v.as_str());
    let top_new = args
        .get("new_str")
        .or_else(|| args.get("new_string"))
        .and_then(|v| v.as_str());
    if top_old.is_some() || top_new.is_some() {
        let first = edits_val.as_array().and_then(|arr| arr.first());
        let first_old = first
            .and_then(|item| item.get("old_str").or_else(|| item.get("old_string")))
            .and_then(|v| v.as_str());
        let first_new = first
            .and_then(|item| item.get("new_str").or_else(|| item.get("new_string")))
            .and_then(|v| v.as_str());
        let old_matches = top_old.is_none_or(|o| first_old == Some(o));
        let new_matches = top_new.is_none_or(|n| first_new == Some(n));
        if !(old_matches && new_matches) {
            return Err(ToolError::InvalidArguments {
                tool: "edit_file".to_string(),
                message: "不要同时传不同的 edits[] 和 old_str/new_str：多编辑只填 edits[]，单编辑只填 old_str + new_str。".to_string(),
            });
        }
    }

    // v1.0.555：模型偶发把 edits 数组**二次序列化**成 JSON 字符串
    // （会话实证 session_202611060915358590001 两次：
    // `"edits": "[{\"old_str\":...}]"`，schema 校验报
    // `/edits: "..." is not of type "array"`，模型看不懂裸校验文案便反复重发）。
    // 与 run_subagents_parallel 的 tasks 字符串容错同口径：解析成功即按数组处理，
    // 解析失败仍回原本的类型错误（不吞掉真正畸形的值）。
    let edits_array: Vec<serde_json::Value> = match edits_val {
        serde_json::Value::Array(arr) => arr.clone(),
        serde_json::Value::String(s) => match serde_json::from_str::<Vec<serde_json::Value>>(s) {
            Ok(arr) => arr,
            Err(_) => {
                return Err(ToolError::InvalidArguments {
                    tool: "edit_file".to_string(),
                    message: format!(
                        "edits 是字符串但无法 parse 为 JSON 数组（前 100 字符：{}）。正确形态: {{\"file_path\": \"...\", \"edits\": [{{\"old_str\": \"旧片段\", \"new_str\": \"新片段\"}}]}}",
                        s.chars().take(100).collect::<String>()
                    ),
                })
            }
        },
        _ => {
            return Err(ToolError::InvalidArguments {
                tool: "edit_file".to_string(),
                message: "edits 必须是数组。正确形态: {\"file_path\": \"...\", \"edits\": [{\"old_str\": \"旧片段\", \"new_str\": \"新片段\"}]}".to_string(),
            })
        }
    };
    let arr = &edits_array;
    if arr.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: "edits 不能为空数组：一次至少给一条编辑。".to_string(),
        });
    }
    if arr.len() > MAX_BATCH_EDITS {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: format!(
                "edits 一次最多 {} 条（本次 {} 条）。请拆成多次调用，或改用 edit_file 的 content 参数整体重写。",
                MAX_BATCH_EDITS,
                arr.len()
            ),
        });
    }

    let mut requests = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let old_str = item
            .get("old_str")
            .or_else(|| item.get("old_string"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArguments {
                tool: "edit_file".to_string(),
                message: format!(
                    "edits[{}] 缺少 old_str（或 old_string）：每条编辑都需要旧片段来定位。正确形态: {{\"edits\": [{{\"old_str\": \"旧片段\", \"new_str\": \"新片段\"}}]}}",
                    idx
                ),
            })?;
        let new_str = item
            .get("new_str")
            .or_else(|| item.get("new_string"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArguments {
                tool: "edit_file".to_string(),
                message: format!(
                    "edits[{}] 缺少 new_str（或 new_string）：删除该片段请显式传空串 \"\"，省略不构成删除。",
                    idx
                ),
            })?;
        let request = EditRequest {
            old_str: old_str.to_string(),
            new_str: new_str.to_string(),
            start_line: get_optional_u64_arg(item, "start_line").map(|n| n as usize),
            replace_all: item
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        validate_edit_request(&request, Some(idx))?;
        requests.push(request);
    }
    Ok(requests)
}

/// 请求级校验：old_str 非空、old_str != new_str。
fn validate_edit_request(req: &EditRequest, index: Option<usize>) -> ToolResult<()> {
    let prefix = index.map(|i| format!("edits[{}] ", i)).unwrap_or_default();
    if req.old_str.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: format!(
                "{}old_str 不能为空；插入内容请在 old_str 中包含锚点文本；新建/整体重写请改用 edit_file 的 content 参数（与 old_str/new_str 互斥）。",
                prefix
            ),
        });
    }
    if req.old_str == req.new_str {
        return Err(ToolError::InvalidArguments {
            tool: "edit_file".to_string(),
            message: format!("{}old_str 与 new_str 相同，无需编辑。", prefix),
        });
    }
    Ok(())
}

/// 按优先级查找匹配：逐字精确 → 行尾容忍 → NFKC 模糊 → 整行空白容忍。
fn find_edit_matches(content: &str, old_str: &str, use_crlf: bool) -> (Vec<EditSpan>, MatchMode) {
    let exact = find_substring_spans(content, old_str);
    if !exact.is_empty() {
        return (exact, MatchMode::Exact);
    }
    let eol_needle = adapt_eol(old_str, use_crlf);
    if eol_needle != old_str {
        let spans = find_substring_spans(content, &eol_needle);
        if !spans.is_empty() {
            return (spans, MatchMode::Eol);
        }
    }
    // 混合换行文件：目标段落可能用「少数派」EOL。再试一次相反口径，
    // 否则这类文件只能靠 NFKC 模糊层兜底，会把整段标成「容错匹配」。
    let alt_needle = adapt_eol(old_str, !use_crlf);
    if alt_needle != old_str && alt_needle != eol_needle {
        let spans = find_substring_spans(content, &alt_needle);
        if !spans.is_empty() {
            return (spans, MatchMode::Eol);
        }
    }
    let fuzzy = find_fuzzy_spans(content, old_str);
    if !fuzzy.is_empty() {
        return (fuzzy, MatchMode::Fuzzy);
    }
    let whole_line = find_whole_line_spans(content, old_str);
    if !whole_line.is_empty() {
        return (whole_line, MatchMode::LineTolerant);
    }
    (find_near_miss_spans(content, old_str), MatchMode::NearMiss)
}

/// 从全部命中中选定本次要替换的区间：唯一命中直接取；replace_all 全取；
/// 否则在 start_line ±5 行窗口内选**距离 start_line 唯一最近**的一处。
///
/// 为什么不是「窗口内必须恰好一处」：相邻函数里出现同一行代码（如两处
/// `println!("x");` 相隔 3 行）时，窗口内恒有多处，而错误信息又建议模型
/// 「传 start_line 消歧」——建议本身无效，模型会在同一个报错上反复重试直到
/// 被 Doom Loop 拦截（2026-11-21 压测 D4 实证）。取唯一最近处让 start_line
/// 真正起到「我指的是这一行」的作用；距离并列时仍报错，避免猜错位置。
fn select_spans_for_request(
    spans: &[EditSpan],
    start_line: Option<usize>,
    replace_all: bool,
) -> Result<Vec<EditSpan>, String> {
    if spans.len() == 1 {
        return Ok(vec![spans[0]]);
    }
    if replace_all {
        return Ok(spans.to_vec());
    }
    let lines = format_span_lines(spans, 10);
    let Some(sl) = start_line else {
        return Err(format!(
            "old_str 匹配 {} 处（行: {}）不唯一。请用更长的上下文、传 start_line=<行号> 消歧，或 replace_all=true 全部替换。",
            spans.len(),
            lines
        ));
    };
    let win: Vec<EditSpan> = spans
        .iter()
        .filter(|s| s.line.abs_diff(sl) <= 5)
        .copied()
        .collect();
    match win.len() {
        1 => Ok(win),
        0 => Err(format!(
            "old_str 全文件匹配 {} 处，start_line={} 附近（±5 行）找到 0 处。匹配所在行: {}",
            spans.len(),
            sl,
            lines
        )),
        _ => {
            let min_dist = win.iter().map(|s| s.line.abs_diff(sl)).min().unwrap_or(0);
            let nearest: Vec<EditSpan> = win
                .iter()
                .filter(|s| s.line.abs_diff(sl) == min_dist)
                .copied()
                .collect();
            if nearest.len() == 1 {
                Ok(nearest)
            } else {
                Err(format!(
                    "old_str 全文件匹配 {} 处，start_line={} 附近（±5 行）找到 {} 处，其中 {} 处与 start_line 距离相同（{} 行），无法确定目标。请用更长的上下文或 replace_all=true。匹配所在行: {}",
                    spans.len(),
                    sl,
                    win.len(),
                    nearest.len(),
                    min_dist,
                    lines
                ))
            }
        }
    }
}

/// 0 匹配时追加诊断：过期提示、读后改指引、start_line 预览、最接近位置对照。
fn append_not_found_hints(
    mut msg: String,
    content: &str,
    old_str: &str,
    full_path: &Path,
    context: &ToolContext,
    file_was_stale: bool,
    start_line: Option<usize>,
) -> String {
    if file_was_stale {
        msg.push_str(
            "\n[过期提示] 文件自上次读取后已被外部修改，旧内容已失效，请先 read_file 获取最新内容。",
        );
    }
    if !has_file_been_read(context, full_path) {
        msg.push_str(&read_first_hint(context, full_path));
    }
    if let Some(sl) = start_line {
        let win = line_window_preview(content, sl, 5);
        if !win.is_empty() {
            msg.push_str(&format!("\nstart_line={} 附近内容:\n{}", sl, win));
        }
    }
    // v1.0.433：补「最接近位置 + 差异行」诊断。旧版只说 0 匹配，模型无从自查，
    // 会反复用错 old_str 重试直到被 Doom Loop 拦截（2026-10-05 真实事故）。
    msg.push_str(&nearest_mismatch_hint(content, old_str));
    msg
}

/// 生成标准 unified patch（供 UI 展示、审计与回滚；仅放 metadata，不进模型内容）。
fn generate_unified_patch(full_path: &Path, old_content: &str, new_content: &str) -> String {
    let label = full_path.display().to_string();
    let patch = similar::TextDiff::from_lines(old_content, new_content)
        .unified_diff()
        .context_radius(4)
        .header(&format!("a/{}", label), &format!("b/{}", label))
        .to_string();
    const MAX_PATCH_BYTES: usize = 64 * 1024;
    if patch.len() <= MAX_PATCH_BYTES {
        return patch;
    }
    let mut cut = MAX_PATCH_BYTES;
    while cut > 0 && !patch.is_char_boundary(cut) {
        cut -= 1;
    }
    format!(
        "{}\n... patch 已截断（共 {} 字节）\n",
        &patch[..cut],
        patch.len()
    )
}

/// 替换文本在新文件中占用的行数（整行容错模式会重排缩进，需按实际结果计算）
fn replacement_line_count(edit: &SelectedEdit, content: &str) -> usize {
    let repl = match edit.mode {
        MatchMode::LineTolerant => {
            build_line_tolerant_replacement(content, &edit.span, &edit.new_str)
        }
        _ => edit.new_str.clone(),
    };
    repl.lines().count().max(1)
}

/// 生成变更 diff，同时返回真实的增删行数
///
/// 用 `similar::text::TextDiff` 做按内容对齐的行级 diff（而非按行号错位对比）：
/// 旧逻辑用 `old_lines[i] vs new_lines[i]` 逐行号比较，一旦编辑导致行数变化
/// （如头部插入几十行），后续所有行号整体错位，从编辑点往后的几千行内容
/// 即使完全相同也会被判定为"差异"，导致 CHANGELOG.md 头部插入几十行却报
/// "±7000 行"的误报。TextDiff 按内容对齐，只输出真正变化的行。
///
/// 界面要显示「新增 N 行, 删除 M 行」，而 diff 文本受 `max_changes` 截断，
/// 数它得到的不是真实改动量。两件事在一次遍历里一起做——同一个
/// `TextDiff` 只算一遍（此前是「生成 diff」与「统计」各跑一次全文 diff，
/// 大文件上是双倍开销）。
///
/// 输出格式：每段用 `@@ <旧行起>-<旧行止> <新行起>-<新行止> @@` 标位置，
/// 段内 `- ` 删除行（带旧行号）/ `+ ` 新增行（带新行号），最多显示 max_changes
/// 个变化行，超出截断。
pub(super) fn generate_edit_diff_with_stats(
    old_content: &str,
    new_content: &str,
    max_changes: usize,
) -> (String, usize, usize) {
    let diff = similar::TextDiff::from_lines(old_content, new_content);

    let mut output = String::new();
    let mut change_rows = 0usize; // 已输出的变化行（受截断预算限制）
    let mut total_changed = 0usize; // 全部变化行（截断提示用）
    let mut added = 0usize; // 真实新增行数（不受截断影响）
    let mut removed = 0usize; // 真实删除行数（不受截断影响）
    let mut old_line_no = 0usize; // 旧文件行号（0-based 计数，输出时 +1 转 1-based）
    let mut new_line_no = 0usize; // 新文件行号（0-based 计数）

    for line in diff.iter_all_changes() {
        let tag = line.tag();
        // `from_lines` 的行值自带行尾（`\n` 或 `\r\n`），不剥掉的话下面模板
        // 再补一个 `\n`，每行 diff 后面都会多出一个空行——结果文本体积翻倍，
        // 界面上也是一行改动隔一行空白。
        let text = line.as_str().unwrap_or("").trim_end_matches(['\r', '\n']);
        match tag {
            similar::ChangeTag::Equal => {
                // 未变化行：只推进行号
                old_line_no += 1;
                new_line_no += 1;
            }
            similar::ChangeTag::Delete => {
                total_changed += 1;
                removed += 1;
                if change_rows < max_changes {
                    let _ = std::fmt::write(
                        &mut output,
                        format_args!(
                            "{:>6}- {}\n",
                            old_line_no + 1,
                            truncate_str_preview(text, 200)
                        ),
                    );
                    change_rows += 1;
                }
                old_line_no += 1;
            }
            similar::ChangeTag::Insert => {
                total_changed += 1;
                added += 1;
                if change_rows < max_changes {
                    let _ = std::fmt::write(
                        &mut output,
                        format_args!(
                            "{:>6}+ {}\n",
                            new_line_no + 1,
                            truncate_str_preview(text, 200)
                        ),
                    );
                    change_rows += 1;
                }
                new_line_no += 1;
            }
        }
    }

    // 截断提示放在已输出行的末尾（与逐行输出时「本行之后」的位置一致），
    // 但计数要跑完整个 diff 才准，所以不在循环里提前 break
    if total_changed > change_rows {
        output.push_str(&format!(
            "... 还有 {} 行差异未显示（本行之后）\n",
            total_changed - change_rows
        ));
    }

    let text = if output.trim().is_empty() {
        "(无行级差异)".to_string()
    } else {
        output.trim_end().to_string()
    };
    (text, added, removed)
}

/// 将字节位置转换为 1-based 行号（find_line_number）
pub(super) fn byte_pos_to_line(content: &str, pos: usize) -> usize {
    let pos = pos.min(content.len());
    if pos >= content.len() {
        // 位置在文件末尾：返回最后一行号
        return content.lines().count().max(1);
    }
    // 钳制到有效字符边界，防止多字节字符中间切片 panic
    let pos = clamp_to_char_boundary(content, pos, true);
    content[..pos].lines().count() + 1
}

/// 找到新旧内容首个差异的字节位置（用于定位编辑发生处）
///
/// 返回值始终为有效字符边界，避免后续切片操作 panic。
pub(super) fn first_diff_pos(old: &str, new: &str) -> Option<usize> {
    let min_len = old.len().min(new.len());
    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();
    for i in 0..min_len {
        if old_bytes[i] != new_bytes[i] {
            // 钳制到有效字符边界（向回退到字符起点）
            let mut pos = i;
            while pos > 0 && !old.is_char_boundary(pos) {
                pos -= 1;
            }
            return Some(pos);
        }
    }
    if old.len() != new.len() {
        // 长度不同：钳制到有效边界
        Some(clamp_to_char_boundary(old, min_len, true))
    } else {
        None
    }
}

/// 提取编辑位置附近的上下文行（extract_context）
/// 帮助模型确认编辑结果并基于最新内容进行连续编辑。
/// edit_start/edit_end 为 1-based 行号，padding 为前后额外行数。
pub(super) fn extract_edit_context(
    content: &str,
    edit_start: usize,
    edit_end: usize,
    padding: usize,
) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return String::new();
    }
    let start = edit_start.saturating_sub(padding + 1);
    let end = (edit_end + padding).min(total_lines);
    if start >= end {
        return String::new();
    }
    lines[start..end]
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{:>6}\t{}", start + i + 1, line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 读取文件用于编辑（H2 编码对称修复）：返回 (解码文本, 编码, BOM 标记)。
///
/// 与 `write_edit_file_with_encoding` 配对：GBK 等非 UTF-8 文件读取时检测编码，
/// 写回按同一编码重新编码，保证"能读也能改"且往返不静默改变文件编码。
/// BOM 被剥离，避免模型复制首行文本做 old_str 时因隐含 BOM 匹配失败。
pub(super) async fn read_file_for_edit(
    full_path: &Path,
) -> std::io::Result<(String, crate::FileEncoding, bool)> {
    let bytes = tokio::fs::read(full_path).await?;
    Ok(crate::decode_with_encoding(&bytes))
}

/// 原子写入编辑后的文件内容（保留原文件编码与 BOM）
///
/// 返回「编码是否无损」：Legacy 编码无法表示新内容里的字符时为 `false`，
/// 此时磁盘上已被写成 `&#NNNN;` 实体，调用方必须向模型/用户提示。
///
/// 写入成功后同步更新文件内容指纹注册表，使后续 multi_edit 的过期校验
/// 基于最新内容比对，避免误报过期。
pub(super) fn write_edit_file_with_encoding(
    tool: &str,
    full_path: &Path,
    new_content: &str,
    encoding: crate::FileEncoding,
    has_bom: bool,
    context: &ToolContext,
) -> ToolResult<bool> {
    let (bytes, lossless) = crate::encode_with_encoding(new_content, encoding, has_bom);
    // v1.0.437：权限不足转 PermissionDenied → 触发用户授权对话框（edit_file 路径）
    crate::atomic_write_file_sync(full_path, &bytes)
        .map_err(|e| file_io_error(tool, "写入文件", &full_path.to_string_lossy(), &e))?;
    // 写入成功：以最新写入内容更新指纹（读到的编码可能被解码为 \r\n 归一化，
    // 指纹始终基于解码后文本，与 read_file / read_file_for_edit 的记录口径一致）
    record_file_fingerprint(context, full_path, new_content);
    Ok(lossless)
}

/// 计算文件内容指纹（默认 SipHash-1-3，仅需会话内一致性，无需密码学强度）
pub(super) fn content_fingerprint(content: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

/// 生成注册表键：Windows 路径大小写不敏感统一小写，分隔符统一为正斜杠
pub(super) fn fingerprint_key(path: &Path) -> String {
    let s = path.to_string_lossy();

    if cfg!(windows) {
        s.replace('\\', "/").to_lowercase()
    } else {
        s.replace('\\', "/")
    }
}

/// 记录文件内容指纹（读/写工具在成功路径上调用）
pub(super) fn record_file_fingerprint(context: &ToolContext, path: &Path, content: &str) {
    if let Ok(mut guard) = context.file_fingerprints.lock() {
        // 全文口径：哈希取自完整内容，元信息取自当前文件（供口径不一致时兜底比对）
        let (len, mtime_ns) = current_file_meta(path).unwrap_or((0, 0));
        guard.insert(
            fingerprint_key(path),
            FileFingerprint {
                hash: content_fingerprint(content),
                kind: FingerprintKind::Full,
                len,
                mtime_ns,
            },
        );
    }
}

/// 流式逐行扫描的结果统计
pub struct ScanStats {
    /// 实际喂给回调的行数
    pub lines: usize,
    /// 是否有行因超长被截断
    pub truncated_lines: usize,
    /// 是否提前终止（回调返回 false，或触到 max_lines）
    pub stopped_early: bool,
}

/// 流式逐行扫描（**同步**版，供脚本线程使用）
///
/// # 为什么必须有同步版（v1.0.429 的一个真实教训）
///
/// 最初 `grep_lines` 沿用了 async 版扫描函数并在内部
/// `block_on` + 新建 runtime，测试直接 panic：
/// `Cannot start a runtime from within a runtime`。
///
/// 原因是脚本跑在 `run_pass` 的 `rt.block_on(async { eval })` 内部 —— 那已经是
/// runtime 上下文了，**再建一个就是嵌套**，tokio 直接拒绝。
///
/// 而脚本本来就跑在**专用线程**（16MiB 栈，`sinocode-script`）上，
/// 那条线程不服务任何 tokio worker，于是在那里做**阻塞式文件 IO 完全安全**：
/// 不会卡住任何 async 任务。
///
/// 这也让实现更简单：不需要 BufReader 的 async 适配，直接 `std::fs`。
///
/// # 单行超长
///
/// 按 [`MAX_READ_LINE_LEN`] 截断并计入 `truncated_lines`，
/// 避免一行几 MB 的 JSONL 撑爆脚本的字符串上限。
pub fn scan_lines_blocking<F>(
    path: &std::path::Path,
    start_line: usize,
    max_lines: usize,
    max_line_bytes: usize,
    mut on_line: F,
) -> std::io::Result<ScanStats>
where
    F: FnMut(usize, &str) -> bool,
{
    use std::io::BufRead;

    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut raw: Vec<u8> = Vec::with_capacity(8 * 1024);

    let mut lines = 0usize;
    let mut truncated_lines = 0usize;
    let mut idx = 0usize;
    let mut stopped_early = false;

    loop {
        raw.clear();
        let n = reader.read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        if idx < start_line {
            idx += 1;
            continue;
        }
        if lines >= max_lines {
            stopped_early = true;
            break;
        }
        idx += 1;

        // 按字节上限截断单行（按行读天然不会切断多字节字符）
        let slice: &[u8] = if raw.len() > max_line_bytes {
            truncated_lines += 1;
            &raw[..max_line_bytes]
        } else {
            &raw[..]
        };
        let text = crate::decode_output(slice);
        let text = text.trim_end_matches(['\r', '\n']);

        lines += 1;
        if !on_line(idx, text) {
            stopped_early = true;
            break;
        }
    }

    Ok(ScanStats {
        lines,
        truncated_lines,
        stopped_early,
    })
}

/// 二进制预检（同步版，供脚本线程使用）
///
/// 与 [`detect_binary_head`] 同一判据，但走同步 IO 以便在 runtime 上下文中调用。
pub fn detect_binary_head_blocking(path: &std::path::Path, file_len: u64) -> ToolResult<()> {
    use std::io::Read;

    let mut f = std::fs::File::open(path).map_err(|e| ToolError::ExecutionFailed {
        tool: "grep_lines".to_string(),
        message: format!("打开 文件 失败: {}", io_error_reason(&e)),
    })?;
    let mut head = vec![0u8; 8192];
    let n = f.read(&mut head).unwrap_or(0);
    if head[..n].contains(&0x00) {
        return Err(ToolError::ExecutionFailed {
            tool: "grep_lines".to_string(),
            message: format!(
                "文件 '{}' 是二进制文件（包含 null 字节），大小 {} 字节，无法作为文本扫描。",
                path.display(),
                file_len
            ),
        });
    }
    Ok(())
}

/// 指纹的**口径标记**：区分「全文哈希」与「窗口+元信息哈希」
///
/// # 为什么需要标记（v1.0.429）
///
/// 大文件走流式路径时拿不到全文，只能用「读到的窗口 + 文件元信息」当指纹。
/// 而写侧 [`is_file_content_stale`] 手上拿的是**全文**——若两者用同一函数
/// 哈希，必然算出完全不同的值，于是**每一次编辑都会被判为「内容已过期」**，
/// 那比不检测更糟（会把正确的编辑全拦下来）。
///
/// 所以指纹值里带口径，比对时按口径分派。
///
/// 定义在 [`crate::types`]（随 `ToolContext` 一起），此处重导出便于本模块使用。
pub use crate::types::FingerprintKind;

/// 一个已登记的文件指纹（随 `ToolContext` 一起，定义在 [`crate::types`]）
pub use crate::types::FileFingerprint;

/// 读取文件当前的元信息，格式与 [`FileFingerprint`] 的字段对应
///
/// 【v1.0.429】mtime 早于 UNIX_EPOCH 时**不返回 None**。
///
/// `SystemTime::duration_since` 对负值返回 `Err(Underflow)`，原实现用 `.ok()?`
/// 直接吞掉 → 整个函数返回 None。而从 tar/zip 解压出的文件常带
/// 1970-01-01 甚至更早的 mtime（归档工具对无时间戳条目写 0），
/// 于是一个 9MB 的源码文件会「读不到指纹」→ `has_file_been_read` 为 false
/// → `edit_file` 报「请先 read_file」——**而模型刚刚读过**，
/// 陷入「反复读、反复失败」的死循环。
///
/// 改为：mtime 不可用时用 `0` 占位，并让比对侧把 `0` 视为「元信息不可信」，
/// 只比 `len`。
pub(super) fn current_file_meta(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime_ns))
}

/// 记录一个**带口径**的指纹
pub(super) fn record_fingerprint_kind(
    context: &ToolContext,
    path: &Path,
    kind: FingerprintKind,
    hash: u64,
    len: u64,
    mtime_ns: u128,
) {
    if let Ok(mut guard) = context.file_fingerprints.lock() {
        guard.insert(
            fingerprint_key(path),
            FileFingerprint {
                hash,
                kind,
                len,
                mtime_ns,
            },
        );
    }
}

/// 流式路径的指纹：**文件元信息 + 窗口内容**
///
/// 长度固定、不随文件增长，故内存开销可忽略。
pub(super) fn record_streaming_fingerprint(
    context: &ToolContext,
    path: &Path,
    window_lines: &[String],
) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let (len, mtime_ns) = match current_file_meta(path) {
        Some(m) => m,
        // 连 metadata 都拿不到（文件刚被删除 / 权限不足）→ 无法登记。
        // 此时**必须跳过**：登记一个永远比对不上的假指纹比不登记更糟。
        None => return,
    };

    // 【v1.0.429】口径**单调**：已有 Full 指纹时不降级为 Windowed。
    //
    // 否则检测强度会在「逐字比对」与「只看元信息」之间来回抖动：
    // read_file(流式→Windowed) → edit_file(写入→Full) → read_file(流式→又 Windowed)
    // → edit_file …… 每一轮 read 都会把刚升级的 Full 覆盖掉。
    //
    // Full 是**更强**的口径（逐字），降级只会让检测变弱，永不变强。
    {
        let key = fingerprint_key(path);
        if let Ok(guard) = context.file_fingerprints.lock() {
            if let Some(existing) = guard.get(&key) {
                if existing.kind == FingerprintKind::Full {
                    return;
                }
            }
        }
    }

    let mut hasher = DefaultHasher::new();
    len.hash(&mut hasher);
    mtime_ns.hash(&mut hasher);
    for l in window_lines {
        l.hash(&mut hasher);
    }
    record_fingerprint_kind(
        context,
        path,
        FingerprintKind::Windowed,
        hasher.finish(),
        len,
        mtime_ns,
    );
}

/// 检查文件内容是否过期：
/// - 注册表无记录（从未 read_file）→ 不视为过期（首次编辑直接执行）；
/// - 注册表记录与当前内容指纹一致 → 未过期；
/// - 不一致 → 过期（模型基于的内容已不是最新）。
///
/// # 口径不一致时怎么办（v1.0.429）
///
/// 大文件经流式路径读取时，登记的是 [`FingerprintKind::Windowed`]
/// （窗口内容 + 文件元信息），而这里拿到的是**全文**。两者无法直接比对：
/// 若强行拿全文哈希去比窗口哈希，**每次编辑都会判为过期** ——
/// 那比不检测更糟（会把正确的编辑全拦下来）。
///
/// 故口径不同时**只信元信息**：`mtime + len` 变化即视为过期。
/// 这对 >8MB 的文件是够的 —— 那类文件模型一次只改极小一部分。
pub(super) fn is_file_content_stale(
    context: &ToolContext,
    path: &Path,
    current_content: &str,
) -> bool {
    let key = fingerprint_key(path);
    let Ok(guard) = context.file_fingerprints.lock() else {
        return false;
    };
    match guard.get(&key) {
        Some(&fp) if fp.kind == FingerprintKind::Full => {
            fp.hash != content_fingerprint(current_content)
        }
        Some(&fp) => {
            // 口径不同 → 退化为「登记时的元信息 vs 现在的元信息」。
            //
            // 为什么这样是对的：流式只在 >8MB 时启用，那种文件模型一次
            // 只改极小一部分，len 或 mtime 变化即可可靠捕捉。
            //
            // 拿不到现在的元信息时**保守判为未过期** —— 宁可漏检不可误拦，
            // 因为误拦会把正确的编辑全挡下来，比不做检测更糟。
            match current_file_meta(path) {
                Some((len, mtime_ns)) => {
                    // len 变化 → 一定被改了
                    if len != fp.len {
                        return true;
                    }
                    // mtime 为 0（早于 epoch / 不可用）→ 元信息不可信，
                    // 此时等长同 mtime 改写会漏检。漏检的后果是模型基于
                    // 旧内容编辑；而**误报**的后果是把正确编辑全拦下，
                    // 后者严重得多。故一律判为「未过期」。
                    fp.mtime_ns != 0 && mtime_ns != 0 && mtime_ns != fp.mtime_ns
                }
                None => false,
            }
        }
        None => false,
    }
}

/// 判断目标文件本会话是否已在上下文读取/写入过（file_fingerprints 有记录）。
/// 无记录 → 模型从未 read_file 该文件，编辑只能靠对内容的猜测，应引导其先读取。
pub(crate) fn has_file_been_read(context: &ToolContext, path: &Path) -> bool {
    let Ok(guard) = context.file_fingerprints.lock() else {
        return false;
    };
    guard.contains_key(&fingerprint_key(path))
}

/// 生成"先 read_file 再编辑"的确定性指引文案。
/// 在 edit_file/apply_patch 因内容未命中或缺 old_str 而失败，且目标文件本会话尚未被
/// read_file 读取过时追加到错误 message 中，引导模型先 get 真实内容再复制精确文本重试。
/// 仅作提示：任何读取失败都只返回指引本身，绝不 panic。
pub(crate) fn read_first_hint(_context: &ToolContext, full_path: &Path) -> String {
    format!(
        "\n[读后改] 本会话尚未用 read_file 读取过该文件，你给出的 old_str/old_content 只能靠猜测，极易不匹配。请先 read_file '{}' 获取当前真实内容，再据此复制精确的 old_str 重试编辑。",
        full_path.display()
    )
}

/// edit_file 匹配区间（字节偏移，均为有效字符边界）
#[derive(Debug, Clone, Copy)]
pub(super) struct EditSpan {
    start: usize,
    end: usize,
    line: usize,
}

/// 逐字子串匹配（非重叠）
pub(super) fn find_substring_spans(content: &str, needle: &str) -> Vec<EditSpan> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = content[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let line = content[..start].matches('\n').count() + 1;
        spans.push(EditSpan { start, end, line });
        from = end;
    }
    spans
}

/// 内容按行的 (行文本, 行首字节, 行尾字节) 表；行尾不含 CR/LF。
fn content_lines(content: &str) -> Vec<(&str, usize, usize)> {
    let mut lines: Vec<(&str, usize, usize)> = Vec::new();
    let mut seg_start = 0usize;
    for (i, &b) in content.as_bytes().iter().enumerate() {
        if b == b'\n' {
            let mut end = i;
            if end > seg_start && content.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            lines.push((&content[seg_start..end], seg_start, end));
            seg_start = i + 1;
        }
    }
    if seg_start < content.len() {
        lines.push((&content[seg_start..], seg_start, content.len()));
    }
    lines
}

/// 整行匹配：按行比较（每行仅忽略首尾空白，区分大小写），命中整行区间。
/// 不重叠滑窗；行尾 \r 随 \n 天然剥离。
pub(super) fn find_whole_line_spans(content: &str, old_str: &str) -> Vec<EditSpan> {
    let old_lines: Vec<&str> = old_str.lines().collect();
    if old_lines.is_empty() {
        return Vec::new();
    }
    let lines = content_lines(content);
    let n = old_lines.len();
    // old_str 以换行结尾时，命中区间要连带最后一行的 EOL，否则 new_str 自带的
    // 结尾换行会与原文残留换行叠加，凭空多出一个空行。
    let include_trailing_eol = old_str.ends_with('\n');
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i + n <= lines.len() {
        let hit = lines[i..i + n]
            .iter()
            .zip(&old_lines)
            .all(|(a, b)| a.0.trim() == b.trim());
        if hit {
            let mut end = lines[i + n - 1].2;
            if include_trailing_eol {
                end = extend_over_eol(content, end);
            }
            spans.push(EditSpan {
                start: lines[i].1,
                end,
                line: i + 1,
            });
            i += n;
        } else {
            i += 1;
        }
    }
    spans
}

/// 若位置 `end` 正好落在行尾，向后吞掉一个 `\r\n` / `\n`
fn extend_over_eol(content: &str, end: usize) -> usize {
    let bytes = content.as_bytes();
    if end + 1 < bytes.len() && bytes[end] == b'\r' && bytes[end + 1] == b'\n' {
        end + 2
    } else if end < bytes.len() && bytes[end] == b'\n' {
        end + 1
    } else {
        end
    }
}

/// 近失匹配的单行相似度下限
const NEAR_MISS_MIN_LINE_RATIO: f64 = 0.90;
/// 近失匹配的整段平均相似度下限
const NEAR_MISS_MIN_AVG_RATIO: f64 = 0.93;
/// 近失匹配允许的总编辑距离上限（按字符计）
const NEAR_MISS_MAX_CHAR_DIFFS: usize = 5;

/// 近失匹配：old_str 与文件整段只差个别字符。
///
/// # 为什么需要（2026-10-29 会话实证）
///
/// 模型把 `` | `.\scripts\build.ps1` | `` 抄成 `` | `\scripts\build.ps1` | ``
/// （丢一个点、反斜杠被 JSON 转义写坏成制表符），同一段 3 行表格连续 3 次
/// 「0 处匹配」。精确 / EOL / NFKC / 整行四档都要求每行逐字相等，一个字符抄错
/// 就全体落空，而失败信息已给出真实内容模型仍会照记忆重写。
///
/// 安全边界（宁可失败，不做猜谜）：
/// - 行数一致，且至少 1 行 trim 后逐字相等（锚点，排除整段漂移）；
/// - 每行相似度 ≥ 0.90、整段平均 ≥ 0.93，且总编辑距离 ≤ 5（排除结构性改写）；
/// - 全文件唯一最佳窗口，并列即放弃（有歧义就不改）。
fn find_near_miss_spans(content: &str, old_str: &str) -> Vec<EditSpan> {
    let old_lines: Vec<&str> = old_str.lines().collect();
    let n = old_lines.len();
    if n < 2 {
        return Vec::new();
    }
    let lines = content_lines(content);
    if lines.len() < n {
        return Vec::new();
    }

    // 候选窗口只从「锚点行」（trim 后逐字相等）推导，避免对整文件做 O(n·m·L²) 比较
    let mut candidates = std::collections::BTreeSet::new();
    for (j, ol) in old_lines.iter().enumerate() {
        let ot = ol.trim();
        if ot.is_empty() {
            continue;
        }
        for (i, fl) in lines.iter().enumerate() {
            if fl.0.trim() != ot {
                continue;
            }
            if let Some(start) = i.checked_sub(j) {
                if start + n <= lines.len() {
                    candidates.insert(start);
                }
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }

    // (起始行下标, 平均相似度, 逐字相等行数)
    let mut best: Option<(usize, f64, usize)> = None;
    let mut tied = false;
    for start in candidates {
        let mut sum = 0.0f64;
        let mut exact = 0usize;
        let mut char_diff = 0usize;
        let mut ok = true;
        for j in 0..n {
            let a = lines[start + j].0.trim();
            let b = old_lines[j].trim();
            if a == b {
                exact += 1;
                sum += 1.0;
                continue;
            }
            if a.is_empty() || b.is_empty() {
                ok = false;
                break;
            }
            let av: Vec<char> = a.chars().take(400).collect();
            let bv: Vec<char> = b.chars().take(400).collect();
            let dist = edit_distance(&av, &bv);
            let ratio = 1.0 - dist as f64 / av.len().max(bv.len()) as f64;
            if ratio < NEAR_MISS_MIN_LINE_RATIO {
                ok = false;
                break;
            }
            char_diff += dist;
            sum += ratio;
        }
        if !ok || exact == 0 || char_diff > NEAR_MISS_MAX_CHAR_DIFFS {
            continue;
        }
        let avg = sum / n as f64;
        if avg < NEAR_MISS_MIN_AVG_RATIO {
            continue;
        }
        match best {
            None => {
                best = Some((start, avg, exact));
                tied = false;
            }
            Some((_, bavg, bexact)) => {
                if avg > bavg + 1e-9 || ((avg - bavg).abs() <= 1e-9 && exact > bexact) {
                    best = Some((start, avg, exact));
                    tied = false;
                } else if (avg - bavg).abs() <= 1e-9 && exact == bexact {
                    tied = true;
                }
            }
        }
    }

    if tied {
        return Vec::new();
    }
    best.map(|(start, _, _)| {
        let mut end = lines[start + n - 1].2;
        if old_str.ends_with('\n') {
            end = extend_over_eol(content, end);
        }
        vec![EditSpan {
            start: lines[start].1,
            end,
            line: start + 1,
        }]
    })
    .unwrap_or_default()
}

/// 字符级编辑距离（两行滚动数组）
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut cur = vec![0usize; m + 1];
    for i in 1..=n {
        cur[0] = i;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[m]
}

/// NFKC 模糊匹配（P2）：全角字符、智能引号/破折号、特殊空格归一化，
/// 统一换行为 LF 并剥离行尾空白。
///
/// 归一化只用于**定位**；命中区间映射回原文坐标后直接拼接替换，
/// 区间之外的字节（缩进、CRLF、BOM 等）完全不动——这是模糊匹配不误伤文件的底线。
///
/// # 流式实现（内存 O(needle)，不再随文件大小放大）
///
/// 旧实现先把整个文件归一化进 `expanded: Vec<(char, usize)>` + `text` +
/// `origin` + `orig_byte` 四张表（1MB ASCII 实测峰值额外分配 25MB），再在
/// 归一化文本上做子串查找。这里改为：
/// - 按原文字符流式产生归一化字符（延迟行尾空白用「原文区间重扫」表示，O(1)）；
/// - KMP 在线匹配，只保留最近 `needle.len()` 个归一化字符的原文起止字节
///   （环形缓冲，O(needle)）；
/// - 行号随命中起点单调推进，避免每命中一次重扫全文。
///
/// 命中结果与旧的「整文件归一化 + `str::find` 非重叠循环」逐字节等价：
/// 归一化规则、行尾空白丢弃、NFKC 展开的源区间映射、非重叠匹配全部保持一致。
fn find_fuzzy_spans(content: &str, old_str: &str) -> Vec<EditSpan> {
    let mut needle: Vec<char> = Vec::new();
    stream_fuzzy_normalized(old_str, |ch, _, _| needle.push(ch));
    let m = needle.len();
    if m == 0 {
        return Vec::new();
    }

    // KMP 前缀函数
    let mut prefix = vec![0usize; m];
    for i in 1..m {
        let mut j = prefix[i - 1];
        while j > 0 && needle[i] != needle[j] {
            j = prefix[j - 1];
        }
        if needle[i] == needle[j] {
            j += 1;
        }
        prefix[i] = j;
    }

    let mut spans = Vec::new();
    // 环形缓冲：最近 m 个归一化字符对应的原文 (start_byte, end_byte)
    let mut ring: Vec<(usize, usize)> = vec![(0, 0); m];
    let mut emitted = 0usize;
    let mut matched = 0usize;
    let mut line_scan_pos = 0usize;
    let mut line_no = 1usize;

    stream_fuzzy_normalized(content, |ch, src_start, src_end| {
        let idx = emitted;
        emitted += 1;
        ring[idx % m] = (src_start, src_end);

        while matched > 0 && needle[matched] != ch {
            matched = prefix[matched - 1];
        }
        if needle[matched] == ch {
            matched += 1;
        }
        if matched == m {
            let first = ring[(idx + 1) % m];
            let last = ring[idx % m];
            let start = first.0;
            let end = last.1;
            if end > start {
                if start >= line_scan_pos {
                    line_no += content[line_scan_pos..start].matches('\n').count();
                    line_scan_pos = start;
                } else {
                    line_no = content[..start].matches('\n').count() + 1;
                    line_scan_pos = start;
                }
                // NFKC 单字符多展开（ﬀ→ffi）时，同一原文字符会产出多个归一化字符，
                // 它们共享同一个原文 (start, end)；旧实现会为同一区间重复 push
                // （如 content=“ﬀ”、old_str=“f” 得到两个相同的 span），
                // 导致报「匹配 3 处」且 replace_all 自报「区间重叠」。按区间去重。
                let duplicate = spans
                    .last()
                    .is_some_and(|s: &EditSpan| s.start == start && s.end == end);
                if !duplicate {
                    spans.push(EditSpan {
                        start,
                        end,
                        line: line_no,
                    });
                }
            }
            // 与旧 `from = end_byte` 一致：命中后从下一个归一化字符重新开始（非重叠）
            matched = 0;
        }
    });
    spans
}

/// 对一个原文字符按旧 `fuzzy_normalize` 的单字符规则映射：
/// `\r` 丢弃；ASCII 的 NFKC 与 [`map_fuzzy_char`] 均为恒等映射（快速路径）；
/// 其它字符逐字符 NFKC 后再经 [`map_fuzzy_char`]。
fn for_each_mapped<F: FnMut(char)>(c: char, mut f: F) {
    use unicode_normalization::UnicodeNormalization;

    if c == '\r' {
        return;
    }
    if c.is_ascii() {
        f(c);
    } else {
        for n in c.nfkc() {
            f(map_fuzzy_char(n));
        }
    }
}

/// 流式归一化器：逐字符产出与旧 `fuzzy_normalize` 完全相同的字符序列，
/// 并附带每个归一化字符对应的原文起止字节（用于命中区间回射）。
struct FuzzyStream<'a, F: FnMut(char, usize, usize)> {
    source: &'a str,
    emit: F,
    /// 当前原文字符的 NFKC 展开缓冲（复用，大小仅与单字符展开长度相关）
    buf: Vec<char>,
    /// 当前原文字符内尚未提交的空白字符（仅当该字符同时产出非空白/换行时使用）
    local_ws: Vec<char>,
    /// 上一个混合展开字符尾部的空白（不能整字符重扫，单独保存）
    prefix: Vec<(char, usize, usize)>,
    /// 连续「整个原字符只映射为空白」的原文区间，flush 时重扫
    full: Option<(usize, usize)>,
}

impl<'a, F: FnMut(char, usize, usize)> FuzzyStream<'a, F> {
    fn new(source: &'a str, emit: F) -> Self {
        Self {
            source,
            emit,
            buf: Vec::with_capacity(8),
            local_ws: Vec::new(),
            prefix: Vec::new(),
            full: None,
        }
    }

    fn clear_pending(&mut self) {
        self.prefix.clear();
        self.full = None;
    }

    fn flush_pending(&mut self) {
        for (ch, start, end) in self.prefix.drain(..) {
            (self.emit)(ch, start, end);
        }
        if let Some((start, end)) = self.full.take() {
            let source = self.source;
            let emit = &mut self.emit;
            for (rel, c) in source[start..end].char_indices() {
                let abs = start + rel;
                let cend = abs + c.len_utf8();
                for_each_mapped(c, |m| emit(m, abs, cend));
            }
        }
    }

    fn process_char(&mut self, c: char, byte: usize, end: usize) {
        self.buf.clear();
        for_each_mapped(c, |m| self.buf.push(m));
        if self.buf.is_empty() {
            return;
        }

        let mut had_non_ws = false;
        let mut had_newline = false;
        self.local_ws.clear();
        for i in 0..self.buf.len() {
            let ch = self.buf[i];
            match ch {
                ' ' | '\t' => self.local_ws.push(ch),
                '\n' => {
                    // 行尾空白随换行丢弃，换行本身保留
                    self.clear_pending();
                    self.local_ws.clear();
                    (self.emit)('\n', byte, end);
                    had_newline = true;
                }
                _ => {
                    self.flush_pending();
                    for wc in self.local_ws.drain(..) {
                        (self.emit)(wc, byte, end);
                    }
                    (self.emit)(ch, byte, end);
                    had_non_ws = true;
                }
            }
        }

        if self.local_ws.is_empty() {
            return;
        }
        if had_non_ws || had_newline {
            // 该原字符同时产生了非空白/换行输出：尾部空白不能整字符重扫
            self.prefix.clear();
            for wc in self.local_ws.drain(..) {
                self.prefix.push((wc, byte, end));
            }
        } else {
            // 整个字符只映射为空白：并入原文区间，flush 时按原文重扫
            self.local_ws.clear();
            let start = match self.full {
                Some((s0, _)) => s0,
                None => byte,
            };
            self.full = Some((start, end));
        }
    }
}

/// 流式产生与旧 `fuzzy_normalize(s).text` 完全相同的归一化字符序列；
/// 每个字符附带其来源原文字符的 `[start_byte, end_byte)`。
/// 文本结束时未提交的行尾空白直接丢弃（与旧实现一致）。
fn stream_fuzzy_normalized<F>(s: &str, emit: F)
where
    F: FnMut(char, usize, usize),
{
    let mut stream = FuzzyStream::new(s, emit);
    for (byte, c) in s.char_indices() {
        stream.process_char(c, byte, byte + c.len_utf8());
    }
}

/// 智能标点/特殊空格 → ASCII 等价物（NFKC 不覆盖这些码位）
fn map_fuzzy_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        other => other,
    }
}

/// 整行空白容忍命中后的替换文本：逐行套用命中块各行的原缩进（替换行多于
/// 命中行时，多余行沿用最后一行缩进）；new_str 为空表示整块删除。
pub(super) fn build_line_tolerant_replacement(
    content: &str,
    sp: &EditSpan,
    new_str: &str,
) -> String {
    if new_str.is_empty() {
        return String::new();
    }
    let indents: Vec<String> = content[sp.start..sp.end]
        .lines()
        .map(|l| l.chars().take_while(|c| matches!(c, ' ' | '\t')).collect())
        .collect();
    let norm = new_str.replace("\r\n", "\n");
    let mut parts: Vec<&str> = norm.split('\n').collect();
    let trailing_eol = parts.last().copied() == Some("");
    if trailing_eol {
        parts.pop();
    }
    let rebuilt: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(j, l)| {
            let indent = indents
                .get(j)
                .or_else(|| indents.last())
                .cloned()
                .unwrap_or_default();
            format!("{}{}", indent, l.trim_start())
        })
        .collect();
    let mut s = rebuilt.join("\n");
    if trailing_eol {
        s.push('\n');
    }
    s
}

/// 命中区间自身倾向的 EOL：区间含 CRLF → CRLF；只含 LF → LF；
/// 区间内没有换行（单行编辑）→ 先看**所在行的行尾**，再看上一行行尾，
/// 都没有（文件只有一行且无结尾换行）才回落到全文件多数派 `fallback_crlf`。
///
/// 为什么不用全文件多数派：混合换行文件（常见于 Windows 上被不同工具
/// 写过的文件）里，把 LF 段落改成 CRLF 会凭空制造整段 diff，也会让
/// 「只改一行」的编辑污染同段其余行。
///
/// 为什么单行编辑要看行尾而不是直接用多数派：把一行改成两行时新插入的换行
/// 落在**该行所属段落**里，用文件多数派会在段落内部制造混排
/// （2026-11-21 实测：CRLF 占多数的文件里改唯一的 LF 行，插出 CRLF）。
fn span_prefers_crlf(content: &str, span: &EditSpan, fallback_crlf: bool) -> bool {
    let slice = &content[span.start..span.end];
    if slice.contains("\r\n") {
        return true;
    }
    if slice.contains('\n') {
        return false;
    }
    match line_eol_after(content, span.end).or_else(|| line_eol_before(content, span.start)) {
        Some(crlf) => crlf,
        None => fallback_crlf,
    }
}

/// `pos` 之后到本行行尾之间的换行风格：CRLF → Some(true)，裸 LF → Some(false)，
/// 直到文件结束都没有换行 → None。`pos` 落在行中间时只看该行剩余部分。
fn line_eol_after(content: &str, pos: usize) -> Option<bool> {
    let bytes = content.as_bytes();
    let nl = bytes[pos..].iter().position(|b| *b == b'\n')? + pos;
    Some(nl > 0 && bytes[nl - 1] == b'\r')
}

/// `pos` 之前最近一个换行的风格（用于末行无结尾换行的情形）。
fn line_eol_before(content: &str, pos: usize) -> Option<bool> {
    let bytes = content.as_bytes();
    let nl = bytes[..pos].iter().rposition(|b| *b == b'\n')?;
    Some(nl > 0 && bytes[nl - 1] == b'\r')
}

/// 将文本换行归一/转换为目标 EOL（先把 CRLF 归一为 LF 再转换，幂等）
pub(super) fn adapt_eol(s: &str, crlf: bool) -> String {
    let lf = s.replace("\r\n", "\n");
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

/// 0 匹配时的「最接近位置 + 差异行」诊断（v1.0.433）
///
/// # 为什么必须有（2026-10-05 真实事故）
///
/// 会话实证：上下文压缩（Compaction）之后，模型重建的 `old_str` 会出现个别行
/// 失真——常见形态是**首行丢缩进**（`} finally {` 而非 `    } finally {`）
/// 或**括号/参数被改写**（`catch (e)` 而非 `catch (e, stackTrace)`）。
/// 此时精确匹配、EOL 容错、整行容错三档全部落空，旧提示只有一句
/// 「未找到 old_str（0 处匹配）」，模型既不知道文件真实长相、也不知道自己
/// 哪一行抄错，于是同参数重试 6 次直到被 Doom Loop 拦截，任务卡死。
///
/// 本函数做一次「行级 trim 滑窗」：
/// 1. 在文件里找与 `old_str` 行集合**最像**的连续窗口（按 trim 后相等的行数打分）；
/// 2. 回报该窗口的真实行号区间与真实内容（带行号）；
/// 3. 逐行比出第一个不一致，明确写出「old_str 第 j 行 ≠ 文件第 i 行」。
///
/// 模型据此一次就能自查修正，不必再盲试。只提示、不自动替换——位置有歧义、
/// 或差异属于结构性改写（改动超过字符级阈值）时宁可失败，不做静默的猜测性修改；
/// 只有 `find_near_miss_spans` 认定的「唯一 + 逐行高度相似」才允许自动替换。
pub(super) fn nearest_mismatch_hint(content: &str, old_str: &str) -> String {
    let old_lines: Vec<&str> = old_str.lines().collect();
    let file_lines: Vec<&str> = content.lines().collect();
    if old_lines.is_empty() {
        return String::new();
    }
    let n = old_lines.len();

    // 文件比 old_str 还短（或仅由空行构成）：无处可比对，退化为首行锚点预览
    if file_lines.len() < n || content.trim().is_empty() {
        return String::new();
    }

    // 锚点投票（而非朴素滑窗）：对每一对「old 第 j 行 ≡ 文件第 i 行（trim 后相等）」
    // 给偏移 d = i - j 投一票，得票最多的 d 即整体最贴合的对齐方式。
    // 朴素滑窗在 old_str 首行就失真时会被带偏（实测事故里窗口起点错 1 行），
    // 投票法按"全段联合最优"对齐，能把窗口钉在真正那一段上。
    let shift = n;
    let len = shift + file_lines.len() + 1;
    let mut votes = vec![0usize; len];
    let mut anchor: Vec<(usize, usize)> = vec![(0usize, 0usize); len];
    for (j, ol) in old_lines.iter().enumerate() {
        let ot = ol.trim();
        if ot.is_empty() {
            continue;
        }
        for (i, fl) in file_lines.iter().enumerate() {
            if fl.trim() != ot {
                continue;
            }
            let d = i + shift - j;
            if d < len {
                votes[d] += 1;
                if anchor[d] == (0, 0) {
                    anchor[d] = (i, j);
                }
            }
        }
    }
    let mut best_d = 0usize;
    let mut best_score = 0usize;
    for (d, &v) in votes.iter().enumerate() {
        if v > best_score {
            best_score = v;
            best_d = d;
        }
    }
    let (anchor_i, anchor_j) = anchor[best_d];
    let best_i = anchor_i.saturating_sub(anchor_j);

    // R-FIX-2026-11-05 (F1)：锚点投票只保证 best_i = i - j（某对 trim 相等行的偏移），
    // 从未校验 best_i + n <= file_lines.len()。当 old_str 首行恰好 trim 等于文件尾部某行、
    // 其余行不匹配时，best_i 会落在靠近末尾处，预览/差异循环访问 file_lines[best_i + j]
    // 越界 panic。这里把 best_i 钳到「窗口完整落在文件内」的最大合法起点。
    let best_i = best_i.min(file_lines.len().saturating_sub(n));

    // 打分门槛：连 trim 后都没一行对得上，说明完全不是同一段——
    // 退回用 old_str 首个非空行当锚点，只给附近内容，避免误导。
    let anchor_hit = if best_score == 0 {
        old_lines
            .iter()
            .filter_map(|l| {
                let t = l.trim();
                if t.is_empty() {
                    None
                } else {
                    file_lines
                        .iter()
                        .position(|fl| fl.trim() == t)
                        .map(|p| (l, p))
                }
            })
            .min_by_key(|(_, p)| *p)
            .map(|(l, p)| (l.to_string(), p))
    } else {
        None
    };

    if best_score == 0 {
        let (needle, pos) = match anchor_hit {
            Some(v) => v,
            None => return String::new(),
        };
        let radius = 5usize;
        let start = pos.saturating_sub(radius);
        let end = (pos + radius).min(file_lines.len().saturating_sub(1));
        let mut out = format!(
            "\n【最接近位置】old_str 中没有一行与文件逐字（trim 后）相等，文件第 {} 行最像该片段：\n",
            pos + 1
        );
        out.push_str(&format!("  old_str 起首行为: {:?}\n", needle.trim()));
        for (k, line) in file_lines.iter().enumerate().take(end + 1).skip(start) {
            out.push_str(&format!("  {}: {}\n", k + 1, line));
        }
        return out;
    }

    let mut out = format!(
        "\n【最接近位置】文件第 {}–{} 行（old_str 有 {}/{} 行 trim 后逐字一致）：\n",
        best_i + 1,
        best_i + n,
        best_score,
        n
    );
    // 真实内容预览（最多 20 行，避免刷屏）
    let preview_len = n.min(20);
    for j in 0..preview_len {
        out.push_str(&format!(
            "  {}: {}\n",
            best_i + j + 1,
            file_lines[best_i + j]
        ));
    }
    if n > preview_len {
        out.push_str(&format!("  ...（还有 {} 行未展示）\n", n - preview_len));
    }
    // 差异行：最多列 5 个
    let diffs: Vec<(usize, &str, &str)> = (0..n)
        .filter(|&j| file_lines[best_i + j].trim() != old_lines[j].trim())
        .take(5)
        .map(|j| (j + 1, old_lines[j], file_lines[best_i + j]))
        .collect();
    if !diffs.is_empty() {
        out.push_str("【不一致行】对照修正后重试：\n");
        for (oj, model_line, file_line) in diffs {
            out.push_str(&format!(
                "  old_str 第 {} 行 {:?}\n     ≠ 文件第 {} 行 {:?}\n",
                oj,
                model_line.trim(),
                best_i + oj,
                file_line.trim()
            ));
        }
    }
    // 可直接复制块：只给带行号的预览时，模型仍会照记忆重写 old_str 并连续失败
    // （2026-10-29 会话：同一段 3 行 old_str 连错 3 次）。给一段无行号的纯文本，
    // 让模型能逐字复制，避免再次引入字符级偏差。
    const COPY_BLOCK_MAX_LINES: usize = 60;
    if best_score > 0 && n <= COPY_BLOCK_MAX_LINES {
        out.push_str("【可直接使用的 old_str】逐字复制下面代码块（不要凭记忆重写）：\n~~~\n");
        for line in file_lines.iter().take(best_i + n).skip(best_i) {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("~~~\n");
    } else if n > COPY_BLOCK_MAX_LINES {
        out.push_str(&format!(
            "【建议】old_str 过长（{} 行），请缩小到 1–3 行唯一锚点后重试，减少抄写偏差。\n",
            n
        ));
    }
    out
}

/// 多匹配报错：列出命中行号
pub(super) fn format_span_lines(spans: &[EditSpan], limit: usize) -> String {
    let mut s = spans
        .iter()
        .take(limit)
        .map(|sp| sp.line.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if spans.len() > limit {
        s.push_str(" ...");
    }
    s
}

/// start_line 附近内容预览（带行号）
pub(super) fn line_window_preview(content: &str, center: usize, radius: usize) -> String {
    let start = center.saturating_sub(radius).max(1);
    let end = center + radius;
    let mut out = String::new();
    for (i, line) in content.lines().enumerate() {
        let ln = i + 1;
        if ln < start {
            continue;
        }
        if ln > end {
            break;
        }
        out.push_str(&format!("{}: {}\n", ln, line));
    }
    out
}

/// 将字节位置钳制到最近的有效字符边界。
/// prefer_start=true 向后找（范围起始）；false 向前找（范围结束）。
pub(super) fn clamp_to_char_boundary(s: &str, pos: usize, prefer_start: bool) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    if s.is_char_boundary(pos) {
        return pos;
    }
    let mut p = pos;
    if prefer_start {
        while p > 0 && !s.is_char_boundary(p) {
            p -= 1;
        }
    } else {
        while p < s.len() && !s.is_char_boundary(p) {
            p += 1;
        }
    }
    p
}

#[cfg(test)]
mod scratch_note_tests {
    use super::*;

    #[test]
    fn new_script_encoding_defaults() {
        use crate::FileEncoding;
        let p = std::path::Path::new;
        assert_eq!(
            default_encoding_for_new_file(p("a.ps1"), "# 中文"),
            (FileEncoding::Utf8, true),
            ".ps1 含中文必须带 BOM"
        );
        assert_eq!(
            default_encoding_for_new_file(p("a.bat"), "echo 中文"),
            (FileEncoding::Legacy(encoding_rs::GBK), false),
            ".bat 含中文默认 GBK"
        );
        assert_eq!(
            default_encoding_for_new_file(p("a.ps1"), "Write-Host ok"),
            (FileEncoding::Utf8, false),
            "纯 ASCII 不强制 BOM"
        );
    }

    /// Legacy 编码无法表示新字符时，`encode_with_encoding` 必须报告
    /// 「非无损」，调用方据此给模型/用户可见的编码警告（旧实现静默写坏）。
    #[test]
    fn encode_reports_lossy_legacy_conversion() {
        // GBK 能表示中文，但表示不了 emoji。
        let (bytes, lossless) = crate::encode_with_encoding(
            "中文😀",
            crate::FileEncoding::Legacy(encoding_rs::GBK),
            false,
        );
        assert!(!lossless, "GBK 无法表示 emoji，必须报告非无损");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("&#128512;"),
            "encoding_rs 会用数字实体替换不可表示字符: {text}"
        );

        let (_bytes, lossless) = crate::encode_with_encoding(
            "纯中文",
            crate::FileEncoding::Legacy(encoding_rs::GBK),
            false,
        );
        assert!(lossless, "GBK 可表示的文本必须报告无损");

        let (_bytes, lossless) =
            crate::encode_with_encoding("😀", crate::FileEncoding::Utf8, false);
        assert!(lossless, "UTF-8 永远无损");
    }

    #[test]
    fn appdata_path_gets_visibility_note() {
        let p = std::path::Path::new(r"C:\Users\Administrator\AppData\Local\SinoCode\a.ps1");
        assert!(path_visibility_note(p).is_some());
        let d = std::path::Path::new(r"C:\Users\CY\Desktop\a.ps1");
        assert!(path_visibility_note(d).is_none());
    }

    #[test]
    fn scratch_script_names_get_hint() {
        for p in ["check.ps1", "validate2.ps1", "test_x.py", "probe.cmd"] {
            assert!(
                scratch_script_note(std::path::Path::new(p)).is_some(),
                "{p} 应触发临时脚本提示"
            );
        }
        for p in ["Fix-Mstsc.ps1", "src/main.rs", "checkerboard.png"] {
            assert!(
                scratch_script_note(std::path::Path::new(p)).is_none(),
                "{p} 不应触发临时脚本提示"
            );
        }
    }
}

#[cfg(test)]
mod fuzzy_stream_tests {
    use super::*;
    use unicode_normalization::UnicodeNormalization;

    /// 旧实现的逐字复刻（仅测试用），作为流式实现的语义基准。
    struct RefFuzzy {
        text: String,
        origin: Vec<usize>,
    }

    fn ref_fuzzy_normalize(s: &str) -> RefFuzzy {
        let mut expanded: Vec<(char, usize)> = Vec::with_capacity(s.len());
        for (orig_idx, c) in s.chars().enumerate() {
            if c == '\r' {
                continue;
            }
            for n in c.to_string().nfkc() {
                expanded.push((map_fuzzy_char(n), orig_idx));
            }
        }
        let mut text = String::with_capacity(expanded.len());
        let mut origin = Vec::with_capacity(expanded.len() + 1);
        let mut pending: Vec<(char, usize)> = Vec::new();
        for (c, orig_idx) in expanded {
            match c {
                ' ' | '\t' => pending.push((c, orig_idx)),
                '\n' => {
                    pending.clear();
                    text.push('\n');
                    origin.push(orig_idx);
                }
                _ => {
                    for (pc, pidx) in pending.drain(..) {
                        text.push(pc);
                        origin.push(pidx);
                    }
                    text.push(c);
                    origin.push(orig_idx);
                }
            }
        }
        origin.push(s.chars().count());
        RefFuzzy { text, origin }
    }

    fn ref_find_fuzzy_spans(content: &str, old_str: &str) -> Vec<EditSpan> {
        let needle = ref_fuzzy_normalize(old_str).text;
        if needle.is_empty() {
            return Vec::new();
        }
        let haystack = ref_fuzzy_normalize(content);
        let mut orig_byte = Vec::with_capacity(content.len().min(4096) + 1);
        for (byte, _) in content.char_indices() {
            orig_byte.push(byte);
        }
        orig_byte.push(content.len());
        let text = &haystack.text;
        let mut spans = Vec::new();
        let mut from = 0usize;
        while let Some(rel) = text[from..].find(&needle) {
            let start_byte = from + rel;
            let end_byte = start_byte + needle.len();
            let start_char = text[..start_byte].chars().count();
            let end_char = text[..end_byte].chars().count();
            let orig_start = haystack.origin[start_char];
            let orig_end = haystack.origin[end_char - 1] + 1;
            let start = orig_byte[orig_start];
            let end = orig_byte[orig_end];
            let duplicate = spans
                .last()
                .is_some_and(|s: &EditSpan| s.start == start && s.end == end);
            if end > start && !duplicate {
                spans.push(EditSpan {
                    start,
                    end,
                    line: content[..start].matches('\n').count() + 1,
                });
            }
            from = end_byte;
        }
        spans
    }

    fn span_tuples(spans: &[EditSpan]) -> Vec<(usize, usize, usize)> {
        spans.iter().map(|s| (s.start, s.end, s.line)).collect()
    }

    fn assert_same(content: &str, old_str: &str) {
        let got = find_fuzzy_spans(content, old_str);
        let want = ref_find_fuzzy_spans(content, old_str);
        assert_eq!(
            span_tuples(&got),
            span_tuples(&want),
            "content={content:?} old={old_str:?}"
        );
    }

    #[test]
    fn streaming_matches_reference_on_edge_cases() {
        let cases = [
            ("", ""),
            ("abc", ""),
            ("", "abc"),
            ("   \t \r\n", " "),
            ("abc   \t\nxyz", "abc"),
            ("abc   \t\nxyz", "abc   "),
            ("abc   \t\nxyz", "xyz"),
            ("line1\r\nline2\r\n", "line1\nline2"),
            ("line1\rline2\rline3", "line1line2line3"),
            ("a  \r b", "a  b"),
            ("a  \r b", "a b"),
            ("\u{FF41}\u{FF42}\u{FF43} and abc", "abc"),
            ("\u{201C}hi\u{201D} \u{2014} ok", "\"hi\" - ok"),
            ("\u{FB03}x\u{FB03}", "ffi"),
            ("\u{FB03}", "f"),
            ("\u{FB03}\u{FB03}", "ffi"),
            ("x\u{00A8}y", "x \u{0308}y"),
            ("a\tb  \n c\t\n", "a\tb\n c"),
            ("\u{3000}a\u{00A0}b", "a b"),
            ("abc", "abc"),
            ("aaaa", "aa"),
            ("aabaaab", "aab"),
            ("a\nb\nc\n", "b\nc"),
            ("a\nb\nc", "c\n"),
            ("trailing spaces only     ", "     "),
            ("x     ", "x"),
            ("x     y", "x     y"),
            ("line with\u{2028}separator", "line with separator"),
            (" \r ", " "),
            ("x \r y", "x  y"),
        ];
        for (content, old) in cases {
            assert_same(content, old);
        }
    }

    #[test]
    fn streaming_matches_reference_on_generated_inputs() {
        let tokens = [
            "a", "b", "c", " ", "\t", "\n", "\r\n", "\r", "\u{FF41}", "\u{FB03}", "\u{201C}",
            "\u{201D}", "\u{3000}", "\u{00A8}", "中", "文", "1", "x  ", " \t",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let n = (next() % 40) as usize;
            let mut content = String::new();
            for _ in 0..n {
                content.push_str(tokens[(next() as usize) % tokens.len()]);
            }
            let old = match next() % 3 {
                0 => {
                    let chars: Vec<char> = content.chars().collect();
                    if chars.is_empty() {
                        String::new()
                    } else {
                        let a = (next() as usize) % chars.len();
                        let len = 1 + (next() as usize) % (chars.len() - a);
                        chars[a..a + len].iter().collect()
                    }
                }
                1 => {
                    let m = (next() % 20) as usize;
                    let mut s = String::new();
                    for _ in 0..m {
                        s.push_str(tokens[(next() as usize) % tokens.len()]);
                    }
                    s
                }
                _ => {
                    let chars: Vec<char> = content.chars().collect();
                    if chars.is_empty() {
                        String::new()
                    } else {
                        let a = (next() as usize) % chars.len();
                        let len = 1 + (next() as usize) % (chars.len() - a).min(12);
                        chars[a..a + len]
                            .iter()
                            .map(|c| if *c == 'a' { 'b' } else { *c })
                            .collect()
                    }
                }
            };
            assert_same(&content, &old);
        }
    }

    #[test]
    fn fuzzy_stream_handles_100k_line_fullwidth_input() {
        // 10 万行全角文本（1MB）：ASCII old_str 只能走 NFKC 模糊层，每行都命中。
        // 验证流式匹配在大量命中下区间/行号正确，且不因整文件归一化表或逐命中重扫退化。
        let mut content = String::with_capacity(1_000_000);
        for _ in 0..100_000 {
            content.push_str("\u{FF41}\u{FF42}\u{FF43}\n"); // ａｂｃ\n
        }
        assert_eq!(content.len(), 1_000_000);
        let t = std::time::Instant::now();
        let spans = find_fuzzy_spans(&content, "abc");
        let elapsed = t.elapsed();
        assert_eq!(spans.len(), 100_000);
        assert_eq!((spans[0].start, spans[0].end, spans[0].line), (0, 9, 1));
        let last = spans.last().unwrap();
        assert_eq!(last.line, 100_000);
        assert_eq!(last.end, content.len() - 1);
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "流式模糊匹配耗时异常: {elapsed:?}"
        );
    }

    /// 回归（2026-12-22 审计 #7）：NFKC 单字符多展开不得产生重复 span。
    /// `ﬀ`(U+FB00) 归一化为 `ffi`，匹配短串 `f` 时旧实现会为同一原文区间
    /// (0,3) push 两次，进而报「匹配 N 处」且 replace_all 自相矛盾地报区间重叠。
    #[test]
    fn fuzzy_nfkc_expansion_does_not_emit_duplicate_span() {
        let content = "\u{FB00}";
        let spans = find_fuzzy_spans(content, "f");
        assert_eq!(
            span_tuples(&spans),
            vec![(0, 3, 1)],
            "同一原文区间只能出现一个 span，实际: {:?}",
            span_tuples(&spans)
        );
        // 与参考实现保持一致，并验证 replace_all 不再自报重叠
        assert_same(content, "f");
        let selected = select_spans_for_request(&spans, None, true).unwrap();
        assert_eq!(selected.len(), 1);
    }

    #[test]
    fn fuzzy_stream_defers_large_whitespace_runs_without_pending_growth() {
        let spaces_only = " ".repeat(1_000_000);
        assert!(find_fuzzy_spans(&spaces_only, "x").is_empty());

        let mut content = " ".repeat(100_000);
        content.push('x');
        let spans = find_fuzzy_spans(&content, "x");
        assert_eq!(span_tuples(&spans), vec![(100_000, 100_001, 1)]);
        let spans = find_fuzzy_spans(&content, "   x");
        assert_eq!(span_tuples(&spans), vec![(99_997, 100_001, 1)]);
    }
}
