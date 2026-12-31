// =============================================================================
// SinoCode Tools - 工具执行器：参数读取、输出截断与工具名建议
// =============================================================================

use super::*;

/// 从 JSON 参数中获取字符串值
pub(super) fn get_string_arg<'a>(args: &'a serde_json::Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: String::new(),
            message: format!("缺少必需的字符串参数: {}", key),
        })
}

/// 文件路径参数专用提取器：同时接受 `path` 和 `file_path` 两个参数名
///
/// LLM 对"文件路径类"工具的参数名命名不一致——有的用 `path`，有的用 `file_path`。
/// schema 层已同时声明两个 key，但 executor 之前只用 `get_string_arg(args, "path")`，
/// 导致 LLM 写成 `file_path` 时 executor 找不到参数而报"缺少必需参数 path"。
///
/// 此函数先查 `path`（主要键），找不到再 fallback `file_path`（别名），
/// 统一在一个地方解决命名不一致问题，保证文件系统类工具的首次调用成功率。
pub(super) fn get_path_arg<'a>(args: &'a serde_json::Value, tool: &str) -> ToolResult<&'a str> {
    args.get("path")
        .or_else(|| args.get("file_path"))
        // R-v1.0.307：模型常把文件路径参数写成 `file`（search_in_file/inspect 等工具
        // 的自然命名），而 schema 只声明 path / file_path，导致"缺少路径参数"。
        // 作为所有路径工具共用入口，这里补 file 别名，从根上消除这一整类误报。
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: tool.to_string(),
            message: path_missing_message(args, tool),
        })
}

/// v1.0.460：路径缺失时的自教学报错。
///
/// 【实测事故】2026-10-12 12:11 模型调 edit_file 只传了
/// `{intent, new_str, old_str}`，漏掉路径。旧文案只有
/// 「缺少必需的路径参数 (path / file_path / file)」——不说目标工具、
/// 不说正确形态长什么样，模型只能盲猜重试、浪费一轮推理。
/// 沿用 v1.0.442（file_pattern 歧义点破）/ v1.0.457（todo_write 形态示例）
/// 的既定先例：报错自带 canonical 形态示例 + 上下文点破「已给了什么、只缺什么」。
///
/// 注意保留「缺少必需的路径参数」前缀字面量——既有回归测试断言该子串。
pub(super) fn path_missing_message(args: &serde_json::Value, tool: &str) -> String {
    let example = match tool {
        "edit_file" => {
            "{\"file_path\": \"E:/project/src/main.rs\", \"old_str\": \"旧片段（逐字精确）\", \"new_str\": \"新片段\"}（查找替换）或 {\"file_path\": \"E:/project/src/main.rs\", \"content\": \"完整文件内容\"}（新建/全文覆盖）"
        }
        "read_file" => {
            "{\"file_path\": \"E:/project/src/main.rs\", \"offset\": 0, \"limit\": 2000}"
        }
        _ => "{\"file_path\": \"<文件绝对路径>\"}",
    };
    let mut msg = format!(
        "缺少必需的路径参数 (path / file_path / file 任一)。{tool} 必须指定目标文件，\
         正确形态: {example}"
    );
    // 上下文点破：参数体已具备、唯独缺路径时，明确告知「补一个键即可」，
    // 避免模型误以为 old_str/new_str 也有问题而整体重写。
    if tool == "edit_file" && args.get("old_str").is_some() && args.get("new_str").is_some() {
        msg.push_str(
            "\n你本次已提供 old_str / new_str，只差目标文件路径——补上 file_path 后原样重试即可，其余参数不必改动。",
        );
    }
    msg
}

/// 可选版本的路径参数提取器
pub(super) fn get_optional_path_arg(args: &serde_json::Value) -> Option<&str> {
    args.get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str())
}

/// old_str / old_string alias (edit_file, multi_edit)
///
/// v1.0.460：补 `tool` 参数填入错误信息，避免出现 "工具参数错误 []:" 的空工具名。
/// 文案前缀「缺少必需参数 old_str」不可改动——execute_edit_file 依赖它做
/// read_first_hint 的 starts_with 匹配。
pub(super) fn get_old_str_arg<'a>(args: &'a serde_json::Value, tool: &str) -> ToolResult<&'a str> {
    args.get("old_str")
        .or_else(|| args.get("old_string"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: tool.to_string(),
            message: "缺少必需参数 old_str (或 old_string)。查找替换需要 old_str 来定位要替换的旧内容；请提供准确复制的旧片段。若你想整体覆写/创建文件内容，应改用 edit_file(file_path=..., content=...)".to_string(),
        })
}

/// new_str / new_string alias (edit_file, multi_edit)
///
/// v1.0.480：报错自带教学，与同族的 get_old_str_arg / get_pattern_arg 对齐。
/// 【实测事故】session_202610162240193770000 里 edit_file 只给了 file_path +
/// old_str，回执却只有一句「缺少必需参数 new_str (或 new_string)」——不说该工具
/// 一定要它、不说删除场景该怎么表达，模型只能盲猜下一轮怎么改。
/// 语义要点：省略 new_str ≠ 删除，删除必须显式传空串，这一点必须在回执里讲明白。
pub(super) fn get_new_str_arg<'a>(args: &'a serde_json::Value, tool: &str) -> ToolResult<&'a str> {
    args.get("new_str")
        .or_else(|| args.get("new_string"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: tool.to_string(),
            message: {
                // v1.0.541：重复失败的自救指引。
                //
                // 【实测事故】session_202611022134313220000：模型连续 3 次调用
                // edit_file，参数只有 file_path + old_str（old_str 1313 字符），
                // 而推理正文每次都明确写了「Now the new_str / Let me write it」，
                // 说明它并非不知道要替换，只是 new_str 没随参数发出。旧回执只讲
                // 「删除要传空串」，模型读不出「补一个键即可」，于是原样重发同一组
                // 参数直至第 4 次。回执必须先给出最省事的纠法，再补截断/超大参数
                // 的兜底建议。
                "缺少必需参数 new_str (或 new_string)。edit 类工具必须有替换后的内容才能执行；\
                 若你想删除 old_str 命中的片段，请显式传 new_str=“”（空串），\
                 省略本参数不构成删除。正确形态: {\"file_path\": \"...\", \"old_str\": \"旧片段\", \"new_str\": \"新片段或空串\"}\
                 \n若你本意是替换、只是漏传了 new_str：保留本次 file_path / old_str，补上 new_str 后重试即可，不必重写 old_str。\
                 若输出被长度截断（old_str 很长时常见）：把 new_str 放到 old_str 之前传（截断只发生在末尾），\
                 把 old_str 缩短为能唯一定位的最小片段，并把大改动拆成多次小 edit_file 调用；\
                 不要原样重发同一组超长参数。"
                    .to_string()
            },
        })
}

