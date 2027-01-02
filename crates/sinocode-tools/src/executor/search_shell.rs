// =============================================================================
// SinoCode Tools - 工具执行器：search_files 与危险命令检测
// =============================================================================

use super::args_truncate::missing_glob_prefix_hint;
use super::*;
use crate::types::ShellKind;

/// 执行 search_files：按 glob 模式搜索文件
///
/// 参数: pattern (必须), path (可选，默认当前目录)
pub(super) async fn execute_search_files(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // 🔀 双模式：有 content/grep 参数 → 内容搜索（ripgrep）；否则 → 文件名 glob
    //
    // 关键修复（v1.0.365）：先检查 content/grep，再要求 pattern。
    // 此前 get_pattern_arg 写在最前面，导致模型只传 content（不传 pattern）
    // 做内容搜索时被误报"缺少必需参数 pattern"，首次调用即失败。
    // 现在 content 搜索分支不依赖 pattern，文件名 glob 分支才要求 pattern。
    let content_pattern = args
        .get("content")
        .or_else(|| args.get("grep"))
        .or_else(|| args.get("search_content"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if let Some(content_pat) = content_pattern {
        let case_insensitive = args
            .get("case_insensitive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let search_dir = get_optional_path_arg(args)
            .map(|p| resolve_read_path(p, context))
            .transpose()?
            .unwrap_or_else(|| std::path::PathBuf::from(&context.working_dir));
        // v1.0.462：path 不存在时给可执行引导，而不是透出 rg 的原始 IO error
        ensure_search_path_exists(&search_dir, context)?;
        if has_ripgrep() {
            return execute_grep_with_ripgrep(
                &content_pat,
                &search_dir,
                args,
                case_insensitive,
                Some(&super::output_spool::search_spill_dir_for(context)),
            )
            .await;
        }
        return execute_grep_fallback(
            &content_pat,
            &search_dir,
            args,
            case_insensitive,
            Some(&super::output_spool::search_spill_dir_for(context)),
        )
        .await;
    }

    // 文件名 glob 搜索（content/grep 均未提供）。
    //
    // v1.0.462：只传 file_pattern/include/glob（无 content、无 pattern）时，
    // 根本不存在「内容搜索的范围过滤器」这一角色，唯一合理意图就是按文件名找 ——
    // 直接把它当 glob 模式执行并附参数教学，让首次调用就成功。
    // 【会话实证】模型传 {"file_pattern":"routes.php","path":"...config"} 被
    // v1.0.442 的教学报错挡下，仍要多花一轮改成 pattern；容错别名比报错教学更省。
    let (pattern, pattern_from_filter) = match get_pattern_arg(args, "search_files") {
        Ok(p) => (p.to_string(), false),
        Err(original) => {
            let filter_value = args
                .get("file_pattern")
                .or_else(|| args.get("include"))
                .or_else(|| args.get("glob"))
                .and_then(|v| v.as_str());
            match filter_value {
                Some(v) if !v.trim().is_empty() => (v.to_string(), true),
                _ => return Err(original),
            }
        }
    };

    let mut search_dir = get_optional_path_arg(args)
        .map(|p| resolve_read_path(p, context))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(&context.working_dir));
    ensure_search_path_exists(&search_dir, context)?;
    // 文件名 glob 需要一个目录作为枚举根；模型把 path 指向单个文件时，
    // 按它所在的目录检索（内容搜索分支允许 path 指向文件，不受影响）。
    if search_dir.is_file() {
        if let Some(parent) = search_dir.parent() {
            search_dir = parent.to_path_buf();
        }
    }

    // 路径遍历防护：拒绝含 .. 的 pattern 和绝对路径 pattern
    // 绝对路径 pattern 可越界读取任意目录（如 /etc/passwd）
    // 含 .. 的 pattern 可逃逸 search_dir（如 ../../etc/passwd）
    let pattern_normalized = pattern.replace('\\', "/");
    if Path::new(&pattern).is_absolute() {
        return Err(ToolError::PermissionDenied(format!(
            "search_files: absolute patterns not allowed: {} (use path param to specify directory)",
            pattern
        )));
    }
    if pattern_normalized.split('/').any(|c| c == "..") {
        return Err(ToolError::PermissionDenied(format!(
            "search_files: '..' not allowed in pattern: {}",
            pattern
        )));
    }

    // 构建完整的 glob 模式路径（glob crate 内部使用 / 分隔，不依赖平台）。
    // 用归一化后的 pattern（反斜杠已转正斜杠），与 rg 分支保持一致。
    let full_pattern = {
        let dir_str = search_dir.to_string_lossy().replace('\\', "/");
        format!("{}/{}", dir_str, pattern_normalized)
    };

    // 获取 search_dir 的 canonicalize 路径用于结果过滤
    let canonical_search_root =
        std::fs::canonicalize(&search_dir).unwrap_or_else(|_| search_dir.clone());

    // v1.0.410：文件名枚举主用内置 rg `--files`（尊重 .gitignore + 统一忽略
    // 名单 + --hidden 保留点文件），旧 glob crate 全量遍历（不做任何忽略过滤、
    // 大仓会扫穿 node_modules/target）仅在 rg 双失败时兜底。
    let mut matched_files: Vec<String> = Vec::new();
    let mut engine_note: String = String::new();
    if has_ripgrep() {
        match ripgrep_list_files(&pattern_normalized, &search_dir).await {
            Ok((stdout, stderr, exit_code)) => {
                if exit_code == 2 {
                    return Err(ToolError::ExecutionFailed {
                        tool: "search_files".to_string(),
                        message: format!("ripgrep --files error: {}", stderr.trim()),
                    });
                }
                for line in stdout.lines() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let path = PathBuf::from(line.trim());
                    // 二次校验：canonicalize 结果路径，确保仍在 search_dir 内
                    let canonical_path =
                        std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if canonical_path.starts_with(&canonical_search_root) {
                        matched_files.push(path.to_string_lossy().to_string());
                    } else {
                        tracing::warn!(
                            "search_files 过滤越界结果: {:?} (canonical: {:?}, root: {:?})",
                            path,
                            canonical_path,
                            canonical_search_root
                        );
                    }
                }
                if let Some(warn) = stderr.lines().find(|l| {
                    let l = l.to_lowercase();
                    l.contains("error") || l.contains("unrecognized")
                }) {
                    // rg 对陌生 glob 语法可能告警；不阻断结果，仅在输出末尾提示
                    engine_note = format!("\n[rg note] {}", warn.trim());
                }
            }
            Err(e) => {
                // rg 执行异常（超时/进程失败）→ 退回 glob crate，保证可用性
                tracing::warn!("ripgrep --files 失败，退回 glob crate: {}", e);
                matched_files = filename_glob_fallback(
                    &full_pattern,
                    &canonical_search_root,
                    &pattern_normalized,
                )?;
                engine_note =
                    "\n[note] ripgrep unavailable, used built-in glob walker (no ignore filtering)"
                        .to_string();
            }
        }
    } else {
        matched_files =
            filename_glob_fallback(&full_pattern, &canonical_search_root, &pattern_normalized)?;
        engine_note =
            "\n[note] ripgrep unavailable, used built-in glob walker (no ignore filtering)"
                .to_string();
    }

    // v1.0.462：过滤器名被当作文件名 pattern 使用时，结果照给（首次调用成功），
    // 但在末尾附一句参数分工教学，引导模型下次直接用 pattern。
    if pattern_from_filter {
        engine_note.push_str(
            "\n[参数提示] 本次未提供 content，已将 file_pattern/include/glob \
             按文件名 glob 匹配处理；按文件名查找请直接传 pattern，\
             file_pattern 仅在 content 内容搜索时用作范围过滤。",
        );
    }

    let count = matched_files.len();
    // v1.0.224：展示上限——`**/*` 类宽泛 pattern 在大项目可能命中数万文件，
    // 全量 join 会撑爆上下文。最多展示 500 条并说明总数。
    const MAX_SHOWN: usize = 500;
    let result = if matched_files.is_empty() {
        let mut msg = format!("no files match '{}'{}", pattern, engine_note);
        // 前缀目录拼错（如 `crates/sinocode-tui/src/**` 里没有该 crate）时，
        // 直接指出真实目录，省掉「原样重试一次」的往返。
        if let Some(hint) = missing_glob_prefix_hint(&pattern, &search_dir) {
            msg.push_str(&hint);
        }
        msg
    } else if count > MAX_SHOWN {
        // 展示上限（500 条）不变；完整文件名列表落盘供分页取回。
        let spill_note = super::output_spool::spill_list(
            &super::output_spool::search_spill_dir_for(context),
            "glob",
            &matched_files,
        )
        .map(|p| {
            format!(
                "\n[完整结果已落盘] 全部 {} 个文件见 {}，可用 read_file 配合 offset/limit 分页读取",
                count,
                p.display()
            )
        })
        .unwrap_or_default();
        format!(
            "{} files found (showing first {}):\n{}\n... 还有 {} 个未展示，请用更精确的 pattern 缩小范围{}{}",
            count,
            MAX_SHOWN,
            matched_files[..MAX_SHOWN].join("\n"),
            count - MAX_SHOWN,
            engine_note,
            spill_note
        )
    } else {
        format!(
            "{} files found:\n{}{}",
            count,
            matched_files.join("\n"),
            engine_note
        )
    };

    Ok(ToolExecutionResult::success(
        "search_files",
        truncate_output_smart_v2(&result, TRUNCATE_DEFAULT_MAX_LINES, TRUNCATE_BODY_BYTES).content,
    ))
}

/// 文件名枚举的 glob crate 兜底路径（rg 不可用/执行失败时使用）。
///
/// 注意：glob crate 全量遍历且**不做忽略过滤**（会扫穿 node_modules/target），
/// 仅作为无 rg 环境的保底；正常路径走 [ripgrep_list_files]。
pub(super) fn filename_glob_fallback(
    full_pattern: &str,
    canonical_search_root: &Path,
    pattern_for_err: &str,
) -> ToolResult<Vec<String>> {
    let mut matched_files = Vec::new();
    match glob::glob(full_pattern) {
        Ok(paths) => {
            for entry in paths {
                match entry {
                    Ok(path) => {
                        // 二次校验：canonicalize 结果路径，确保仍在 search_dir 内
                        // 防止 glob 结果通过符号链接指向工作目录外
                        let canonical_path =
                            std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                        if canonical_path.starts_with(canonical_search_root) {
                            matched_files.push(path.to_string_lossy().to_string());
                        } else {
                            tracing::warn!(
                                "search_files 过滤越界结果: {:?} (canonical: {:?}, root: {:?})",
                                path,
                                canonical_path,
                                canonical_search_root
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!("glob 匹配路径出错: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            return Err(ToolError::ExecutionFailed {
                tool: "search_files".to_string(),
                message: format!("invalid glob pattern '{}': {}", pattern_for_err, e),
            });
        }
    }
    Ok(matched_files)
}

/// 灾难性命令黑名单（子串匹配）——**不可覆盖的硬底线**，任何权限模式都拦截。
///
/// v1.0.646 收窄（2026-12-10 22:36 会话复盘）：旧列表把 shutdown/reboot/
/// restart-computer/stop-computer/cmdkey/dd if=/chmod -R 777/chown -R 等
/// **可逆或常规**操作也当危险命令硬拒，导致全权模式下正常运维被拦。现仅保留
/// 「不可逆的系统级破坏」：删根/删 home、格式化磁盘、裸设备写入、fork 炸弹、
/// 删整个文件系统。其余命令交由权限模式/审批/白名单管理，不再硬拒。
///
/// 注意：路径类危险命令（rm -rf / 等）在 EXACT_DANGEROUS 中精确匹配，
/// 避免子串匹配误报（如 `rm -rf /tmp` 不应匹配 `rm -rf /`）。
// 注意：Windows 磁盘格式化命令 `format X:` 不在此子串列表中——裸子串
// "format " 会误伤 PowerShell 的 `-Format <值>` 参数（如 Get-Date -Format）。
// 改由 `is_format_disk_command` 做"独立命令词 + 空格 + 参数"的精确判定，
// Format-Table 等 cmdlet 与 -Format 参数均不命中。
pub(super) const DANGEROUS_COMMANDS: &[&str] = &[
    "rm -rf /*",
    "rm -rf ~/*",
    "rm -rf $home/",
    "del /s /q c:\\",
    "mkfs",
    ":(){ :|:& };:",
    "find / -delete",
    "mv / /dev/null",
];

/// 路径根目录类危险命令（精确匹配）
///
/// 这些命令删除整个根目录或 home 目录，必须精确匹配，
/// 不能用子串匹配，否则 `rm -rf /tmp/foo` 会被误拦。
pub(super) const EXACT_DANGEROUS: &[&str] = &[
    "rm -rf /",
    "rm -r -f /",
    "rm -rf ~",
    "rm -r -f ~",
    "rm -rf $home",
];

/// SEC-BUG-001 修复：关键系统目录的 rm -rf 模式
///
/// 原实现仅精确匹配 `rm -rf /`，漏掉了 `rm -rf /etc`、`rm -rf /usr` 等。
/// 这些命令会破坏系统，必须拦截。用前缀+路径边界匹配，避免误杀
/// `rm -rf /tmp/foo`（/tmp 是临时目录，允许清理）。
pub(super) const DANGEROUS_ROOT_PATHS: &[&str] = &[
    "/etc",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/boot",
    "/proc",
    "/sys",
    "/dev",
    "/var/lib",
    "/var/log",
    "/var/spool",
    "/root",
    "/home",
    "/opt",
    "/srv",
    "c:\\windows",
    "c:\\program files",
    "c:\\users",
];

/// 剥离 `rm` 之前的包装前缀（sudo/doas/env/nohup/command/exec/setsid/nice/time），
/// 包括包装词自带的选项（带值选项连值一起）与 `VAR=val` 环境赋值。
///
/// 不剥前缀时 `sudo rm -rf /etc` 不以 `rm` 开头，会绕过灾难性硬拒门。
fn strip_wrapper_prefix(cmd: &str) -> &str {
    // 包装词及其需跳过下一个 token 的带值选项。
    const WRAPPERS: &[(&str, &[&str])] = &[
        (
            "sudo",
            &["-u", "-g", "-p", "-C", "-r", "-t", "-U", "-h", "-T"],
        ),
        ("doas", &["-u", "-C"]),
        ("env", &["-u", "-C", "-S"]),
        ("nohup", &[]),
        ("command", &[]),
        ("exec", &["-a"]),
        ("setsid", &[]),
        ("nice", &["-n"]),
        ("time", &["-o", "-f"]),
    ];
    let mut rest = cmd.trim_start();
    loop {
        let Some(tok) = rest.split_whitespace().next() else {
            return rest;
        };
        let Some((_, value_opts)) = WRAPPERS.iter().find(|(w, _)| *w == tok) else {
            // VAR=val 前缀赋值（无引号包裹）不是命令本身
            let is_assignment = tok.contains('=')
                && !tok.starts_with('-')
                && !tok.starts_with('\'')
                && !tok.starts_with('"');
            if is_assignment {
                rest = rest[tok.len()..].trim_start();
                continue;
            }
            return rest;
        };
        rest = rest[tok.len()..].trim_start();
        while let Some(opt) = rest.split_whitespace().next() {
            if !opt.starts_with('-') || opt == "-" {
                break;
            }
            let takes_value = value_opts.contains(&opt);
            rest = rest[opt.len()..].trim_start();
            if takes_value {
                if let Some(val) = rest.split_whitespace().next() {
                    rest = rest[val.len()..].trim_start();
                }
            }
        }
    }
}

/// 检查是否为危险根路径删除（SEC-BUG-001 修复）
///
/// 匹配 `rm -rf /<系统目录>` 模式，但允许 `/tmp`、`/var/tmp` 等临时目录。
pub(super) fn is_dangerous_root_deletion(cmd_normalized: &str) -> bool {
    // `sudo rm -rf /etc` 这类带包装前缀的命令先剥到真正的命令主体再判定
    let cmd_normalized = strip_wrapper_prefix(cmd_normalized);
    // 仅检查 rm -rf /xxx 模式
    if !cmd_normalized.starts_with("rm ") && !cmd_normalized.starts_with("rm -") {
        return false;
    }
    // 必须含 -r 和 -f 标志（递归强制删除）。
    // GNU rm 长选项 --recursive/--force 与短选项 -r/-f 等价，同样须识别，
    // 否则 `rm --recursive --force /etc` 会绕过灾难性硬拒门（与 rm -rf /etc 等价）。
    let has_r = cmd_normalized.contains(" -r")
        || cmd_normalized.contains("-rf")
        || cmd_normalized.contains("-fr")
        || cmd_normalized.contains("--recursive");
    let has_f = cmd_normalized.contains(" -f")
        || cmd_normalized.contains("-rf")
        || cmd_normalized.contains("-fr")
        || cmd_normalized.contains("--force");
    if !(has_r && has_f) {
        return false;
    }
    // 裸根 `/` 本身：长选项形式（`rm --recursive --force /`）不在 EXACT_DANGEROUS
    // 精确匹配里，须在此用 token 精确匹配兜底（子串 " /" 会误伤 /tmp/foo）。
    // 逐个 token 归一化后判定：折叠重复斜杠、去掉 `/./` 段——POSIX 下
    // `//etc`、`/./etc`、`//`、`//*` 与 `/etc`、`/`、`/*` 等价，不归一化
    // 就能绕过灾难性删除硬拒门（旧实现只认字面 `/` 与 ` /etc` 子串）。
    for tok in cmd_normalized.split_whitespace() {
        let t = normalize_target_path(tok);
        if matches!(t.as_str(), "/" | "/*" | "/." | "/..") {
            return true;
        }
        for path in DANGEROUS_ROOT_PATHS {
            if t == *path
                || t.starts_with(&format!("{}/", path))
                || t.starts_with(&format!("{}\\", path))
            {
                return true;
            }
        }
    }
    // 含空格的 Windows 系统路径（如 `c:\program files`）无法按 token 切分，
    // 保留子串变体判定兜底。
    for path in DANGEROUS_ROOT_PATHS {
        if cmd_normalized.contains(&format!(" {}", path))
            || cmd_normalized.contains(&format!(" \"{}\"", path))
            || cmd_normalized.contains(&format!(" '{}'", path))
            || cmd_normalized.contains(&format!("={}", path))
        {
            return true;
        }
    }
    false
}

/// 归一化 shell 目标路径 token：剥引号 / `--target=` 前缀，折叠重复斜杠，
/// 去掉 `/./` 段（保留尾部 `/.` 供调用方按根路径判定）。
pub(super) fn normalize_target_path(tok: &str) -> String {
    let t = tok.trim_matches(|c| c == '\'' || c == '"');
    let t = t.strip_prefix("--target=").unwrap_or(t);
    let mut out = String::with_capacity(t.len());
    let mut prev_slash = false;
    for ch in t.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    while out.contains("/./") {
        out = out.replace("/./", "/");
    }
    out
}

/// 检测 Windows 磁盘格式化命令（`format C:` / `format.com /q D:` 等）。
///
/// R-v1.0.386：旧实现用子串 `"format "` 匹配，会误伤 PowerShell：
/// - `... | Format-Table`（Format-* 是格式化输出 cmdlet，不是磁盘操作）
/// - `Get-Date -Format yyyy`（-Format 是常见 cmdlet 参数）
///
/// 精确判定规则（入参应已小写且归一化空白）：
/// 1. 出现的 `format` 必须是**独立命令词**：位于行首，或前一个字符是
///    空白/管道/分号/`&`/括号等分隔符；前一个字符为 '-' 时它是参数名，放行。
/// 2. `format` 后可跟 `.com`（真实可执行文件名），随后**必须是空白**——
///    即用户所说"Format 后面是空格的才是极度危险命令"；`Format-Table` 后跟
///    连字符，不命中。
/// 3. 空白后必须还有参数（盘符/开关，如 `C:`、`/q`），裸 `format`（仅进入
///    交互提示）不在此硬拦。
pub(super) fn is_format_disk_command(cmd_normalized: &str) -> bool {
    let bytes = cmd_normalized.as_bytes();
    const NEEDLE: &[u8] = b"format";
    let mut i = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            let prev_ok = match i {
                0 => true,
                _ => matches!(bytes[i - 1], b' ' | b'|' | b';' | b'&' | b'('),
            };
            if prev_ok {
                let after = &bytes[i + NEEDLE.len()..];
                // 可选的 .com 后缀
                let skip = if after.len() >= 4 && after[..4].eq_ignore_ascii_case(b".com") {
                    4
                } else {
                    0
                };
                // 紧接着必须是空格，且后面第一项参数必须像盘符（`C:`）或 cmd 开关
                // （`/q`、`/fs:ntfs`），不能是任意文本——v1.0.670 修复：旧实现只判
                // 「空格后还有非空白字符」，导致 `echo "=== wiring format ==="`、
                // `echo '--- claude plugin format ---'` 这类文案被误判成格式化磁盘并硬拒
                // （2026-12-17 会话两条普通读取/搜索命令因此报「危险命令被阻止」）。
                if after.get(skip) == Some(&b' ') {
                    let tail = &after[skip + 1..];
                    let arg = tail
                        .split(|b: &u8| b.is_ascii_whitespace())
                        .find(|s| !s.is_empty())
                        .unwrap_or(&[]);
                    let looks_like_drive =
                        arg.len() >= 2 && arg[0].is_ascii_alphabetic() && arg[1] == b':';
                    let looks_like_switch = arg.len() >= 2
                        && matches!(arg[0], b'/' | b'-')
                        && arg[1].is_ascii_alphabetic();
                    if looks_like_drive || looks_like_switch {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// 检查命令是否危险
///
/// 通过黑名单匹配、模式匹配和正则检测危险命令。
/// 故意避免误杀安全命令（如 `rustfmt` 不匹配 `format`）。
pub fn is_dangerous_command(command: &str) -> bool {
    is_dangerous_impl(command, 0)
}

/// 危险命令的**唯一**判定口径（平台默认语义）：命中即硬拒（不弹审批、不因用户授权放行）。
///
/// 预检（`check_permission`）与执行层（run_command 前台/后台、MCP 撤销）必须用
/// 这同一句话——此前预检说「危险命令被拒绝（即使用户已授权该工具）」、执行层说
/// 「危险命令被阻止」，同一件事两处理由不同，审批按键与实际拦截对不上。
///
/// Windows 默认命令体系是 Git Bash（POSIX 语义），故按非 PowerShell 判定；
/// 用户在设置里切到 PowerShell 后，生产路径改用
/// [`dangerous_command_reason_for_context`]，按实际 shell 语义判定。
pub fn dangerous_command_reason(command: &str) -> Option<String> {
    dangerous_command_reason_for_shell(command, false)
}

/// 按 `ToolContext` 中的实际 shell 判定危险命令（生产路径统一入口）。
///
/// Windows + PowerShell 时反引号/`$()` 为良性 PS 语法，其它情况按 POSIX 语义
/// 把反引号/`$()` 当命令替换拦截。非 Windows 恒为 POSIX。
pub fn dangerous_command_reason_for_context(
    command: &str,
    context: &crate::types::ToolContext,
) -> Option<String> {
    let powershell = cfg!(target_os = "windows") && context.shell_kind() == ShellKind::PowerShell;
    dangerous_command_reason_for_shell(command, powershell)
}

/// 显式指定「目标 shell 是否为 PowerShell」的判定入口（便于测试与跨平台复用）。
///
/// 语义与 [`dangerous_command_reason`] 完全一致，仅把平台推断变成参数。
///
/// v1.0.646 起判定收窄为「灾难性命令」，`$()`/反引号不再一刀切拦截，而是
/// 递归检查替换内容是否含灾难性命令（POSIX 与 PowerShell 同口径）。`powershell`
/// 参数保留以兼容既有调用方与测试，但不再改变灾难性判定结果。
pub fn dangerous_command_reason_for_shell(command: &str, _powershell: bool) -> Option<String> {
    if is_dangerous_impl(command, 0) {
        // 只回显命令首行并截断：heredoc/多行脚本可达数 KB，整段回显会污染上下文，
        // 且正文里的「超时/参数」等词会误导错误分类器（2026-12-10 22:36 会话）。
        // 预检与执行层共用本函数，截断后两侧文案仍逐字一致（契约测试钉死）。
        let first_line = command.lines().next().unwrap_or(command);
        let shown: String = first_line.chars().take(160).collect();
        let ellipsis = if first_line.chars().count() > 160 || command.lines().count() > 1 {
            "…"
        } else {
            ""
        };
        Some(format!("危险命令被阻止: {shown}{ellipsis}"))
    } else {
        None
    }
}

/// 实际判定实现（v1.0.646 收窄为「灾难性命令」硬底线）。
///
/// 只拦截**不可逆的系统级破坏**：删根/删 home/删系统目录、格式化磁盘、裸设备
/// 写入、fork 炸弹、删整个文件系统、下载并执行（curl|sh 类 RCE）。其余命令
/// （shutdown/reboot、sudo、chmod、dd if=、eval/exec/source、内联脚本、普通
/// `$()`/反引号替换等）不再硬拒，交由权限模式/审批/白名单管理。
///
/// - `depth`：命令替换段递归深度（防御 `$($(...))` 深嵌套）。
///
/// 灾难性判定与 shell 方言无关（rm -rf / 在任何 shell 里都是破坏），
/// 故不再携带 ps_context 参数（v1.0.646 收窄后它只被递归透传、无实际作用）。
pub(super) fn is_dangerous_impl(command: &str, depth: u32) -> bool {
    // 换行在 POSIX sh / PowerShell 中都是命令分隔符，但 split_whitespace
    // 会把 `echo ok\nrm -rf /` 折叠成 `echo ok rm -rf /`，导致精确匹配与
    // 前缀判定全部失效。顶层先按链拆分逐段判定（heredoc 正文已被
    // split_command_chain 识别为数据、不参与拆分）。
    if depth == 0 {
        // 先剥掉已闭合 heredoc 的正文再拆分判定：正文是数据不是命令——
        // markdown 里的 `curl … | sh` 示例、反引号代码片段不应触发判定
        // （2026-12-10 会话）。未闭合 heredoc 不剥（fail-closed）。
        let effective = strip_heredoc_bodies(command).unwrap_or_else(|| command.to_string());
        let segments = split_command_chain(&effective);
        if segments.len() > 1 {
            // 逐段判定 + 整串判定：`curl … | sh` 类 RCE 模式跨管道段，
            // 只看单段会漏（拆分把管道两侧分开了）。
            if segments
                .iter()
                .any(|segment| is_dangerous_impl(segment, depth))
            {
                return true;
            }
            return is_dangerous_impl(&effective, 1);
        }
        if segments.len() == 1 && segments[0] != effective.trim() {
            // 拆分丢弃了内容（未闭合 heredoc 的命令头）：对拆出的段判定
            return is_dangerous_impl(&segments[0], depth);
        }
        if effective != command {
            return is_dangerous_impl(&effective, depth);
        }
    }

    let cmd_lower = command.to_lowercase();
    // 归一化空白：将连续空白压缩为单空格，堵住 `|  sh`/`|sh` 等绕过
    let cmd_normalized: String = cmd_lower.split_whitespace().collect::<Vec<_>>().join(" ");

    // 精确匹配路径类危险命令（避免 rm -rf /tmp 误报）。
    // 也匹配引号包裹的变体：`php -r "exec('rm -rf /');"` 拆段后是
    // `'rm -rf /'`，剥掉成对引号后仍须命中。
    let unquoted = cmd_normalized
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| {
            cmd_normalized
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
        })
        .unwrap_or(&cmd_normalized);
    for dangerous in EXACT_DANGEROUS {
        if &cmd_normalized == dangerous || unquoted == *dangerous {
            return true;
        }
    }

    // 检查 rm -rf 针对系统关键目录
    if is_dangerous_root_deletion(&cmd_normalized) {
        return true;
    }

    // 内联脚本字符串里的灾难性命令：`php -r "exec('rm -rf /');"` 的
    // `rm -rf /` 藏在引号内，链拆分不会拆引号内容。提取成对单/双引号段
    // 递归判定（双引号段覆盖 `sh -c "rm -rf /etc"` 这类载荷）。
    // 良性内容（'ls'、'USE db'）递归后不命中，不误杀。
    if depth < 3 {
        let nested = extract_single_quoted_segments(&cmd_normalized)
            .into_iter()
            .chain(extract_double_quoted_segments(&cmd_normalized));
        for segment in nested {
            if is_dangerous_impl(&segment, depth + 1) {
                return true;
            }
        }
    }

    // format 磁盘命令精确判定（避免误伤 Format-Table / -Format）
    if is_format_disk_command(&cmd_normalized) {
        return true;
    }

    // 子串匹配灾难性命令
    for dangerous in DANGEROUS_COMMANDS {
        if cmd_normalized.contains(&dangerous.to_lowercase()) {
            return true;
        }
    }

    // 裸设备写入 / 下载并执行（RCE）/ fork 炸弹。
    // R14-DEEP-003: OnceLock<Option<Regex>>，编译失败降级为 None。
    static DANGER_RE: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let re = DANGER_RE.get_or_init(|| {
        match regex::Regex::new(
            r"(?xi)
            # 管道右段命令前缀（可重复）：包装词 | 环境赋值/含=选项 | 选项[+一个值]。
            # F5：旧版包装词后只允许紧跟 shell 词，`sudo -u root bash` 带选项即逃逸。
            # 选项吃掉其后一个「值」token（首字符不是 - 也不含 =），与
            # sandbox permission.rs 的 has_pipe_to_shell 状态机同口径；
            # `sudo -i bash` 这类无值选项后直接接 shell 词。
            # 注意：regex crate 不支持 look-around，值 token 不能写排除式断言，
            # 只能用字符类约束（首字符非 -/=/空白/|/;，整体不含 =/空白/|/;）。
            \|\s*(?:(?:sudo|doas|env|nohup|command|exec|setsid|nice|time)\s+|[^\s|;]*=[^\s|;]*\s+|-{1,2}[^\s|;=]+\s+(?:[^-\s|;=][^=\s|;]*\s+)?)*(?:sh|bash|zsh)\b  # 管道到 shell（含 sudo/env 包装与选项）
            | \|/bin/(sh|bash)             # 管道到 /bin/sh
            | \|/usr/bin/(sh|bash)         # 管道到 /usr/bin/sh
            | base64\s+.*\|\s*(sh|bash)    # base64 解码后管道到 shell
            | (curl|wget)\b.*\|\s*(?:(?:sudo|doas|env|nohup|command|exec|setsid|nice|time)\s+|[^\s|;]*=[^\s|;]*\s+|-{1,2}[^\s|;=]+\s+(?:[^-\s|;=][^=\s|;]*\s+)?)*(?:sh|bash|zsh)\b # curl/wget 管道到 shell（含 sudo 包装）
            | \|\s*env\s+(sh|bash)         # env sh/bash
            | \binvoke-webrequest\b.*\|\s*iex # PowerShell 下载并执行
            | \biwr\b.*\|\s*iex            # iwr 别名下载并执行
            | >\s*/dev/(sd[a-z]|hd[a-z]|nvme|disk|rdisk) # 重定向写入裸磁盘设备
            | \bdd\b[^|;]*\bof=/dev/(sd[a-z]|hd[a-z]|nvme|disk|rdisk) # dd 写入裸磁盘
            ",
        ) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::error!("危险命令正则编译失败: {}，降级为跳过正则检测", e);
                None
            }
        }
    });
    if let Some(re) = re {
        if re.is_match(&cmd_normalized) {
            return true;
        }
    }

    // 命令替换（$() 与反引号）：不再一刀切拦截，而是递归检查替换**内容**是否
    // 含灾难性命令。`echo $(whoami)`、`echo \`ls\`` 等良性替换放行；
    // `echo $(rm -rf /)`、`echo \`curl x|sh\`` 仍拦截。POSIX 与 PS 同口径。
    if depth < 3 {
        if cmd_normalized.contains("$(") {
            for segment in extract_substitution_segments(&cmd_normalized) {
                if is_dangerous_impl(&segment, depth + 1) {
                    return true;
                }
            }
        }
        if cmd_normalized.contains('`') {
            for segment in extract_backtick_segments(&cmd_normalized) {
                if is_dangerous_impl(&segment, depth + 1) {
                    return true;
                }
            }
        }
    }

    // fork 炸弹变体（归一化后 :(){ 变为 : () { )
    cmd_normalized.contains(": () {") || cmd_normalized.contains(":(){")
}

/// 提取命令中所有成对单引号段的内部文本（不含引号本身）。
///
/// 用于内联脚本（`php -r "exec('rm -rf /');"`）：链拆分不拆引号内容，
/// 灾难性命令藏在单引号字符串里时须递归判定。未闭合单引号停止扫描。
pub(super) fn extract_single_quoted_segments(cmd: &str) -> Vec<String> {
    extract_quoted_segments(cmd, b'\'')
}

/// 提取命令中所有成对双引号段的内部文本（不含引号本身）。
///
/// 用于 shell `-c` 载荷（`sh -c "rm -rf /etc"`、`bash -c "rm -rf /"`、
/// `env -S "rm -rf /etc"`）：只抽单引号段时这类命令首词不是 `rm`，
/// 引号内容又不参与链拆分，会绕过灾难性硬拒门。
fn extract_double_quoted_segments(cmd: &str) -> Vec<String> {
    extract_quoted_segments(cmd, b'"')
}

fn extract_quoted_segments(cmd: &str, quote: u8) -> Vec<String> {
    let bytes = cmd.as_bytes();
    let mut segments: Vec<String> = Vec::new();
    let mut i = 0usize;
    // POSIX 单引号内没有转义语义：`'a\'` 的单引号段在 `\'` 处**不**闭合
    // （反斜杠是普通字符）。双引号内才有 `\` 转义。旧实现对两者用同一规则，
    // 导致单引号段在 `\'` 处提前闭合 → 引号内灾难性命令漏配 → 递归判定漏检。
    let backslash_escapes = quote == b'"';
    while i < bytes.len() {
        if backslash_escapes && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() {
                if backslash_escapes && bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == quote {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() {
                segments.push(cmd[start..j].to_string());
                i = j + 1;
                continue;
            }
            break;
        }
        i += 1;
    }
    segments
}

/// 提取命令中所有反引号命令替换段的内部文本（不含反引号本身）。
///
/// 与 [`extract_substitution_segments`] 对应：POSIX 反引号 `` `...` `` 是命令
/// 替换，需递归检查内容是否含灾难性命令。反斜杠转义的反引号跳过；未闭合的
/// 反引号无法可靠配对，停止扫描。
pub(super) fn extract_backtick_segments(cmd: &str) -> Vec<String> {
    let bytes = cmd.as_bytes();
    let mut segments: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'`' {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() {
                segments.push(cmd[start..j].to_string());
                i = j + 1;
                continue;
            }
            break;
        }
        i += 1;
    }
    segments
}

/// 提取命令中所有**顶层** `$(...)` 命令替换/子表达式段的内部文本（不含 `$(`与配对 `)`）。
///
/// 用于在"整条命令被识别为 PowerShell、$() 按良性语法降火"时，仍能检查子表达式
/// 内部是否藏着真实破坏命令（`rm -rf /`、`curl|sh` 等）。
///
/// 配对规则（实用近似，POSIX 与 PowerShell 在这些点上语义一致）：
/// - 单引号 `'...'` 内 `$(` 不解释、括号不计数，整体跳过；
/// - 双引号 `"..."` 内 `$(` **仍会解释**（两种 shell 皆然），故双引号不跳过 `$(`，
///   但段配对时双引号内的裸括号不应当作嵌套层级（段内配对独立维护引号状态）；
/// - POSIX 反斜杠转义 `\$` 与 PowerShell 反引号转义 `` `$ `` 后的 `$(` 不解释，跳过。
/// - 段内部用括号深度配对，正确处理 `$((...))` 算术展开与嵌套 `$(a $(b))`。
pub(super) fn extract_substitution_segments(cmd: &str) -> Vec<String> {
    let bytes = cmd.as_bytes();
    let mut segments: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut in_single = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if in_single {
            i += 1;
            continue;
        }
        // 转义掉的 $( 不解释：POSIX `\$`、PowerShell `` `$ ``
        if b == b'\\' || b == b'`' {
            i += 2;
            continue;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut j = start;
            let mut depth = 1usize;
            let mut seg_single = false;
            let mut seg_double = false;
            while j < bytes.len() && depth > 0 {
                let c = bytes[j];
                if c == b'\\' && !seg_single {
                    j += 2;
                    continue;
                }
                if c == b'\'' && !seg_double {
                    seg_single = !seg_single;
                } else if c == b'"' && !seg_single {
                    seg_double = !seg_double;
                } else if !seg_single && !seg_double {
                    if c == b'(' {
                        depth += 1;
                    } else if c == b')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                j += 1;
            }
            if depth == 0 && j < bytes.len() {
                segments.push(cmd[start..j].to_string());
                i = j + 1;
                continue;
            }
            // 未闭合段：无法可靠配对，停止扫描（交由其它规则/拒绝策略处理）
            break;
        }
        i += 1;
    }
    segments
}

/// 将复合命令按链式操作符（&&、||、;、|）拆分为子命令列表。
/// 用于白名单校验时对每个子命令分别检查，防止 `ls && rm -rf /` 类绕过。
/// 引号感知：跳过单引号和双引号内的操作符，避免误拆 `echo "a && b"` 类命令。
/// heredoc 感知（v1.0.646）：`<< 'EOF'` / `<<EOF` / `<<-EOF` 的正文是**数据**，
/// 不是命令——正文里的反引号/管道/分号/换行一律不拆分、不参与危险判定。
/// 2026-12-10 22:36 会话：`cat > plan.md << 'EOF'` 写含反引号与表格的 markdown
/// 被逐行拆成"命令"后误判危险硬拒。未闭合的 heredoc 保守处理：其后内容仍按
/// 命令拆分（fail-closed，不给"声明 heredoc 就能藏命令"的绕过留口子）。
pub(super) fn split_command_chain(command: &str) -> Vec<String> {
    split_chain_inner(command)
}

/// 剥掉命令中所有**已闭合** heredoc 的正文行（保留命令行与定界符行）。
///
/// 供危险判定使用：正文是数据，markdown 里的 `curl … | sh` 示例、反引号代码
/// 片段不应触发判定。无 heredoc 或存在未闭合 heredoc 时返回 None（调用方按
/// 原串判定，fail-closed）。
pub(super) fn strip_heredoc_bodies(command: &str) -> Option<String> {
    if !command.contains("<<") {
        return None;
    }
    let mut out = String::with_capacity(command.len());
    let mut pending: Vec<String> = Vec::new();
    let mut saw_heredoc = false;
    for line in command.split_inclusive('\n') {
        if !pending.is_empty() {
            let content = line.trim_end_matches(['\n', '\r']);
            if content.trim() == pending[0] {
                pending.remove(0);
                out.push_str(line); // 定界符行保留
            }
            // 正文行丢弃（数据不参与判定）
            continue;
        }
        out.push_str(line);
        let delims = heredoc_delimiters_in_line(line);
        if !delims.is_empty() {
            saw_heredoc = true;
            pending.extend(delims);
        }
    }
    if saw_heredoc && pending.is_empty() {
        Some(out)
    } else {
        None
    }
}

/// 提取一行命令里所有 heredoc 定界符（`<<EOF` / `<< 'EOF'` / `<<-EOF` / `<<\EOF`）。
/// 引号感知：引号内的 `<<` 是数据；`<<<`（herestring）不是 heredoc。
fn heredoc_delimiters_in_line(line: &str) -> Vec<String> {
    let mut delims = Vec::new();
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            continue;
        }
        if ch == '\\' {
            chars.next(); // 转义字符跳过
            continue;
        }
        if ch != '<' || chars.peek() != Some(&'<') {
            continue;
        }
        chars.next(); // 第二个 <
        if chars.peek() == Some(&'<') {
            chars.next(); // herestring，不是 heredoc
            continue;
        }
        if chars.peek() == Some(&'-') {
            chars.next();
        }
        while matches!(chars.peek(), Some(' ') | Some('\t')) {
            chars.next();
        }
        let mut delim = String::new();
        let mut dq: Option<char> = None;
        while let Some(&c) = chars.peek() {
            if c == '\n' || c == '\r' {
                break;
            }
            if let Some(q) = dq {
                chars.next();
                if c == q {
                    dq = None;
                } else {
                    delim.push(c);
                }
                continue;
            }
            if c == '\'' || c == '"' {
                dq = Some(c);
                chars.next();
                continue;
            }
            if c == '\\' {
                chars.next();
                if let Some(&e) = chars.peek() {
                    if e != '\n' && e != '\r' {
                        chars.next();
                        delim.push(e);
                    }
                }
                continue;
            }
            if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
                break;
            }
            chars.next();
            delim.push(c);
        }
        if !delim.is_empty() {
            delims.push(delim);
        }
    }
    delims
}

fn split_chain_inner(command: &str) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut quote_char: Option<char> = None;
    // 待消费的 heredoc 定界符队列（同一行可有多个 `<<A <<B`，按序逐行消费）
    let mut pending_heredocs: Vec<String> = Vec::new();

    while let Some(ch) = chars.next() {
        if let Some(qc) = quote_char {
            // 在引号内，原样收集直到遇到闭合引号
            current.push(ch);
            if ch == qc {
                quote_char = None;
            }
            continue;
        }

        // 不在引号内
        if ch == '\'' || ch == '"' {
            quote_char = Some(ch);
            current.push(ch);
            continue;
        }

        // 反斜杠转义：`\;`、`\|`、`\&` 里的分隔符是字面量，不是命令分隔。
        // 不识别转义会把一条命令拆成多段（白名单校验因此把「同一命令」当成
        // 多个子命令，逐段比对首词 → 误判「子命令不在白名单」）。
        if ch == '\\' {
            current.push(ch);
            if let Some(&e) = chars.peek() {
                if e != '\n' && e != '\r' {
                    chars.next();
                    current.push(e);
                }
            }
            continue;
        }

        // heredoc 起始：`<<` 后跟可选 `-`（<<- 允许缩进定界符）与定界符词。
        // `<<<`（herestring）不是 heredoc，原样收集。
        if ch == '<' && chars.peek() == Some(&'<') {
            chars.next(); // 消费第二个 <
            current.push('<');
            current.push('<');
            if chars.peek() == Some(&'<') {
                continue; // herestring：第三个 < 走普通字符路径
            }
            if chars.peek() == Some(&'-') {
                chars.next();
                current.push('-');
            }
            while matches!(chars.peek(), Some(' ') | Some('\t')) {
                current.push(chars.next().unwrap());
            }
            // 定界符词：可带引号（'EOF' / "EOF" / \EOF），引号只影响正文是否
            // 展开变量，不影响"正文是数据"这一拆分语义。
            let mut delim = String::new();
            let mut delim_quote: Option<char> = None;
            while let Some(&c) = chars.peek() {
                if c == '\n' || c == '\r' {
                    break;
                }
                if let Some(q) = delim_quote {
                    chars.next();
                    current.push(c);
                    if c == q {
                        delim_quote = None;
                    } else {
                        delim.push(c);
                    }
                    continue;
                }
                if c == '\'' || c == '"' {
                    delim_quote = Some(c);
                    chars.next();
                    current.push(c);
                    continue;
                }
                if c == '\\' {
                    chars.next();
                    current.push(c);
                    if let Some(&e) = chars.peek() {
                        if e != '\n' && e != '\r' {
                            chars.next();
                            current.push(e);
                            delim.push(e);
                        }
                    }
                    continue;
                }
                if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
                    break;
                }
                chars.next();
                current.push(c);
                delim.push(c);
            }
            if !delim.is_empty() {
                pending_heredocs.push(delim);
            }
            continue;
        }

        // 换行也是命令分隔符（POSIX sh 与 PowerShell 均支持多行语句）。
        // 不拆分会让白名单只看到首命令，危险命令随之静默执行。
        if ch == '\n' || ch == '\r' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next(); // CRLF 视为一个换行
            }
            if !pending_heredocs.is_empty() {
                // 本行命令收尾，接下来逐行消费 heredoc 正文直到定界符行。
                // 正文原样并入当前段（保持"段=完整命令"语义），但不拆分。
                current.push('\n');
                let mut hit_eof = false;
                while let Some(delim) = pending_heredocs.first().cloned() {
                    let mut body_line = String::new();
                    let mut saw_any = false;
                    for c in chars.by_ref() {
                        saw_any = true;
                        if c == '\n' {
                            break;
                        }
                        if c == '\r' {
                            if chars.peek() == Some(&'\n') {
                                chars.next();
                            }
                            break;
                        }
                        body_line.push(c);
                    }
                    current.push_str(&body_line);
                    current.push('\n');
                    if body_line.trim() == delim {
                        pending_heredocs.remove(0);
                    }
                    if !saw_any {
                        hit_eof = true;
                        break;
                    }
                }
                if pending_heredocs.is_empty() {
                    // heredoc 全部闭合：当前段（含正文数据）收尾，后续行恢复拆分
                    if !current.trim().is_empty() {
                        result.push(current.trim().to_string());
                    }
                    current.clear();
                } else if hit_eof {
                    // 未闭合 heredoc（fail-closed）：正文行按普通命令拆分，
                    // 不给"声明 heredoc 就能藏命令"的绕过留口子。
                    // 只取首个换行之后的正文重拆（首行是命令头，已判定过；
                    // 整段重拆会再次进入本分支造成无限递归）。
                    let body = std::mem::take(&mut current);
                    pending_heredocs.clear();
                    if let Some(pos) = body.find('\n') {
                        let tail = &body[pos + 1..];
                        // 递归保护：正文里若还有 heredoc 头（`<<X`），不再
                        // 递归，按行兜底拆分（每行独立判定，同样 fail-closed）。
                        let has_nested_heredoc = tail
                            .lines()
                            .any(|l| !heredoc_delimiters_in_line(l).is_empty());
                        if has_nested_heredoc {
                            for line in tail.lines() {
                                if !line.trim().is_empty() {
                                    result.push(line.trim().to_string());
                                }
                            }
                        } else {
                            for seg in split_chain_inner(tail) {
                                result.push(seg);
                            }
                        }
                    }
                }
                continue;
            }
            if !current.trim().is_empty() {
                result.push(current.trim().to_string());
            }
            current.clear();
            continue;
        }

        if ch == '&' {
            if let Some('&') = chars.peek() {
                chars.next(); // 消费第二个 &
                if !current.trim().is_empty() {
                    result.push(current.trim().to_string());
                }
                current.clear();
                continue;
            }
            // 单 & 也是命令分隔符：POSIX sh 里是后台执行分隔符，Windows cmd.exe 里是顺序执行分隔符。
            // 不拆分会导致白名单绕过：白名单命令 & 危险命令（如 `echo ok & rm -rf /etc`，
            // POSIX 下 & 后的 rm -rf /etc 会照常执行）。
            if !current.trim().is_empty() {
                result.push(current.trim().to_string());
            }
            current.clear();
            continue;
        } else if ch == '|' {
            if let Some('|') = chars.peek() {
                chars.next(); // 消费第二个 |
                if !current.trim().is_empty() {
                    result.push(current.trim().to_string());
                }
                current.clear();
                continue;
            }
            // 单 | 管道符也拆分
            if !current.trim().is_empty() {
                result.push(current.trim().to_string());
            }
            current.clear();
        } else if ch == ';' {
            if !current.trim().is_empty() {
                result.push(current.trim().to_string());
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }

    if !current.trim().is_empty() {
        result.push(current.trim().to_string());
    }

    result
}

/// 格式化后台命令启动回执（v1.0.439）
///
/// 三个内置工具（check_command / list_background_commands /
/// kill_background_command）移除后，模型靠这条回执里的信息用操作系统自带
/// 命令完成同样的事，因此每一项都必须给全：
///
/// - **PID**：`taskkill /PID <pid> /T`（Windows，/T 杀整树）或
///   `kill -TERM -<pid>`（Unix，进程已 setsid 自成会话，pgid == pid）。
///   两者都能终止整棵进程树，与原先的 `terminate_tree()` 等价。
/// - **日志路径**：输出实时落盘，用 `read_file` 查看即可，不受 1MB 缓冲截断影响。
/// - **存活判断**：`tasklist /FI "PID eq <pid>"`（Windows）或 `ps -p <pid>`（Unix）。
pub(super) fn format_background_launch(
    launch: &BackgroundLaunch,
    command: &str,
    cwd: &std::path::Path,
) -> String {
    let pid_part = match launch.pid {
        Some(p) => format!(", PID: {}", p),
        None => String::new(),
    };
    let mut msg = format!(
        "后台命令已启动 (ID: {}{})\n命令: {}\n目录: {}",
        launch.id,
        pid_part,
        command,
        cwd.display()
    );

    match (&launch.pid, &launch.log_path) {
        (Some(pid), Some(log)) => {
            msg.push_str(&format!(
                "\n输出日志: {}\n查看进度: 首选 job_output(id={}) 读输出（可分页、带退出码）；read_file 读日志为兜底\n\
                 查看存活: tasklist /FI \"PID eq {}\"（Windows）或 ps -p {}（Unix）\n\
                 终止进程: taskkill /PID {} /T（Windows）或 kill -TERM -{}（Unix，负号表示整组）",
                log.display(),
                launch.id,
                pid,
                pid,
                pid,
                pid
            ));
            // 管道过滤会让 stdout 在进程退出前不落盘（`... | tail -40` 实测日志只有
            // 表头，模型以为任务没开始，连续空轮询）。这里是唯一能提前告知的时机。
            if command.contains('|') {
                msg.push_str(
                    "\n⚠ 命令含管道（|）：stdout 会先被管道进程吃掉，日志在命令结束前通常为空。\
                     等进度请用 job_output，或去掉 tail/head 之类的管道再后台运行。",
                );
            }
        }
        (Some(pid), None) => {
            msg.push_str(&format!(
                "\n（日志文件创建失败，输出仅在内存中）\n\
                 终止进程: taskkill /PID {} /T（Windows）或 kill -TERM -{}（Unix）",
                pid, pid
            ));
        }
        (None, _) => {
            msg.push_str("\n（无法获取 PID，无法用系统命令终止）");
        }
    }
    msg
}

/// run_command 使用的 shell 与固定前缀参数（按 `ToolContext` 的设置选择）。
///
/// - Windows + `GitBash`（默认）：`bash -c <脚本>`，bash 程序按
///   [`windows_git_bash_program`] 探测（PATH → 常见安装路径 → `bash`）。
/// - Windows + `PowerShell`：`pwsh -NoLogo -NoProfile … -EncodedCommand <base64>`。
/// - 非 Windows：恒为 `sh -c`，忽略本设置。
pub(super) fn run_command_shell_for(context: &crate::types::ToolContext) -> (String, Vec<String>) {
    if cfg!(target_os = "windows") {
        match context.shell_kind() {
            ShellKind::GitBash => (
                windows_git_bash_program(),
                vec![
                    "--noprofile".to_string(),
                    "--norc".to_string(),
                    "-c".to_string(),
                ],
            ),
            ShellKind::PowerShell => (
                windows_shell_program(),
                vec![
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    // 脚本通过 -EncodedCommand 传入：外层 PowerShell 不会再解析脚本文本，
                    // 因此嵌套 `powershell -Command "...$x..."` 里的 $变量不会被提前展开。
                    "-EncodedCommand".to_string(),
                ],
            ),
        }
    } else {
        ("sh".to_string(), vec!["-c".to_string()])
    }
}

/// run_command 的启动方案。
pub(super) enum CommandInvocation {
    /// `<program> <args...>`：由目标 shell 解析命令文本（Git Bash / PowerShell /
    /// POSIX sh）。命令文本已由 [`command_invocation`] 追加到 `args` 末尾。
    Shell { program: String, args: Vec<String> },
    /// Windows cmd.exe 方言：`<program> /D /S /C "<command>"`，命令行**原样**拼接。
    ///
    /// 不能走常规 argv：Rust 会把内层 `"` 转义成 `\"`，而 cmd 不认反斜杠转义，
    /// 实测 `cmd /C start /b cmd /c \"ping ...\"` 直接报「不是内部或外部命令」。
    /// `/S` 让 cmd 只剥最外层一对引号、其余原样执行；`/D` 关闭注册表 AutoRun。
    ///
    /// 只在 Windows 上编译：非 Windows 的 [`command_invocation`] 永远返回
    /// [`CommandInvocation::Shell`]，若让该变体在所有平台存在，Linux/macOS 构建
    /// 会因「variant is never constructed」在 `-D warnings` 下直接失败
    /// （2026-12-09 CI 事故：本机 Windows 编译看不到，Linux runner 全红）。
    #[cfg(windows)]
    CmdRaw { program: String, command: String },
}

impl CommandInvocation {
    pub(super) fn program(&self) -> &str {
        match self {
            Self::Shell { program, .. } => program,
            #[cfg(windows)]
            Self::CmdRaw { program, .. } => program,
        }
    }

    /// 构造 tokio 命令（参数已就绪；调用方继续设置 cwd / stdio / kill_on_drop）。
    pub(super) fn to_tokio_command(&self) -> tokio::process::Command {
        let mut cmd = command_no_window(self.program());
        match self {
            Self::Shell { args, .. } => {
                cmd.args(args);
            }
            #[cfg(windows)]
            Self::CmdRaw { command, .. } => {
                append_raw_arg(&mut cmd, &format!("/D /S /C \"{command}\""));
            }
        }
        cmd
    }

    /// 非流式（spawn_blocking）路径：`(program, argv, raw 尾)`。
    pub(super) fn for_process_tree(&self) -> (String, Vec<String>, Option<String>) {
        match self {
            Self::Shell { program, args } => (program.clone(), args.clone(), None),
            #[cfg(windows)]
            Self::CmdRaw { program, command } => (
                program.clone(),
                Vec::new(),
                Some(format!("/D /S /C \"{command}\"")),
            ),
        }
    }

    /// 只接受 argv 的执行器（OS 沙箱）：CmdRaw 的引号语义无法安全表达，
    /// 退回常规 shell（即修复前的行为），避免二次转义产生新错误。
    pub(super) fn into_argv(
        self,
        context: &crate::types::ToolContext,
        command: &str,
    ) -> (String, Vec<String>) {
        // 仅 Windows 的 CmdRaw 分支需要 context/command；非 Windows 上只有 Shell
        // 一种构造方式，显式消费形参以保持调用点签名统一（否则 unused_variables）。
        #[cfg(not(windows))]
        let _ = (context, command);
        match self {
            Self::Shell { program, args } => (program, args),
            #[cfg(windows)]
            Self::CmdRaw { .. } => {
                let (program, mut args) = run_command_shell_for(context);
                args.push(encoded_command_arg(&program, command));
                (program, args)
            }
        }
    }
}

#[cfg(windows)]
fn append_raw_arg(cmd: &mut tokio::process::Command, raw: &str) {
    use std::os::windows::process::CommandExt;
    cmd.as_std_mut().raw_arg(raw);
}

/// 选择命令的启动方案。
///
/// 与 [`run_command_shell_for`] 的差别：Windows + Git Bash 下，若命令是
/// cmd.exe 方言（见 [`windows_cmd_dialect`]），改由 `cmd.exe` 执行（即
/// `CommandInvocation::CmdRaw`，该变体只在 Windows 上编译）。由 Rust 直接
/// spawn，argv 不经过 MSYS 的参数路径转换，也不会命中 Git Bash 里的同名工具
/// （`start` 脚本、coreutils 的 `timeout`/`dir` 等）。
pub(super) fn command_invocation(
    context: &crate::types::ToolContext,
    command: &str,
) -> CommandInvocation {
    #[cfg(windows)]
    {
        if context.shell_kind() == ShellKind::GitBash && windows_cmd_dialect(command) {
            debug!(
                "命令命中 cmd.exe 方言，改由 cmd.exe /D /S /C 执行（绕过 Git Bash MSYS 参数改写）: {}",
                command
            );
            return CommandInvocation::CmdRaw {
                program: windows_cmd_program(),
                command: command.to_string(),
            };
        }
    }
    let (program, mut args) = run_command_shell_for(context);
    args.push(encoded_command_arg(&program, command));
    CommandInvocation::Shell { program, args }
}

/// cmd.exe 里存在、Git Bash 下不存在（或语义完全不同）的原生命令名。
///
/// 这些名字直接交给 cmd.exe 没有歧义：Git Bash 要么根本没有它们，要么同名
/// 工具的行为与 Windows 用户的预期无关（如 `start` 是 Git 的 MSYS 包装脚本）。
const CMD_ONLY_PROGRAMS: &[&str] = &[
    "start",
    "cmd",
    "taskkill",
    "tasklist",
    "schtasks",
    "reg",
    "regedit",
    "regsvr32",
    "where",
    "findstr",
    "xcopy",
    "robocopy",
    "wmic",
    "netsh",
    "ipconfig",
    "sfc",
    "chkdsk",
    "diskpart",
    "fsutil",
    "bcdedit",
    "certutil",
    "icacls",
    "takeown",
    "assoc",
    "ftype",
    "comp",
    "compact",
    "convert",
    "defrag",
    "driverquery",
    "expand",
    "label",
    "mode",
    "openfiles",
    "pathping",
    "print",
    "recover",
    "route",
    "runas",
    "setx",
    "subst",
    "systeminfo",
    "title",
    "tracert",
    "vol",
    "verify",
    "wusa",
    "shutdown",
    "logoff",
    "mklink",
    "cipher",
    "clip",
    "color",
    "tzutil",
    "powercfg",
    "chcp",
    "cls",
    "pause",
    "choice",
    "ver",
    "msiexec",
    "pnputil",
];

/// 与 Git Bash 同名工具冲突的 cmd 内建：仅在出现 `/x` 开关时才认定为 cmd 方言。
///
/// 例如 `timeout /t 10`（coreutils timeout 会把它当参数报错）、`dir /s`、
/// `copy /y a b`（coreutils 没有 copy/move/del，本就会失败，改道后按 cmd 语义
/// 正常工作）。不带开关的裸 `dir`、`timeout 10s` 仍按 POSIX 处理。
const CMD_SHADOWED_PROGRAMS: &[&str] = &[
    "dir", "copy", "move", "del", "erase", "ren", "rename", "md", "rd", "rmdir", "type", "attrib",
    "timeout", "tree", "more",
];

/// Git Bash / POSIX 才有的命令行工具名（cmd.exe 不存在或语义完全不同）。
///
/// 用于阻止 [`windows_cmd_dialect`] 把「cmd 原生程序 + POSIX 管道」的混合命令
/// 整条交给 cmd.exe（见该函数内 v1.0.670 注释）。刻意收窄为常用只读/文本工具，
/// 不放 echo/printf 这类两侧都有或易出现在参数里的词。
const POSIX_UTILITY_PROGRAMS: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "head", "tail", "sed", "awk", "gawk", "ls", "cat", "wc", "cut",
    "rev", "sort", "uniq", "tr", "tee", "xargs", "basename", "dirname", "touch", "rm", "cp", "mv",
    "chmod", "chown", "ln", "readlink", "realpath", "which", "jq", "perl", "python", "python3",
    "sleep", "find",
];

