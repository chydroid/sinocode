// =============================================================================
// SinoCode Tools - 工具执行器：read_file 及读取辅助
// =============================================================================

use super::*;

/// 执行 read_file：读取文件内容
///
/// 参数: file_path (必须), offset (可选), limit (可选)
pub(super) async fn execute_read_file(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = get_path_arg(args, "read_file")?;

    // URI 虚拟文件系统拦截：skill://、pr://、issue://、agent://、rule://
    if let Some(uri_result) = crate::uri_resolver::try_resolve_uri(file_path, context).await {
        return uri_result;
    }

    // 读取不受项目根围栏（DSH fs-sandbox：沙箱只约束写入；2026-12-19）
    let full_path = resolve_read_path(file_path, context)?;

    // ── 参数解析前置（offset/limit/start_line/end_line）：供大文件预检与行切片使用 ──
    // 支持 offset/limit 按行读取（0-based）；同时兼容 start_line/end_line（1-based），
    // 两种行范围风格，二者不可混用。
    // R-v1.0.307 对齐 read_file_lines：start_line 兼容 start 别名、end_line 兼容 end 别名、
    // limit 兼容 line_count 别名，避免模型换个参数名就报"缺少必需参数"。
    let offset_arg = get_optional_u64_arg(args, "offset");
    let limit_arg =
        get_optional_u64_arg(args, "limit").or_else(|| get_optional_u64_arg(args, "line_count"));
    let start_line_arg =
        get_line_range_arg(args, "start_line").or_else(|| get_line_range_arg(args, "start"));
    let end_line_arg =
        get_line_range_arg(args, "end_line").or_else(|| get_line_range_arg(args, "end"));

    // R47-健壮性根因修复：模型偶尔把 1-based（start_line/end_line）与 0-based（offset/limit）
    // 两种行范围风格同时传入。此前直接抛 InvalidArguments 硬报错，会打断本可推进的任务、
    // 诱发模型来回重试。改为"优先调和而非拒绝"——只要语义确定就给合理结果，优先级：
    //   ① 给了 end_line → 按 start_line..end_line（1-based，end 含）精确范围；
    //   ② 否则给了 offset → 按 offset..offset+limit（0-based，read_file 原生风格）；
    //   ③ 否则给了 start_line → 按 start_line..start_line+limit（1-based）；
    //   ④ 均未给 → 整读。
    // 任何"混用"组合都能得到一个合法范围，不再因两风格并存而失败。
    // R-v1.0.307（与 read_file_lines 对齐）：只给 end_line 而漏传 start_line 时，
    //   默认 start_line=1（从头读到 end_line），而不是硬报错——模型常漏传，
    //   报错只会诱发来回重试。
    let (offset, limit) = if let Some(with_end) = end_line_arg {
        let sl = match start_line_arg {
            Some(v) if v >= 1 => v,
            // 只给了 end_line：默认从第 1 行读到 end_line
            _ => 1,
        };
        if with_end == 0 {
            return Err(ToolError::InvalidArguments {
                tool: "read_file".to_string(),
                message: "end_line 必须 ≥ 1（1-based）".to_string(),
            });
        }
        if with_end < sl {
            return Err(ToolError::InvalidArguments {
                tool: "read_file".to_string(),
                message: format!("end_line ({}) 不能小于 start_line ({})", with_end, sl),
            });
        }
        let start = sl - 1;
        let lim = with_end - sl + 1;
        (start, Some(lim))
    } else if let Some(ofs) = offset_arg {
        let start = ofs as usize;
        let lim = limit_arg.map(|l| l as usize);
        (start, lim)
    } else if let Some(sl) = start_line_arg {
        if sl == 0 {
            return Err(ToolError::InvalidArguments {
                tool: "read_file".to_string(),
                message: "start_line 必须 ≥ 1（1-based）".to_string(),
            });
        }
        let start = sl - 1;
        let lim = limit_arg.map(|l| l as usize);
        (start, lim)
    } else {
        // v1.0.428 修复：**只给 limit** 时此前落到这里并返回 `(0, None)`，
        // 把 limit 整个丢掉了 —— 模型说「读 200 行」，实际拿到的是整个文件。
        //
        // 这个分支原先判断为「均未给 → 整读」，但 `limit` 本身就是一个范围
        // 约束，不该被当作「未给」。它尤其伤 token：大文件上模型主动限行
        // 是最省钱的读法，却被静默忽略。
        //
        // 变异验证：把下一行改回 `(0, None)`，
        // `read_file_signals_more_even_when_limit_given` 必定变红。
        (0, limit_arg.map(|l| l as usize))
    };
    let with_hashes = get_optional_bool_arg(args, "with_hashes").unwrap_or(false);
    let has_range = offset > 0 || limit.is_some();

    // ── 图片直读：把图片作为多模态结果返回（不按文本解码）──
    //
    // 视觉模型能直接看图。若走文本路径，图片会在下面的二进制检测处被拒绝，
    // 模型只能改用 script 读字节再手工 base64，几乎不可用。图片分支必须放在
    // 「大小预检」**之前**：默认 max_file_read_size（256KB）的 8 倍预算会把
    // 常见截图/照片全部误判为「超预算文本」。
    if let Some(media_type) = image_media_type(&full_path) {
        // 文件不存在时不要直接走图片分支：文本分支的 NotFound 处理会给出相似文件
        // 建议与最近存在的祖先目录，这正是模型臆造路径（xxx.png）时最需要的纠错信息。
        if tokio::fs::metadata(&full_path).await.is_ok() {
            return read_image_file(&full_path, media_type).await;
        }
    }

    // ── 大小预检（防 OOM）+ 体积分流 ──
    // 文件不存在时跳过预检，由下方 read 的 NotFound 分支给出相似文件建议
    let mut file_len: Option<u64> = None;
    if let Ok(meta) = tokio::fs::metadata(&full_path).await {
        file_len = Some(meta.len());
        let hard_cap_bytes: u64 = 512 * 1024 * 1024;
        if meta.len() > hard_cap_bytes {
            return Err(ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!(
                    "文件 '{}' 大小约 {} MB，超过 {} MB 内存安全上限。请用 search_files 的 content 参数检索内容，\
                     或用 read_file 的 offset+limit 按行分片读取（先 list_directory 查看结构）。",
                    full_path.display(),
                    meta.len() / (1024 * 1024),
                    hard_cap_bytes / (1024 * 1024)
                ),
            });
        }
        if !has_range
            && context.max_file_read_size > 0
            && meta.len() > context.max_file_read_size as u64 * 8
        {
            // 注：此处的提示措辞在有了流式读取后已略微过时 —— 现在并非
            // 「内存装不下」，而是「一次读完没意义」。但拒绝仍然成立：
            // 80MB 的文本交给模型逐页翻是不现实的，应先搜索定位。
            return Err(ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!(
                    "文件 '{}' 大小约 {} MB，远超有效阅读预算 {} MB。请先用 search_files 的 content 参数检索关键词定位行，\
                     再用 read_file 的 offset/limit 参数按行范围分片读取。",
                    full_path.display(),
                    meta.len() / (1024 * 1024),
                    context.max_file_read_size / (1024 * 1024)
                ),
            });
        }
    }

    // ── 大文件：流式分页路径 ──
    //
    // 阈值以上不把整个文件读进内存。旧路径要做四件事：
    // `fs::read`(Vec<u8>) → `decode_output`(String) → `lines().collect()`(Vec<&str>)
    // → 格式化 `join`(String)。**实测峰值 3.66× 文件体积**（8MB 文件 → 29MB）。
    // 而模型一次只看 256KB —— 8MB 文件里 99.99% 的内容这一轮根本看不到。
    //
    // 【v1.0.429 修正】原先把「文件大小」当作「是否给精确值」的代理，结果
    // 阈值两侧出现能力断层：>8MB 精确 total_lines 与文件指纹**全丢**。
    // 而模型对文件规模的认知直接影响决策（以为只有 2001 行就会去读
    // 不存在的第 2002 行）。现在改为：
    //   - `total_lines`：流式数一遍换行即可拿到精确值，O(file) 时间 / O(1) 内存；
    //   - 文件指纹：流式下用「窗口内容 + 文件元信息」的口径记录，
    //     并让 `is_file_content_stale` 用同一口径比对，两侧语义一致。
    if let Some(len) = file_len {
        if len > READ_STREAM_THRESHOLD_BYTES {
            detect_binary_head(&full_path, len).await?;

            let (page_lines, page_bytes) = read_page_budget(limit, context.max_file_read_size);
            let page = read_file_page_streaming(&full_path, offset, page_lines, page_bytes).await?;

            // 【v1.0.429】元信息一律以**实际跳过的行数**为基准，不用传入的 offset。
            //
            // offset 可能超出文件末尾（脚本翻页算错 / 模型手动给大 offset）。
            // 旧代码用 `offset + lines.len()`，此时 lines 为空 →
            // `total_lines = offset`（谎报，且 `total_is_exact=true` 声称精确），
            // 伴随首尾倒置的 `read_range=200001-200000` 与 `status=COMPLETE`。
            let effective_offset = page.skipped;
            let first_line = effective_offset + 1;

            // 精确总行数：流式数换行（内存 O(1)）。
            // 只在「本次没读到文件末尾」时才需要 —— 读到末尾时页内计数已是精确值。
            let (total_lines, total_is_exact) = if page.has_more {
                let (n, exact) = count_lines_streaming(&full_path, None).await?;
                (n, exact)
            } else {
                // 已到 EOF：总行数 = 实际跳过的 + 窗口内的
                (effective_offset + page.lines.len(), true)
            };

            // 指纹：流式路径没有全文，改用「窗口内容 + 文件元信息」。
            // 登记的元信息让 `is_file_content_stale` 在口径不一致时仍能判断
            // 「文件是否被改写」，否则大文件的「读后改」检测会永远失配。
            record_streaming_fingerprint(context, &full_path, &page.lines);

            let refs: Vec<&str> = page.lines.iter().map(|s| s.as_str()).collect();
            return Ok(ToolExecutionResult::success(
                "read_file",
                finish_read_file(
                    &full_path,
                    &refs,
                    first_line,
                    page.has_more,
                    total_lines,
                    total_is_exact,
                    page.hit_byte_cap,
                    with_hashes,
                    // **绝不能**在「offset 越界导致空窗口」时报 (空文件)：
                    // 9MB 文件在 offset=200000 时窗口同样为空，但文件并不空。
                    // 误报会让模型以为文件是空的，进而覆盖写入 —— 损坏文件。
                    // 全量路径的等价保护是 `offset.min(all_lines.len())` 钳位。
                    !page.hit_eof_during_skip
                        && refs.iter().all(|l| l.trim().is_empty())
                        && !page.has_more,
                ),
            ));
        }
    }

    // 以下是 <= threshold 的全量路径（行为与 1.0.427 及之前保持一致）

    // v1.0.442：**先判目录**。
    //
    // 【实测事故】模型调用 `read_file` 传了 `E:/develop/novel_reader/lib` —— 那是个
    // **目录**。Windows 上 `fs::read` 读目录返回 `EACCES`（errno 13），被
    // `is_permission_denied_io` 判定为「权限不足」→ 抛 `PermissionDenied`
    // → 弹出权限对话框。用户点「加入白名单」授权后**依然失败**（读目录本来就不可能
    // 成功），于是反复弹窗 —— 实测一个会话里弹了 8 次，只有 1 个 read_file 真正完成。
    //
    // 【为什么必须前置判断】这不是权限问题，任何授权都无效；把它归类成权限问题
    // 会把用户引向错误的方向（去检查 ACL、去加白名单），且掩盖了真正的解法。
    if full_path.is_dir() {
        // 顺手给出目录内容提示，让模型一步就能拿到它想要的
        let entries = std::fs::read_dir(&full_path)
            .ok()
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let preview = if entries.is_empty() {
            "（该目录为空）".to_string()
        } else {
            let mut shown: Vec<String> = entries.iter().take(20).cloned().collect();
            if entries.len() > 20 {
                shown.push(format!("… 共 {} 项", entries.len()));
            }
            format!("目录内容: {}", shown.join(", "))
        };
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "{} 是一个**目录**，不是文件，无法按文本读取。\n{}\n\
                 请改用 list_directory 查看该目录下的条目，或用 search_files \
                 按 glob（如 lib/**/*.dart）定位具体文件后再读。",
                full_path.display(),
                preview
            ),
        });
    }

    // R4.3k: 二进制文件检测，避免 read_to_string 遇到非 UTF-8 直接失败
    let raw_bytes = match tokio::fs::read(&full_path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // 文件不存在时给出相似文件建议，帮助模型从
            // 路径拼写错误/臆造路径中恢复，提升工具调用成功率。
            // 增强：先同目录扫描，无结果时向上层目录递归搜索同名/相似文件，
            // 覆盖模型臆造整个目录（如 config/database.php 实际在 src/Core/Database.php）的场景。
            let suggestions = find_similar_files_deep(&full_path, &context.working_dir);
            // 无相似建议时，给出最近存在的祖先目录，让模型知道该 list 哪里
            let anchor = deepest_existing_ancestor(&full_path)
                .or_else(|| deepest_existing_ancestor(std::path::Path::new(&context.working_dir)))
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| context.working_dir.clone());
            let mut msg = if suggestions.is_empty() {
                format!(
                    "文件 '{}' 不存在，且未找到相似文件。请先用 list_directory 查看 '{}' \
                     的实际内容，或用 glob 搜索真实文件名，再读取真实存在的文件，不要臆造路径。",
                    full_path.display(),
                    anchor
                )
            } else {
                format!(
                    "文件 '{}' 不存在。你是否想找:\n{}\n\
                     若都不是，请先用 list_directory 查看 '{}' 的实际内容，\
                     或用 glob 搜索真实文件名。",
                    full_path.display(),
                    suggestions.join("\n"),
                    anchor
                )
            };
            msg.push_str(&path_correction_hint(&full_path));

            return Err(ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: msg,
            });
        }
        Err(e) => {
            // v1.0.437：权限不足转为 PermissionDenied，触发用户授权对话框
            return Err(file_io_error("read_file", "读取文件", file_path, &e));
        }
    };
    // 检查前 8KB 是否包含 null 字节（二进制文件的典型特征）
    let check_len = raw_bytes.len().min(8192);
    if raw_bytes[..check_len].contains(&0x00) {
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "文件 '{}' 是二进制文件（包含 null 字节），无法作为文本读取",
                full_path.display()
            ),
        });
    }
    // 多编码解码（UTF-8/GBK/Shift_JIS/Big5），见下方 BOM 口径说明。
    // 【H1 修复】保留完整解码内容 full_content：行切片与元信息基于完整内容计算，
    // 截断只作用于实际输出。旧实现先截断再切片，offset 续读永远只能拿到同一截
    // 前缀，第二次读取返回空并误报为"(空文件)"，模型可能据此覆盖写入损坏文件。
    // 【BOM 口径修复】改用 decode_with_encoding（多编码探测顺序与 decode_output
    // 一致，但剥离 UTF-8 BOM）：与 edit_file 的 read_file_for_edit 同口径。
    // 旧实现用 decode_output 保留 U+FEFF，模型复制首行做 old_str 必失配，
    // 且此处登记的指纹含 BOM、编辑侧内容无 BOM，is_file_content_stale 误报过期。
    let full_content = crate::decode_with_encoding(&raw_bytes).0;

    // 注：offset 越界（超出总行数）时走下方正常切片路径，切片为空后由
    // 空结果提示分支返回"(请求的行范围 ... 未产生输出，文件共 N 行)"，
    // 语义为"成功 + 明确空结果"（TC-8.7 锁定），模型一次即知已到文件末尾。

    // ── 计算实际输出内容 ──
    //
    // 统一采用「**一页窗口 + 后续标记**」模型：不管有没有给范围，
    // 先确定本页窗口，再判断窗口之后是否还有内容 —— 后者是续读信号的唯一来源。
    let all_lines: Vec<&str> = full_content.lines().collect();

    // 字节预算：显式给了 limit 时尊重模型的意图（沿用 max_file_read_size），
    // 未给 limit 时收紧到「一页」（脚本模式仍是同一套判据，只是页更大）。
    let (page_lines_cap, byte_budget) = read_page_budget(limit, context.max_file_read_size);

    let is_markdown = full_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
        .unwrap_or(false);

    // Markdown 的 section-aware 读取：按章节分配预算，保留文档骨架。
    // 仅在「未指定行范围」时生效 —— 给了范围说明模型知道要读哪几行，不应被改写。
    let md_content: Option<String> = if !has_range
        && limit.is_none()
        && byte_budget > 0
        && full_content.len() > byte_budget
        && is_markdown
    {
        Some(read_budgeted_section_aware(&full_content, byte_budget))
    } else {
        None
    };

    let (window, has_more, byte_truncated) = match &md_content {
        Some(c) => {
            let all: Vec<&str> = c.lines().collect();
            // 骨架视图刻意覆盖全文各处，线性续读没有意义，故不给 next_offset
            (all, false, true)
        }
        None => {
            let start = if has_range {
                offset.min(all_lines.len())
            } else {
                0
            };
            // 未给 limit 时按默认页取，而不是一路读到文件末尾 ——
            // 这正是「不要把文件整个搬进上下文」原则的直接体现。
            let page_lines = page_lines_cap;
            let mut end = start.saturating_add(page_lines).min(all_lines.len());
            let mut more = end < all_lines.len();
            let mut btr = false;

            // 行数与字节数**双限**（参考要点 2）：
            // 只限行数挡不住一行几 MB 的 JSONL；只限字节数则会把一行的中间切断。
            // 按行回退天然保护 UTF-8 多字节边界。
            if byte_budget > 0 {
                let mut acc = 0usize;
                let mut keep = 0usize;
                for (i, l) in all_lines[start..end].iter().enumerate() {
                    let cost = format_read_line(l).len() + 8; // +8：行号与制表符开销
                                                              // keep>0 才允许中断：保证至少输出一行，不会因单行超限返回空
                    if acc + cost > byte_budget && keep > 0 {
                        btr = true;
                        break;
                    }
                    acc += cost;
                    keep = i + 1;
                }
                if keep < (end - start) {
                    end = start + keep;
                    more = true;
                }
            }
            (all_lines[start..end].to_vec(), more, btr)
        }
    };

    let result_content = finish_read_file(
        &full_path,
        &window,
        if has_range {
            offset.min(all_lines.len()) + 1
        } else {
            1
        },
        has_more,
        all_lines.len(),
        true, // 全量路径下总行数总是精确的
        byte_truncated,
        with_hashes,
        full_content.trim().is_empty(),
    );

    // 读取成功：记录完整内容指纹，供 multi_edit 等写工具检测文件内容是否过期
    // （指纹基于解码后的完整内容，与 read_file_for_edit 返回的内容口径一致）
    record_file_fingerprint(context, &full_path, &full_content);

    Ok(ToolExecutionResult::success("read_file", result_content))
}