/// pattern / query / search alias (search tools)
///
/// `tool` 参数用于在错误信息中填入实际工具名，避免出现 "工具参数错误 []:"
/// 这种 tool 名为空的丑陋提示（[] 来自 String::new()）。
pub(super) fn get_pattern_arg<'a>(args: &'a serde_json::Value, tool: &str) -> ToolResult<&'a str> {
    args.get("pattern")
        .or_else(|| args.get("query"))
        .or_else(|| args.get("search"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: tool.to_string(),
            message: {
                // v1.0.442：file_pattern 撞名诊断。
                //
                // 【实测事故】模型两次只传了 `file_pattern`（"**/*.dart"）而漏传
                // pattern，被回执笼统地告知「缺少必需参数 pattern」。模型没读懂
                // 两者语义差异，连发两次**完全相同**的错误调用后才改用别的参数。
                //
                // file_pattern 顾名思义像"要搜什么"，实际语义是「内容搜索的结果过滤器」
                // （限定只在哪些文件里搜），与 pattern（检索目标本身）正好相反 ——
                // 名字前缀 file_ 反而最容易让人误解成"按文件找"，这就是模型踩坑的成因。
                // 这里显式点破歧义，让报错自带教学，模型一次即可纠正。
                if args.get("file_pattern").is_some()
                    || args.get("include").is_some()
                    || args.get("glob").is_some()
                {
                    "缺少必需参数 pattern —— 你传入的是 file_pattern/include/glob，\
                         它们的语义是「**限定搜索范围的文件过滤器**」，不是检索目标本身。\
                         search_files 需要两者的分工：\
                           · 按文件名找文件 → pattern=\"**/*.dart\"（裸 *.dart 也可匹配任意层级）\
                           · 按文件内容找代码 → content=\"要搜的代码或正则\" + 可选 file_pattern 限定范围\
                         你本次只给了过滤器、没有给检索目标，因此无结果可返回。".to_string()
                } else {
                    format!(
                        "缺少必需参数 pattern (或 query / search)。\
                         search_files 必须给出检索目标：按文件名查找请传 glob 形式如 \"*.php\"；\
                         按文件内容查找请传 content 参数。\
                         若目的只是查看某个目录下有哪些条目，请改用 list_directory —— \
                         不带 pattern 地调用 {tool} 没有可返回结果，这是参数遗漏而非工具限制。",
                        tool = tool
                    )
                }
            },
        })
}

/// v1.0.462：search_files 的 path 必须是**已存在的目录**。
///
/// 【会话实证】模型把不存在的**文件**路径 `...\database.sql` 当 path 传入做内容搜索，
/// 拿到的是 rg 原样抛出的 `IO error ... 系统找不到指定的文件 (os error 2)` ——
/// 既无法自检「path 该填目录」，也没有相似路径建议，一轮调用白白浪费。
/// 这里在派发 rg 之前拦截，给出与 read_file/edit_file 同档次的中文引导。
pub(super) fn ensure_search_path_exists(
    search_dir: &Path,
    context: &ToolContext,
) -> ToolResult<()> {
    if search_dir.exists() {
        return Ok(());
    }
    let suggestions = find_similar_files_deep(search_dir, &context.working_dir);
    let anchor = deepest_existing_ancestor(search_dir)
        .or_else(|| deepest_existing_ancestor(Path::new(&context.working_dir)))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| context.working_dir.clone());

    let mut msg = format!(
        "搜索路径 '{}' 不存在：search_files 的 path 必须是**已存在的目录**\
         （内容搜索也允许直接指向已存在的文件），不能凭推测拼出路径。",
        search_dir.display()
    );
    if search_dir.extension().is_some() {
        msg.push_str(
            " 该路径看起来像一个**文件**且当前不存在：要读取它请用 read_file；\
             要搜索内容请确认路径拼写（path 可指向已存在文件或所在目录）。",
        );
    }
    if suggestions.is_empty() {
        msg.push_str(&format!(
            " 未找到相似名称，请先用 list_directory 查看最近的存在目录 '{}'，\
             确认真实路径后再搜索。",
            anchor
        ));
    } else {
        msg.push_str(&format!(
            "\n你是否想找:\n{}\n若都不是，请 list_directory '{}' 后重试。",
            suggestions.join("\n"),
            anchor
        ));
    }
    msg.push_str(&path_correction_hint(search_dir));
    Err(ToolError::ExecutionFailed {
        tool: "search_files".to_string(),
        message: msg,
    })
}

/// 从 JSON 参数中获取可选字符串值
pub(super) fn get_optional_string_arg<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

/// 从 JSON 参数中获取可选整数值
pub(super) fn get_optional_u64_arg(args: &serde_json::Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| v.as_u64())
}

/// 文件名 glob 的**前缀目录**不存在时，给出最近的已存在祖先及其子目录。
///
/// 2026-12-21 会话实证：模型按推测拼出 `crates/sinocode-tui/src/**/*.rs`
/// （仓库里没有该 crate），只拿到一句 `no files match`，随后原样重试一次。
/// 前缀目录不存在属于「路径拼错」而非「真的没有匹配」；直接指出真实目录
/// 可省掉一轮试错（`ensure_search_path_exists` 只覆盖 path 参数不存在的情况）。
pub(super) fn missing_glob_prefix_hint(pattern: &str, root: &Path) -> Option<String> {
    let normalized = pattern.replace('\\', "/");
    let first_glob = normalized.find(['*', '?', '[']).unwrap_or(normalized.len());
    let prefix = normalized[..first_glob].trim_end_matches('/');
    // 只处理带目录段的 pattern；纯文件名找不到不算路径拼错。
    let dir_part = prefix
        .rsplit_once('/')
        .map(|(d, _)| d)
        .filter(|d| !d.is_empty())?;
    // 绝对路径 / 盘符 pattern 已被上游拒绝，这里不再兜底。
    if dir_part.starts_with('/') || dir_part.contains(':') {
        return None;
    }
    let candidate = root.join(dir_part);
    if candidate.exists() {
        return None;
    }
    let mut ancestor = candidate.as_path();
    while !ancestor.exists() {
        ancestor = ancestor.parent()?;
    }
    let mut dirs: Vec<String> = std::fs::read_dir(ancestor)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .take(12)
        .collect();
    dirs.sort();
    let list = if dirs.is_empty() {
        "（无子目录）".to_string()
    } else {
        dirs.join(", ")
    };
    Some(format!(
        "\n[路径提示] pattern 的前缀目录 '{}' 不存在。'{}' 下实际存在的目录: {}\n\
         请用真实目录重试：path 指向该目录，pattern 只写相对它的 glob。",
        dir_part,
        ancestor.display(),
        list
    ))
}