/// 逐个「命令位」检查是否使用 POSIX 专属工具（忽略引号内的文本，按 `| ; & \n`
/// 与括号切段）。只取每段第一个词（跳过 `FOO=bar` 与重定向前缀），避免把
/// `echo "use grep"` 这类字符串误判成管道。
#[cfg_attr(not(windows), allow(dead_code))]
fn command_uses_posix_utility(command: &str) -> bool {
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for c in command.chars() {
        if escaped {
            // 引号外的反斜杠转义只影响下一个字符；引号内原样保留但也不参与命令位识别
            if !in_single && !in_double {
                current.push(c);
            } else {
                current.push(' ');
            }
            escaped = false;
            continue;
        }
        match c {
            '\\' if !in_single => {
                escaped = true;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(' ');
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(' ');
            }
            '|' | ';' | '&' | '\n' | '(' | ')' if !in_single && !in_double => {
                segments.push(std::mem::take(&mut current));
            }
            _ => {
                if !in_single && !in_double {
                    current.push(c);
                } else {
                    // 引号内文本不属于命令位（避免 `cmd /c "echo head"` 被误判）
                    current.push(' ');
                }
            }
        }
    }
    segments.push(current);
    for segment in segments {
        let mut tokens = segment.split_whitespace().peekable();
        // 跳过前置 env 赋值与重定向 token
        let first = loop {
            let Some(tok) = tokens.peek().copied() else {
                break None;
            };
            let trimmed = tok.trim_matches('"');
            if trimmed.is_empty()
                || trimmed.contains('=')
                || trimmed.starts_with('<')
                || trimmed.starts_with('>')
                || trimmed.chars().all(|c| c.is_ascii_digit())
            {
                tokens.next();
                continue;
            }
            tokens.next();
            break Some(trimmed);
        };
        let Some(word) = first else { continue };
        let lower = word.to_ascii_lowercase();
        let stem = lower
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&lower)
            .trim_end_matches(".exe");
        if POSIX_UTILITY_PROGRAMS.contains(&stem) {
            return true;
        }
    }
    false
}