/// 单张图片读取的字节上限。
///
/// base64 后体积约放大 1.33 倍，且图片会随每轮请求回放 —— 过大既费钱又容易
/// 触发上下文溢出。3 MB 原始数据约 4 MB base64，仍低于 Anthropic 的
/// 单图 5 MB 限制。超限时给出明确建议，而不是静默拒绝。
const IMAGE_READ_MAX_BYTES: u64 = 3 * 1024 * 1024;

/// 扩展名 → 视觉模型可消费的 MIME 类型（无法识别的格式返回 None，按文本处理）
fn image_media_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 降采样的长边上限与总像素上限。
///
/// 视觉模型通常会把超大图切块处理，既费 token 也容易丢上下文细节；
/// 2048 长边 / 400 万像素覆盖常见截图与照片，同时把重编码体积压进 3 MB 以内。
const IMAGE_MAX_DIMENSION: u32 = 2048;
const IMAGE_MAX_PIXELS: u64 = 4_000_000;

/// 允许读入内存做降采样的原始文件上限。
///
/// 降采样必须先解码整图，64 MB 已覆盖 8K 级截图/照片（含无损 PNG）；
/// 更大的文件基本是误用或伪装格式，直接拒绝而不是把内存打满。
const IMAGE_DOWNSAMPLE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 把超限图片按长边/总像素降采样并重编码。
///
/// 返回 `(重编码字节, 输出 media_type, 尺寸说明)`。说明写进元信息，
/// 让模型知道看到的是缩小后的图、并给出 WxH 换算。
///
/// GIF 动图重编码会丢掉后续帧，因此不做自动降采样，仍按超限拒绝。
pub(super) fn downsample_image(
    raw: &[u8],
    media_type: &str,
) -> Result<(Vec<u8>, &'static str, String), String> {
    if media_type == "image/gif" {
        return Err("GIF 动图不做自动降采样（重编码会丢帧）".to_string());
    }

    let img = image::load_from_memory(raw).map_err(|e| format!("解码失败：{e}"))?;
    let (orig_w, orig_h) = (img.width(), img.height());
    // 带透明通道的图输出 PNG 保留 alpha；其余用 JPEG 才能把照片压到 3 MB 以内。
    let keep_alpha = img.color().has_alpha();

    let mut scale = 1.0f64;
    let long_edge = orig_w.max(orig_h) as f64;
    if long_edge > IMAGE_MAX_DIMENSION as f64 {
        scale = IMAGE_MAX_DIMENSION as f64 / long_edge;
    }
    let pixels = orig_w as f64 * orig_h as f64;
    if pixels > IMAGE_MAX_PIXELS as f64 {
        scale = scale.min((IMAGE_MAX_PIXELS as f64 / pixels).sqrt());
    }
    let mut scale = scale.min(1.0);

    // 尺寸上限是经验值：噪点多的图重编码后仍可能超限，逐轮再缩。
    // 最多 8 轮（0.7^8 ≈ 5.8%），带 alpha 的 PNG 压缩率低时也能压进上限。
    for _ in 0..8 {
        let nw = ((orig_w as f64 * scale).round() as u32).max(1);
        let nh = ((orig_h as f64 * scale).round() as u32).max(1);
        let resized = img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3);

        let (bytes, out_media_type) = if keep_alpha {
            let mut buf = Vec::new();
            resized
                .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
                .map_err(|e| format!("PNG 编码失败：{e}"))?;
            (buf, "image/png")
        } else {
            let mut buf = Vec::new();
            let rgb = resized.to_rgb8();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 82);
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| format!("JPEG 编码失败：{e}"))?;
            (buf, "image/jpeg")
        };

        if bytes.len() as u64 <= IMAGE_READ_MAX_BYTES {
            let note = format!(
                "已从 {orig_w}×{orig_h} 缩到 {nw}×{nh}（超过 {} MB 自动降采样）",
                IMAGE_READ_MAX_BYTES / (1024 * 1024)
            );
            return Ok((bytes, out_media_type, note));
        }
        scale *= 0.7;
    }

    Err(format!(
        "降采样后仍超过 {} MB 单图上限",
        IMAGE_READ_MAX_BYTES / (1024 * 1024)
    ))
}