/// 兼容别名与数字/数字字符串的行号参数提取
///
/// `read_file_lines` 等工具既接受 `start_line`/`end_line`（推荐命名），也接受模型
/// 偶会猜用的 `start`/`end` 别名；同时行号既可能是 JSON number 也可能是数字字符串
/// （部分网关会以字符串序列化）。统一在此处做宽容解析，保证即便命名或类型略有出入，
/// 也能在首次调用成功，避免"参数名错 → 改参数再调一次"的浪费往返。
pub(super) fn get_line_range_arg(args: &serde_json::Value, key: &str) -> Option<usize> {
    let v = args.get(key)?;
    let n = match v {
        serde_json::Value::Number(num) => num.as_u64(),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    n.map(|n| n as usize)
}

/// 从 JSON 参数中获取可选布尔值
pub(super) fn get_optional_bool_arg(args: &serde_json::Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

/// 安全截断字符串到指定字节数，保证 UTF-8 边界安全
///
/// 如果截断位置在多字节 UTF-8 字符中间，会回退到最近的有效边界。
pub(crate) fn safe_truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    // 找到不超过 max_bytes 的最大有效 UTF-8 边界
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    &s[..boundary]
}

/// v1.0.420：取不超过 `max_bytes` 的最长**整行**前缀。
///
/// `safe_truncate` 只保证 UTF-8 字符边界，**不保证行边界**——它会切出半行。
/// 半行 JSON / 半行代码会让模型据此产出语法错误（对标 Pi `truncate.ts`
/// 明确要求 "Never returns partial lines"）。
///
/// 先用 `safe_truncate` 拿到字符安全的窗口，再回退到该窗口内最后一个换行符之后；
/// 若连第一行都放不下则返回空串——宁可少给，也不给半行。
pub(crate) fn head_at_line_boundary(s: &str, max_bytes: usize) -> &str {
    let head = safe_truncate(s, max_bytes);
    if head.len() >= s.len() {
        return s;
    }
    match head.rfind('\n') {
        Some(i) => &head[..i + 1],
        None => "",
    }
}

/// v1.0.420：取从 `from` 之后的下一个**行首**到字符串末尾。
///
/// 用于截断尾部——若不吸附到行首，尾部的第一行会是从中间截断的半行。
pub(crate) fn tail_from_line_boundary(s: &str, from: usize) -> &str {
    let mut i = from.min(s.len());
    // 先对齐到字符边界
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    if i >= s.len() {
        return "";
    }
    // 判定 i 是否已是**行首**：行首 = 串首，或紧跟换行符之后。
    // 注意不能用「s[i] != '\n'」当作「在行中间」——换行符之后的第一个字符
    // 本身就是行首（其值当然不是 '\n'）。
    let at_line_start = i == 0 || s.as_bytes()[i - 1] == b'\n';
    if !at_line_start {
        match s[i..].find('\n') {
            Some(p) => i += p + 1,
            None => return "", // 剩余部分没有完整行
        }
    }
    &s[i..]
}

// =============================================================================
// #3 Pi 式工具输出截断：双维度默认值（行数 2000 + 字节 50KB）
// =============================================================================
/// Pi 式工具输出截断双维度默认值
pub const TRUNCATE_DEFAULT_MAX_LINES: usize = 2000;
pub const TRUNCATE_DEFAULT_MAX_BYTES: usize = 50 * 1024; // 50KB

/// v1.0.421：**工具输出正文的唯一上限**。
///
/// 此前散落的阈值跨 `30 ~ 120_000`（4000 倍），语义上同属"工具输出该留多少"
/// 却被切成十余档；其中 `search_files` 的两处（120KB / 80KB）甚至**超过本常量
/// 2.4 倍 / 1.6 倍**——输出先膨胀到 120KB，才轮到 `guard_context_overflow`
/// 的 50KB 硬上限收口，中间白白构造并丢弃大块缓冲。
///
/// 现统一到本常量：**任何工具在交给模型前，正文都不应超过 50KB**。
/// 下层更细的分档（错误行优先、诊断片段、后台流式 900KB 缓冲）是**不同性质**的
/// 裁剪——前者控制"给模型看多少"，后者控制"进程内缓冲多大"，不应混为一谈。
pub const TRUNCATE_BODY_BYTES: usize = TRUNCATE_DEFAULT_MAX_BYTES;

/// 双维度截断结果元数据
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncationResult {
    pub content: String,
    pub truncated: bool,
    /// 触发截断的维度（"lines" / "bytes" / None 未截断）
    pub truncated_by: Option<&'static str>,
    pub total_lines: usize,
    pub total_bytes: usize,
}

/// Pi 式工具输出截断（v2）：双维度 — 行数 + 字节
///
/// 逐行累加 bytes（含换行符），超过任一阈值即停止，保留已累加的完整行。
/// 不截断时原样返回；截断时尾部追加 `\n...[truncated N lines / M bytes]...` 提示。
///
/// 与旧的 `truncate_output_smart` 并存，便于渐进迁移。
pub fn truncate_output_smart_v2(
    content: &str,
    max_lines: usize,
    max_bytes: usize,
) -> TruncationResult {
    // 同上：脚本模式下放宽到「脚本可见额度」，单行改动覆盖全部调用点。
    let max_lines = script_max_lines(max_lines);
    let max_bytes = script_max_bytes(max_bytes);
    let total_lines = content.lines().count();
    let total_bytes = content.len();

    // 同时满足两个阈值：直接返回不截断
    if total_lines <= max_lines && total_bytes <= max_bytes {
        return TruncationResult {
            content: content.to_string(),
            truncated: false,
            truncated_by: None,
            total_lines,
            total_bytes,
        };
    }

    // 逐行累加，保留完整行
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut kept_bytes: usize = 0;
    let mut line_count: usize = 0;
    // utf-8 安全的按行迭代（保留原始行的换行符处理）
    let mut it = content.lines().peekable();
    while let Some(line) = it.next() {
        // 估计这一行会占用的字节（行内容 + 可能的换行符 — 最后一行无换行）
        let is_last = it.peek().is_none();
        let line_bytes = line.len() + if is_last { 0 } else { 1 }; // 近似：\n 占 1 字节
        let would_exceed_lines = line_count + 1 > max_lines;
        let would_exceed_bytes = kept_bytes + line_bytes > max_bytes;
        if would_exceed_lines || would_exceed_bytes {
            break;
        }
        kept_lines.push(line);
        kept_bytes += line_bytes;
        line_count += 1;
    }

    let truncated_by = if kept_lines.is_empty() {
        // 第一行就超出：按字节维度（否则按触发阈值判断）
        if total_lines > max_lines {
            "lines"
        } else {
            "bytes"
        }
    } else if total_lines > max_lines && kept_lines.len() >= max_lines {
        "lines"
    } else {
        "bytes"
    };

    // 重建内容 — 保持原始行分隔符感知：用 '\n' 拼接（工具输出通常是 LF）
    let kept_content = kept_lines.join("\n");
    let truncated_lines = total_lines.saturating_sub(kept_lines.len());
    let truncated_bytes = total_bytes.saturating_sub(kept_content.len());
    let content = format!(
        "{}\n...[truncated {} lines / {} bytes, full output available via read_tool_result]...",
        kept_content, truncated_lines, truncated_bytes
    );

    TruncationResult {
        content,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
    }
}

/// 简化版 Reducer（SoL-Pi 风格）：从 bash 输出中提取真正重要的行
///
/// 保留：含 error/warning/fail/fatal/panic/exception/traceback 关键词的行
/// 保留：前后各 2 行上下文
/// 丢弃：纯进度行（进度条、百分比、... done 等）
///
/// 如果提取结果 ≥ 原文 50%，直接返回原文（说明大部分行都重要）
pub fn extract_diagnostic_lines(output: &str, max_chars: usize) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let important_keywords: &[&str] = &[
        "error",
        "warning",
        "warn",
        "fail",
        "failed",
        "failure",
        "fatal",
        "panic",
        "exception",
        "traceback",
        "e[", // Rust tracing 格式
        "w[", // Rust tracing 格式
        "thread",
        "finished",
        "compiling",
    ];

    // 标记每行是否重要
    let mut is_important = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();
        for kw in important_keywords {
            if lower.contains(kw) {
                is_important[i] = true;
                // 前后各扩 2 行
                let start = i.saturating_sub(2);
                let end = (i + 3).min(lines.len());
                for flag in &mut is_important[start..end] {
                    *flag = true;
                }
                break;
            }
        }
    }

    let important_lines: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| is_important[*i])
        .map(|(_, l)| *l)
        .collect();

    let total_chars = output.len();
    let important_chars: usize = important_lines.iter().map(|l| l.len() + 1).sum();

    // 如果提取结果 ≥ 50% 或 max_chars 限制没超，返回原文
    if important_chars * 2 >= total_chars || important_chars <= max_chars {
        return output.to_string();
    }

    // 否则只返回重要行（加标记说明被截断）
    let result = important_lines.join("\n");
    format!(
        "{}\n\n[诊断行提取: 原文 {} 行，保留 {} 行，其余为普通进度行]",
        result,
        lines.len(),
        important_lines.len()
    )
}

