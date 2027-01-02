// =============================================================================
// SinoCode Tools - 工具执行器：list_directory / grep 与会话历史
// =============================================================================

use super::*;

// =============================================================================
// 新增工具执行函数
// =============================================================================

/// 执行 list_directory：列出目录内容
///
/// 参数: path (必须), recursive (可选，默认 false)
pub(super) async fn execute_list_directory(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // path 缺省回退项目根目录
    let dir_path = match get_optional_path_arg(args) {
        Some(p) if !p.trim().is_empty() => p.to_string(),
        _ => context.working_dir.clone(),
    };

    // 读取不受项目根围栏（DSH fs-sandbox：沙箱只约束写入；2026-12-19）
    let full_path = resolve_read_path(&dir_path, context)?;

    let recursive = args
        .get("recursive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let metadata =
        tokio::fs::metadata(&full_path)
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "list_directory".to_string(),
                message: format!(
                    "无法访问路径 '{}': {}{}",
                    full_path.display(),
                    io_error_reason(&e),
                    path_correction_hint(&full_path)
                ),
            })?;

    if !metadata.is_dir() {
        return Err(ToolError::ExecutionFailed {
            tool: "list_directory".to_string(),
            message: format!("'{}' 不是目录", full_path.display()),
        });
    }

    let mut items: Vec<DirLine> = Vec::new();
    list_directory_recursive(&full_path, "", 0, recursive, &mut items).await;

    // 条目数上限：递归大项目可达上万项，只留前 MAX_ENTRIES 条并提示定向搜索
    const MAX_ENTRIES: usize = 1500;
    let total = items
        .iter()
        .filter(|l| matches!(l, DirLine::Item { .. }))
        .count();
    let truncated = total > MAX_ENTRIES;
    let notices: Vec<&str> = items
        .iter()
        .filter_map(|l| match l {
            DirLine::Notice(m) => Some(m.as_str()),
            _ => None,
        })
        .collect();
    let mut entries: Vec<&DirLine> = items
        .iter()
        .filter(|l| matches!(l, DirLine::Item { .. }))
        .collect();
    // 目录在前、再按相对路径排序
    entries.sort_by(|a, b| match (a, b) {
        (
            DirLine::Item {
                is_dir: da,
                rel: ra,
                ..
            },
            DirLine::Item {
                is_dir: db,
                rel: rb,
                ..
            },
        ) => db.cmp(da).then_with(|| ra.cmp(rb)),
        _ => std::cmp::Ordering::Equal,
    });
    if truncated {
        entries.truncate(MAX_ENTRIES);
    }

    let result = if total == 0 {
        let mut s = format!("目录 '{}' 为空", full_path.display());
        for n in &notices {
            s.push_str(&format!("\n[SKIP] {}", n));
        }
        s
    } else {
        let mut s = format!("目录 '{}' 内容 ({} 项):\n", full_path.display(), total);
        for line in &entries {
            if let DirLine::Item { depth, is_dir, rel } = line {
                let tag = if *is_dir { "[DIR] " } else { "[FILE]" };
                if recursive {
                    s.push_str(&format!("{}{} {}\n", "  ".repeat(*depth), tag, rel));
                } else {
                    let name = rel.rsplit('/').next().unwrap_or(rel);
                    s.push_str(&format!("{} {}\n", tag, name));
                }
            }
        }
        for n in &notices {
            s.push_str(&format!("[SKIP] {}\n", n));
        }
        if truncated {
            s.push_str(&format!(
                "...(共 {} 项，仅展示前 {} 项；定位具体文件请用 search_files 按 pattern/content 定向搜索)\n",
                total, MAX_ENTRIES
            ));
        }
        s
    };

    // 缺省 path 时注明列的是项目根目录
    let prefix = if get_optional_path_arg(args)
        .map(|p| p.trim().is_empty())
        .unwrap_or(true)
    {
        format!(
            "（未指定 path，已默认列出项目根目录 '{}'）\n",
            full_path.display()
        )
    } else {
        String::new()
    };

    Ok(ToolExecutionResult::success(
        "list_directory",
        truncate_output_smart_v2(
            &format!("{prefix}{result}"),
            TRUNCATE_DEFAULT_MAX_LINES,
            8000,
        )
        .content,
    ))
}

/// list_directory 收集的行：条目（深度/是否目录/相对根目录路径）或读取告警
pub(super) enum DirLine {
    Item {
        depth: usize,
        is_dir: bool,
        rel: String,
    },
    Notice(String),
}

