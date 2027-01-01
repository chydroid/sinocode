// =============================================================================
// Tauri Commands - 内联补全 / 内联编辑 / 诊断 / 查找替换 / 格式化
// =============================================================================

use std::collections::HashMap;
use std::sync::Arc;

use sinocode_models::types::{ChatMessage as ModelChatMessage, ChatRequest};

use crate::commands::fs::grep_content;
use crate::commands::mcp::resolve_command_path;
use crate::commands::util::{get_project_root, validate_path_within_root};
use crate::dto::*;
use crate::{decode_file_content, decode_terminal_output, encode_gui_write_bytes, AppState};

/// 内联代码补全
#[tauri::command]
pub(crate) async fn inline_completion(
    state: tauri::State<'_, Arc<AppState>>,
    request: InlineCompletionRequest,
) -> Result<InlineCompletionResponse, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let context_lines = request.context_lines.unwrap_or(20);
    let language = request.language.as_deref().unwrap_or("代码");

    // 根据光标位置截取上下文
    let lines: Vec<&str> = request.content.lines().collect();
    let cursor_line = request.cursor_line.min(lines.len().saturating_sub(1));
    let start_line = cursor_line.saturating_sub(context_lines / 2);
    let end_line = (cursor_line + context_lines / 2).min(lines.len());
    let context = lines[start_line..end_line].join("\n");

    let prompt = format!(
        "你是 {} 编程助手。根据以下光标处上下文，给出接下来要补全的代码片段，不解释，不重复已有内容。\n\n文件: {}\n上下文:\n{}{}\n\n光标位于第 {} 行第 {} 列，只输出补全代码:",
        language,
        request.file_path,
        context,
        "",
        request.cursor_line + 1,
        request.cursor_column + 1
    );

    let chat_request = ChatRequest::new("default", vec![ModelChatMessage::user(&prompt)])
        .with_max_tokens(256)
        .with_temperature(0.2);

    let start = std::time::Instant::now();

    // 引擎归一 B1：一次性调用同样过 PrepareRequest Gate deny/modify。
    let hook_manager = state.plugin_runtime.read().await.hook_manager().clone();
    let session_id = state.current_session_id.read().await.clone();

    // P2-盲区六：优先使用快速模型（Groq > DeepSeek > Ollama），降低补全延迟
    // Groq 推理延迟 ~200ms，DeepSeek ~500ms，Ollama 本地 ~100ms
    let fast_priority = [
        sinocode_models::ProviderType::Groq,
        sinocode_models::ProviderType::DeepSeek,
        sinocode_models::ProviderType::Ollama,
    ];

    for ptype in &fast_priority {
        for name in router.list_providers() {
            if let Some(provider) = router.get_provider(name) {
                if provider.provider_type() == *ptype {
                    if let Some(models) = router.list_models(name) {
                        if let Some(first_model) = models.first() {
                            let mut req = chat_request.clone();
                            req.model = first_model.clone();
                            tracing::info!("内联补全使用快速模型: {} / {}", name, first_model);
                            match sinocode_core::gated_direct_chat(
                                provider,
                                Some(&hook_manager),
                                session_id.as_deref(),
                                req,
                            )
                            .await
                            {
                                Ok(response) => {
                                    let completion = response
                                        .choices
                                        .first()
                                        .map(|c| c.message.content.as_text())
                                        .unwrap_or_default();
                                    let completion = clean_completion(&completion, language);
                                    return Ok(InlineCompletionResponse {
                                        completion,
                                        confidence: 0.85,
                                        model: response.model,
                                        latency_ms: start.elapsed().as_millis() as u64,
                                    });
                                }
                                Err(e) => {
                                    tracing::warn!("快速补全模型 {} 失败，尝试下一个: {}", name, e);
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 回退到默认路由（使用主模型）——引擎归一 B1：纳入 Gate + failover。
    tracing::info!("内联补全回退到默认路由");
    drop(router);
    match crate::commands::chat::gated_gui_chat((*state).clone(), chat_request).await {
        Ok(response) => {
            let completion = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            let completion = clean_completion(&completion, language);
            Ok(InlineCompletionResponse {
                completion,
                confidence: 0.85,
                model: response.model,
                latency_ms: start.elapsed().as_millis() as u64,
            })
        }
        Err(e) => Err(format!("补全失败: {}", e)),
    }
}

/// 清理模型返回的补全文本：去除代码块标记和语言前缀
pub(crate) fn clean_completion(completion: &str, language: &str) -> String {
    completion
        .trim_start_matches("```")
        .trim_start_matches(&format!("{}\n", language))
        .trim_start_matches("plaintext\n")
        .trim_end_matches("```")
        .trim()
        .to_string()
}

/// 内联 AI 编辑（Ctrl+K）
///
/// 根据自然语言指令修改选中的代码片段，返回修改后的完整代码。
/// 使用单次模型调用，不走完整 agent loop，避免副作用。
#[tauri::command]
pub(crate) async fn inline_edit(
    state: tauri::State<'_, Arc<AppState>>,
    request: InlineEditRequest,
) -> Result<String, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let language = request
        .language
        .as_deref()
        .map(|l| l.to_string())
        .unwrap_or_else(|| {
            std::path::Path::new(&request.file_path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("代码")
                .to_string()
        });
    let prompt = format!(
        "你是 {} 编程专家。按以下指令修改选中代码，只返回修改后的完整代码，不解释，不使用 markdown 代码块标记。\n\n指令：{}\n\n代码：\n{}",
        language, request.instruction, request.selected_text
    );

    let chat_request = ChatRequest::new("default", vec![ModelChatMessage::user(&prompt)])
        .with_max_tokens(2048)
        .with_temperature(0.3);

    // 引擎归一 B1：纳入 Gate + failover（仍是单次调用，不走 agent loop）。
    drop(router);
    match crate::commands::chat::gated_gui_chat((*state).clone(), chat_request).await {
        Ok(response) => {
            let edited = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            // 去除可能的代码块标记
            let edited = edited
                .trim_start_matches("```")
                .trim_start_matches(&format!("{}\n", language))
                .trim_start_matches("plaintext\n")
                .trim_end_matches("```")
                .trim()
                .to_string();
            Ok(edited)
        }
        Err(e) => Err(format!("内联编辑失败: {}", e)),
    }
}

/// 检查文件诊断信息（lint）
///
/// 根据文件类型运行对应的 linter，返回诊断列表。
/// Rust: cargo clippy; TypeScript: tsc; Python: ruff; Go: go vet
#[tauri::command]
pub(crate) async fn lint_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<DiagnosticInfo>, String> {
    let working_dir = get_project_root(&state).await;
    // G5: lint 会把路径交给外部 linter 进程，先做项目根沙箱校验，拒绝越界路径
    let validated = validate_path_within_root(&path, &working_dir, true).await?;
    let lint_path = validated.to_string_lossy().to_string();
    let ext = validated
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();

    let (linter, args): (String, Vec<String>) = match ext.as_str() {
        "rs" => (
            "cargo".to_string(),
            vec!["clippy".to_string(), "--message-format=json".to_string()],
        ),
        // R3b-13: 此前 tsc 未传文件路径，会检查整个项目所有 TS 文件，
        // 与 lint_file 单文件语义不符且耗时过长。改为只检查目标文件。
        "ts" | "tsx" => (
            "npx".to_string(),
            vec!["tsc".to_string(), "--noEmit".to_string(), lint_path.clone()],
        ),
        "py" => (
            "ruff".to_string(),
            vec![
                "check".to_string(),
                "--format=json".to_string(),
                lint_path.clone(),
            ],
        ),
        "go" => ("go".to_string(), vec!["vet".to_string(), lint_path.clone()]),
        _ => return Ok(Vec::new()),
    };

    let mut result = tokio::task::spawn_blocking(move || -> Result<Vec<DiagnosticInfo>, String> {
        let mut cmd = std::process::Command::new(linter);
        cmd.args(&args).current_dir(&working_dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let output = cmd
            .output()
            .map_err(|e| format!("运行 linter 失败: {}", e))?;

        let stdout = decode_terminal_output(&output.stdout);
        let stderr = decode_terminal_output(&output.stderr);
        let combined = format!("{}\n{}", stdout, stderr);

        let diagnostics = match ext.as_str() {
            "rs" => parse_cargo_clippy(&combined),
            "ts" | "tsx" => parse_tsc(&combined),
            "py" => parse_ruff(&stdout),
            "go" => parse_go_vet(&combined),
            _ => Vec::new(),
        };
        Ok(diagnostics)
    })
    .await
    .map_err(|e| format!("lint 任务失败: {}", e))??;

    // R9-F13: 仅为没有自带路径的诊断补充 file_path，使前端 DiagnosticItem 类型完整。
    // clippy / tsc 解析器已从输出中带上真实文件（多文件项目里被覆盖成目标路径会报错行）。
    for d in &mut result {
        if d.file_path.is_empty() {
            d.file_path = path.clone();
        }
    }

    Ok(result)
}

/// 解析 cargo clippy JSON 输出
pub(crate) fn parse_cargo_clippy(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(line) {
            if json.get("reason").and_then(|r| r.as_str()) == Some("compiler-message") {
                if let Some(msg) = json.get("message") {
                    let level = msg
                        .get("level")
                        .and_then(|l| l.as_str())
                        .unwrap_or("warning");
                    let message = msg.get("message").and_then(|m| m.as_str()).unwrap_or("");
                    let code = msg
                        .get("code")
                        .and_then(|c| c.get("code"))
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string());
                    if let Some(spans) = msg.get("spans").and_then(|s| s.as_array()) {
                        for span in spans {
                            if span.get("is_primary").and_then(|p| p.as_bool()) == Some(true) {
                                let line =
                                    span.get("line_start").and_then(|l| l.as_u64()).unwrap_or(1)
                                        as u32;
                                let column =
                                    span.get("column_start")
                                        .and_then(|c| c.as_u64())
                                        .unwrap_or(1) as u32;
                                let end_line = span
                                    .get("line_end")
                                    .and_then(|l| l.as_u64())
                                    .unwrap_or(line as u64)
                                    as u32;
                                let end_column = span
                                    .get("column_end")
                                    .and_then(|c| c.as_u64())
                                    .unwrap_or(column as u64)
                                    as u32;
                                let severity = match level {
                                    "error" => "error",
                                    "warning" => "warning",
                                    _ => "info",
                                };
                                let file_path = span
                                    .get("file_name")
                                    .and_then(|f| f.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                diagnostics.push(DiagnosticInfo {
                                    severity: severity.to_string(),
                                    message: message.to_string(),
                                    line,
                                    column,
                                    end_line,
                                    end_column,
                                    code: code.clone(),
                                    file_path,
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    diagnostics
}

/// 解析 tsc 输出
pub(crate) fn parse_tsc(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        // tsc 输出格式: file.ts(line,col): error TS1234: message
        if let Some(rest) = line.find("(") {
            let (file_part, rest) = line.split_at(rest);
            if let Some(end) = rest.find("): ") {
                let coords = &rest[1..end];
                let parts: Vec<&str> = coords.split(',').collect();
                if parts.len() >= 2 {
                    let file_path = file_part.trim().to_string();
                    let line_num = parts[0].trim().parse::<u32>().unwrap_or(1);
                    let col = parts[1].trim().parse::<u32>().unwrap_or(1);
                    let msg_part = &rest[end + 3..];
                    let (severity, message) = if msg_part.starts_with("error") {
                        ("error", msg_part.to_string())
                    } else if msg_part.starts_with("warning") {
                        ("warning", msg_part.to_string())
                    } else {
                        ("info", msg_part.to_string())
                    };
                    diagnostics.push(DiagnosticInfo {
                        severity: severity.to_string(),
                        message,
                        line: line_num,
                        column: col,
                        end_line: line_num,
                        end_column: col + 1,
                        code: None,
                        file_path,
                    });
                }
            }
        }
    }
    diagnostics
}

/// 解析 ruff JSON 输出
pub(crate) fn parse_ruff(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(output) {
        if let Some(arr) = json.as_array() {
            for item in arr {
                let location = item.get("location").unwrap_or(&serde_json::Value::Null);
                let line = location.get("row").and_then(|l| l.as_u64()).unwrap_or(1) as u32;
                let column = location.get("column").and_then(|c| c.as_u64()).unwrap_or(1) as u32;
                let end_location = item.get("end_location").unwrap_or(&serde_json::Value::Null);
                let end_line = end_location
                    .get("row")
                    .and_then(|l| l.as_u64())
                    .unwrap_or(line as u64) as u32;
                let end_column = end_location
                    .get("column")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(column as u64) as u32;
                let message = item.get("message").and_then(|m| m.as_str()).unwrap_or("");
                let code = item
                    .get("code")
                    .and_then(|c| c.as_str())
                    .map(|s| s.to_string());
                let severity = match item.get("severity").and_then(|s| s.as_str()) {
                    Some("E") | Some("error") => "error",
                    _ => "warning",
                };
                diagnostics.push(DiagnosticInfo {
                    severity: severity.to_string(),
                    message: message.to_string(),
                    line,
                    column,
                    end_line,
                    end_column,
                    code,
                    file_path: String::new(),
                });
            }
        }
    }
    diagnostics
}

/// 解析 go vet 输出
pub(crate) fn parse_go_vet(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        // go vet 输出格式: file.go:line:col: message
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() >= 4 {
            let line_num = parts[1].trim().parse::<u32>().unwrap_or(1);
            let col = parts[2].trim().parse::<u32>().unwrap_or(1);
            let message = parts[3].trim();
            let severity = if message.contains("error") {
                "error"
            } else {
                "warning"
            };
            diagnostics.push(DiagnosticInfo {
                severity: severity.to_string(),
                message: message.to_string(),
                line: line_num,
                column: col,
                end_line: line_num,
                end_column: col + 1,
                code: None,
                file_path: String::new(),
            });
        }
    }
    diagnostics
}

#[tauri::command]
pub(crate) async fn replace_in_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
    replacement: String,
    use_regex: bool,
    file_pattern: Option<String>,
) -> Result<Vec<ReplacePreview>, String> {
    let project_root = if path.is_empty() {
        get_project_root(&state).await
    } else {
        path
    };

    let regex_pattern = if use_regex {
        Some(regex::Regex::new(&pattern).map_err(|e| format!("无效正则: {}", e))?)
    } else {
        None
    };

    // 找到所有匹配。grep_content 只做 line.contains（字面量），
    // use_regex 时必须用真正的正则匹配器，否则带语法（如 \bfn\b）的模式找不到待替换行。
    let hits: Vec<(String, usize)> = match regex_pattern.as_ref() {
        Some(re) => grep_regex_lines(&state, project_root, re.clone()).await?,
        None => {
            let matches = grep_content(state, project_root, pattern.clone()).await?;
            matches.into_iter().map(|m| (m.path, m.line)).collect()
        }
    };

    let mut previews = Vec::new();
    for (hit_path, hit_line) in &hits {
        // 必须取磁盘上的**真实整行**，不能用 grep 的 preview。
        //
        // preview 生成时做了 `line.trim().chars().take(200)`：带缩进的行
        // （几乎所有代码）和超长行都会与真实行不一致，后续按整行比较必然
        // 失败 → 「预览里有 N 处匹配」但应用时一处都没改；若拿截断文本回写，
        // 还会把行尾内容截掉。这里按行号回读原文，替换后原样写回。
        // G5: 同步磁盘读会阻塞 async 执行器，移入 spawn_blocking（路径先 clone 成 owned）
        let read_path = hit_path.clone();
        let read_line = *hit_line;
        let old_text = match tokio::task::spawn_blocking(move || std::fs::read(&read_path))
            .await
            .map_err(|e| format!("读取文件任务失败: {}", e))?
        {
            Ok(bytes) => {
                let content = decode_file_content(&bytes);
                match content.lines().nth(read_line.saturating_sub(1)) {
                    Some(line) => line.to_string(),
                    None => continue,
                }
            }
            Err(_) => continue,
        };
        let new_text = if let Some(ref re) = regex_pattern {
            re.replace_all(&old_text, replacement.as_str()).to_string()
        } else {
            old_text.replace(&pattern, &replacement)
        };
        if old_text != new_text {
            previews.push(ReplacePreview {
                file_path: hit_path.clone(),
                line: *hit_line as u32,
                old_text,
                new_text,
            });
        }
    }

    // 文件过滤
    if let Some(fp) = file_pattern {
        let glob_pattern =
            glob::Pattern::new(&fp).map_err(|e| format!("无效文件过滤模式: {}", e))?;
        previews.retain(|p| {
            let name = std::path::Path::new(&p.file_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            glob_pattern.matches(name)
        });
    }

    Ok(previews)
}

/// 项目级查找替换 - 应用
#[tauri::command]
pub(crate) async fn apply_replacements(
    state: tauri::State<'_, Arc<AppState>>,
    replacements: Vec<ReplacePreview>,
) -> Result<u32, String> {
    let project_root = get_project_root(&state).await;
    let mut by_file: HashMap<String, Vec<ReplacePreview>> = HashMap::new();
    for r in replacements {
        by_file.entry(r.file_path.clone()).or_default().push(r);
    }

    let mut count = 0u32;
    for (file_path, items) in by_file {
        let validated = validate_path_within_root(&file_path, &project_root, true).await?;
        let content_bytes = tokio::fs::read(&validated)
            .await
            .map_err(|e| format!("读取文件失败 {}: {}", file_path, e))?;
        let content = decode_file_content(&content_bytes);

        // R3b-11: 按行号精准替换，而非全量字符串替换
        // 此前 new_content.replace(old_text, new_text) 会替换文件中所有匹配行，
        // 即使只有一行被预览。现改为按 line 号定位，仅替换对应行。
        //
        // v1.0.509：必须逐段保留原换行符。此前用 `content.lines()` + `join("\n")`
        // 重建，会把整份 CRLF 文件改成 LF —— 一次「替换一行」就造成全文件 diff
        // （git 显示每行都改），在 Windows 项目上是破坏性副作用。
        let (new_content, changed) = apply_line_replacements(&content, &items);

        if changed {
            // 编码往返一致（H2）：与 write_file_content 同口径，按磁盘原编码
            // 重编码写回（上面 content_bytes 即本次读到的原字节）。此前直接写
            // UTF-8 字符串，一次「替换一行」就把 GBK/UTF-16/BOM 文件整体转码。
            let bytes = encode_gui_write_bytes(Some(&content_bytes), &new_content, &validated)?;
            tokio::fs::write(&validated, &bytes)
                .await
                .map_err(|e| format!("写入文件失败 {}: {}", file_path, e))?;
            count += 1;
        }
    }
    Ok(count)
}

/// 按 1-based 行号精准替换（R3b-11），逐段保留原换行符（v1.0.509）。
///
/// 仅当行内容与 `old_text` 完全一致时才替换（防止预览后文件被修改导致
/// 替换错误行）。返回 `(新内容, 是否发生替换)`。
fn apply_line_replacements(content: &str, items: &[ReplacePreview]) -> (String, bool) {
    let mut changed = false;
    let mut new_content = String::with_capacity(content.len());
    for (idx, segment) in content.split_inclusive('\n').enumerate() {
        let (body, terminator) = match segment.strip_suffix('\n') {
            Some(without_lf) => match without_lf.strip_suffix('\r') {
                Some(without_crlf) => (without_crlf, "\r\n"),
                None => (without_lf, "\n"),
            },
            None => (segment, ""),
        };
        match items.iter().find(|it| it.line as usize == idx + 1) {
            Some(item) if body == item.old_text => {
                new_content.push_str(&item.new_text);
                changed = true;
            }
            _ => new_content.push_str(body),
        }
        new_content.push_str(terminator);
    }
    (new_content, changed)
}

/// 格式化文件
#[tauri::command]
pub(crate) async fn format_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Option<String>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let ext = validated
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();

    let validated_str = validated.to_string_lossy().to_string();
    let (formatter, args): (String, Vec<String>) = match ext.as_str() {
        "rs" => (
            "rustfmt".to_string(),
            vec![
                "--emit".to_string(),
                "stdout".to_string(),
                validated_str.clone(),
            ],
        ),
        "ts" | "tsx" | "js" | "jsx" => (
            "npx".to_string(),
            vec![
                "--yes".to_string(),
                "prettier".to_string(),
                "--parser".to_string(),
                ext_to_prettier_parser(&ext),
                validated_str.clone(),
            ],
        ),
        "py" => (
            "python".to_string(),
            vec!["-m".to_string(), "black".to_string(), "-".to_string()],
        ),
        "go" => ("gofmt".to_string(), vec![validated_str.clone()]),
        _ => return Ok(None),
    };

    let content = decode_file_content(
        &tokio::fs::read(&validated)
            .await
            .map_err(|e| format!("读取文件失败: {}", e))?,
    );

    let ext_clone = ext.clone();
    // 解析 formatter 完整路径（Windows 下 npx → npx.cmd 等），避免 Command::new 找不到程序
    // 而误报 program not found；formatter 未安装时优雅跳过本次格式化（文件已保存成功）
    let resolved_formatter = match resolve_command_path(&formatter).await {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        let mut cmd = std::process::Command::new(&resolved_formatter);
        cmd.args(&args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // 对于 Python black，通过 stdin 传入内容
        if ext_clone == "py" {
            cmd.stdin(std::process::Stdio::piped());
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::piped());
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                // P7.3b: formatter 程序未安装（program not found）属"格式化工具不可用"，
                // 文件已保存成功，不应按失败弹黄色警告，优雅跳过本次格式化即可
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("启动 formatter 失败: {}", e)),
            };
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                // P7.3a: write_all 失败时（如 formatter 崩溃导致 broken pipe）必须显式 kill 子进程，
                // 否则 std::process::Child::drop 既不 kill 也不 wait，子进程变为僵尸/孤儿
                if let Err(e) = stdin.write_all(content.as_bytes()) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("写入 stdin 失败: {}", e));
                }
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("等待 formatter 失败: {}", e))?;
            if output.status.success() {
                let formatted = decode_terminal_output(&output.stdout).to_string();
                if formatted != content {
                    return Ok(Some(formatted));
                }
            }
            return Ok(None);
        }

        let output = match cmd.output() {
            Ok(o) => o,
            // P7.3b: formatter 程序未安装（program not found）属"格式化工具不可用"，
            // 文件已保存成功，不应按失败弹黄色警告，优雅跳过本次格式化即可
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("运行 formatter 失败: {}", e)),
        };
        if output.status.success() {
            let formatted = decode_terminal_output(&output.stdout).to_string();
            if formatted != content {
                return Ok(Some(formatted));
            }
        }
        Ok(None)
    })
    .await
    .map_err(|e| format!("格式化任务失败: {}", e))?;

    result
}

/// 正则模式下的内容搜索：与 `grep_content` 同口径遍历（跳过隐藏/构建目录与超大文件），
/// 但按正则匹配。返回 (路径, 行号)。
async fn grep_regex_lines(
    state: &tauri::State<'_, Arc<AppState>>,
    root: String,
    re: regex::Regex,
) -> Result<Vec<(String, usize)>, String> {
    const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
    let project_root = get_project_root(state).await;
    let validated = validate_path_within_root(&root, &project_root, true).await?;
    tokio::task::spawn_blocking(move || {
        fn walk(dir: &std::path::Path, re: &regex::Regex, results: &mut Vec<(String, usize)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.starts_with('.')
                        || name == "node_modules"
                        || name == "target"
                        || name == "__pycache__"
                        || name == "dist"
                        || name == ".git"
                    {
                        continue;
                    }
                    walk(&path, re, results);
                } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    let too_big = std::fs::metadata(&path)
                        .map(|m| m.len() > MAX_FILE_BYTES)
                        .unwrap_or(true);
                    if too_big {
                        continue;
                    }
                    if let Ok(bytes) = std::fs::read(&path) {
                        let content = decode_file_content(&bytes);
                        for (idx, line) in content.lines().enumerate() {
                            if re.is_match(line) {
                                results.push((path.to_string_lossy().to_string(), idx + 1));
                            }
                        }
                    }
                }
            }
        }
        let mut results = Vec::new();
        walk(&validated, &re, &mut results);
        results.truncate(100);
        results
    })
    .await
    .map_err(|e| format!("搜索任务失败: {}", e))
}

/// 将文件扩展名映射为 prettier parser 名称
pub(crate) fn ext_to_prettier_parser(ext: &str) -> String {
    match ext {
        "ts" | "tsx" => "typescript".to_string(),
        "js" | "jsx" => "babel".to_string(),
        _ => "babel".to_string(),
    }
}

#[cfg(test)]
mod apply_replacements_encoding_tests {
    use super::apply_line_replacements;
    use crate::dto::ReplacePreview;
    use crate::{decode_file_content, encode_gui_write_bytes};
    use std::path::Path;

    fn replace_line(content: &str, line: u32, old_text: &str, new_text: &str) -> (String, bool) {
        let items = vec![ReplacePreview {
            file_path: "t".to_string(),
            line,
            old_text: old_text.to_string(),
            new_text: new_text.to_string(),
        }];
        apply_line_replacements(content, &items)
    }

    /// GBK 文件替换一行后必须仍按 GBK 写回，且 CRLF 完整保留。
    #[test]
    fn gbk_replacement_roundtrip_keeps_encoding_and_crlf() {
        let (original, _, had_errors) = encoding_rs::GBK.encode("echo 你好\r\necho 旧行\r\n");
        assert!(!had_errors);
        let content = decode_file_content(&original);
        let (new_content, changed) = replace_line(&content, 2, "echo 旧行", "echo 新行");
        assert!(changed);
        let bytes =
            encode_gui_write_bytes(Some(&original), &new_content, Path::new("a.bat")).unwrap();
        assert!(
            std::str::from_utf8(&bytes).is_err(),
            "GBK 中文写回不应变成合法 UTF-8（否则一次替换即全文件转码）"
        );
        assert_eq!(decode_file_content(&bytes), "echo 你好\r\necho 新行\r\n");
    }

    /// UTF-16 LE（记事本「Unicode」）文件替换后 BOM 与字节序不得丢失。
    #[test]
    fn utf16_replacement_roundtrip_keeps_bom() {
        let mut original = vec![0xFF, 0xFE];
        for unit in "Write-Host 你好\r\nWrite-Host 旧行\r\n".encode_utf16() {
            original.extend_from_slice(&unit.to_le_bytes());
        }
        let content = decode_file_content(&original);
        let (new_content, changed) =
            replace_line(&content, 2, "Write-Host 旧行", "Write-Host 新行");
        assert!(changed);
        let bytes =
            encode_gui_write_bytes(Some(&original), &new_content, Path::new("a.ps1")).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xFE], "UTF-16 LE BOM 必须保留");
        assert_eq!(
            decode_file_content(&bytes),
            "Write-Host 你好\r\nWrite-Host 新行\r\n"
        );
    }

    /// 替换文本含原编码无法表示的字符时必须拒写（返回错误），不得写成实体。
    #[test]
    fn gbk_replacement_rejects_unrepresentable_chars() {
        let (original, _, _) = encoding_rs::GBK.encode("echo 你好\r\n");
        let content = decode_file_content(&original);
        let (new_content, changed) = replace_line(&content, 1, "echo 你好", "echo 😀");
        assert!(changed);
        let err = encode_gui_write_bytes(Some(&original), &new_content, Path::new("a.bat"))
            .expect_err("GBK 无法表示 emoji，必须拒写");
        assert!(err.contains("UTF-8"), "错误须指导转 UTF-8: {err}");
    }

    /// 行内容不匹配（预览后文件被改）时不得替换、不得触发写回。
    #[test]
    fn mismatched_line_is_not_replaced() {
        let (new_content, changed) = replace_line("行一\n行二\n", 2, "别的行", "新行");
        assert!(!changed);
        assert_eq!(new_content, "行一\n行二\n");
    }

    /// 无结尾换行的文件替换末行后不得被追加换行。
    #[test]
    fn last_line_without_newline_keeps_no_trailing_newline() {
        let (new_content, changed) = replace_line("a\r\nb", 2, "b", "c");
        assert!(changed);
        assert_eq!(new_content, "a\r\nc");
    }
}