/// 智能截断：错误行优先保留 + 头尾截断回退
///
/// E1: 对标 Cline v4.0 的工具结果相关性截断。改进原有 60/40 头尾固定截断：
/// 1. 识别"关键行"（含 error/failed/panic/exception/traceback/warning 等关键词）
/// 2. 关键行 + 上下文窗口（前后各 3 行）优先保留
/// 3. 剩余预算分配给头部和尾部
/// 4. 若关键行总大小已超 max_chars，回退到 60/40 头尾截断
///
/// 这样命令输出中的错误信息和堆栈跟踪不会被截断丢失，
/// 而搜索结果（无关键行）仍走原头尾截断逻辑。
///
/// UTF-8 边界安全；头尾截断点均吸附行边界（v1.0.420，对标 Pi truncate.ts
/// "Never returns partial lines"），首行超预算时返回空串而非半行
/// （`test_truncate_output_smart_never_returns_partial_lines` 守护）。
///
/// 与 `truncate_output_smart_v2` 的分工：
/// - 本函数：**错误行优先 + 头尾保留**。命令 stdout/stderr、后台结果和 MCP
///   撤销结果都要交给模型；尾部常含退出摘要或最终错误，不能机械改成 head-only。
///   当前仍有 10 个生产调用点：run_command×4、后台命令×4、MCP 撤销×1、
///   web_fetch 错误页预览×1。它们是活跃模型输出路径，不是废弃或非模型内容。
/// - v2：**行数+字节双限、从头保留完整行**。列表/搜索/会话上下文适用。
///   web_fetch 正文使用专用字符上限截断器，严格满足其 `max_length` 参数契约。
///
/// 两者都保证不返回半行；新旧 API 的差异是保留策略，不代表旧入口无用。
pub fn truncate_output_smart(content: &str, max_bytes: usize) -> String {
    // 双额度：脚本模式下把额度提升到 SCRIPT_VISIBLE_MAX_BYTES。
    // 放在这里而非 28 个调用点，是因为本函数是「工具输出裁剪」的唯一收口；
    // 在这一个地方放宽，等价于让所有经由此处的工具都对脚本开放更多数据。
    let max_bytes = script_max_bytes(max_bytes);
    if content.len() <= max_bytes {
        return content.to_string();
    }

    // 尝试错误行优先截断
    if let Some(result) = truncate_with_error_priority(content, max_bytes) {
        return result;
    }

    // 回退：保留 60% 头部 + 40% 尾部
    let head_size = (max_bytes as f64 * 0.6) as usize;
    let tail_size = max_bytes.saturating_sub(head_size);

    // v1.0.420：头尾都吸附到**行边界**。此前头用 `safe_truncate`、尾用裸字符
    // 边界对齐，两者都会切出半行；半行 JSON / 半行代码会诱导模型产出语法错误。
    let head = head_at_line_boundary(content, head_size);

    // 尾部：从末尾向前取 tail_size 字节，再吸附到行首
    let tail_start = content.len().saturating_sub(tail_size);
    let tail = tail_from_line_boundary(content, tail_start);

    format!(
        "{}\n...[truncated {} bytes, full output available via read_tool_result]...\n{}",
        head,
        content.len().saturating_sub(max_bytes),
        tail
    )
}

/// 关键行关键词（大小写不敏感匹配）
///
/// 单一判定来源：`truncate_with_error_priority`（截断时优先保留）与
/// `OutputSpool`（输出滚出内存窗口时把命中行留下）共用它。此前关键词只活在
/// 截断函数内部，落盘窗口无法复用，长输出滚掉的中间行就再也享受不到「错误行优先」。
pub(super) const ERROR_KEYWORDS: &[&str] = &[
    "error",
    "failed",
    "failure",
    "panic",
    "exception",
    "traceback",
    "warning",
    "fatal",
    "undefined",
    "cannot find",
    "not found",
    "denied",
    "refused",
    "timeout",
    "overflow",
    "segfault",
];