/// 列出目录内容；recursive=true 时递归（最大深度 32，防符号链接环/超深目录）。
/// 单个子目录读取失败只记 Notice，不中断整体列表。
pub(super) fn list_directory_recursive<'a>(
    dir: &'a Path,
    rel_prefix: &'a str,
    depth: usize,
    recursive: bool,
    items: &'a mut Vec<DirLine>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        const MAX_DEPTH: usize = 32;
        if depth >= MAX_DEPTH {
            items.push(DirLine::Notice(format!(
                "已达最大递归深度 {}，跳过: {}",
                MAX_DEPTH,
                dir.display()
            )));
            return;
        }

        let mut read_dir = match tokio::fs::read_dir(dir).await {
            Ok(rd) => rd,
            Err(e) => {
                items.push(DirLine::Notice(format!(
                    "无法读取目录 {}: {}",
                    dir.display(),
                    io_error_reason(&e)
                )));
                return;
            }
        };

        loop {
            let entry = match read_dir.next_entry().await {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(e) => {
                    items.push(DirLine::Notice(format!("读取目录条目失败: {}", e)));
                    break;
                }
            };

            let name = entry.file_name().to_string_lossy().to_string();
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", rel_prefix, name)
            };
            let is_dir = match entry.file_type().await {
                Ok(t) => t.is_dir(),
                Err(e) => {
                    items.push(DirLine::Notice(format!(
                        "无法获取文件类型 '{}': {}",
                        rel, e
                    )));
                    continue;
                }
            };

            if is_dir {
                items.push(DirLine::Item {
                    depth,
                    is_dir: true,
                    rel: rel.clone(),
                });
                if recursive {
                    // v1.0.410：递归时剪枝统一忽略名单（node_modules/target/.git 等），
                    // 避免大仓递归列目录被依赖目录淹没；非递归单层列举不受影响。
                    if is_ignored_dir_name(&name) {
                        items.push(DirLine::Notice(format!(
                            "已跳过忽略目录（依赖/构建产物）: {}",
                            rel
                        )));
                    } else {
                        list_directory_recursive(&entry.path(), &rel, depth + 1, true, items).await;
                    }
                }
            } else {
                items.push(DirLine::Item {
                    depth,
                    is_dir: false,
                    rel,
                });
            }
        }
    })
}

// =============================================================================
// #11 Grep 单行 500 字符截断（Pi 式，防 minified JS 场景输出爆炸）
// =============================================================================
pub(super) const GREP_MAX_LINE_LENGTH: usize = 500;

pub(super) fn truncate_grep_line(line: &str) -> String {
    if line.chars().count() <= GREP_MAX_LINE_LENGTH {
        line.to_string()
    } else {
        let truncated: String = line.chars().take(GREP_MAX_LINE_LENGTH).collect();
        format!("{}... [truncated]", truncated)
    }
}

/// 判断内容正则是否需要 ripgrep 的 `--multiline`（-U）。
///
/// rg 默认拒绝匹配换行：模型写 `a\nb`（JSON 中为 `a\\nb`）时直接以 exit 2
/// 报 "the literal \"\\n\" is not allowed in a regex"，一次调用白费。
/// 检测到换行转义/真实换行后自动开启多行模式，而不是把调用打回让模型改写法。
pub(super) fn pattern_needs_multiline(pattern: &str) -> bool {
    pattern.contains('\n') || pattern.contains("\\n") || pattern.contains("\\r")
}

/// 为 rg 的 exit 2 错误补充可执行提示（正则语法类问题）
fn rg_error_with_hint(stderr: &str) -> String {
    let mut msg = stderr.to_string();
    if stderr.contains("not allowed in a regex") || stderr.contains("regex parse error") {
        msg.push_str(
            "\n[提示] pattern 需为合法正则；跨行匹配可直接写 \\n（工具会自动启用 --multiline）。",
        );
    }
    msg
}