/// 把图片文件读成多模态结果。
///
/// `content` 只放一行元信息（文件名、格式、大小），图片本体挂在 `images` 上；
/// AgentLoop 随后以一条 user 多模态消息投递图片（OpenAI 兼容协议的 tool 消息
/// 不能携带图片块）。
async fn read_image_file(
    full_path: &Path,
    media_type: &'static str,
) -> ToolResult<ToolExecutionResult> {
    let display_path = full_path.to_string_lossy();
    let meta = tokio::fs::metadata(full_path)
        .await
        .map_err(|e| file_io_error("read_file", "读取图片", &display_path, &e))?;
    let size_mb = meta.len() as f64 / (1024.0 * 1024.0);

    // 读盘前先卡硬上限：降采样需要整文件进内存，伪装成图片的超大文件
    // 若先读盘再判断，会把进程内存打满（旧行为是元数据超限即拒绝、不读盘）。
    if meta.len() > IMAGE_DOWNSAMPLE_MAX_BYTES {
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "图片 '{}' 大小约 {:.1} MB，超过 {} MB 自动降采样上限，拒绝读入内存。\
                 请先压缩/缩小分辨率后重试，或改用 script 处理该文件。",
                full_path.display(),
                size_mb,
                IMAGE_DOWNSAMPLE_MAX_BYTES / (1024 * 1024)
            ),
        });
    }

    let raw = tokio::fs::read(full_path)
        .await
        .map_err(|e| file_io_error("read_file", "读取图片", &display_path, &e))?;

    // 超限时先尝试降采样；降采样后仍超限才拒绝（3 MB 常量语义不变）。
    // 尺寸上限不能只看压缩体积：纯色 12000×12000 PNG 压缩后只有几百 KB，
    // 原样下发会绕过 IMAGE_MAX_DIMENSION / IMAGE_MAX_PIXELS 契约（provider 单图
    // 边长上限会 400 整轮）。解码探针同步执行，但读数已被 64 MB 硬上限约束，
    // 典型图解码在几十毫秒量级。
    let needs_downsample = meta.len() > IMAGE_READ_MAX_BYTES
        || image::load_from_memory(&raw)
            .map(|img| {
                img.width().max(img.height()) > IMAGE_MAX_DIMENSION
                    || (img.width() as u64 * img.height() as u64) > IMAGE_MAX_PIXELS
            })
            .unwrap_or(false);
    let (bytes, media_type, downsample_note) = if needs_downsample {
        let raw_for_task = raw;
        let (bytes, out_media_type, note) =
            tokio::task::spawn_blocking(move || downsample_image(&raw_for_task, media_type))
                .await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "read_file".to_string(),
                    message: format!("图片降采样任务异常：{e}"),
                })?
                .map_err(|reason| ToolError::ExecutionFailed {
                    tool: "read_file".to_string(),
                    message: format!(
                "图片 '{}' 大小约 {:.1} MB，超过 {} MB 单图上限，且{}。请先压缩/缩小分辨率后重试，\
                         或改用 script 处理该文件。",
                full_path.display(),
                size_mb,
                IMAGE_READ_MAX_BYTES / (1024 * 1024),
                reason
            ),
                })?;
        (bytes, out_media_type, Some(note))
    } else {
        (raw, media_type, None)
    };

    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
    let file_name = full_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");

    let note_line = downsample_note
        .as_deref()
        .map(|n| format!("\n[{n}]"))
        .unwrap_or_default();

    let mut details = serde_json::json!({
        "kind": "image",
        "path": display_path.as_ref(),
        "media_type": media_type,
        "bytes": bytes.len(),
    });
    if let Some(note) = &downsample_note {
        details["downsampled"] = serde_json::json!(true);
        details["downsample_note"] = serde_json::json!(note);
    }

    Ok(ToolExecutionResult::success(
        "read_file",
        format!(
            "[IMAGE_READ_META: file='{}', media_type={}, bytes={}]{}",
            file_name,
            media_type,
            bytes.len(),
            format_args!(
                "{}\n图片已作为多模态内容随本次结果返回，可直接查看。",
                note_line
            )
        ),
    )
    .with_image(ToolImage::new(media_type, data))
    .with_details(details))
}