/// 识别「高置信度的 cmd.exe 方言命令」。
///
/// # 背景（2026-12-08「B: 弹窗」实证）
///
/// 默认 shell 是 Git Bash，但模型/测试常按 Windows 文档写 cmd 语法：
/// `start /b cmd /c "timeout /t 15 /nobreak"` 在执行时命中 Git 的
/// `/usr/bin/start`（内部 `"$COMSPEC" //c start ...`），MSYS 参数路径转换把
/// `/b` → `B:/`、`/c` → `C:/`，最终变成 `cmd /c start B:/ cmd C:/ ...`；
/// cmd 的 `start` 找不到 `B:/`，弹出标题为 `B:/` 的 **GUI** 错误框（“找不到
/// 文件/驱动器不存在”），随测试进程树回收而消失。`timeout /t`、`dir /s` 等
/// 则被 coreutils 同名工具静默接管，输出错误结果。
///
/// 命中时由 [`command_invocation`] 改走 `cmd.exe`。识别刻意保守：
/// 只认明确属于 cmd 的语法特征，带 `$()`/`${}`/反引号等 POSIX 展开的脚本
/// 一律不改道。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_cmd_dialect(command: &str) -> bool {
    let mut s = command.trim_start();
    if s.is_empty() {
        return false;
    }
    // POSIX/PS 专属展开语法出现时绝不改道（bash 的 `$(...)`、`${...}`、反引号）。
    if s.contains("$(") || s.contains("${") || s.contains('`') {
        return false;
    }
    // v1.0.670：整条命令的任一命令位使用了 POSIX 专属工具（grep/head/tail/sed/awk/
    // ls/cat/wc/...）时也不改道。2026-12-17 会话实证：`tasklist | grep -iE ... | head`
    // 仅因首词 `tasklist` 在 CMD_ONLY_PROGRAMS 里就被整条交给 cmd.exe，cmd 不认 grep
    // 与 head，直接报「'grep' 不是内部或外部命令」；`cmd //c "... " | head` 的外层
    // `| head` 同样被 cmd 吞掉。这些命令在 Git Bash 下本来整条可用（Windows 原生
    // exe 也在 PATH 中），只有纯 cmd 方言（无 POSIX 工具）才该改道。
    if command_uses_posix_utility(command) {
        return false;
    }
    // `FOO=bar cmd` 是 POSIX 前缀赋值。
    if is_posix_env_prefix(s) {
        return false;
    }
    // cmd 的行首 `@`（@echo off）。
    if let Some(stripped) = s.strip_prefix('@') {
        s = stripped.trim_start();
    }
    let (first, rest) = split_first_word(s);
    let first = first.trim_matches('"');
    if first.is_empty() {
        return false;
    }
    let lower = first.to_ascii_lowercase();
    if lower.ends_with(".bat") || lower.ends_with(".cmd") {
        return true;
    }
    // Windows 盘符/反斜杠路径（`.\gradlew.bat`、`C:\tools\app.exe`）在 Git Bash
    // 下本就无法正确解析；行尾反斜杠是 bash 转义写法，排除。
    if first.as_bytes().get(1) == Some(&b':') || (first.contains('\\') && !first.ends_with('\\')) {
        return true;
    }
    let stem = lower
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&lower)
        .trim_end_matches(".exe");
    if CMD_ONLY_PROGRAMS.contains(&stem) {
        return true;
    }
    if CMD_SHADOWED_PROGRAMS.contains(&stem) && rest_has_cmd_switch(rest) {
        return true;
    }
    let keyword_hit = match stem {
        "for" => rest_has_cmd_switch(rest),
        "if" => rest
            .split_whitespace()
            .map(|w| w.to_ascii_lowercase())
            .any(|w| matches!(w.as_str(), "exist" | "errorlevel" | "defined")),
        "call" => rest.trim_start().starts_with(':'),
        _ => false,
    };
    keyword_hit || contains_percent_var(command)
}