/// 使用 ripgrep 执行正则搜索
///
/// `spill_dir` 为超限结果落盘目录：展示上限不变，但完整命中列表写盘，
/// 模型可用 `read_file` 分页取回（DSH glob/grep 的 spillStore 同源设计）。
pub(super) async fn execute_grep_with_ripgrep(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
    case_insensitive: bool,
    spill_dir: Option<&Path>,
) -> ToolResult<ToolExecutionResult> {
    // 兼容别名：include/glob → file_pattern
    let file_pattern = get_optional_string_arg(args, "file_pattern")
        .or_else(|| get_optional_string_arg(args, "include"))
        .or_else(|| get_optional_string_arg(args, "glob"));

    // v1.0.224：正则合法性预检。模型常把字面量文本（如 `foo(`、`a|b.txt`）当正则传，
    // rg 会以 exit 2 报错。此处先用 regex crate 预编译：非法正则自动降级为
    // --fixed-strings 字面量匹配，并在结果中标注，保证首次调用即有可用结果。
    let (use_fixed_strings, regex_note) = match regex::Regex::new(pattern) {
        Ok(_) => (false, String::new()),
        Err(e) => (
            true,
            format!(
                "[提示] pattern '{}' 不是合法正则（{}），已自动按字面量文本匹配。\n",
                pattern, e
            ),
        ),
    };

    // v1.0.409：主用内置 ripgrep 15.2.0（resources/bin/rg.exe），PATH rg 兜底；
    // --json 结构化输出：确定性解析 path/line/text，规避路径含冒号、二进制等歧义，
    // 与 Claude Code/Codex 内置 rg 的用法对齐。
    let rg_program: std::ffi::OsString = resolve_bundled_ripgrep()
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("rg"));
    let mut cmd = command_no_window(&rg_program);
    cmd.arg("--color=never")
        .arg("--json")
        .arg("--max-count=50")
        .arg("--max-filesize=10M");
    // 跨行正则（pattern 含 `\n`/`\r` 转义或真实换行）必须显式开启多行模式，
    // 否则 rg 以 exit 2 拒绝。见 pattern_needs_multiline 的说明。
    let multiline = pattern_needs_multiline(pattern);
    if multiline {
        cmd.arg("--multiline");
    }
    if use_fixed_strings {
        cmd.arg("--fixed-strings");
    }
    cmd.arg("-e").arg(pattern);

    for g in rg_ignore_globs() {
        cmd.arg("--glob").arg(g);
    }

    if case_insensitive {
        cmd.arg("-i");
    }

    // 如果指定了文件模式过滤
    if let Some(glob_pattern) = file_pattern {
        if glob_pattern != "**/*" && !glob_pattern.is_empty() {
            cmd.arg("--glob").arg(glob_pattern);
        }
    }

    cmd.arg(search_dir);

    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| {
            ToolError::TimeoutError(format!(
                "search_files timed out (60s) searching '{}'; try narrowing the search scope",
                pattern
            ))
        })?
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "search_files".to_string(),
            message: format!("ripgrep execution failed: {}", e),
        })?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stderr = crate::decode_output(&output.stderr);
    if exit_code == 2 {
        return Err(ToolError::ExecutionFailed {
            tool: "search_files".to_string(),
            message: format!("ripgrep error: {}", rg_error_with_hint(stderr.trim())),
        });
    }

    let stdout = crate::decode_output(&output.stdout);

    // 解析 --json 流（每行一个 JSON 消息），只取 type="match" 的命中。
    // 输出格式与旧文本模式保持一致：`相对路径:行号:内容`。
    let mut rendered: Vec<String> = Vec::new();
    let mut json_errors: Vec<String> = Vec::new();
    for raw_line in stdout.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(raw_line) else {
            continue;
        };
        let Some(kind) = event.get("type").and_then(|t| t.as_str()) else {
            continue;
        };
        match kind {
            "match" => {
                let path_text = event
                    .pointer("/data/path/text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                let line_no = event.pointer("/data/line_number").and_then(|n| n.as_u64());
                let hit_text = event
                    .pointer("/data/lines/text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .trim_end_matches(['\n', '\r']);
                // 路径相对搜索目录展示（正斜杠归一），失败则用原始路径。
                // path 直接指向单个文件时无法 strip_prefix，退回文件名。
                let rel = if search_dir.is_file() {
                    Path::new(path_text)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path_text.replace('\\', "/"))
                } else {
                    Path::new(path_text)
                        .strip_prefix(search_dir)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| path_text.replace('\\', "/"))
                };
                let rel = rel.trim_start_matches('/');
                let line = match line_no {
                    Some(n) => format!("{}:{}:{}", rel, n, hit_text),
                    None => format!("{}:{}", rel, hit_text),
                };
                rendered.push(line);
            }
            "error" => {
                if let Some(msg) = event.pointer("/data/message/text").and_then(|t| t.as_str()) {
                    if !msg.trim().is_empty() {
                        json_errors.push(msg.trim().to_string());
                    }
                }
            }
            _ => {}
        }
    }

    let total = rendered.len();
    let result = if total == 0 {
        // v1.0.224：exit 1 = 无匹配（正常）；若同时有告警（个别目录无权限等），
        // 附带说明避免模型误以为全部目录都已搜索。
        let mut notes: Vec<String> = Vec::new();
        if !stderr.trim().is_empty() {
            notes.push(format!("[stderr] {}", stderr.trim()));
        }
        for e in json_errors.iter().take(5) {
            notes.push(format!("[rg] {}", e));
        }
        let warn_note = if notes.is_empty() {
            String::new()
        } else {
            format!("\n{}", notes.join("\n"))
        };
        format!("{}no matches for '{}'{}", regex_note, pattern, warn_note)
    } else {
        // #11 行级截断（minified JS 行可能上万字符）
        let shown: Vec<String> = rendered
            .iter()
            .take(100)
            .map(|l| truncate_grep_line(l))
            .collect();
        if total > shown.len() {
            // 展示上限（100 条）保持不变；完整命中列表落盘供分页取回。
            // 此前 5000 条命中只能看到 100 条，其余**永久丢失**，模型只能反复换
            // pattern 盲猜；落盘失败时降级为现状提示，不影响本次结果成功。
            let spill_note = spill_dir
                .and_then(|dir| super::output_spool::spill_list(dir, "search", &rendered))
                .map(|p| {
                    format!(
                        "\n[完整结果已落盘] 全部 {} 条见 {}，可用 read_file 配合 offset/limit 分页读取",
                        total,
                        p.display()
                    )
                })
                .unwrap_or_default();
            format!(
                "{}{} matches (showing first {}):\n{}\n... 还有 {} 条未展示，可用 file_pattern 缩小范围或更换更精确的 pattern{}",
                regex_note, total, shown.len(), shown.join("\n"), total - shown.len(), spill_note
            )
        } else {
            format!("{}{} matches:\n{}", regex_note, total, shown.join("\n"))
        }
    };

    Ok(ToolExecutionResult::success(
        "search_files",
        truncate_output_smart_v2(&result, TRUNCATE_DEFAULT_MAX_LINES, TRUNCATE_BODY_BYTES).content,
    ))
}