/// read_file 的统一收尾：格式化行号 + 元信息头 + **分页续读信号**
///
/// # 为什么必须有续读信号（参考要点 3）
///
/// 旧实现只在「字节预算耗尽」时提示 `Use read_file offset=N`，于是出现一个隐蔽陷阱：
/// 模型传了 `limit=200`、文件有 1000 行时，**没有任何提示**说下面还有内容，
/// 模型会理所当然地以为文件只有 200 行。
///
/// 更糟的是那条提示里的 `offset` 用的是「本次显示行数」而非「累计位置」——
/// 从第 100 行续读时它会让你重新从第 0 行开始（这里已修正为真实偏移）。
///
/// 现在的行为是：**只要还有没读到的内容，就一定给出 next_offset**。
///
/// # 机器可解析性
///
/// `[PAGING next_offset=N next_start_line=M has_more=true]` 这一段是给
/// **脚本层**用的（见 script 侧的 `page_next` / `page_has_more`），
/// 让脚本能自动续读完整个文件，而不需要模型一页一页手动请求。
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_read_file(
    full_path: &Path,
    lines: &[&str],
    first_line: usize, // 1-based
    has_more: bool,
    total_lines: usize, // 精确值或下界
    total_is_exact: bool,
    byte_truncated: bool,
    with_hashes: bool,
    file_is_blank: bool, // 整个文件是否只有空白
) -> String {
    let shown_lines = lines.len();

    // ── 正文：带行号 ──
    let body = if with_hashes {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                format!(
                    "{:>6}\t#{} | {}",
                    first_line + i,
                    hash_line(line),
                    format_read_line(line)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\t{}", first_line + i, format_read_line(line)))
            .collect::<Vec<_>>()
            .join("\n")
    };

    // ── 空结果提示 ──
    //
    // `file_is_blank` 单独传入而不是靠 `total_lines == 0` 推断：
    // 全文只有一个空行的文件（如 " \n"）也算「只有空白」，
    // 那是 1 行而不是 0 行，靠行数推断会把旧行为从 "(空文件)" 变成一行空白。
    let body = if body.trim().is_empty() {
        if file_is_blank && !has_more {
            "(空文件)".to_string()
        } else {
            format!(
                "(请求的行范围 {}-{} 未产生输出，文件共 {} 行)",
                first_line,
                first_line + shown_lines.saturating_sub(1),
                total_lines
            )
        }
    } else {
        body
    };

    // ── 元信息头 ──
    //
    // 即使正文被压缩，此标记也应当保留（防止模型重复读同一文件）。
    // `total_lines` 无法确定时写作 `N+`，读作「至少 N 行」——
    // 大文件的精确行数需要全量扫描，而参考要点 5 明确建议不要每次都算。
    let file_name = full_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");
    let total_display = if total_is_exact {
        format!("{}", total_lines)
    } else {
        format!("{}+", total_lines)
    };
    // 空窗口（shown_lines=0，如 offset 远超 EOF）时 first_line-1 会首尾倒置
    // 报出 `read_range=3-2`；与上面的空结果提示同口径，改用 saturating_sub。
    let read_end_line = first_line + shown_lines.saturating_sub(1);
    let status = if !has_more && !byte_truncated {
        "COMPLETE"
    } else if byte_truncated {
        "PARTIAL_TRUNCATED"
    } else {
        "PARTIAL"
    };
    let mut out = format!(
        "[FILE_READ_META: file='{}', total_lines={}, read_range={}-{}, status={}]\n{}\n",
        file_name, total_display, first_line, read_end_line, status, body
    );

    // ── 分页续读信号（关键）──
    if has_more {
        let next_offset = (first_line - 1) + shown_lines; // 0-based 下一页起点
        let next_start_line = next_offset + 1;
        out.push_str(&format!(
            "[PAGING next_offset={} next_start_line={} has_more=true] 文件未读完：已显示第 {}-{} 行。\
             继续读取请用 read_file(offset={}, limit={})。\n",
            next_offset,
            next_start_line,
            first_line,
            read_end_line,
            next_offset,
            READ_PAGE_MAX_LINES
        ));
        // 参考要点 4：大文件不要从第 1 行硬读，优先搜索定位
        out.push_str(
            "[提示] 文件较大且只需查特定内容时，建议先用 search_files 的 content 参数定位行号，\
             再用 offset/limit 读取该处，避免逐页翻。\n",
        );
    }

    out
}

/// 读取文件时单行最大长度（MAX_LINE_LEN=2000）。
/// 超过该长度的行截断显示，避免单行超长内容撑爆上下文。
pub(crate) const MAX_READ_LINE_LEN: usize = 2000;

// ── 大文件分页读取参数（v1.0.428）──
//
// 背景：`max_file_read_size` 默认 **10MB**，那是**内存安全**上限，不是
// 上下文预算。一个 5000 行的源码文件约 150KB ≈ 4 万 token，而模型真正
// 需要的往往只是其中一小段。
//
// 原则是：**不要把文件整个搬进上下文，而是按需取一小段**。
// 故这里给出「一页」的默认边界，行数和字节数同时限制（二者先到者生效）。

/// 计算本次读取的**页额度**（行数上限、字节上限）
///
/// - 显式给了 `limit`：尊重模型的意图，但字节仍不超过 `max_file_read_size`；
/// - 未给 `limit`：按「一页」取 —— **脚本模式拿大页，模型模式拿小页**。
///
/// 脚本拿大页是双额度的自然延伸：它在沙箱里多读一些，过滤聚合后只把摘要
/// 交给模型。若脚本与模型共享同一个页额度，它就只是在重复模型已有的工作。
pub(super) fn read_page_budget(
    explicit_limit: Option<usize>,
    max_file_read_size: usize,
) -> (usize, usize) {
    let script = script_result_mode();
    let (default_lines, default_bytes) = if script {
        (SCRIPT_READ_PAGE_MAX_LINES, SCRIPT_READ_PAGE_MAX_BYTES)
    } else {
        (READ_PAGE_MAX_LINES, READ_PAGE_MAX_BYTES)
    };
    match explicit_limit {
        Some(l) => (l.max(1), max_file_read_size.max(1)),
        None => (default_lines, default_bytes.min(max_file_read_size).max(1)),
    }
}

/// 单次 read_file 的**默认行数上限**（未显式给 limit 时生效）
pub(crate) const READ_PAGE_MAX_LINES: usize = 2000;

/// 单次 read_file 的**默认字节上限**（未显式给 limit 时生效）
///
/// 取值理由：约 64k token，单次读取仍足以覆盖绝大多数源文件全貌
/// （2000 行 × 每行平均 80 字节 ≈ 160KB，故 256KB 通常先由行数触发）。
pub(crate) const READ_PAGE_MAX_BYTES: usize = 256 * 1024;

/// **脚本模式**下的单页行数上限
///
/// 双额度模型的自然延伸：模型一次只看一小页，脚本则可以在沙箱里多取一些，
/// 在内部过滤聚合后再把摘要交出来。少了这一层，脚本每次都受限于模型额度，
/// 「沙箱内过滤」就退化为「把模型本来就看到的内容换个格式」——省不了 token。
pub(crate) const SCRIPT_READ_PAGE_MAX_LINES: usize = 20_000;

/// **脚本模式**下的单页字节上限
///
/// 【为什么是 512KiB 而不是 1MiB —— v1.0.429 修的隐蔽缺陷】
///
/// 初版取 `1024 * 1024`，理由是「对齐 rhai 字符串的 1MiB 硬边界」。
/// 但那个对齐是**错的**：页内容送进脚本前会先被
/// [`crate::script::bridge::to_outcome_raw`}] 按 `max_string_size`（1MiB）
/// 做 head/tail 截断，而 `read_file` 的**带行号格式化**会让实际内容
/// **略大于**原始字节（每行多出 `{:>6}\t` 前缀）。
///
/// 于是每页都恰好超过 1MiB → 每页都被截掉中间一半，
/// 而 `read_all` 仍返回 `complete = true`。
/// 触发条件：平均行长 > ~256 字节（minified JS / JSONL / 日志）。
///
/// 取一半留足余量，使「页内容（含行号前缀）」稳定落在上限内。
/// 代价是页略小、页数略多 —— 那是**可见且诚实**的成本，
/// 而静默丢一半内容是不可接受的。
pub(crate) const SCRIPT_READ_PAGE_MAX_BYTES: usize = 512 * 1024;

/// 超过该体积的文件改用**流式**读取路径
///
/// 流式路径不把整个文件读进内存：跳过 offset 之前的内容只数换行、
/// 窗口内的行才解码。低于此阈值的文件走原有全量路径——
/// 全量路径能拿到精确的 `total_lines` 与完整文件指纹（`record_file_fingerprint`
/// 依赖完整内容做「读后是否被改」检测），这些能力不应为省内存而牺牲。
///
/// 【这个数字怎么来的 —— 刻意说清，避免下次当成"经验值"照抄】
/// 它是按「512MB 硬上限 ÷ 64」倒推的工程值，**不是**从任何语义约束推出的：
/// - 不是上下文预算：模型一次只看 256KB（2000 行 / 一页）；
/// - 不是内存红线：全量路径实测放大 3.66×，8MB → 29MB，对桌面应用无压力。
///
/// 真正决定它的是**能力一致性**：阈值两侧必须有**相同的能力**。
/// v1.0.428 曾让 >8MB 丢掉精确 `total_lines` 与文件指纹，于是 7.9MB 与 8.1MB
/// 的源码文件能力天差地别 —— 那是悬崖，不是量级差异。
/// 故现在两侧都给精确值：
/// - `total_lines`：流式数换行即可（O(file) 时间 / O(1) 内存）；
/// - 指纹：流式用「窗口 + 元信息」口径，比对时按口径分派。
///
/// 保留一个较高阈值的唯一理由是**避开退化**：全量路径额外提供
/// 精确 `total_lines` 与全文指纹，二者都不需额外一遍扫描；
/// 而流式路径在**没有传 offset** 的整读场景下要数两遍（取窗 + 计数）。
/// 8MB 是个合理的折中点，但它现在是**性能**阈值，不是**能力**阈值。
pub(super) const READ_STREAM_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

/// `grep_lines` 单次扫描的行数上限
///
/// 【为什么不设成"无上限"】脚本有总预算兜底（`ScriptTools::with_deadline`
/// 让扫描回调按时间提前退出），但流式扫描的**单趟**仍必须有行数上界：
/// 一个 10 亿行的文件即使只跑 1ms，也可能让 UI 线程感到卡顿。
/// 超限时 `stopped_early=true`，脚本可据此判断「没扫完」。
///
/// 200 万行 × 平均 100 字节 ≈ 200MB，足够覆盖绝大多数真实日志；
/// 真要扫更大的文件，脚本可以用 `store` 记录进度分多次跑。
pub const SCRIPT_SCAN_MAX_LINES: usize = 2_000_000;

/// 流式分页读取的窗口结果
pub(super) struct ReadPage {
    /// 窗口内的行（已解码，不含换行符）
    pub(super) lines: Vec<String>,
    /// 窗口之后文件中**是否还有**更多行
    pub(super) has_more: bool,
    /// 阶段 1 实际跳过的行数
    ///
    /// 【v1.0.429 新增】`requested_offset` 可能**超出文件末尾**（脚本翻页
    /// 算错、模型手动给个大盘 offset）。此时 `skipped` 停在真实行数，
    /// 若调用方仍按传入的 offset 算元信息，会得到 `total_lines = offset`
    /// 这种谎报（真实值更小），并伴随首尾倒置的 `read_range` 与
    /// `status=COMPLETE`。故把实际值回传。
    skipped: usize,
    /// 阶段 1 是否因提前 EOF 而**没跳够**请求的行数
    ///
    /// 为 true 时窗口必然为空，且**不能**据此推断「文件是空的」——
    /// 一个 9MB 的文件在 offset 越界时，窗口同样为空。
    hit_eof_during_skip: bool,
    /// 是否因触到字节上限而停止（区别于行数上限/EOF）
    pub(super) hit_byte_cap: bool,
}

/// 流式路径的整文件编码判定结果（口径与 [`crate::decode_with_encoding`] 一致）
struct StreamEncoding {
    encoding: crate::FileEncoding,
    /// 所有候选编码都失败，回退 `String::from_utf8_lossy`
    lossy_fallback: bool,
    /// 文件以 UTF-8 BOM 开头
    has_bom: bool,
}

/// 把一段字节喂给流式解码器，返回是否出现解码错误（replacement）
fn feed_encoding_detector(
    decoder: &mut encoding_rs::Decoder,
    sink: &mut String,
    bytes: &[u8],
    last: bool,
) -> bool {
    let mut had_errors = false;
    let mut offset = 0usize;
    loop {
        sink.clear();
        let need = bytes.len().saturating_sub(offset).saturating_mul(3) + 16;
        if sink.capacity() < need {
            sink.reserve(need - sink.capacity());
        }
        let (result, read, replaced) = decoder.decode_to_string(&bytes[offset..], sink, last);
        had_errors |= replaced;
        offset += read;
        match result {
            encoding_rs::CoderResult::InputEmpty => break,
            encoding_rs::CoderResult::OutputFull => {
                if read == 0 {
                    break;
                }
            }
        }
    }
    had_errors
}

/// 流式扫描整文件判定编码：候选顺序与 `decode_with_encoding` 相同
/// （严格 UTF-8 → GBK → Shift_JIS → Big5 → UTF-8 lossy 回退），O(1) 内存。
async fn detect_stream_encoding(path: &std::path::Path) -> ToolResult<StreamEncoding> {
    use encoding_rs::{BIG5, GBK, SHIFT_JIS, UTF_8};
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| file_io_error("read_file", "打开文件", &path.to_string_lossy(), &e))?;
    let mut buf = vec![0u8; 64 * 1024];

    // 先读满 3 字节判 UTF-8 BOM（文件可能不足 3 字节）
    let mut head: Vec<u8> = Vec::with_capacity(3);
    while head.len() < 3 {
        let n = file.read(&mut buf[..3 - head.len()]).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("读取 文件 失败: {}", io_error_reason(&e)),
            }
        })?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let has_bom = head == [0xEF, 0xBB, 0xBF];
    let initial: Vec<u8> = if has_bom { Vec::new() } else { head };

    let mut utf8 = UTF_8.new_decoder_without_bom_handling();
    let mut gbk = GBK.new_decoder_without_bom_handling();
    let mut shift_jis = SHIFT_JIS.new_decoder_without_bom_handling();
    let mut big5 = BIG5.new_decoder_without_bom_handling();
    let mut utf8_err = false;
    let mut gbk_err = false;
    let mut shift_jis_err = false;
    let mut big5_err = false;
    let mut sink = String::new();

    let mut feed = |bytes: &[u8]| {
        utf8_err |= feed_encoding_detector(&mut utf8, &mut sink, bytes, false);
        gbk_err |= feed_encoding_detector(&mut gbk, &mut sink, bytes, false);
        shift_jis_err |= feed_encoding_detector(&mut shift_jis, &mut sink, bytes, false);
        big5_err |= feed_encoding_detector(&mut big5, &mut sink, bytes, false);
    };
    if !initial.is_empty() {
        feed(&initial);
    }
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("读取 文件 失败: {}", io_error_reason(&e)),
            })?;
        if n == 0 {
            break;
        }
        feed(&buf[..n]);
    }
    // 收尾：空输入 + last=true，捕获尾部截断的多字节序列
    utf8_err |= feed_encoding_detector(&mut utf8, &mut sink, &[], true);
    gbk_err |= feed_encoding_detector(&mut gbk, &mut sink, &[], true);
    shift_jis_err |= feed_encoding_detector(&mut shift_jis, &mut sink, &[], true);
    big5_err |= feed_encoding_detector(&mut big5, &mut sink, &[], true);

    let (encoding, lossy_fallback) = if !utf8_err {
        (crate::FileEncoding::Utf8, false)
    } else if !gbk_err {
        (crate::FileEncoding::Legacy(GBK), false)
    } else if !shift_jis_err {
        (crate::FileEncoding::Legacy(SHIFT_JIS), false)
    } else if !big5_err {
        (crate::FileEncoding::Legacy(BIG5), false)
    } else {
        (crate::FileEncoding::Utf8, true)
    };
    Ok(StreamEncoding {
        encoding,
        lossy_fallback,
        has_bom,
    })
}