/// 单行是否为「关键行」（含错误/警告/堆栈跟踪线索）。
///
/// 关键词全是 ASCII 小写，用逐字节大小写不敏感子串匹配即可，不必
/// `line.to_lowercase()` 每行分配一个新 String：大构建日志（十万行量级）
/// 里这个分配会把裁剪变成 O(行数) 次堆分配。UTF-8 多字节字符的字节值
/// 都 ≥ 0x80，`to_ascii_lowercase()` 不会改动它们，所以按字节扫描与
/// `lowercase().contains(kw)` 在这些关键词上等价。
pub(super) fn line_is_error_bearing(line: &str) -> bool {
    ERROR_KEYWORDS
        .iter()
        .any(|kw| contains_ascii_case_insensitive(line.as_bytes(), kw.as_bytes()))
}

/// ASCII 大小写不敏感的子串匹配（不分配）。
fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// 错误行优先截断
///
/// 识别关键行（错误/警告/堆栈跟踪），保留关键行 + 上下文窗口。
/// 返回 None 表示关键行总大小超预算，应回退到头尾截断。
pub(super) fn truncate_with_error_priority(content: &str, max_chars: usize) -> Option<String> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return None;
    }

    // 找到所有关键行的索引
    let key_line_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line_is_error_bearing(line))
        .map(|(i, _)| i)
        .collect();

    // 无关键行则回退
    if key_line_indices.is_empty() {
        return None;
    }

    // 计算关键行 + 上下文窗口（前后各 3 行）的行范围
    const CONTEXT_LINES: usize = 3;
    let mut selected_ranges: Vec<(usize, usize)> = Vec::new();
    for &idx in &key_line_indices {
        let start = idx.saturating_sub(CONTEXT_LINES);
        let end = (idx + CONTEXT_LINES + 1).min(lines.len());
        // 合并相邻/重叠范围
        if let Some(last) = selected_ranges.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        selected_ranges.push((start, end));
    }

    // 为截断标记预留预算，避免最终输出超过 max_chars
    const MARKER_BUDGET: usize = 96;
    let effective_max = max_chars.saturating_sub(MARKER_BUDGET);

    // 计算选中内容的总字节大小
    let mut selected_content = String::new();
    for &(start, end) in &selected_ranges {
        for line in &lines[start..end] {
            selected_content.push_str(line);
            selected_content.push('\n');
        }
    }

    // 如果关键行内容已超预算，回退到头尾截断
    if selected_content.len() > effective_max {
        return None;
    }

    // 剩余预算用于头部和尾部
    let remaining_budget = effective_max.saturating_sub(selected_content.len());
    let head_budget = (remaining_budget as f64 * 0.5) as usize;
    let tail_budget = remaining_budget.saturating_sub(head_budget);

    let mut result = String::with_capacity(max_chars);
    let mut truncated_chars = 0usize;
    let mut last_end = 0usize;

    // 添加头部（第一个选中范围之前的行）
    if head_budget > 0 && selected_ranges[0].0 > 0 {
        let head_end = selected_ranges[0].0.min(lines.len());
        let mut head_size = 0usize;
        for line in &lines[..head_end] {
            head_size += line.len() + 1;
            if head_size > head_budget {
                head_size -= line.len() + 1;
                break;
            }
        }
        if head_size > 0 {
            let mut written = 0usize;
            let mut written_lines = 0usize;
            for line in &lines[..head_end] {
                if written + line.len() + 1 > head_size {
                    break;
                }
                result.push_str(line);
                result.push('\n');
                written += line.len() + 1;
                written_lines += 1;
            }
            // 只统计未写出的行数，不能把保留的头部计成“已截断”
            truncated_chars += lines[written_lines..head_end]
                .iter()
                .map(|l| l.len() + 1)
                .sum::<usize>();
        }
    }

    // 添加选中的关键行范围
    for &(start, end) in &selected_ranges {
        if start > last_end && last_end > 0 {
            let skipped = lines[last_end..start]
                .iter()
                .map(|l| l.len() + 1)
                .sum::<usize>();
            result.push_str(&format!(
                "\n...[truncated {} lines / {} chars, full output available via read_tool_result]...\n",
                start - last_end,
                skipped
            ));
            truncated_chars += skipped;
        }
        for line in &lines[start..end] {
            result.push_str(line);
            result.push('\n');
        }
        last_end = end;
    }

    // 添加尾部（最后一个选中范围之后的行）
    if tail_budget > 0 && last_end < lines.len() {
        let tail_start = last_end;
        let tail_lines = &lines[tail_start..];
        let mut tail_size = 0usize;
        for line in tail_lines {
            tail_size += line.len() + 1;
            if tail_size > tail_budget {
                tail_size -= line.len() + 1;
                break;
            }
        }
        if tail_size > 0 {
            let mut remaining = tail_size;
            for line in tail_lines {
                if remaining < line.len() + 1 {
                    break;
                }
                result.push_str(line);
                result.push('\n');
                remaining -= line.len() + 1;
            }
            let total_tail_bytes: usize = tail_lines.iter().map(|l| l.len() + 1).sum();
            truncated_chars += total_tail_bytes - tail_size;
        } else {
            truncated_chars += tail_lines.iter().map(|l| l.len() + 1).sum::<usize>();
        }
    }

    if truncated_chars > 0 {
        result = format!(
            "{}\n...[total truncated {} chars]...",
            result.trim_end(),
            truncated_chars
        );
    }

    Some(result)
}

/// 截断字符串预览，安全处理多字节字符
///
/// 用于变更摘要中预览原始/替换内容，避免过长输出。
pub(super) fn truncate_str_preview(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

// =============================================================================
// 常见忽略目录（.gitignore 感知）
// =============================================================================

/// 常见的应忽略的目录
///
/// 搜索工具遍历目录时跳过这些目录，避免搜索
/// node_modules、target 等大型依赖目录。
pub(super) const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".vscode",
    ".idea",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    ".cache",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".terraform",
    "venv",
    ".venv",
    "env",
    ".env",
    "coverage",
    ".coverage",
];

/// 判断目录名是否应被跳过
pub(super) fn should_skip_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

/// 判断文件路径是否位于忽略目录中
///
/// 检查路径的各个组件，如果任一组件在忽略列表中则返回 true。
pub(super) fn should_skip_path(path: &Path) -> bool {
    path.components().any(|comp| {
        if let std::path::Component::Normal(os_str) = comp {
            os_str.to_str().map(should_skip_dir).unwrap_or(false)
        } else {
            false
        }
    })
}

// =============================================================================
// ripgrep 检测与集成（v1.0.409：主用内置 ripgrep 15.2.0，--json 结构化输出）
// =============================================================================