/// 切出第一个空白分隔的词；双引号内的空格不分割（Windows 路径常含空格）。
fn split_first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let mut in_quotes = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => return (&s[..i], s[i..].trim_start()),
            _ => {}
        }
    }
    (s, "")
}

fn is_posix_env_prefix(s: &str) -> bool {
    let Some(eq) = s.find('=') else {
        return false;
    };
    let head = &s[..eq];
    let mut chars = head.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    !s[eq + 1..].trim_start().is_empty()
}

fn rest_has_cmd_switch(rest: &str) -> bool {
    rest.split_whitespace().any(is_cmd_switch_token)
}

/// 形如 `/s`、`/t:10`、`/?`、`/-y` 的 cmd 开关；`/tmp` 这类多字母 POSIX 路径
/// 不会命中（字母前缀最多 2 个）。
fn is_cmd_switch_token(token: &str) -> bool {
    let t = token.trim_matches('"');
    let Some(body) = t.strip_prefix('/') else {
        return false;
    };
    if body == "?" {
        return true;
    }
    let body = body.strip_prefix('-').unwrap_or(body);
    let letters: String = body
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if letters.is_empty() || letters.len() > 2 {
        return false;
    }
    let tail = &body[letters.len()..];
    tail.is_empty() || (tail.starts_with(':') && !tail.contains('/'))
}