/// 用整文件判定出的编码解码窗口字节（与全量路径同口径）
fn decode_streaming_slab(slab: &[u8], detected: &StreamEncoding, at_file_start: bool) -> String {
    let payload = if at_file_start && detected.has_bom && slab.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &slab[3..]
    } else {
        slab
    };
    if detected.lossy_fallback {
        return String::from_utf8_lossy(payload).into_owned();
    }
    match detected.encoding {
        crate::FileEncoding::Utf8 => match std::str::from_utf8(payload) {
            Ok(s) => s.to_string(),
            Err(_) => String::from_utf8_lossy(payload).into_owned(),
        },
        crate::FileEncoding::Legacy(enc) => enc.decode_without_bom_handling(payload).0.into_owned(),
    }
}

/// 流式分页读取：**不把整个文件读进内存**
///
/// # 为什么按 `\n` 切行来跳过是安全的
///
/// 支持的编码里，任何多字节序列的**后续字节都不可能是 0x0A**：
/// - UTF-8 续字节 0x80..0xBF
/// - GBK 低位字节 0x40..0xFE（不含 0x7F）
/// - Shift_JIS 第二字节 0x40..0x7E / 0x80..0xFC
/// - Big5 第二字节 0x40..0x7E / 0xA1..0xFE
///
/// 故按 0x0A 切分永远不会把字符切坏，切片末尾一定是完整的字符边界。
/// 编码本身在 [`detect_stream_encoding`] 中按整文件判定，窗口切片只按该编码
/// 解码，因此与「按整个文件解码」结果一致。
///
/// # 三阶段
///
/// 1. **跳过**：把 `start_line` 之前的内容读完并丢弃，只累计换行数，不解码。
/// 2. **采集**：把窗口内的行以**整行**为单位追加进 `slab`（字节上限在追加完整行之后才检查）。
/// 3. **探测**：再尝试读一行——读得到说明还有后续。
///
/// # 关于「整行追加」
///
/// 字节上限的检查放在**追加完一整行之后**，因此 slab 的结尾永远是行边界。
/// 代价是最多超出 `max_bytes` 一个行的长度，换来的是「不会输出半行乱码」。
pub(super) async fn read_file_page_streaming(
    path: &std::path::Path,
    start_line: usize,
    max_lines: usize,
    max_bytes: usize,
) -> ToolResult<ReadPage> {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let file = tokio::fs::File::open(path)
        .await
        // v1.0.437：权限不足转 PermissionDenied（见 is_permission_denied_io 注释）
        .map_err(|e| file_io_error("read_file", "打开文件", &path.to_string_lossy(), &e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line_buf: Vec<u8> = Vec::with_capacity(8 * 1024);

    // ── 阶段 1：跳到起始行 ──
    // 只数换行，不保留内容 —— 这是省内存的关键：O(1) 内存而非 O(file)。
    let mut skipped: usize = 0;
    // 记录是否因提前 EOF 而没跳够 —— 见 ReadPage 字段说明
    let mut hit_eof_during_skip = false;
    while skipped < start_line {
        line_buf.clear();
        let n = reader.read_until(b'\n', &mut line_buf).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("读取 文件 失败: {}", io_error_reason(&e)),
            }
        })?;
        if n == 0 {
            // 提前到达 EOF：请求的行范围在文件末尾之后。
            // **必须置位 hit_eof_during_skip** —— 否则调用方会把空窗口
            // 当成「文件是空的」，对 9MB 的文件也报 (空文件)，
            // 模型据此覆盖写入就会损坏文件。
            hit_eof_during_skip = true;
            break;
        }
        skipped += 1;
    }

    // ── 阶段 2：采集窗口 ──
    let mut slab: Vec<u8> = Vec::with_capacity(max_bytes.min(1024 * 1024) + 1024);
    let mut collected: usize = 0;
    let mut hit_byte_cap = false;
    loop {
        if collected >= max_lines {
            break;
        }
        if slab.len() >= max_bytes {
            hit_byte_cap = true;
            break;
        }
        line_buf.clear();
        let n = reader.read_until(b'\n', &mut line_buf).await.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("读取 文件 失败: {}", io_error_reason(&e)),
            }
        })?;
        if n == 0 {
            break;
        }
        slab.extend_from_slice(&line_buf);
        collected += 1;
    }

    // ── 阶段 3：确认是否还有后续 ──
    let mut has_more = hit_byte_cap || collected >= max_lines;
    if has_more {
        line_buf.clear();
        let n = reader.read_until(b'\n', &mut line_buf).await.unwrap_or(0);
        has_more = n > 0;
    }

    // 审计 #9：字节上限只在「确认还有后续内容」时才算截断。若上限恰好落在
    // 文件末尾（探测不到后续行），本页已包含全部剩余内容，必须清掉 hit_byte_cap，
    // 否则 finish_read_file 会把完整页误报为 PARTIAL_TRUNCATED。
    if !has_more {
        hit_byte_cap = false;
    }

    // 编码判定必须基于**整文件**（与全量路径 decode_with_encoding 同口径），
    // 不能只对窗口字节子集独立探测：窗口里恰好合法的字节可能是另一种编码的
    // 合法序列（如 Shift_JIS 的 U+3000 `81 40` 也是合法 GBK「丂」），按窗口
    // 独立探测会让同一文件的不同页解成不同字符。BOM 只剥离文件头（首窗口）。
    let detected = detect_stream_encoding(path).await?;
    let text = decode_streaming_slab(&slab, &detected, skipped == 0);
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();

    Ok(ReadPage {
        lines,
        has_more,
        skipped,
        hit_eof_during_skip,
        hit_byte_cap,
    })
}