/// 降级方案：逐文件正则匹配（无 ripgrep 时使用）
pub(super) async fn execute_grep_fallback(
    pattern: &str,
    search_dir: &Path,
    args: &serde_json::Value,
    case_insensitive: bool,
    spill_dir: Option<&Path>,
) -> ToolResult<ToolExecutionResult> {
    // 编译正则表达式
    // v1.0.224：与 rg 路径对齐——非法正则自动降级为字面量匹配（regex::escape），
    // 而非直接报错。模型传 `foo(` 这类文本时两条执行路径行为一致。
    let (effective_pattern, literal_note) = match regex::RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
    {
        Ok(_) => (pattern.to_string(), String::new()),
        Err(e) => (
            regex::escape(pattern),
            format!(
                "[提示] pattern '{}' 不是合法正则（{}），已自动按字面量文本匹配。\n",
                pattern, e
            ),
        ),
    };
    let re = regex::RegexBuilder::new(&effective_pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| ToolError::InvalidArguments {
            tool: "search_files".to_string(),
            message: format!("invalid regex '{}': {}", pattern, e),
        })?;
    // 与 rg 路径保持一致：含换行的 pattern 按整段内容匹配（rg 侧对应 -U）
    let multiline = pattern_needs_multiline(pattern);

    let file_glob = get_optional_string_arg(args, "file_pattern")
        .or_else(|| get_optional_string_arg(args, "include"))
        .or_else(|| get_optional_string_arg(args, "glob"))
        .unwrap_or("**/*");

    // 构建 glob 模式
    // B-5 修复：绝对路径 file_pattern 若不在 search_dir 下，直接逐文件读取会越过
    // search_dir 边界（文件名分支 search_shell.rs 已拒绝绝对路径，内容分支漏了对称校验）。
    // 回退为相对 **/* 并告警，与文件名分支行为对齐。
    let file_glob = if Path::new(file_glob).is_absolute() {
        let canonical_search_dir =
            std::fs::canonicalize(search_dir).unwrap_or_else(|_| search_dir.to_path_buf());
        let canonical_pattern = std::fs::canonicalize(Path::new(file_glob))
            .unwrap_or_else(|_| Path::new(file_glob).to_path_buf());
        if !canonical_pattern.starts_with(&canonical_search_dir) {
            tracing::warn!(
                "search_files: 绝对路径 file_pattern '{}' 不在 search_dir 下，已回退为相对 **/*",
                file_glob
            );
            "**/*".to_string()
        } else {
            file_glob.to_string()
        }
    } else {
        file_glob.to_string()
    };

    let full_glob = if Path::new(&file_glob).is_absolute() {
        file_glob.replace('\\', "/")
    } else {
        let dir_str = search_dir.to_string_lossy().replace('\\', "/");
        format!("{}/{}", dir_str, file_glob)
    };

    let gitignore = crate::gitignore::GitignoreMatcher::load_from_project(search_dir);

    let mut results = Vec::new();
    // R4.3j: 结果数上限，防止高频关键词匹配大文件时 results 膨胀导致 OOM
    const MAX_RESULTS: usize = 5000;

    // path 直接指向单个文件时（内容搜索的合法用法），不再走 glob 枚举；
    // 否则按 file_pattern 展开候选文件。
    let candidates: Vec<std::path::PathBuf> = if search_dir.is_file() {
        vec![search_dir.to_path_buf()]
    } else {
        match glob::glob(&full_glob) {
            Ok(paths) => paths
                .filter_map(|entry| match entry {
                    Ok(e) => Some(e),
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                        None
                    }
                })
                .collect(),
            Err(e) => {
                return Err(ToolError::ExecutionFailed {
                    tool: "search_files".to_string(),
                    message: format!("invalid glob pattern '{}': {}", file_glob, e),
                });
            }
        }
    };

    for entry in candidates {
        // 达到上限时停止搜索
        if results.len() > MAX_RESULTS {
            break;
        }

        // 只搜索文件
        if !entry.is_file() {
            continue;
        }

        // 跳过忽略目录中的文件
        if should_skip_path(&entry) || gitignore.is_ignored(&entry, false) {
            continue;
        }

        // 2027-01-02 审计：rg 不可用时逐文件读全文，必须与 read_file 对齐 512MB
        // 内存安全上限（read_file.rs:117），否则大文件可让 search_files 回退路径 OOM。
        const MAX_FALLBACK_READ_BYTES: u64 = 512 * 1024 * 1024;
        match tokio::fs::metadata(&entry).await {
            Ok(meta) if meta.len() > MAX_FALLBACK_READ_BYTES => {
                tracing::warn!(
                    "search_files: 跳过超大文件 '{}'（{} MB > {} MB 上限）",
                    entry.display(),
                    meta.len() / (1024 * 1024),
                    MAX_FALLBACK_READ_BYTES / (1024 * 1024)
                );
                continue;
            }
            Err(_) => continue,
            Ok(_) => {}
        }
        // 使用 decode_output 支持多编码（UTF-8/GBK/Shift_JIS/Big5）
        let raw_bytes = match tokio::fs::read(&entry).await {
            Ok(b) => b,
            Err(_) => continue,
        };
        // 二进制文件检测：检查前 8KB 是否包含 null 字节
        let check_len = raw_bytes.len().min(8192);
        if raw_bytes[..check_len].contains(&0x00) {
            continue;
        }
        let file_content = crate::decode_output(&raw_bytes);

        if multiline {
            // 跨行正则：在整段内容上匹配，并反算命中位置的行号
            let file_path_str = entry.to_string_lossy().to_string();
            for m in re.find_iter(&file_content) {
                let line_no = file_content[..m.start()]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count()
                    + 1;
                // 跨行命中在单行展示中把换行折成 \n，避免破坏 "路径:行号:内容" 格式
                let matched = m.as_str().replace(['\r', '\n'], "\\n");
                results.push(format!(
                    "{}:{}: {}",
                    file_path_str,
                    line_no,
                    truncate_grep_line(&matched)
                ));
                if results.len() > MAX_RESULTS {
                    break;
                }
            }
        } else {
            // 逐行正则匹配
            for line in file_content.lines() {
                if re.is_match(line) {
                    let file_path_str = entry.to_string_lossy().to_string();
                    // #11 行级截断（minified JS 等长行）
                    let truncated_line = truncate_grep_line(line);
                    results.push(format!("{}: {}", file_path_str, truncated_line));
                    if results.len() > MAX_RESULTS {
                        break;
                    }
                }
            }
        }
    }

    // §9.32：多收集的 1 条在这里定谳——超过上限才是真截断（提示改确定性
    // 措辞并裁回上限），恰达上限不再显示截断提示（Pi #11747 同源细节）
    let truncated = results.len() > MAX_RESULTS;
    if truncated {
        results.truncate(MAX_RESULTS);
    }
    let count = results.len();
    let result = if results.is_empty() {
        format!("{}no matches for '{}'", literal_note, pattern)
    } else if truncated {
        // 展示上限（MAX_RESULTS）不变；完整命中列表落盘，避免最终行级截断后
        // 尾部命中永久丢失。
        let spill_note = spill_dir
            .and_then(|dir| super::output_spool::spill_list(dir, "search", &results))
            .map(|p| {
                format!(
                    "\n[完整结果已落盘] 见 {}，可用 read_file 配合 offset/limit 分页读取",
                    p.display()
                )
            })
            .unwrap_or_default();
        format!(
            "{}{}+ matches (limit {}, 已截断):\n{}{}",
            literal_note,
            count,
            MAX_RESULTS,
            results.join("\n"),
            spill_note
        )
    } else {
        format!("{}{} matches:\n{}", literal_note, count, results.join("\n"))
    };

    Ok(ToolExecutionResult::success(
        "search_files",
        truncate_output_smart_v2(&result, TRUNCATE_DEFAULT_MAX_LINES, TRUNCATE_BODY_BYTES).content,
    ))
}