/// `%NAME%` 形式的环境变量展开是 cmd 专属语法（POSIX 用 `$NAME`/`${NAME}`）。
/// 单字符名不算（避免误伤 `date +"%Y%m%d"` 这类格式串）。
fn contains_percent_var(s: &str) -> bool {
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            return false;
        };
        let name = &after[..end];
        let mut chars = name.chars();
        if let Some(first) = chars.next() {
            if (first.is_ascii_alphabetic() || first == '_')
                && name.len() >= 2
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return true;
            }
        }
        rest = &after[end..];
    }
    false
}

#[cfg(windows)]
fn windows_cmd_program() -> String {
    std::env::var("COMSPEC")
        .ok()
        .filter(|p| std::path::Path::new(p).is_file())
        .unwrap_or_else(|| "cmd.exe".to_string())
}

#[cfg(test)]
mod shell_selection_tests {
    use super::*;

    #[test]
    fn shell_kind_from_config_defaults_to_git_bash() {
        assert_eq!(ShellKind::from_config("git_bash"), ShellKind::GitBash);
        assert_eq!(ShellKind::from_config("powershell"), ShellKind::PowerShell);
        assert_eq!(ShellKind::from_config("PoSh"), ShellKind::PowerShell);
        assert_eq!(
            ShellKind::from_config("PowerShell 7"),
            ShellKind::PowerShell
        );
        assert_eq!(ShellKind::from_config("git bash"), ShellKind::GitBash);
        assert_eq!(ShellKind::from_config("unknown"), ShellKind::GitBash);
        assert_eq!(ShellKind::default(), ShellKind::GitBash);
        assert_eq!(ShellKind::PowerShell.as_config(), "powershell");
    }