/// 流式统计文件总行数（不物化内容）
///
/// # 为什么要专门加这个
///
/// v1.0.428 曾把「>8MB 走流式」当作分界线，于是 8MB 两侧出现**能力断层**：
/// 大文件拿不到精确 `total_lines`（只能给下界 `N+`）。实测全量路径的
/// 内存放大是 3.66×，但模型一次只看 256KB —— 也就是说 8MB 文件里
/// 99.99% 的内容这一轮根本看不到，**为省内存放弃行数精度是笔亏本买卖**：
/// 省下的 29MB 内存，换来的是模型对文件规模认知失真（它会以为文件只有
/// 2001 行，转而去读并不存在的第 2002 行）。
///
/// 逐行数换行符的代价只是 O(file) 的顺序读，内存 O(1)：
/// - 8MB 文件实测约 10~30ms；
/// - 换来两侧**完全一致**的 `total_lines` 语义。
///
/// 故改为：**只要调用方需要精确行数，就流式数一遍**，
/// 不再用「文件大小」去代理「是否值得给精确值」。
///
/// # 提前退出
///
/// `stop_after` 给出一个上界：数够这么多行就可以返回下界而不必扫完。
/// 用于「我只想知道文件是不是超过 N 行」这类场景。
pub(crate) async fn count_lines_streaming(
    path: &std::path::Path,
    stop_after: Option<usize>,
) -> ToolResult<(usize, bool)> {
    use tokio::io::AsyncBufReadExt;

    let file = tokio::fs::File::open(path)
        .await
        // v1.0.437：权限不足转 PermissionDenied（见 is_permission_denied_io 注释）
        .map_err(|e| file_io_error("read_file", "打开文件", &path.to_string_lossy(), &e))?;
    let mut reader = tokio::io::BufReader::with_capacity(256 * 1024, file);
    let mut buf = Vec::with_capacity(64 * 1024);

    let mut lines: usize = 0;
    let mut saw_any: bool = false;
    loop {
        if let Some(cap) = stop_after {
            if lines >= cap {
                // 达到上界：返回下界，exact=false
                return Ok((lines, false));
            }
        }
        buf.clear();
        let n =
            reader
                .read_until(b'\n', &mut buf)
                .await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "read_file".to_string(),
                    message: format!("读取 文件 失败: {}", io_error_reason(&e)),
                })?;
        if n == 0 {
            break;
        }
        saw_any = true;
        // 末行没有换行符时，read_until 也会返回它，此时不能多算一行
        if buf.last() != Some(&b'\n') {
            lines += 1;
            // 最后一行且无换行 → 后面没有了
            return Ok((lines, true));
        }
        lines += 1;
    }

    // 空文件：saw_any=false → 0 行
    let _ = saw_any;
    Ok((lines, true))
}