// =============================================================================
// 多文件原子编辑事务
// =============================================================================

/// 执行 read_session_history：按时间顺序直接读取会话历史消息
pub(super) async fn execute_read_session_history(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let searcher = match &context.session_history_searcher {
        Some(s) => s,
        None => {
            return Ok(ToolExecutionResult::failure(
                "read_session_history",
                "会话历史搜索器未初始化，无法读取会话历史。",
            ));
        }
    };

    let session_id = args.get("session_id").and_then(|v| v.as_str());
    let scope = args.get("scope").and_then(|v| v.as_str());
    let from_offset = args
        .get("from_offset")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let count = args.get("count").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
    let role_filter = args.get("role_filter").and_then(|v| v.as_str());
    let max_fallback_sessions = args
        .get("max_fallback_sessions")
        .and_then(|v| v.as_u64())
        .unwrap_or(3) as usize;

    let results = searcher
        .read_history(
            session_id,
            scope,
            from_offset,
            count,
            role_filter,
            max_fallback_sessions,
        )
        .await;

    if results.is_empty() {
        return Ok(ToolExecutionResult::success(
            "read_session_history",
            "没有可读取的会话历史消息。",
        ));
    }

    Ok(ToolExecutionResult::success(
        "read_session_history",
        truncate_output_smart_v2(&results, TRUNCATE_DEFAULT_MAX_LINES, TRUNCATE_BODY_BYTES).content,
    ))
}