/// 目录级忽略名单的**唯一来源**（v1.0.410 起 rg 内容搜索 / 文件枚举 /
/// 递归列目录 / 路径纠错共用，消除历史上 6 套互不一致的过滤规则）。
///
/// - rg 路径：由本名单生成单条 brace `--glob !**/{...}/**`，rg 原生
///   .gitignore / .ignore / .rgignore 语义在此之外仍生效；
/// - 非 rg 路径（递归列目录等）：按路径组件名精确匹配剪枝。
pub(super) const IGNORED_DIR_NAMES: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    "node_modules",
    "vendor",
    "target",
    "build",
    "dist",
    "out",
    "bin",
    "obj",
    ".venv",
    "venv",
    "__pycache__",
    "dist-newstyle",
    ".cargo",
    ".next",
    ".nuxt",
    ".vscode",
    ".idea",
    ".cache",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".terraform",
    "coverage",
    // SinoCode 自身产物目录（tool-results / cmd-output / background / search-output）：
    // `--hidden` 枚举文件名时不应把落盘日志当用户文件列出。
    ".sinocode",
];

/// 由 [IGNORED_DIR_NAMES] 生成的 rg brace glob（进程内缓存）。
pub(super) fn rg_ignore_globs() -> &'static [String] {
    use std::sync::OnceLock;
    static GLOBS: OnceLock<Vec<String>> = OnceLock::new();
    GLOBS.get_or_init(|| vec![format!("!**/{{{}}}/**", IGNORED_DIR_NAMES.join(","))])
}

/// 路径组件名是否命中统一忽略名单（供非 rg 的递归遍历剪枝）。
pub(super) fn is_ignored_dir_name(name: &str) -> bool {
    IGNORED_DIR_NAMES.contains(&name)
}

/// 用内置/系统 ripgrep 枚举文件名（`rg --files`），返回每行一个路径的文本。
///
/// - `pattern`：glob（如 `**/*.rs`、`*.toml`），裸 basename（`*.rs`）按
///   gitignore 语义匹配任意层级（比旧 glob crate 的"仅根级"更符合直觉）；
/// - `--hidden`：保留 .github/.env 等点文件（依赖垃圾目录由 [RG_IGNORE_GLOBS] 排除），
///   .gitignore 忽略规则仍生效；
/// - 调用方负责 canonicalize 越界校验与输出截断。
///
/// 返回 `Ok((stdout, stderr, exit_code))`；exit 1 = 无匹配（正常）。
pub(super) async fn ripgrep_list_files(
    pattern: &str,
    search_dir: &Path,
) -> ToolResult<(String, String, i32)> {
    let rg_program: std::ffi::OsString = resolve_bundled_ripgrep()
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("rg"));
    let mut cmd = command_no_window(&rg_program);
    cmd.arg("--files").arg("--color=never").arg("--hidden");
    for g in rg_ignore_globs() {
        cmd.arg("--glob").arg(g);
    }
    // 用户 glob 放在忽略名单之后：rg 后出现的 --glob 不能"复活"已被前面
    // 排除的目录（ignore 优先级按首次匹配），保证黑名单不可被绕过。
    //
    // 注意：search_dir 是绝对路径时 rg 按绝对路径输出、--glob 也按完整
    // 路径匹配，用户写的相对前缀 glob（`src/**/*.tsx`）会整体落空。
    // 统一前置 `**/`（匹配零或多个路径段）把锚点放宽到任意层级，
    // 裸 basename（`*.rs`）和自带 `**/` 前缀的写法保持原样。
    let trimmed = pattern.trim_start_matches("./");
    let user_glob = if trimmed.starts_with("**/") {
        trimmed.to_string()
    } else {
        format!("**/{}", trimmed)
    };
    cmd.arg("--glob").arg(&user_glob);
    cmd.arg(search_dir);

    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| {
            ToolError::TimeoutError(format!(
                "search_files timed out (60s) listing files for '{}'",
                pattern
            ))
        })?
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "search_files".to_string(),
            message: format!("ripgrep --files execution failed: {}", e),
        })?;
    let exit_code = output.status.code().unwrap_or(-1);
    Ok((
        crate::decode_output(&output.stdout),
        crate::decode_output(&output.stderr),
        exit_code,
    ))
}

/// 解析 ripgrep 可执行文件路径：
///
/// 优先级：
/// 1. 环境变量 `SINOCODE_RG_PATH` 显式覆盖；
/// 2. 可执行文件同级 `bin/rg[.exe]`（CLI zip 布局：sinocode.exe + bin/rg.exe）；
/// 3. 可执行文件向上 4 级祖先目录内的 `resources/bin/rg[.exe]`
///    （Tauri 安装布局：安装目录/resources/bin/rg.exe；开发布局：仓库/resources/bin）；
/// 4. PATH 中的系统 `rg`（has_ripgrep 另行探测版本可用性）。
///
/// 结果缓存；找不到内置二进制时返回 None，调用方退回 PATH 查找。
pub(super) fn resolve_bundled_ripgrep() -> Option<PathBuf> {
    use std::sync::OnceLock;
    static RESOLVED: OnceLock<Option<PathBuf>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let exe_name = if cfg!(windows) { "rg.exe" } else { "rg" };

            // 1. 环境变量覆盖
            if let Ok(p) = std::env::var("SINOCODE_RG_PATH") {
                let pb = PathBuf::from(p);
                if pb.is_file() {
                    return Some(pb);
                }
            }

            let exe = std::env::current_exe().ok()?;
            let exe_dir = exe.parent()?;

            // 2. 同级 bin/（CLI zip：sinocode.exe 与 bin/ 并列）
            let sibling = exe_dir.join("bin").join(exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }

            // 3. 向上查找 resources/bin/（Tauri 安装目录 & 开发态仓库根）。
            //    开发态的深度随构建布局浮动：平铺 target/debug/deps 是 3 层父跳到
            //    仓库根，而 .cargo/config.toml 锁定 GNU 目标后多一层三元组目录
            //    （deps→debug→x86_64-pc-windows-gnu→target→仓库根 = 4 层父跳），
            //    旧边界 0..4 恰好查不到根（v1.0.536 实测内置 rg 解析失败）。给到
            //    6 层余量，两种布局都覆盖；到根即止，不会越出仓库向上扫盘。
            let mut ancestor: Option<&Path> = Some(exe_dir);
            for _ in 0..6 {
                let dir = ancestor?;
                let candidate = dir.join("resources").join("bin").join(exe_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                ancestor = dir.parent();
            }
            None
        })
        .clone()
}