/// 流式路径的二进制预检（读前若干 KB，含 `\x00` 即判为二进制）
///
/// 参考实现要点 7：二进制不要当文本塞给模型，只回报 size 即可。
pub(crate) async fn detect_binary_head(path: &std::path::Path, file_len: u64) -> ToolResult<()> {
    use tokio::io::AsyncReadExt;

    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("打开 文件 失败: {}", io_error_reason(&e)),
        })?;
    let mut head = vec![0u8; 8192];
    let n = f.read(&mut head).await.unwrap_or(0);
    if head[..n].contains(&0x00) {
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "文件 '{}' 是二进制文件（包含 null 字节），大小 {} 字节，无法作为文本读取。\
                 如需内容请用专用工具解析，不要当作文本读取。",
                path.display(),
                file_len
            ),
        });
    }
    Ok(())
}

/// 格式化读取输出中的单行：超长行截断并追加省略标记
pub(crate) fn format_read_line(line: &str) -> String {
    if line.chars().count() > MAX_READ_LINE_LEN {
        let mut truncated: String = line.chars().take(MAX_READ_LINE_LEN).collect();
        truncated.push_str("...");
        truncated
    } else {
        line.to_string()
    }
}

/// 扫描目标文件所在目录，找出文件名相近的文件作为建议。
/// 用于文件不存在时帮助模型从路径拼写错误中恢复。
pub(crate) fn find_similar_files(path: &Path) -> Vec<String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut suggestions: Vec<String> = Vec::new();
    if filename.is_empty() {
        return suggestions;
    }
    // 目标 stem（去掉扩展名）。空 stem（如纯扩展名文件 ".env"）作为目标也无意义。
    let target_stem = filename
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&filename);
    if target_stem.is_empty() {
        return suggestions;
    }
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name == filename {
                continue;
            }
            // 跳过隐藏文件/目录（.env .git .cneider 等）：其 stem 为空，
            // 会因"任意字符串包含空串"而误匹配所有目标，污染建议列表。
            if name.starts_with('.') {
                continue;
            }
            // 简单相似度：目标名包含候选名，或候选名包含目标名（忽略扩展名差异）
            let name_stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(&name);
            // name_stem 为空时跳过（候选为隐藏文件，已在上方过滤，此处防御性处理）
            if name_stem.is_empty() {
                continue;
            }
            if name.contains(&filename)
                || filename.contains(&name)
                || (name_stem.len() >= 3 && name_stem.contains(target_stem))
                || (target_stem.len() >= 3 && target_stem.contains(name_stem))
            {
                suggestions.push(entry.path().display().to_string());
                if suggestions.len() >= 3 {
                    break;
                }
            }
        }
    }
    suggestions
}

/// 深度相似文件搜索（read_file 等文件工具的"文件不存在"兜底增强）
///
/// 模型常臆造整个路径（例如读取 `config/database.php`，但实际数据库配置在
/// `src/Core/Database.php`）。仅扫描同目录（原 `find_similar_files`）在
/// 目录本身都不匹配时返回空，模型只能继续瞎猜路径。此函数：
/// 1. 优先复用同目录扫描结果（`find_similar_files`）；
/// 2. 同目录无结果时，以 `search_root`（通常为工作目录或目标路径能确定
///    的项目根）为根，向下做有限深度（`FIND_SIMILAR_MAX_DEPTH`）的目录遍历，
///    按文件名 stem 相似度匹配，优先 `.php` 等常见源码扩展名。
///
/// 返回按"接近度"排序的候选绝对路径，最多 3 条；无匹配返回空。
pub(super) const FIND_SIMILAR_MAX_DEPTH: usize = 4;

pub(crate) fn find_similar_files_deep(path: &Path, search_root: &str) -> Vec<String> {
    // 同目录相似文件优先：命中即返回（更高优先级的精确近似）
    let shallow = find_similar_files(path);
    if !shallow.is_empty() {
        return shallow;
    }

    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if filename.is_empty() {
        return Vec::new();
    }
    // 去除扩展名用于模糊匹配：`database.php` -> `database`
    let stem = filename
        .rsplit_once('.')
        .map(|(s, _)| s.to_lowercase())
        .unwrap_or_else(|| filename.to_lowercase());
    if stem.len() < 3 {
        // 短文件名相似度匹配噪声太大，放弃递归搜索
        return Vec::new();
    }

    // 确定搜索根：优先工作目录；若它不在目标路径的祖先链上则回退到目标的最深现有祖先
    let working = std::path::Path::new(search_root);
    let working_norm = if search_root.is_empty() {
        None
    } else {
        Some(normalize_path(working))
    };

    // v1.0.670：DSH 语义下读工具不再被项目根拦下，任意不存在的项目外路径
    // （如 `/definitely/not/exists.txt` → `C:\definitely\...`）会走到这里。
    // 旧逻辑找不到祖先就回退到盘符根 `C:\` 做 4 层 DFS / `rg --files`，会扫整盘
    // 直到 20s 超时（工具测试 ok_reflects_tool_success / output_is_not_duplicated
    // 实测超时）。项目外目标只保留同目录浅扫描（上面已做），不做项目树深搜。
    let inside_working = working_norm.as_ref().is_some_and(|w| {
        !w.as_os_str().is_empty() && super::format_helpers::path_lexically_within(path, w)
    });
    if !inside_working {
        return Vec::new();
    }
    // 搜索根：工作目录（若可达）否则目标最近存在的祖先目录
    let search_base = if let Some(w) = &working_norm {
        if path.starts_with(w) || w.starts_with(path.parent().unwrap_or(w)) {
            w.clone()
        } else {
            let mut anc = path.parent();
            let mut nearest = None;
            while let Some(a) = anc {
                if a.exists() {
                    nearest = Some(normalize_path(a));
                }
                anc = a.parent();
            }
            nearest.unwrap_or_else(|| normalize_path(path.parent().unwrap_or(w)))
        }
    } else {
        normalize_path(path.parent().unwrap_or(std::path::Path::new(".")))
    };

    // v1.0.410：优先用内置 rg `--files` 一次性枚举（尊重 .gitignore + 统一
    // 忽略名单、不跟随符号链接），替代原来 4 层手写 DFS；rg 不可用时回退 DFS。
    let mut results: Vec<String> = Vec::new();
    let mut used_ripgrep = false;
    if has_ripgrep() {
        if let Some(files) = ripgrep_list_files_blocking(&search_base) {
            used_ripgrep = true;
            for f in files {
                let Some(name_lower) = f.file_name().map(|s| s.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                if similar_candidate_matches(&name_lower, &stem) {
                    let display = f.display().to_string();
                    if !results.contains(&display) {
                        results.push(display);
                    }
                }
            }
        }
    }
    if !used_ripgrep {
        // 记录已访问目录，防止符号链接回环
        let mut visited = std::collections::HashSet::new();
        find_similar_walk(&search_base, &stem, 0, &mut visited, &mut results);
    }
    // 越浅的目录优先，稳定排序后只保留前 3
    results.sort();
    results.truncate(3);
    results
}

/// read_file 路径纠错：候选文件名（已小写）是否与目标 stem 相似且扩展名有意义。
///
/// 规则与旧 [find_similar_walk] 完全一致（双向包含 + 扩展名白名单 + 隐藏文件
/// 排除），抽成谓词供 rg 枚举路径与 DFS 兜底路径共用。
pub(super) fn similar_candidate_matches(file_name_lower: &str, stem: &str) -> bool {
    if file_name_lower.starts_with('.') {
        return false;
    }
    let name_stem = file_name_lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(file_name_lower);
    if name_stem.is_empty() {
        return false;
    }
    // v1.0.463 修复：双向包含若被包含一方仅 1~2 字符，会误匹配几乎所有目标
    // （如目标 "changelog" 含单字符 "r"/"u" → 把 E:\tmp\r.json 这类无关文件当相似建议）。
    // 要求候选 stem 至少 3 个字符，杜绝极短候选污染建议列表。
    let stem_match = name_stem.len() >= 3 && (name_stem.contains(stem) || stem.contains(name_stem));
    if !stem_match {
        return false;
    }
    let ext = file_name_lower
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("");
    matches!(
        ext,
        "php"
            | "py"
            | "js"
            | "ts"
            | "json"
            | "yml"
            | "yaml"
            | "toml"
            | "ini"
            | "conf"
            | "cfg"
            | "env"
            | "xml"
            | "vue"
            | "sql"
            | "sh"
            | "go"
            | "rs"
            | "java"
    )
}

/// [ripgrep_list_files] 的同步版本：供 read_file 路径纠错等同步调用点使用，
/// 返回全部文件路径；rg 缺失或执行失败返回 None 由调用方回退。
pub(super) fn ripgrep_list_files_blocking(search_base: &Path) -> Option<Vec<PathBuf>> {
    let rg_program: PathBuf = resolve_bundled_ripgrep().unwrap_or_else(|| PathBuf::from("rg"));
    let mut cmd = std::process::Command::new(&rg_program);
    cmd.arg("--files").arg("--color=never").arg("--hidden");
    for g in rg_ignore_globs() {
        cmd.arg("--glob").arg(g);
    }
    cmd.arg(search_base);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.output().ok()?;
    // exit 0 = 有结果，1 = 无结果（均正常）；其余视为失败回退
    if !matches!(out.status.code(), Some(0) | Some(1)) {
        return None;
    }
    let text = crate::decode_output(&out.stdout);
    Some(
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(PathBuf::from)
            .collect(),
    )
}

/// 返回 path 最近（最深）存在的祖先目录（含 path 自身若为目录且存在）。
///
/// 用于 read_file 等工具在"文件不存在且无相似文件建议"时，告诉模型应该
/// 用 list_directory 查看哪一个真实目录，避免模型继续臆造整条路径。
///
/// 会话实证：旧实现向上走时每次命中都覆盖 nearest，返回的其实是**最浅**
/// 存在祖先（盘根 'D:\'），search_files / read_file / write_file 的报错
/// 锚点因此完全失效。自深向浅走，首个命中即最深祖先，直接返回。
pub(super) fn deepest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut anc = Some(path);
    while let Some(a) = anc {
        if a.exists() {
            return Some(a.to_path_buf());
        }
        anc = a.parent();
    }
    None
}