/// 执行 list_sessions：列出最近活跃的会话
pub(super) async fn execute_list_sessions(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let searcher = match &context.session_history_searcher {
        Some(s) => s,
        None => {
            return Ok(ToolExecutionResult::failure(
                "list_sessions",
                "会话历史搜索器未初始化，无法列出会话。",
            ));
        }
    };

    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;

    let results = searcher.list_sessions(limit).await;

    Ok(ToolExecutionResult::success(
        "list_sessions",
        truncate_output_smart_v2(&results, TRUNCATE_DEFAULT_MAX_LINES, TRUNCATE_BODY_BYTES).content,
    ))
}

/// v1.0.457：把模型「拍平」的 todo_write 参数还原成 schema 要求的嵌套形态。
///
/// # 真实会话证据
///
/// `todo_write` 的 schema 是**两层**：`{todos: [{content, status, priority}]}`。
/// 但工具清单里绝大多数工具都是扁平的（`{file_path}`、`{command}`、`{pattern}`），
/// 模型会把这套写法外推过来，直接输出
/// `{"content": "读 README", "status": "pending", "priority": "high"}`。
/// 历史会话统计 690 次调用：674 次形态正确、**16 次被拍平**，
/// 全部以 `"todos" is a required property` 失败。
///
/// # 为什么放在这里（以及为什么它不是死代码）
///
/// `execute_todo_write` 里曾有过同类「缺参兜底校验」，后来被删除了 —— 那是
/// **死代码**：步骤 3.6 的 schema 校验在到达工具函数之前就已把缺参拦下。
/// 本函数必须在 **schema 校验之前**调用（`execute_inner` 顶部，与
/// `legacy_search_args` 同一位置），否则会重蹈覆辙，成为永不执行的装饰。
///
/// # 返回值
/// - `Some(v)`：识别为拍平形态并完成归一，调用方应改用 `v`；
/// - `None`：无法识别（如 `{}`、`{"intent": "查看进度"}`），保持原参数不变，
///   由上层照旧报错并附形态示例引导模型修正。
///
/// # 幂等性
/// 已含 `todos` 的参数直接返回 `None`（不改写），因此重复调用安全 ——
/// agent 侧（`sync_task_steps_from_todo_write`）与执行器入口都会调用它。
pub fn normalize_todo_write_args(args: &serde_json::Value) -> Option<serde_json::Value> {
    // 2026-11-30 15:55 会话实证：模型把整条 todos 数组序列化成字符串塞进
    // `"todos": "[{...}, {...}]"`。旧实现见到 todos 键就早退，随后 coerce_args
    // 按 schema 把字符串包成 `["[{...}]"]`，校验报
    // `/todos/0: "..." is not of type "object"`。edit_file 的 edits 早就有同样的
    // 拆包逻辑（normalize_edit_file_args），todo 这条漏了。
    // 只接受**能解析成 JSON 数组/对象**的字符串；裸文本（如 "abc"）交回 schema
    // 报错，锁定 todo_write_validates_args_at_the_right_layer 的分层契约。
    let mut parsed_todos: Option<serde_json::Value> = None;
    if let Some(serde_json::Value::String(text)) = args.get("todos") {
        let mut cur = text.clone();
        for _ in 0..3 {
            match serde_json::from_str::<serde_json::Value>(&cur) {
                Ok(serde_json::Value::String(next)) if next != cur => cur = next,
                Ok(parsed) => {
                    parsed_todos = Some(parsed);
                    break;
                }
                Err(_) => break,
            }
        }
    }

    // 已是规范形态（数组 / 对象等）→ 原样返回 None，避免二次改写破坏 merge 语义。
    if args.get("todos").is_some() && parsed_todos.is_none() {
        return None;
    }

    // 条目级字段：只有它们会被收进 todos 元素，其余顶层键视为模型串出来的无关键
    // （实测出现 `integrations`、`edits` —— 模型把别的工具参数混了进来）。
    const ITEM_FIELDS: [&str; 4] = ["content", "description", "status", "priority"];

    // 候选条目：
    // - 顶层直接是数组 → 模型把 todos 数组本身当成了参数体；
    // - 顶层是对象 → 模型把「一条任务」当成了参数体（最常见）。
    let candidates: Vec<&serde_json::Value> = if let Some(ref parsed) = parsed_todos {
        match parsed {
            serde_json::Value::Array(arr) => arr.iter().collect(),
            single => vec![single],
        }
    } else if let Some(arr) = args.as_array() {
        arr.iter().collect()
    } else {
        let obj = args.as_object()?;
        if !ITEM_FIELDS.iter().any(|k| obj.contains_key(*k)) {
            return None;
        }
        vec![args]
    };

    let mut items = Vec::new();
    for raw in candidates {
        let item = match raw {
            serde_json::Value::Object(map) => {
                let mut item = serde_json::Map::new();
                for key in ITEM_FIELDS {
                    if let Some(v) = map.get(key) {
                        item.insert(key.to_string(), v.clone());
                    }
                }
                if item.is_empty() {
                    continue;
                }
                serde_json::Value::Object(item)
            }
            // 元素是裸字符串：当作任务描述（content）
            serde_json::Value::String(s) => {
                let mut item = serde_json::Map::new();
                item.insert("content".to_string(), serde_json::Value::String(s.clone()));
                serde_json::Value::Object(item)
            }
            _ => continue,
        };
        items.push(item);
    }
    // 解析出的空数组是显式意图（清空列表），不该被当成「无法归一化」交回字符串形态；
    // 其余空候选仍返回 None，避免从无关参数编造任务。
    let explicit_empty = parsed_todos
        .as_ref()
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.is_empty());
    if items.is_empty() && !explicit_empty {
        return None;
    }

    let mut normalized = serde_json::Map::new();
    normalized.insert("todos".to_string(), serde_json::Value::Array(items));
    // merge 是顶层语义（全量替换/增量合并），与条目内容无关，必须保留原值。
    if let Some(merge) = args.as_object().and_then(|o| o.get("merge")) {
        normalized.insert("merge".to_string(), merge.clone());
    }
    Some(serde_json::Value::Object(normalized))
}