    #[test]
    fn bash_arguments_are_not_base64_encoded() {
        // 回归：编码函数曾按「Windows 且非 sh」一刀切，Git Bash 也会被
        // UTF-16LE base64 化，bash -c 收到的是乱码脚本。
        let raw = "echo $HOME && ls -la";
        assert_eq!(encoded_command_arg("bash.exe", raw), raw);
        // PowerShell 的 -EncodedCommand 路径只在 Windows 上生效（函数内部是
        // cfg!(windows) 编译期分支）；在 Linux/macOS 上断言 base64 必然失败。
        #[cfg(windows)]
        assert_eq!(encoded_command_arg("powershell", raw), {
            use base64::Engine;
            let units: Vec<u16> = raw.encode_utf16().collect();
            let mut bytes = Vec::new();
            for u in units {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            base64::engine::general_purpose::STANDARD.encode(bytes)
        });
    }

    #[cfg(windows)]
    #[test]
    fn shell_selection_follows_context_and_is_hot_swappable() {
        let ctx = crate::types::ToolContext::default();
        let (shell, args) = run_command_shell_for(&ctx);
        assert_eq!(program_stem(&shell), "bash");
        assert_eq!(args, vec!["--noprofile", "--norc", "-c"]);

        ctx.set_shell_kind(ShellKind::PowerShell);
        let (shell, args) = run_command_shell_for(&ctx);
        assert_eq!(program_stem(&shell), program_stem(&windows_shell_program()));
        assert!(args.iter().any(|a| a == "-EncodedCommand"));

        // 同一 Arc 被 clone 的 executor 上下文也即时感知（热更新契约）。
        let clone = ctx.clone();
        assert_eq!(clone.shell_kind(), ShellKind::PowerShell);
        clone.set_shell_kind(ShellKind::GitBash);
        assert_eq!(ctx.shell_kind(), ShellKind::GitBash, "设置切换必须全局生效");
    }

    #[cfg(windows)]
    #[test]
    fn dangerous_reason_follows_shell_semantics() {
        let ctx = crate::types::ToolContext::default();
        // v1.0.646：良性反引号替换（whoami 只读）两种 shell 都放行。
        assert!(dangerous_command_reason_for_context("echo `whoami`", &ctx).is_none());
        // 灾难性替换内容仍拦（POSIX 语义）。
        assert!(dangerous_command_reason_for_context("echo `rm -rf /`", &ctx).is_some());
        ctx.set_shell_kind(ShellKind::PowerShell);
        // PowerShell 下反引号是转义符，不应误拦。
        assert!(dangerous_command_reason_for_context("echo `n", &ctx).is_none());
    }

    /// v1.0.670 回归：文案里的 `format` 字面词不得触发「格式化磁盘」硬拒。
    ///
    /// 2026-12-17 会话两起误杀：`echo "=== wiring format ==="` 与
    /// `echo '--- claude plugin format ---'` 都因 `format` 后跟空格 + 任意参数被
    /// `is_format_disk_command` 判成 `format C:` 同类的磁盘操作，普通读取/搜索命令
    /// 直接 PERMISSION_DENIED。现在只认盘符或 `/x` 开关。
    #[test]
    fn format_word_in_echo_is_not_disk_format() {
        assert!(dangerous_command_reason(
            "cd /repo && sed -n '1,5p' a.rs; echo \"=== wiring format ===\"; grep -n x Cargo.toml | head"
        )
        .is_none());
        assert!(dangerous_command_reason(
            "head -40 ~/.sinocode/skills/a/SKILL.md; echo '--- claude plugin format ---'; grep -rn \"frontmatter\" src"
        )
        .is_none());
        // 真实格式化命令仍必须拦
        assert!(dangerous_command_reason("format C: /q").is_some());
        assert!(dangerous_command_reason("format.com /fs:ntfs D:").is_some());
        assert!(dangerous_command_reason("format /q C:").is_some());
    }

    #[test]
    fn single_ampersand_splits_command_chain_on_all_platforms() {
        // 回归：单 & 在 POSIX sh 里是后台执行分隔符（`echo ok & rm -rf /etc` 中
        // 后半段照常执行），在 Windows cmd 里是顺序执行分隔符。两者都必须拆分，
        // 否则危险命令检测只看首段，「白名单命令 & 危险命令」可绕过硬拒。
        assert_eq!(
            split_command_chain("echo ok & rm -rf /etc"),
            vec!["echo ok".to_string(), "rm -rf /etc".to_string()]
        );
        // 拆出的第二段必须被危险命令检测命中。
        assert!(dangerous_command_reason_for_shell("echo ok & rm -rf /etc", false).is_some());
        // && 仍作为整体分隔符，拆分后不应残留单个 &。
        assert_eq!(
            split_command_chain("echo ok && echo done"),
            vec!["echo ok".to_string(), "echo done".to_string()]
        );
    }

    #[test]
    fn cmd_dialect_detection_recognizes_windows_syntax() {
        // 现场复现：Git Bash 把 /b、/c 改写成 B:/、C:/ 的那条命令
        assert!(windows_cmd_dialect(
            "start /b cmd /c \"timeout /t 15 /nobreak\" & echo windows_ready"
        ));
        assert!(windows_cmd_dialect("timeout /t 10 /nobreak"));
        assert!(windows_cmd_dialect("dir /s /b *.rs"));
        assert!(windows_cmd_dialect("copy /y a.txt b.txt"));
        assert!(windows_cmd_dialect("del /q build\\*.obj"));
        assert!(windows_cmd_dialect("taskkill /F /IM node.exe"));
        assert!(windows_cmd_dialect("schtasks /query /tn X"));
        assert!(windows_cmd_dialect(".\\scripts\\build.bat"));
        assert!(windows_cmd_dialect("C:\\tools\\run.cmd"));
        assert!(windows_cmd_dialect("echo %PATH%"));
        assert!(windows_cmd_dialect(
            "for /f \"delims=\" %i in (x.txt) do @echo %i"
        ));
        assert!(windows_cmd_dialect("if exist out.txt del out.txt"));
        assert!(windows_cmd_dialect("call :deploy"));
    }

    #[test]
    fn cmd_dialect_detection_leaves_posix_alone() {
        assert!(!windows_cmd_dialect("ls -la"));
        assert!(!windows_cmd_dialect("sleep 30 & echo ready"));
        assert!(!windows_cmd_dialect("find /tmp -name '*.rs'"));
        assert!(!windows_cmd_dialect("timeout 10s ./slow.sh"));
        assert!(!windows_cmd_dialect("dir"));
        assert!(!windows_cmd_dialect("date +\"%Y%m%d\""));
        assert!(!windows_cmd_dialect("printf '%s\\n' ok"));
        assert!(!windows_cmd_dialect("RUST_LOG=debug cargo run"));
        assert!(!windows_cmd_dialect("echo $(whoami)"));
        assert!(!windows_cmd_dialect("cat file.txt | grep foo"));
        assert!(!windows_cmd_dialect("./gradlew test"));
    }

    /// v1.0.670 回归：cmd 原生程序 + POSIX 管道的混合命令不得改走 cmd.exe。
    ///
    /// 2026-12-17 会话实证：`tasklist | grep -iE ... | head` 因首词 tasklist 命中
    /// CMD_ONLY_PROGRAMS 被整条交给 cmd，报「'grep' 不是内部或外部命令」；
    /// `cmd //c "tasklist | findstr" | head` 的外层 `| head` 同样在 cmd 里失败。
    /// 纯 cmd 方言（无 POSIX 工具）仍必须改道。
    #[test]
    fn cmd_dialect_detection_keeps_mixed_posix_pipelines_in_bash() {
        assert!(!windows_cmd_dialect(
            "tasklist | grep -iE \"cargo|rustc\" | head -20"
        ));
        assert!(!windows_cmd_dialect(
            "tasklist 2>/dev/null | grep -i \"java\" | head; ls -la .sinocode/rea_analyze.log"
        ));
        assert!(!windows_cmd_dialect(
            "cmd //c \"tasklist | findstr /i java\" 2>&1 | head -5; echo ---; ls -la"
        ));
        assert!(!windows_cmd_dialect(
            "MSYS_NO_PATHCONV=1 cmd.exe /c \"echo ok\" | tail -3"
        ));
        // 引号内出现工具名不应误判（仍是纯 cmd 方言）
        assert!(windows_cmd_dialect(
            "start /b cmd /c \"timeout /t 15 /nobreak\" & echo ready"
        ));
        assert!(windows_cmd_dialect("tasklist /FI \"PID eq 32584\""));
        assert!(windows_cmd_dialect("dir /s | findstr target"));
    }
}

/// 探测 Windows 上的 Git Bash：`bash.exe`。
///
/// 探测顺序：PATH 中路径含 `git` 的 `bash.exe` → Git for Windows 常见安装路径
/// （`Git\bin`、`Git\usr\bin`，含 ProgramFiles / LOCALAPPDATA / 绿色安装盘符）→
/// PATH 中其它 `bash.exe`（排除 System32 的 WSL 启动器）。
/// 刻意不优先 System32：那里的 `bash.exe` 是 WSL，对 Windows 路径不可见。
/// 全部落空时回退 `bash.exe`（由创建进程时的 PATH 解析；缺失则给出真实的
/// "找不到程序"错误，避免把命令偷偷交给 PowerShell 执行、造成语法静默错配）。
#[cfg(windows)]
pub fn windows_git_bash_program() -> String {
    use std::sync::OnceLock;
    static DETECTED: OnceLock<String> = OnceLock::new();
    DETECTED
        .get_or_init(|| {
            let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).collect())
                .unwrap_or_default();

            // 1. PATH 中路径含 "git" 的 bash.exe。优先这一遍是刻意的：
            //    `C:\Windows\System32\bash.exe` 是 WSL 启动器，直接跑 `uname` 会得到
            //    Linux——它对 Windows 路径（D:\proj）不可见，选中它等于所有命令都失败。
            for dir in &path_dirs {
                if dir.to_string_lossy().to_ascii_lowercase().contains("git") {
                    let candidate = dir.join("bash.exe");
                    if candidate.is_file() {
                        debug!("检测到 PATH 中的 Git Bash: {}", candidate.display());
                        return candidate.to_string_lossy().into_owned();
                    }
                }
            }

            // 2. 常见 Git for Windows 安装路径（PATH 缺失时兜底，如 GUI 服务会话）。
            let mut roots: Vec<PathBuf> = Vec::new();
            for env_key in ["ProgramFiles", "ProgramW6432"] {
                if let Some(p) = std::env::var_os(env_key) {
                    roots.push(PathBuf::from(p).join("Git"));
                }
            }
            if let Some(p) = std::env::var_os("LOCALAPPDATA") {
                // 用户级安装（免管理员）落在 Program Files 之外。
                roots.push(PathBuf::from(&p).join("Programs").join("Git"));
                roots.push(PathBuf::from(p).join("Git"));
            }
            for drive in ['C', 'D', 'E'] {
                roots.push(PathBuf::from(format!("{drive}:\\Program Files\\Git")));
                roots.push(PathBuf::from(format!("{drive}:\\ProgramFiles\\Git")));
            }
            for root in roots {
                for rel in [r"bin\bash.exe", r"usr\bin\bash.exe"] {
                    let candidate = root.join(rel);
                    if candidate.is_file() {
                        debug!("检测到固定路径的 Git Bash: {}", candidate.display());
                        return candidate.to_string_lossy().into_owned();
                    }
                }
            }

            // 3. PATH 里其它 bash.exe，但排除 System32 的 WSL 启动器（见上）。
            for dir in &path_dirs {
                if dir
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .trim_end_matches(['\\', '/'])
                    .ends_with("system32")
                {
                    continue;
                }
                let candidate = dir.join("bash.exe");
                if candidate.is_file() {
                    debug!("检测到 PATH 中的 bash: {}", candidate.display());
                    return candidate.to_string_lossy().into_owned();
                }
            }

            warn!("未检测到 Git Bash（bash.exe），回退裸 bash.exe；请安装 Git for Windows 或把 Git Bash 加入 PATH");
            "bash.exe".to_string()
        })
        .clone()
}