/// 路径纠错建议：当请求的路径不存在，但其某个祖先目录存在、且**第一个缺失分量**
/// 与某个兄弟目录/文件仅差一两个字符时，给出最可能的正确路径。
///
/// 典型场景：模型把项目根 `sinocode` 写成 `coder` / `cocoder`
/// （见 2026-10-13 会话中 21 次"路径不存在"的工具失败）。此时直接提示
/// 「你是不是把路径写错了？实际存在的相近路径是 'E:/develop/sinocode/...'」
/// 可让模型在**一轮内纠正**，否则会反复尝试错误路径、浪费大量迭代。
///
/// 仅返回"建议"，**绝不自动改写路径**——避免误读/误写错误文件。
pub(crate) fn suggest_path_correction(missing: &Path) -> Option<String> {
    // 1) 找最深存在的祖先目录
    let mut base: Option<PathBuf> = None;
    let mut cur = Some(missing.to_path_buf());
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            break;
        }
        if p.exists() {
            base = Some(p);
            break;
        }
        cur = p.parent().map(|x| x.to_path_buf());
    }
    let base = base?;

    // 2) 取 base 之后的第一个缺失分量
    let rel = missing.strip_prefix(&base).ok()?;
    let comps: Vec<_> = rel.components().collect();
    if comps.is_empty() {
        return None;
    }
    let first = comps[0].as_os_str().to_string_lossy().to_string();
    if first.is_empty() {
        return None;
    }

    // 3) 在 base 下找编辑距离最近的兄弟，作为纠错候选
    let first_lower = first.to_ascii_lowercase();
    let mut best: Option<(usize, String)> = None;
    if let Ok(rd) = std::fs::read_dir(&base) {
        for e in rd.filter_map(|e| e.ok()) {
            let cand = e.file_name().to_string_lossy().to_string();
            if cand.eq_ignore_ascii_case(&first) {
                continue;
            }
            let cand_lower = cand.to_ascii_lowercase();
            let dist = levenshtein(first_lower.as_str(), cand_lower.as_str());
            if dist == 0 {
                continue;
            }
            let max_len = first_lower.chars().count().max(cand_lower.chars().count());
            // 典型拼写错误为 1~2 字符偏差；阈值随名称长度放宽，封顶 3
            let threshold = (max_len / 3).clamp(1, 3);
            if dist <= threshold && best.as_ref().map(|(d, _)| dist < *d).unwrap_or(true) {
                best = Some((dist, cand));
            }
        }
    }
    let (_, correction) = best?;

    // 4) 用纠错分量重建完整路径
    let mut rebuilt = base;
    rebuilt.push(correction);
    for c in &comps[1..] {
        rebuilt.push(c.as_os_str());
    }
    Some(rebuilt.to_string_lossy().to_string())
}

/// 为"路径不存在"类错误构造纠错提示后缀（无可用纠错时返回空串）。
pub(super) fn path_correction_hint(missing: &Path) -> String {
    match suggest_path_correction(missing) {
        Some(corrected) => format!(
            " 你是不是把路径写错了？实际存在的相近路径是：'{}'。请改用该路径重试。",
            corrected
        ),
        None => {
            // 模型偶尔把工具调用 ID / 子代理批次 UUID 当文件路径传给 read_file
            // （2026-12-15 会话实测：read_file(file_path=c606b120-...) 本意是取回
            // 子代理结论）。给出定向改调 read_tool_result 的提示，避免模型只看到
            // 「文件不存在」后继续拿同一个 UUID 试别的文件工具。
            if let Some(name) = missing.file_name().and_then(|n| n.to_str()) {
                if looks_like_uuid(name) {
                    return format!(
                        " '{}' 看起来像工具调用/子代理批次 id，不是文件路径；取回被截断的工具结果或子代理结论请改用 read_tool_result(tool_call_id=\"{}\")。",
                        name, name
                    );
                }
            }
            String::new()
        }
    }
}

/// 判断字符串是否形如 UUID（8-4-4-4-12 十六进制，大小写不限）。
fn looks_like_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &c)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            c == b'-'
        } else {
            c.is_ascii_hexdigit()
        }
    })
}

/// 递归遍历目录，查找与目标 stem 相似的文件（限制深度、跳过隐藏目录）
pub(super) fn find_similar_walk(
    dir: &Path,
    stem: &str,
    depth: usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    results: &mut Vec<String>,
) {
    if depth > FIND_SIMILAR_MAX_DEPTH {
        return;
    }
    let norm = normalize_path(dir);
    if !visited.insert(norm.clone()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&norm) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            // 跳过隐藏目录与依赖目录（.git/.svn/node_modules/vendor 等）
            let dname = entry.file_name().to_string_lossy().to_lowercase();
            if dname.starts_with('.') || dname == "node_modules" || dname == "vendor" {
                continue;
            }
            find_similar_walk(&entry.path(), stem, depth + 1, visited, results);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // 匹配规则（双向包含 + 扩展名白名单 + 隐藏文件排除）与 rg 路径共用谓词
        if similar_candidate_matches(&name, stem) {
            let display = entry.path().display().to_string();
            if !results.contains(&display) {
                results.push(display);
            }
        }
    }
}