/// 2026-10-21：`edit_file`（原 write_file）缺 `content` 时按同义字段补齐。
///
/// # 真实会话证据
///
/// 同一任务里模型刚用过 `edit_file`（`old_str` / `new_str`），切到全文覆盖
/// 语义时沿用了 `new_str`，被 `"content" is a required property` 直接拦下，
/// 整个收尾轮次因此中断，用户只能再发一次「继续」。
///
/// v1.0.655：write_file 收编进 edit_file，本函数处理 content 形态的别名归一；
/// 查找替换形态（old_str/new_str/edits[]）的归一在 `normalize_edit_file_args`
/// （write_edit.rs）里处理，二者互不干扰。
///
/// # 为什么放在 schema 校验之前
///
/// 与 [`normalize_todo_write_args`] 同理：必须在 `execute_inner` 顶部的
/// 归一位置调用，否则 schema 校验会先失败，本函数永远捞不到执行机会。
///
/// # 边界
/// - 已含 `content` → 返回 `None`（不改写，保持幂等）；
/// - 只接受字符串型同义字段，且要求非空，避免把结构化数据误当正文；
/// - 只有路径字段且无任何正文别名时，按「创建空文件」处理；这不会凭空
///   捏造正文，也避免模型因忘记必填 `content` 而白白浪费一轮；
/// - 含 `old_str`/`new_str`/`edits` 键时**不介入**（查找替换形态，交回
///   `normalize_edit_file_args` 与执行器处理）；
/// - `file_path` 等其他参数原样保留。
pub fn normalize_edit_file_write_args(args: &serde_json::Value) -> Option<serde_json::Value> {
    let obj = args.as_object()?;
    // 查找替换形态：old 侧（old_str 或其别名 old_string）存在即不介入 content
    // 归一，避免把查找替换语义误判成全文覆盖。
    //
    // v1.0.660 回归修复：旧守卫只认 `old_str`。模型按 Claude 风格传
    // `{"old_string":..,"new_string":..}` 时 old_str 缺席、守卫不触发，而
    // `new_string` 命中下方 CONTENT_ALIASES → 被当成全文 content 注入，
    // edit_file 随即走全文覆盖路径，把整个文件替换成 new_string（数据丢失）。
    // 收编前 edit_file 由 `get_old_str_arg` 在解析阶段识别 old_string，无此问题，
    // 属 v1.0.655 合并引入的回归。old_string 与 old_str 同等视为查找替换形态。
    // 仅 new_str 别名（无 old 侧）时仍按 content 归一——这是原 write_file 场景。
    let has_old = obj.get("old_str").is_some() || obj.get("old_string").is_some();
    let has_new = obj.get("new_str").is_some() || obj.get("new_string").is_some();
    if has_old && (has_new || obj.get("edits").is_some()) {
        return None;
    }
    if obj.contains_key("content") {
        return None;
    }
    const CONTENT_ALIASES: [&str; 5] = ["new_str", "new_string", "text", "body", "value"];
    let content = CONTENT_ALIASES
        .iter()
        .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty());
    if content.is_none() {
        // 没有任何正文别名时才走「创建空文件」推断。
        //
        // v1.0.511 会话实证（session_202610271017554360000）：模型把想写的内容
        // 放在 `intent` 里、只传了 file_path。若照样注入 content=""，就会把一次
        // 明显的参数写错**静默变成空文件覆盖**，schema 的 `anyOf` 约束与带正确
        // 形态的教学文案（misc_tools.rs::arg_shape_hint）同时失效。
        // 这里只在调用里除路径别名/then_run 外没有其它键时推断；夹带未知字段时
        // 交回 schema 校验，让模型一次看到正确形态并自纠。
        //
        // 与 CHANGELOG v1.0.610 记录的意图一致：「只传了 file_path 就调用
        // edit_file（全文覆盖形态）」，创建空文件是唯一可无损推断的语义。
        const HARMLESS_KEYS: [&str; 4] = ["file_path", "path", "file", "then_run"];
        if obj.keys().any(|k| !HARMLESS_KEYS.contains(&k.as_str())) {
            return None;
        }
    }
    let mut normalized = obj.clone();
    // v1.0.662 修复：注入 content 后必须移除命中的别名键（如 new_str）。
    // 否则执行器 has_edit 判定会命中残留的 new_str/new_string，把这次归一
    // 出来的「全文覆盖」调用当成 content 与查找替换混用而拒绝 —— 模型按
    // 文档别名写全文覆盖必然失败，且报错文案还会引导它「删掉 new_str」。
    normalized.insert(
        "content".to_string(),
        serde_json::Value::String(content.unwrap_or("").to_string()),
    );
    if let Some(k) = CONTENT_ALIASES
        .iter()
        .find(|k| obj.get(**k).and_then(|v| v.as_str()) == content)
    {
        normalized.remove(*k);
    }
    Some(serde_json::Value::Object(normalized))
}