#[cfg(not(windows))]
pub fn windows_git_bash_program() -> String {
    "bash".to_string()
}

/// 把模型给出的命令转换为 shell 的最后一个 argv 参数。
///
/// PowerShell 家族 → UTF-16LE base64（配 `-EncodedCommand`）；
/// Git Bash / POSIX sh → 原样（配 `-c`），脚本里的 `$` 由目标 shell 解释。
/// 用程序名启发式判断而非整条上下文，调用方传入的 `shell` 即最终程序。
pub fn encoded_command_arg(shell: &str, command: &str) -> String {
    let stem = shell
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(shell)
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_ascii_lowercase();
    if cfg!(windows) && matches!(stem.as_str(), "pwsh" | "powershell") {
        use base64::Engine;
        let units: Vec<u16> = command.encode_utf16().collect();
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        base64::engine::general_purpose::STANDARD.encode(bytes)
    } else {
        command.to_string()
    }
}

/// 解包「命令本身又调用同一个 PowerShell」的冗余嵌套。
///
/// # 为什么需要（2026-10-29 会话实证）
///
/// 模型写 `pwsh -NoProfile -Command "…; $errors=$null; …"`。运行器本就把命令
/// 直接交给 pwsh 执行，于是内层双引号字符串先被**外层** PowerShell 展开：
/// `$errors` / `$null` / `$?` 全变成空串，内层收到 `…; =; if(){…}`，
/// 连续 3 次 ParserError。这层嵌套纯属多余——直接取内层脚本执行即可。
///
/// 只在以下条件全部满足时解包，否则原样返回 `None`：
/// - 程序名与运行器自身的 shell 相同（避免把 `powershell` 5.1 改成 pwsh 7）；
/// - 参数只含无副作用的通用开关（-NoLogo/-NoProfile/-NonInteractive/-ExecutionPolicy）；
/// - `-Command` 之后是**单个**完整引号包裹的脚本，且脚本内不再含同种引号。
pub(super) fn unwrap_self_nested_shell(
    command: &str,
    context: &crate::types::ToolContext,
) -> Option<String> {
    #[cfg(windows)]
    {
        // 只在 PowerShell 命令体系下解包 PS 自嵌套；Git Bash 下 `bash -c "..."`
        // 是合法调用（虽通常冗余），不能按 PS 规则把内层掏出来直接执行。
        if context.shell_kind() == ShellKind::PowerShell {
            unwrap_self_nested_shell_impl(command)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (command, context);
        None
    }
}

#[cfg(windows)]
fn unwrap_self_nested_shell_impl(command: &str) -> Option<String> {
    let mut s = command.trim();
    if let Some(rest) = s.strip_prefix('&') {
        s = rest.trim_start();
    }
    let (program, mut rest) = split_first_token(s)?;
    if program_stem(program) != program_stem(&windows_shell_program()) {
        return None;
    }
    let mut seen_command = false;
    while !rest.is_empty() {
        let (flag, after) = split_first_token(rest)?;
        match flag.to_ascii_lowercase().as_str() {
            "-nologo" | "-noprofile" | "-noninteractive" => rest = after,
            "-executionpolicy" => {
                let (_, after_value) = split_first_token(after)?;
                rest = after_value;
            }
            "-command" => {
                seen_command = true;
                rest = after;
                break;
            }
            _ => return None,
        }
    }
    if !seen_command {
        return None;
    }
    let rest = rest.trim();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    if rest.len() < 2 || !rest.ends_with(quote) {
        return None;
    }
    let inner = &rest[1..rest.len() - quote.len_utf8()];
    if inner.is_empty() || inner.contains(quote) {
        return None;
    }
    Some(inner.to_string())
}

/// 取第一个 token（支持引号包裹的带空格路径），返回 (token, 剩余文本)
#[cfg(windows)]
fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let first = s.as_bytes()[0] as char;
    if first == '"' || first == '\'' {
        let rest = &s[1..];
        let idx = rest.find(first)?;
        Some((&rest[..idx], rest[idx + first.len_utf8()..].trim_start()))
    } else {
        let idx = s.find(char::is_whitespace).unwrap_or(s.len());
        Some((&s[..idx], s[idx..].trim_start()))
    }
}

/// 程序名归一化：取文件名、去 .exe、转小写
#[cfg(windows)]
fn program_stem(program: &str) -> String {
    let file = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
        .trim_matches('"')
        .trim_matches('\'');
    file.strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file)
        .to_ascii_lowercase()
}

/// 探测 Windows 上可用的 PowerShell：必须优先 pwsh 7+。
/// 5.1 会错误剥离原生命令的内嵌双引号（php -r / node -e / python -c 内联脚本必败），
/// 且按 ANSI/GBK 处理脚本编码导致中文乱码；pwsh 7 引号与 UTF-8 处理均正确。
/// 探测顺序：PATH 的 pwsh.exe → 常见安装路径（含绿色目录）→ 回退 powershell；结果缓存。
#[cfg(windows)]
pub fn windows_shell_program() -> String {
    use std::sync::OnceLock;
    static DETECTED: OnceLock<String> = OnceLock::new();
    DETECTED
        .get_or_init(|| {
            // 1. PATH 中的 pwsh.exe（官方 MSI 安装与绿色安装加入 PATH 后均可命中）
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join("pwsh.exe");
                    if candidate.is_file() {
                        debug!("检测到 PATH 中的 PowerShell 7: {}", candidate.display());
                        return candidate.to_string_lossy().into_owned();
                    }
                }
            }
            // 2. 常见安装路径（PATH 缺失时兜底，如 GUI 服务会话继承的 PATH 不全）
            let mut fixed: Vec<PathBuf> = Vec::new();
            for env_key in ["ProgramFiles", "ProgramW6432"] {
                if let Some(pf) = std::env::var_os(env_key) {
                    fixed.push(PathBuf::from(pf).join("PowerShell").join("7").join("pwsh.exe"));
                }
            }
            // 用户机器的绿色安装约定路径
            for drive in ['C', 'D', 'E'] {
                fixed.push(PathBuf::from(format!(
                    "{drive}:\\ProgramFiles\\pwsh\\7\\pwsh.exe"
                )));
                fixed.push(PathBuf::from(format!(
                    "{drive}:\\Program Files\\PowerShell\\7\\pwsh.exe"
                )));
            }
            for candidate in fixed {
                if candidate.is_file() {
                    debug!("检测到固定路径的 PowerShell 7: {}", candidate.display());
                    return candidate.to_string_lossy().into_owned();
                }
            }
            // 3. 回退系统自带 PowerShell 5.1
            warn!("未检测到 PowerShell 7 (pwsh)，回退 Windows PowerShell 5.1；含引号的原生命令内联脚本可能失败，建议安装 PowerShell 7");
            "powershell".to_string()
        })
        .clone()
}

/// 非 Windows 平台的占位（保持跨平台编译签名一致）。
#[cfg(not(windows))]
pub fn windows_shell_program() -> String {
    "sh".to_string()
}

/// 判断命令是否被"放行"（白名单门）。
///
/// 满足任一条件即放行：
/// - 配置白名单 `allowed_commands` 未启用（`None`）→ 无白名单限制，放行
/// - 命令（或其首词）命中配置白名单 `allowed_commands`
/// - 命令（或其首词）命中会话级放行集 `session_allowed_commands`（用户选择"本次允许"）
///
/// # 返回
/// - `Ok(())`：命令被放行
/// - `Err(原因)`：命令不在白名单且未在会话放行集内（对应"权限不足，需用户三选一"）
///
/// 注意：**破坏性命令**不在此处处理，由调用方先调用 `is_dangerous_command` 硬拦截后再进入本门。
pub(super) fn is_command_allowed(context: &ToolContext, command: &str) -> Result<(), String> {
    // v1.0.410：优先使用运行时热更白名单（set_config 即时生效），
    // 句柄为 None 时回退启动时静态配置。
    let override_allowed = match context.allowed_commands_override.read() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    };
    let static_allowed = &context.allowed_commands;
    let effective: Option<&Vec<String>> = match (&override_allowed, static_allowed) {
        (Some(v), _) => Some(v),
        (None, Some(v)) => Some(v),
        (None, None) => None,
    };
    // 白名单未配置（None）或为空列表 → 无限制，直接放行
    // （空列表语义与启动时 allowed_commands.is_empty() → None 保持一致）
    let Some(allowed) = effective else {
        return Ok(());
    };
    if allowed.is_empty() {
        return Ok(());
    }

    // 会话级放行集（用户选择"本次允许"后写入）
    let session_allowed = match context.session_allowed_commands.read() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };

    // 对复合命令（含 &&、||、;、|）拆分后逐个校验，
    // 防止 `ls && rm -rf /` 类命令利用首词通过白名单后执行未授权命令。
    let sub_commands = split_command_chain(command);
    for sub in &sub_commands {
        let cmd_first = sub.split_whitespace().next().unwrap_or(sub.as_str());

        // 会话级放行：整条命令精确匹配或首词匹配均放行
        if session_allowed.contains(command) || session_allowed.contains(cmd_first) {
            continue;
        }

        // 配置白名单匹配（支持简单通配符 * 和 ?）
        let is_allowed = allowed.iter().any(|pattern| {
            if pattern.contains('*') || pattern.contains('?') {
                // 先转义所有正则元字符，再将 \* 和 \? 替换为正则通配符，
                // 最后用 ^...$ 锚定确保全串匹配，防止白名单绕过
                let escaped = regex::escape(pattern);
                let regex_pattern = escaped.replace("\\*", ".*").replace("\\?", ".");
                let anchored = format!("^{}$", regex_pattern);
                regex::Regex::new(&anchored).is_ok_and(|re| re.is_match(cmd_first))
            } else {
                pattern == cmd_first
            }
        });
        if !is_allowed {
            return Err(format!(
                "命令 '{}' 不在白名单中（子命令 '{}' 不被允许）。允许的命令: {:?}",
                command, cmd_first, allowed
            ));
        }
    }
    Ok(())
}