/// 解析随包 `sinocode.exe` 的绝对路径（给「旧版 CLI 缺少 schedule 子命令」的
/// 补救提示用）。
///
/// 与 [`resolve_bundled_ripgrep`] 同一套布局约定，只是文件名不同：
/// 1. 环境变量 `SINOCODE_CLI_PATH` 显式覆盖；
/// 2. 可执行文件同级 `sinocode[.exe]`（CLI 自身）；
/// 3. 向上 6 层祖先目录内的 `resources/bin/sinocode[.exe]`
///    （Tauri 安装布局；GUI 侧 `install_bundled_cli_on_path` 也按此落点查找）。
///
/// 结果缓存；找不到时返回 None，调用方只能提示用户升级。
pub(crate) fn bundled_cli_path() -> Option<PathBuf> {
    use std::sync::OnceLock;
    static RESOLVED: OnceLock<Option<PathBuf>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let exe_name = if cfg!(windows) {
                "sinocode.exe"
            } else {
                "sinocode"
            };

            if let Ok(p) = std::env::var("SINOCODE_CLI_PATH") {
                let pb = PathBuf::from(p);
                if pb.is_file() {
                    return Some(pb);
                }
            }

            let exe = std::env::current_exe().ok()?;
            let exe_dir = exe.parent()?;
            // 2. 自己就是 CLI：同级同名文件（相当于「就是当前这个进程」）
            let own = exe_dir.join(exe_name);
            if own.is_file() {
                return Some(own);
            }

            // 3. 向上查找 resources/bin/
            let mut ancestor: Option<&Path> = Some(exe_dir);
            for _ in 0..6 {
                let dir = ancestor?;
                let candidate = dir.join("resources").join("bin").join(exe_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                ancestor = dir.parent();
            }
            None
        })
        .clone()
}

/// 检查 ripgrep 是否可用（内置 15.2.0 优先，PATH 中的系统 rg 兜底）
///
/// 优先使用内置/系统安装的 rg 进行搜索，性能远超逐文件读取匹配。
pub(super) fn has_ripgrep() -> bool {
    use std::sync::OnceLock;
    static RIPGREP_AVAILABLE: OnceLock<bool> = OnceLock::new();
    *RIPGREP_AVAILABLE.get_or_init(|| {
        let probe = |program: &Path| -> bool {
            let mut cmd = std::process::Command::new(program);
            cmd.arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // R12-F10: 补齐 CREATE_NO_WINDOW，避免首次探测时闪窗
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            cmd.status().map(|s| s.success()).unwrap_or(false)
        };
        // 内置二进制存在即认为可用（发布包随附 15.2.0）
        if let Some(bundled) = resolve_bundled_ripgrep() {
            if probe(&bundled) {
                return true;
            }
        }
        probe(Path::new("rg"))
    })
}

/// Levenshtein 编辑距离
///
/// 用于工具名 "did you mean" 纠错建议。仅在此场景使用，O(n*m) 双行实现足够。
pub(super) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr: Vec<usize> = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// 为未找到的工具名生成 "did you mean" 纠错建议（suggest 逻辑）
///
/// 从候选工具名中找出与 `requested` 编辑距离最近的若干个，阈值按名称长度缩放。
/// 返回最多 3 个建议（按距离升序）。
///
/// v1.0.415：改为 `pub`，供 `sinocode-core` 的 InvalidTool 前置拦截路径复用。
/// 此前本函数只挂在执行器内部的 registry 未命中分支（`execute` 的两处
/// `ok_or_else`），而 Agent 循环的 InvalidTool 兜底会在更早的位置拦截未注册
/// 工具并直接回全量清单，导致模型拿不到定向纠错建议、只能盲目重试臆造名。
pub fn suggest_tool_names(requested: &str, candidates: &[String]) -> Vec<String> {
    // R2.4-FIX：显式别名映射——模型常"想当然"臆造其他 AI 编程助手的工具名，
    // 其与真实工具名的编辑距离可能超过模糊匹配阈值（如 create_file→write_file），
    // 导致无建议、模型只能盲目重试。这里给出确定性的别名→真实工具映射，
    // 命中时优先返回真实工具名，从根本上切断"调用不存在的工具"的循环。
    // v1.0.388：目标工具名必须是当前注册表中真实存在的工具
    // （create_directory/copy_file/grep_search/search_content 均已删除）。
    // v1.0.405：delete_file/move_file 不再注册，删除/移动旧名与习惯名统一指向
    // run_command（与 copy_file 同口径）。
    const ALIASES: &[(&str, &str)] = &[
        // v1.0.655：write_file 收编进 edit_file，全部旧别名改指 edit_file。
        ("create_file", "edit_file"),
        ("create", "edit_file"),
        ("new_file", "edit_file"),
        ("make_file", "edit_file"),
        ("write_file", "edit_file"),
        ("create_folder", "run_command"),
        ("create_dir", "run_command"),
        ("new_folder", "run_command"),
        ("mkdir", "run_command"),
        ("remove_file", "run_command"),
        ("rm", "run_command"),
        ("delete", "run_command"),
        ("delete_file", "run_command"),
        ("modify", "edit_file"),
        ("modify_file", "edit_file"),
        ("find", "search_files"),
        ("search", "search_files"),
        ("grep_search", "search_files"),
        ("search_content", "search_files"),
        ("list", "list_directory"),
        ("list_files", "list_directory"),
        ("rename", "run_command"),
        ("move", "run_command"),
        ("move_file", "run_command"),
        ("copy", "run_command"),
        ("copy_file", "run_command"),
        ("read", "read_file"),
        ("open", "read_file"),
        ("update_file", "edit_file"),
        ("apply_patch", "edit_file"),
        ("git_diff", "run_command"),
        ("git_status", "run_command"),
        // v1.0.388：子代理旧名由 AgentLoop 元工具层处理；执行器边界直接给出
        // 现存工具名，避免模型拿到无建议的"工具不存在"后盲目重试。
        ("task", "run_subagents_parallel"),
        // 截断结果恢复读取（Reasonix 习惯名 → 规范名）
        ("session_tool_result", "read_tool_result"),
        // web_fetch v1.0.405 已恢复为独立注册工具，不再降级到 web_search
    ];
    let needle_lower = requested.to_ascii_lowercase();
    for (alias, real) in ALIASES {
        if (needle_lower == *alias || needle_lower == *real) && candidates.iter().any(|c| c == real)
        {
            return vec![real.to_string()];
        }
    }

    let needle = requested.to_ascii_lowercase();
    let mut scored: Vec<(usize, &str)> = Vec::new();
    for candidate in candidates {
        let hay = candidate.to_ascii_lowercase();
        let score = if hay == needle {
            0
        } else if hay.contains(&needle) || needle.contains(&hay) {
            // 子串匹配优先
            1
        } else {
            let dist = levenshtein(&needle, &hay);
            // 仅接受近似拼写错误，阈值按较长名称缩放
            let threshold = (hay.len().max(needle.len()) / 3).max(2);
            if dist <= threshold {
                3 + dist
            } else {
                continue;
            }
        };
        scored.push((score, candidate.as_str()));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(3)
        .map(|(_, name)| name.to_string())
        .collect()
}

/// 构建 "did you mean" 提示后缀，无建议时返回空字符串
///
/// v1.0.415：改为 `pub`，供 `sinocode-core` 的 InvalidTool 前置拦截路径复用。
/// 语义与执行器内部两处 `ok_or_else` 保持一致，保证同一次误用在两条路径上
/// 给模型的纠错建议完全相同（不因拦截层不同而给出不一致的引导）。
pub fn format_tool_suggestion(requested: &str, candidates: &[String]) -> String {
    let suggestions = suggest_tool_names(requested, candidates);
    if suggestions.is_empty() {
        String::new()
    } else {
        format!("（你是否想调用: {}？）", suggestions.join(", "))
    }
}

// =============================================================================
// 内置工具执行函数
// =============================================================================

/// Section-aware 预算读取（budgeted-read.ts）
///
/// 对于 Markdown 文件，按章节（## header）逐步填充 token 预算：
/// 1. 先提取所有 section header 形成结构骨架
/// 2. 如果骨架本身已超预算，只返回骨架
/// 3. 否则从第一个 section 开始逐个填充，直到预算耗尽
/// 4. 追加 hint 告知 agent 使用 offset 读取剩余内容
pub(super) fn read_budgeted_section_aware(content: &str, budget_bytes: usize) -> String {
    // 解析 markdown sections（以 # 开头的行视为 header）
    let lines: Vec<&str> = content.lines().collect();
    let mut sections: Vec<(usize, &str)> = Vec::new(); // (start_line, header_text)
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with('#') {
            sections.push((i, line));
        }
    }

    // 构建结构骨架
    let skeleton: String = sections
        .iter()
        .map(|(_, header)| *header)
        .collect::<Vec<_>>()
        .join("\n");

    // 如果骨架本身已超预算的 60%，只返回骨架 + hint
    if skeleton.len() > budget_bytes * 6 / 10 {
        return format!(
            "{}\n\n[文件结构骨架（共 {} 个 section），文件过大仅显示 header。\
             使用 read_file 的 offset 参数按行读取具体章节内容]",
            skeleton,
            sections.len()
        );
    }

    // 从第一个 section 开始填充，直到预算耗尽
    let mut result = String::with_capacity(budget_bytes);
    result.push_str("# 文件结构\n");
    result.push_str(&skeleton);
    result.push_str("\n\n# 文件内容（按预算截断）\n");

    let header_positions: Vec<usize> = sections.iter().map(|(i, _)| *i).collect();
    for (idx, &(start, _)) in sections.iter().enumerate() {
        let end = if idx + 1 < sections.len() {
            header_positions[idx + 1]
        } else {
            lines.len()
        };

        for line in &lines[start..end] {
            if result.len() + line.len() + 1 > budget_bytes {
                // 预算耗尽，追加 hint
                result.push_str(&format!(
                    "\n\n[预算已用完，剩余 {} 个 section 未显示。\
                     使用 read_file 的 offset={} 参数读取后续内容]",
                    sections.len() - idx,
                    end
                ));
                return result;
            }
            result.push_str(line);
            result.push('\n');
        }
    }

    result
}