/// 统一工具参数归一入口。
///
/// 执行器与 Agent 层前置参数闸门共用，避免「执行器认识别名、前置闸门却把
/// 调用拦掉」的规则漂移（session_202611292108397500000 的 create_goal
/// 与 write_file 失败都暴露了这个问题）。`Some` 表示调用方应改用归一后的
/// 参数；错误反馈里的「原始参数」仍保留，方便模型看清自己写错了什么。
pub fn normalize_tool_args(tool_name: &str, args: &serde_json::Value) -> Option<serde_json::Value> {
    match tool_name {
        "todo_write" => normalize_todo_write_args(args),
        // v1.0.655：write_file 收编进 edit_file，两个归一函数合并。
        // 顺序：先做 content 别名归一（list_grep.rs 的 normalize_edit_file_write_args，
        // 处理 new_str/new_string/text/body/value 与「只给 file_path」推断），
        // 再拆包 edits 二次序列化（write_edit.rs 的 normalize_edit_file_args）。
        // 两个函数都可能返回 Some，链式 or_else 取第一个生效的；都不生效则 None。
        "edit_file" => {
            normalize_edit_file_write_args(args).or_else(|| normalize_edit_file_args(args))
        }
        "create_goal" | "update_goal" => normalize_goal_tool_args(args),
        _ => None,
    }
}

/// 目标工具字段别名归一。
///
/// 只做无损改写：`criteria` 被二次序列化成 JSON 字符串数组时拆回数组；
/// 模型用 `goal/task/name/title` 代替 `description` 时映射到描述字段；
/// 完全缺描述时，复用 `criteria` 第一条（用户自己写的条件，不凭空编造）。
/// `type` 不是目标工具参数，留给既有全工具描述性字段清洗处理，不在此猜测语义。
pub fn normalize_goal_tool_args(args: &serde_json::Value) -> Option<serde_json::Value> {
    let obj = args.as_object()?;
    let mut normalized = obj.clone();
    let mut changed = false;

    if !normalized.contains_key("criteria") {
        if let Some(criteria) = obj.get("success_criteria").and_then(goal_criteria_values) {
            normalized.insert("criteria".to_string(), criteria);
            changed = true;
        }
    } else if let Some(criteria) = goal_criteria_values(&normalized["criteria"]) {
        normalized.insert("criteria".to_string(), criteria);
        changed = true;
    }

    if !normalized.contains_key("description") {
        for alias in ["goal", "task", "name", "title"] {
            if let Some(description) = obj
                .get(alias)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                normalized.insert(
                    "description".to_string(),
                    serde_json::Value::String(description.to_string()),
                );
                changed = true;
                break;
            }
        }
    }
    if !normalized.contains_key("description") {
        if let Some(description) = normalized
            .get("criteria")
            .and_then(|value| value.as_array())
            .and_then(|values| values.first())
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            normalized.insert(
                "description".to_string(),
                serde_json::Value::String(description.to_string()),
            );
            changed = true;
        }
    }
    changed.then_some(serde_json::Value::Object(normalized))
}

fn goal_criteria_values(value: &serde_json::Value) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::Array(values) => {
            let normalized = values
                .iter()
                .filter_map(|value| match value {
                    serde_json::Value::String(text) => {
                        Some(serde_json::Value::String(text.clone()))
                    }
                    serde_json::Value::Number(number) => {
                        Some(serde_json::Value::String(number.to_string()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            (normalized.len() == values.len() && !normalized.is_empty())
                .then_some(serde_json::Value::Array(normalized))
        }
        serde_json::Value::String(text) => {
            let parsed = serde_json::from_str::<serde_json::Value>(text).ok()?;
            goal_criteria_values(&parsed)
        }
        _ => None,
    }
}