/// 系统变更意图（供 core 的变更台账使用）。
///
/// 只认保守的一小类 Windows 系统变更命令：认不出的一律返回 None，
/// 避免把普通 shell 命令误记成变更、产生无意义的回读门禁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemMutationIntent {
    pub kind: String,
    pub target: String,
    /// 能从命令里提取到的期望值（如注册表值 0）
    pub expect: Option<String>,
    /// 该变更是否需要重启才生效（BCD / 驱动 / 服务）
    pub needs_reboot: bool,
}

fn clean_token(t: &str) -> String {
    t.trim().trim_matches(['"', '\'']).to_string()
}

fn token_after(command: &str, flag: &str) -> Option<String> {
    let mut it = command.split_whitespace();
    while let Some(tok) = it.next() {
        if tok.eq_ignore_ascii_case(flag) {
            return it.next().map(clean_token);
        }
    }
    None
}

fn token_after_prefix(command: &str, prefix: &str) -> Option<String> {
    command
        .split_whitespace()
        .find(|t| t.to_ascii_lowercase().starts_with(prefix))
        .map(|t| clean_token(&t[prefix.len()..]))
}

fn registry_target(command: &str) -> Option<String> {
    let lower = command.to_ascii_lowercase();
    let idx = [
        "hklm:\\",
        "hkcu:\\",
        "hkey_local_machine\\",
        "hkey_current_user\\",
    ]
    .iter()
    .filter_map(|p| lower.find(p))
    .min()?;
    let rest = &command[idx..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .unwrap_or(rest.len());
    let target = rest[..end].trim_matches(['"', '\'']).to_string();
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

/// 把一条成功执行的命令归类为「系统变更」。
///
/// 会话复盘证据：DSH 文档的每一步写入都紧跟一条读取同一键的命令与期望值；
/// 而 SinoCode 的 `MUTATING_TOOL_NAMES` 只覆盖文件编辑，`run_command` 驱动的系统
/// 变更连"发生过变更"都不算。这个函数是变更台账的唯一分类入口。
pub fn classify_system_mutation(command: &str) -> Option<SystemMutationIntent> {
    let lower = command.to_ascii_lowercase();

    let (kind, target, expect, needs_reboot) = if lower.contains("set-itemproperty")
        || lower.contains("new-itemproperty")
        || lower.contains("reg add")
    {
        let mut target = registry_target(command).unwrap_or_else(|| "registry".to_string());
        if let Some(name) = token_after(command, "-name").or_else(|| token_after(command, "/v")) {
            target.push('\\');
            target.push_str(&name);
        }
        let expect = token_after(command, "-value").or_else(|| token_after(command, "/d"));
        ("registry", target, expect, false)
    } else if lower.contains("bcdedit /set") {
        let mut it = command
            .split_whitespace()
            .skip_while(|t| !t.eq_ignore_ascii_case("/set"))
            .skip(1);
        let target = it
            .next()
            .map(clean_token)
            .unwrap_or_else(|| "bcdedit".to_string());
        let expect = it.next().map(clean_token);
        ("bcd", target, expect, true)
    } else if lower.contains("schtasks /create") || lower.contains("schtasks /change") {
        (
            "scheduled_task",
            token_after(command, "/tn").unwrap_or_else(|| "schtasks".to_string()),
            None,
            false,
        )
    } else if lower.contains("cmdkey /delete")
        || lower.contains("cmdkey /generic")
        || lower.contains("cmdkey /add")
    {
        let target = token_after_prefix(command, "/delete:")
            .or_else(|| token_after_prefix(command, "/generic:"))
            .or_else(|| token_after_prefix(command, "/add:"))
            .unwrap_or_else(|| "cmdkey".to_string());
        ("credential", target, None, false)
    } else if lower.contains("sc config") {
        (
            "service",
            token_after(command, "config").unwrap_or_else(|| "sc".to_string()),
            None,
            true,
        )
    } else if lower.contains("netsh") && lower.contains(" set ") {
        ("firewall", "netsh".to_string(), None, false)
    } else {
        return None;
    };

    Some(SystemMutationIntent {
        kind: kind.to_string(),
        target,
        expect,
        needs_reboot,
    })
}

#[cfg(all(test, windows))]
mod nested_shell_tests {
    use super::*;

    fn runner_name() -> String {
        program_stem(&windows_shell_program())
    }

    /// 这些用例断言的是 PowerShell 命令体系下的解包语义；默认已是 Git Bash，
    /// 必须显式构造 PowerShell 上下文（生产路径由设置写入）。
    fn ps_context() -> crate::types::ToolContext {
        let ctx = crate::types::ToolContext::default();
        ctx.set_shell_kind(ShellKind::PowerShell);
        ctx
    }

    #[test]
    fn unwraps_redundant_same_shell_command() {
        let name = runner_name();
        let cmd = format!("{name} -NoProfile -Command \"$x=1; Write-Host $x\"");
        assert_eq!(
            unwrap_self_nested_shell(&cmd, &ps_context()).as_deref(),
            Some("$x=1; Write-Host $x")
        );
    }

    #[test]
    fn unwraps_with_benign_flags_and_leading_ampersand() {
        let name = runner_name();
        let cmd = format!(
            "& \"{name}\" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command '$env:FOO = 1'"
        );
        assert_eq!(
            unwrap_self_nested_shell(&cmd, &ps_context()).as_deref(),
            Some("$env:FOO = 1")
        );
    }

    #[test]
    fn ignores_other_programs() {
        assert_eq!(
            unwrap_self_nested_shell("python -c \"print(1)\"", &ps_context()),
            None
        );
        assert_eq!(
            unwrap_self_nested_shell("pwsh -File .\\scripts.ps1", &ps_context()),
            None
        );
    }

    #[test]
    fn ignores_other_shell_version() {
        let other = if runner_name() == "pwsh" {
            "powershell"
        } else {
            "pwsh"
        };
        let cmd = format!("{other} -Command \"Write-Host $x\"");
        assert_eq!(unwrap_self_nested_shell(&cmd, &ps_context()), None);
    }

    #[test]
    fn ignores_unquoted_or_nested_quotes() {
        let name = runner_name();
        assert_eq!(
            unwrap_self_nested_shell(&format!("{name} -Command Write-Host"), &ps_context()),
            None
        );
        assert_eq!(
            unwrap_self_nested_shell(
                &format!("{name} -Command \"Write-Host \"x\"\""),
                &ps_context(),
            ),
            None
        );
    }
}

#[cfg(test)]
mod system_mutation_tests {
    use super::*;

    #[test]
    fn classifies_registry_set_item_property() {
        let m = classify_system_mutation(
            "Set-ItemProperty \"HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Lsa\" -Name LsaCfgFlags -Value 0 -Type DWord",
        )
        .expect("应识别注册表写入");
        assert_eq!(m.kind, "registry");
        assert!(m.target.contains("LsaCfgFlags"));
        assert_eq!(m.expect.as_deref(), Some("0"));
        assert!(!m.needs_reboot);
    }

    #[test]
    fn classifies_bcd_and_needs_reboot() {
        let m = classify_system_mutation("bcdedit /set hypervisorlaunchtype off")
            .expect("应识别 BCD 写入");
        assert_eq!(m.kind, "bcd");
        assert_eq!(m.target, "hypervisorlaunchtype");
        assert_eq!(m.expect.as_deref(), Some("off"));
        assert!(m.needs_reboot);
    }

    #[test]
    fn classifies_credential_and_ignores_plain_commands() {
        let m = classify_system_mutation("cmdkey /delete:Domain:target=TERMSRV/x")
            .expect("应识别凭据操作");
        assert_eq!(m.kind, "credential");
        assert!(m.target.contains("TERMSRV/x"));
        assert!(classify_system_mutation("git status").is_none());
        assert!(classify_system_mutation("Get-ChildItem").is_none());
    }
}

#[test]
fn background_launch_receipt_warns_about_pipe_and_points_to_job_output() {
    use super::*;
    use std::path::PathBuf;
    let launch = BackgroundLaunch {
        id: 7,
        pid: Some(1234),
        log_path: Some(PathBuf::from("D:/proj/.sinocode/background/bg-7.log")),
    };
    let plain = format_background_launch(&launch, "cargo test", &PathBuf::from("D:/proj"));
    assert!(
        plain.contains("job_output(id=7)"),
        "回执应首选 job_output（可分页、带退出码），实际: {plain}"
    );
    assert!(!plain.contains("命令含管道"), "无管道命令不应出现管道告警");

    let piped = format_background_launch(
        &launch,
        "cargo test 2>&1 | tail -40",
        &PathBuf::from("D:/proj"),
    );
    assert!(
        piped.contains("命令含管道"),
        "含管道时必须在启动回执里警告日志不会实时落盘: {piped}"
    );
}

#[test]
fn wrapper_prefix_is_stripped_before_dangerous_root_deletion_check() {
    // 回归：`sudo rm -rf /etc` 不以 `rm` 开头，旧实现直接返回 false ⇒ 绕过硬拒门。
    assert!(dangerous_command_reason("sudo rm -rf /etc").is_some());
    assert!(dangerous_command_reason("sudo -u root rm -rf /usr").is_some());
    assert!(dangerous_command_reason("env FOO=1 rm -rf /home").is_some());
    assert!(dangerous_command_reason("nohup rm -rf /etc").is_some());
    assert!(dangerous_command_reason("sudo rm -rf /").is_some());
    // 非危险：sudo 但目标不是系统目录
    assert!(dangerous_command_reason("sudo rm -rf /tmp/build").is_none());
}

/// 回归：`sh -c "rm -rf /etc"` 这类双引号载荷——首词不是 `rm`、引号内容
/// 不参与链拆分，旧实现只递归单引号段，灾难性命令绕过硬拒门。
#[test]
fn double_quoted_shell_payloads_are_flagged_dangerous() {
    assert!(dangerous_command_reason("sh -c \"rm -rf /etc\"").is_some());
    assert!(dangerous_command_reason("bash -c \"rm -rf /\"").is_some());
    assert!(dangerous_command_reason("env -S \"rm -rf /etc\"").is_some());
    // 良性双引号载荷不拦截
    assert!(dangerous_command_reason("sh -c \"echo hello\"").is_none());
    // 单引号段路径保持不变（php -r 内联脚本）
    assert!(dangerous_command_reason("php -r \"exec('rm -rf /');\"").is_some());
}

#[test]
fn split_chain_respects_backslash_escaped_separators() {
    // 反斜杠转义的分隔符是字面量，不得把一条命令拆成多段
    assert_eq!(split_command_chain(r"echo a\;b"), vec![r"echo a\;b"]);
    assert_eq!(split_command_chain(r"echo a\|b"), vec![r"echo a\|b"]);
    assert_eq!(split_command_chain(r"echo a\&b"), vec![r"echo a\&b"]);
    // 未转义的分隔符仍要拆分
    assert_eq!(
        split_command_chain("echo a; echo b"),
        vec!["echo a", "echo b"]
    );
}

#[test]
fn single_quoted_segments_have_no_backslash_escapes() {
    // POSIX 单引号内反斜杠是普通字符：`'a\'` 不构成闭合引号，
    // 后续 `'rm -rf /'` 才是完整单引号段（旧实现在 `\'` 处提前闭合导致漏检）。
    assert_eq!(
        extract_single_quoted_segments(r"echo 'a\' 'rm -rf /'"),
        vec![r"a\", "rm -rf /"]
    );
    // 双引号内反斜杠仍按转义处理
    assert_eq!(
        extract_double_quoted_segments(r#"echo "a\"b" "rm -rf /""#),
        vec![r#"a\"b"#, "rm -rf /"]
    );
}