// =============================================================================
// 单元测试：零分配关键词匹配的等价性门禁
// =============================================================================
#[cfg(test)]
mod keyword_matcher_tests {
    use super::{contains_ascii_case_insensitive, line_is_error_bearing, ERROR_KEYWORDS};

    /// 旧实现：`line.to_lowercase()` 后逐个 `contains`。新实现必须与它逐例一致。
    fn old_line_is_error_bearing(line: &str) -> bool {
        let lower = line.to_lowercase();
        ERROR_KEYWORDS.iter().any(|kw| lower.contains(kw))
    }

    #[test]
    fn matcher_matches_lowercase_reference() {
        let cases = [
            "",
            "all good",
            "ERROR: cannot find module",
            "error",
            "Error",
            "ERROR",
            "FaTaL: segfault",
            "warning: deprecated",
            "undefined reference to `foo'",
            "refused connection",
            "timeout after 30s",
            "编译时出现 EXCEPTION 异常", // 关键词两侧有非 ASCII
            "数据 ERROR 数据",           // 多字节字节值 ≥ 0x80
            "érror",                     // 非 ASCII 首字母，不应误判
            "cannot find",
            "CANNOT FIND",
            "not found",
            "overflow",
            "panic! at src/main.rs",
            "traceback (most recent call last)",
            "e", // 短于任何关键词
            "errors errors errors",
            "denied: permission Denied",
        ];
        for case in cases {
            assert_eq!(
                line_is_error_bearing(case),
                old_line_is_error_bearing(case),
                "大小写不敏感匹配结果漂移: {case:?}"
            );
        }
    }

    #[test]
    fn error_priority_respects_max_bytes() {
        // 9 行错误行（每行约 30 字节）+ 50 行普通行
        let mut content = String::new();
        for i in 0..9 {
            content.push_str(&format!(
                "ERROR: important failure line {i:02} padding padding\n"
            ));
        }
        for i in 0..50 {
            content.push_str(&format!(
                "normal noise line {i:02} padding padding padding\n"
            ));
        }
        let max_chars = 1200;
        let out = super::truncate_with_error_priority(&content, max_chars)
            .expect("应产生错误优先截断结果");
        assert!(
            out.len() <= max_chars,
            "输出 {} 字节超过上限 {} 字节",
            out.len(),
            max_chars
        );
        assert!(out.contains("ERROR: important failure line 00"));
        assert!(out.contains("total truncated"), "应保留截断统计标记: {out}");
    }

    #[test]
    fn matcher_edge_cases() {
        assert!(contains_ascii_case_insensitive(b"", b""));
        assert!(!contains_ascii_case_insensitive(b"a", b"ab"));
        assert!(contains_ascii_case_insensitive(b"AbCdEf", b"cd"));
        assert!(contains_ascii_case_insensitive(b"abc", b"abc"));
        assert!(!contains_ascii_case_insensitive(b"abc", b"abd"));
        // ASCII 之外不动：é (0xC3 0xA9) 不应被 to_ascii_lowercase 改写
        let e_acute = "é".as_bytes();
        assert_eq!(e_acute[0].to_ascii_lowercase(), 0xC3);
    }
}
