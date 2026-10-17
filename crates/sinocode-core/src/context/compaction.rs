// =============================================================================
// SinoCode Core - 上下文：压缩与截断辅助函数
// =============================================================================

use super::*;

/// 紧急截断工具输出（借鉴 jcode `emergency_truncated_tool_result`）
///
/// 与 `truncate_str` 只保留头部不同，此函数保留 head + tail，
/// 中间用省略号替代。工具输出的开头通常包含状态信息，
/// 结尾包含最终结果，两者都重要。
///
/// 分配策略：head = max_chars/2，tail = max_chars/4，剩余给省略号标记。
pub fn emergency_truncate_tool_result(content: &str, max_chars: usize) -> String {
    let char_count = content.chars().count();
    if char_count <= max_chars {
        return content.to_string();
    }
    let keep_head = max_chars / 2;
    let keep_tail = max_chars / 4;
    let head: String = content.chars().take(keep_head).collect();
    let tail: String = content.chars().skip(char_count - keep_tail).collect();
    format!(
        "{}\n...[truncated {} chars]...\n{}",
        head,
        char_count - keep_head - keep_tail,
        tail
    )
}

/// 工具输出历史保留截断（借鉴 jcode `cap_tool_output_for_history`）
///
/// 工具返回的输出在写入对话历史前，如果超过 `MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY`
/// (512KB) 则截断并附说明。这是保护 prompt cache、远程协议和会话历史的硬性上限。
///
/// 与 `guard_context_overflow` 的区别：
/// - `guard_context_overflow`：基于当前上下文占比的动态截断（90% / 30% 阈值）
/// - `cap_tool_output_for_history`：固定 512KB 硬上限，无论上下文占比如何
///
/// 两者可以叠加使用：先 `guard_context_overflow` 动态截断，
/// 再 `cap_tool_output_for_history` 硬上限兜底。
pub fn cap_tool_output_for_history(tool_name: &str, output: &str) -> String {
    let char_count = output.chars().count();
    if char_count <= MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY {
        return output.to_string();
    }

    let kept = truncate_str_boundary(output, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
    format!(
        "{}\n\n[Tool output truncated: tool `{}` produced {} chars; kept first {} chars \
         to protect the remote protocol, session history, and prompt cache. \
         Use more targeted queries or pagination to retrieve specific sections.]",
        kept, tool_name, char_count, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY,
    )
}

/// v1.0.414 S5：单条工具输出的行级 / 字节级硬上限（对标 Pi `truncate.ts`
/// DEFAULT_MAX_LINES=2000 / DEFAULT_MAX_BYTES=50KB）。
///
/// 与上下文占比无关，**任何**工具输出先过这道双限（先到先得）：
/// - 最多 2000 行；
/// - UTF-8 字节最多 50KB；
/// - 只在整行边界截断，永不返回半行。
///
/// 极端兜底：若首行自身就超过 50KB（minified JS / 超长单行 JSON），
/// 在 UTF-8 字符边界内截断该行（不返回空，保留诊断信息）。
pub const TOOL_OUTPUT_HARD_MAX_LINES: usize = 2000;
pub const TOOL_OUTPUT_HARD_MAX_BYTES: usize = 50 * 1024;

/// 行级硬上限截断（keep head）。未超限时原样返回；超限返回截断正文 + 英文说明段。
pub fn hard_cap_tool_output(output: &str) -> String {
    let total_bytes = output.len();
    let mut lines: Vec<&str> = output.split('\n').collect();
    // 与 Pi splitLinesForCounting 一致：结尾换行产生的空串不计入行数
    if output.ends_with('\n') {
        lines.pop();
    }
    let total_lines = lines.len();

    if total_lines <= TOOL_OUTPUT_HARD_MAX_LINES && total_bytes <= TOOL_OUTPUT_HARD_MAX_BYTES {
        return output.to_string();
    }

    // 逐行收集完整行：行数 / 字节双限，先到先得
    let mut kept: Vec<&str> = Vec::new();
    let mut used_bytes = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if i >= TOOL_OUTPUT_HARD_MAX_LINES {
            break;
        }
        let line_bytes = line.len() + if i > 0 { 1 } else { 0 }; // +1 = '\n'
        if used_bytes + line_bytes > TOOL_OUTPUT_HARD_MAX_BYTES {
            break;
        }
        kept.push(line);
        used_bytes += line_bytes;
    }

    // 极端：第一行自身就超 50KB → 在 UTF-8 字符边界截断该行（不留空）
    let mut inline_cut = false;
    if kept.is_empty() {
        let line = lines[0];
        let mut cut = TOOL_OUTPUT_HARD_MAX_BYTES.min(line.len());
        while cut > 0 && !line.is_char_boundary(cut) {
            cut -= 1;
        }
        kept.push(&line[..cut]);
        inline_cut = true;
    }

    let content = kept.join("\n");
    let cut_note = if inline_cut {
        " (first line exceeded byte limit; cut at a UTF-8 character boundary)"
    } else {
        ""
    };
    format!(
        "{}\n\n⚠️ OUTPUT HARD-LIMIT TRUNCATED{}: total {} lines / {} bytes; \
         kept first {} lines / {} bytes (hard limits: {} lines, {} KB) to protect context. \
         Narrow the query or read specific ranges (offset/limit, pagination).",
        content,
        cut_note,
        total_lines,
        total_bytes,
        if inline_cut { 1 } else { kept.len() },
        content.len(),
        TOOL_OUTPUT_HARD_MAX_LINES,
        TOOL_OUTPUT_HARD_MAX_BYTES / 1024,
    )
}

/// 上下文溢出保护：执行期对单条工具输出做预算控制（借鉴 jcode `guard_context_overflow`）
///
/// 在工具执行返回后立即检查：当前已用 token + 输出预估 token 是否会超过
/// `token_budget * 0.90`，或单条输出本身是否超过 `token_budget * 0.30`。
/// 任一条件命中即对输出做 head+tail 截断并附说明，防止单条 grep/cat
/// 撑爆上下文与 prompt cache。
///
/// 与 `emergency_truncate_tool_result` 的区别：
/// - `emergency_truncate_tool_result`：用于压缩阶段（已经超限后）
/// - `guard_context_overflow`：用于执行阶段（预测会超限，提前截断）
///
/// # 参数
/// - `tool_name`: 工具名（用于在截断提示中指明来源）
/// - `output`: 原始工具输出
/// - `current_tokens`: 当前已用 token（不含本次输出）
/// - `token_budget`: 总 token 预算
///
/// # 返回
/// 截断后的输出（如未超限则原样返回）
pub fn guard_context_overflow(
    tool_name: &str,
    output: &str,
    current_tokens: usize,
    token_budget: usize,
) -> String {
    // v1.0.414 S5：无论动态阈值是否命中，先执行 2000 行 / 50KB 行级硬上限
    //（对标 Pi truncate.ts），shadow 为截断后的 String 供后续逻辑复用。
    let hard_capped = hard_cap_tool_output(output);
    let output: &str = &hard_capped;

    let output_tokens = approx_tokens_from_chars(output.chars().count());
    let projected = current_tokens.saturating_add(output_tokens);
    let threshold_tokens = ((token_budget as f64) * CONTEXT_GUARD_THRESHOLD) as usize;
    let single_max_tokens = ((token_budget as f64) * SINGLE_OUTPUT_MAX_FRACTION) as usize;

    let needs_truncation = projected > threshold_tokens || output_tokens > single_max_tokens;
    if !needs_truncation {
        return output.to_string();
    }

    // 单输出最大字符数（由 single_max_tokens 反推）
    let max_chars = single_max_tokens.saturating_mul(CHARS_PER_TOKEN).max(4_000);
    // 注意：max_chars 是字符数，但 truncate_str_boundary 期望字节数。
    // 对于 CJK 等多字节字符，直接传 max_chars 会导致过早截断并丢失字符。
    // 正确做法：取前 max_chars 个 UTF-8 字符（to_bytes 时会自动处理边界）。
    let kept: String = output.chars().take(max_chars).collect();
    format!(
        "{}\n\n⚠️ OUTPUT TRUNCATED: tool `{}` produced {} chars (≈{} tokens); \
         kept first {} chars to protect context budget (current {}/{}, single-output limit {}). \
         Use more targeted queries or pagination to retrieve specific sections.",
        kept,
        tool_name,
        output.chars().count(),
        output_tokens,
        max_chars,
        current_tokens,
        token_budget,
        single_max_tokens,
    )
}

/// 紧急批量截断工具输出（借鉴 jcode `emergency_truncate_tool_results`）
///
/// 遍历消息列表，对 tool 角色的消息内容进行 head+tail 截断。
/// 返回被截断的消息数量。
pub fn emergency_truncate_tool_results(messages: &mut [ChatMessage], max_chars: usize) -> usize {
    let mut truncated_count = 0;
    for msg in messages.iter_mut() {
        if msg.role == "tool" {
            let content = msg.content.as_text();
            if content.chars().count() > max_chars {
                let truncated = emergency_truncate_tool_result(&content, max_chars);
                msg.content = MessageContent::Text(truncated);
                truncated_count += 1;
            }
        }
    }
    truncated_count
}

/// 紧急批量截断工具输出（使用默认 4000 字符上限）
///
/// 借鉴 jcode `EMERGENCY_TOOL_RESULT_MAX_CHARS`：在 force_compact 场景下，
/// 使用 4000 字符作为紧急截断上限，最大限度释放上下文空间。
pub fn emergency_truncate_tool_results_default(messages: &mut [ChatMessage]) -> usize {
    emergency_truncate_tool_results(messages, EMERGENCY_TOOL_RESULT_MAX_CHARS)
}

/// 检测错误是否为请求 payload 过大错误（借鉴 jcode `is_request_payload_too_large_error`）
///
/// 不同 provider 对 payload 过大的表述不同，覆盖常见模式：
/// - HTTP 413 Payload Too Large
/// - "request entity too large"
/// - "payload too large"
///
/// # 413 状态码独立匹配（修复 bug）
///
/// 原实现 `lower.contains("413")` 会把 "version 4130" / "id=4134" 等误判为 413 错误。
/// 借鉴 jcode `contains_independent_status_code`：只在 413 作为独立 token 出现时
/// 才匹配（前后是非数字字符或字符串边界）。
pub fn is_request_payload_too_large_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("payload too large")
        || lower.contains("request entity too large")
        || lower.contains("payload_too_large")
        || lower.contains("request too large")
        || lower.contains("request_too_large")
        || lower.contains("exceeds the maximum size")
        || lower.contains("request exceeds the maximum size")
        || contains_independent_status_code(&lower, "413")
}

/// 检测字符串中是否包含独立的状态码 token（借鉴 jcode `contains_independent_status_code`）
///
/// "独立" 指状态码前后均为非数字字符或字符串边界，避免 "4130" / "1413" 等被误匹配。
/// 例如：
/// - "HTTP 413 Payload Too Large" → true（413 前后均为空格）
/// - "error code: 413" → true
/// - "version 4130" → false（413 后面是 0）
/// - "id=1413" → false（413 前面是 1）
pub(super) fn contains_independent_status_code(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let code_bytes = code.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }

    let mut start = 0;
    while start + code_bytes.len() <= bytes.len() {
        if &bytes[start..start + code_bytes.len()] == code_bytes {
            // 检查前一个字符是否为非数字（或边界）
            let prev_ok = start == 0 || !bytes[start - 1].is_ascii_digit();
            // 检查后一个字符是否为非数字（或边界）
            let next_pos = start + code_bytes.len();
            let next_ok = next_pos >= bytes.len() || !bytes[next_pos].is_ascii_digit();
            if prev_ok && next_ok {
                return true;
            }
        }
        start += 1;
    }
    false
}

/// HTTP 413 错误时按字节预算剥离最老的图片（借鉴 jcode `emergency_strip_large_images`）
///
/// 当 provider 返回 413 Payload Too Large 时，往往是因为消息中累积了过多的 inline base64
/// 图片。此函数从最老的图片开始剥离，直到总字节低于 `byte_budget` 或没有图片可剥离。
///
/// 剥离的图片会被替换为文本标记 `[Image omitted during emergency context recovery...]`，
/// 保留消息结构完整性。
///
/// # 图片分类型策略（借鉴 jcode `image 分类型截断`）
///
/// - `Base64` 图片：计入 payload 字节预算，超限时优先剥离
/// - `Url` 图片：不计入 payload（provider 服务端拉取），**永不剥离**
///
/// 这样在剥离时能保留 URL 图片的视觉信息，仅移除占用 payload 的 Base64 图片。
///
/// # 参数
/// - `messages`: 消息列表（原地修改）
/// - `byte_budget`: 图片总字节预算（如 12MB）
///
/// # 返回
/// 被剥离的图片数量
pub fn emergency_strip_large_images(messages: &mut [ChatMessage], byte_budget: usize) -> usize {
    use sinocode_models::types::{ContentBlock, ImageSource, MessageContent};

    // 收集所有图片的总字节数（仅 Base64 计入，URL 视为 0）
    let total_image_bytes: usize = messages
        .iter()
        .flat_map(|m| match &m.content {
            MessageContent::Blocks(blocks) => blocks.iter().collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .filter_map(|b| match b {
            ContentBlock::Image { source } => match source {
                ImageSource::Base64 { data, .. } => Some(data.len()),
                ImageSource::Url { .. } => Some(0), // URL 不占 payload
            },
            _ => None,
        })
        .sum();

    if total_image_bytes <= byte_budget {
        return 0; // 未超预算，无需剥离
    }

    let mut stripped = 0usize;
    let mut bytes_freed = 0usize;
    let bytes_to_free = total_image_bytes.saturating_sub(byte_budget);

    // 从最老的消息开始剥离 Base64 图片（URL 图片永不剥离）
    for msg in messages.iter_mut() {
        if let MessageContent::Blocks(blocks) = &mut msg.content {
            for block in blocks.iter_mut() {
                if let ContentBlock::Image { source } = block {
                    let img_bytes = match source {
                        ImageSource::Base64 { data, .. } => data.len(),
                        ImageSource::Url { .. } => 0,
                    };
                    if img_bytes == 0 {
                        // URL 图片：跳过，永不剥离
                        continue;
                    }
                    // 剥离此 Base64 图片，替换为文本标记
                    *block = ContentBlock::Text {
                        text: "[Image omitted during emergency context recovery to fit provider payload limit]".to_string(),
                    };
                    stripped += 1;
                    bytes_freed += img_bytes;
                    if bytes_freed >= bytes_to_free {
                        return stripped;
                    }
                }
            }
        }
    }

    stripped
}

/// 图片类型计数（借鉴 jcode `count_images_by_type`）
///
/// 用于诊断和日志：统计消息列表中各类图片的数量与字节占用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageTypeCounts {
    /// Base64 图片数量
    pub base64_count: usize,
    /// Base64 图片总字节数
    pub base64_bytes: usize,
    /// URL 图片数量
    pub url_count: usize,
}

/// 统计消息列表中各类型图片的数量与字节占用（借鉴 jcode `count_images_by_type`）
///
/// 用于 emergency_strip_large_images 前后的诊断对比，观察剥离效果。
pub fn count_images_by_type(messages: &[ChatMessage]) -> ImageTypeCounts {
    use sinocode_models::types::{ContentBlock, ImageSource, MessageContent};

    let mut counts = ImageTypeCounts::default();
    for msg in messages {
        if let MessageContent::Blocks(blocks) = &msg.content {
            for block in blocks {
                if let ContentBlock::Image { source } = block {
                    match source {
                        ImageSource::Base64 { data, .. } => {
                            counts.base64_count += 1;
                            counts.base64_bytes += data.len();
                        }
                        ImageSource::Url { .. } => {
                            counts.url_count += 1;
                        }
                    }
                }
            }
        }
    }
    counts
}

/// 带选项的紧急图片剥离（借鉴 jcode `emergency_strip_large_images_with_options`）
///
/// 与 [`emergency_strip_large_images`] 的区别：
/// - `preserve_latest`: 为 true 时，保留最后一条 Base64 图片（即便超预算），
///   确保模型仍有当前视觉上下文。仅在剥离其他图片后仍未达标时才考虑剥离最新图片。
///
/// # 参数
/// - `messages`: 消息列表（原地修改）
/// - `byte_budget`: Base64 图片总字节预算
/// - `preserve_latest`: 是否保留最后一条 Base64 图片
///
/// # 返回
/// 被剥离的图片数量
pub fn emergency_strip_large_images_with_options(
    messages: &mut [ChatMessage],
    byte_budget: usize,
    preserve_latest: bool,
) -> usize {
    use sinocode_models::types::{ContentBlock, ImageSource, MessageContent};

    let counts = count_images_by_type(messages);
    if counts.base64_bytes <= byte_budget {
        return 0;
    }

    // 定位最后一条 Base64 图片的 (msg_idx, block_idx)
    let mut latest_base64: Option<(usize, usize)> = None;
    if preserve_latest {
        for (msg_idx, msg) in messages.iter().enumerate() {
            if let MessageContent::Blocks(blocks) = &msg.content {
                for (block_idx, block) in blocks.iter().enumerate() {
                    if let ContentBlock::Image { source } = block {
                        if matches!(source, ImageSource::Base64 { .. }) {
                            latest_base64 = Some((msg_idx, block_idx));
                        }
                    }
                }
            }
        }
    }

    let bytes_to_free = counts.base64_bytes.saturating_sub(byte_budget);
    let mut stripped = 0usize;
    let mut bytes_freed = 0usize;

    // 第一遍：剥离所有非"最新"的 Base64 图片
    for (msg_idx, msg) in messages.iter_mut().enumerate() {
        if let MessageContent::Blocks(blocks) = &mut msg.content {
            for (block_idx, block) in blocks.iter_mut().enumerate() {
                if let ContentBlock::Image { source } = block {
                    let img_bytes = match source {
                        ImageSource::Base64 { data, .. } => data.len(),
                        ImageSource::Url { .. } => 0,
                    };
                    if img_bytes == 0 {
                        continue;
                    }
                    // 跳过"最新 Base64 图片"（第一遍保留）
                    if preserve_latest && latest_base64 == Some((msg_idx, block_idx)) {
                        continue;
                    }
                    *block = ContentBlock::Text {
                        text: "[Image omitted during emergency context recovery to fit provider payload limit]".to_string(),
                    };
                    stripped += 1;
                    bytes_freed += img_bytes;
                    if bytes_freed >= bytes_to_free {
                        return stripped;
                    }
                }
            }
        }
    }

    // 第二遍：若仍未达标且 preserve_latest=true，剥离最新图片
    if preserve_latest && bytes_freed < bytes_to_free {
        if let Some((msg_idx, block_idx)) = latest_base64 {
            if let Some(msg) = messages.get_mut(msg_idx) {
                if let MessageContent::Blocks(blocks) = &mut msg.content {
                    if let Some(block) = blocks.get_mut(block_idx) {
                        if let ContentBlock::Image {
                            source: ImageSource::Base64 { data, .. },
                        } = block
                        {
                            let img_bytes = data.len();
                            *block = ContentBlock::Text {
                                text: "[Latest image omitted during emergency context recovery to fit provider payload limit]".to_string(),
                            };
                            stripped += 1;
                            // bytes_freed 用于诊断；更新累计释放字节数
                            // R14-DEEP-015: 修复笔误，原 `let _ = bytes_freed.wrapping_add(img_bytes)`
                            // 丢弃了计算结果导致 bytes_freed 未更新
                            bytes_freed = bytes_freed.wrapping_add(img_bytes);
                        }
                    }
                }
            }
        }
    }

    if stripped > 0 {
        tracing::debug!(
            "紧急图片剥离完成: stripped={}, bytes_freed={}, bytes_to_free={}",
            stripped,
            bytes_freed,
            bytes_to_free
        );
    }

    stripped
}

/// 紧急压缩：二分递减寻找能装进预算的 cutoff（借鉴 jcode `hard_compact`）
///
/// 当上下文超过 `CRITICAL_THRESHOLD_RATIO` (95%) 时，需要紧急压缩。
/// 借鉴 jcode 的二分递减算法：
///
/// 1. 从 `RECENT_TURNS_TO_KEEP` (10) 开始尝试
/// 2. 用 `safe_compaction_cutoff` 确保 tool_use/tool_result 配对安全
/// 3. 估算保留段的 token 数
/// 4. 如果超过预算，将 `turns_to_keep` 减半（下限 `MIN_TURNS_TO_KEEP` = 2）
/// 5. 重复直到找到第一个能装进预算的 cutoff，或达到下限
///
/// 与固定 `keep_recent=4` 的区别：
/// - 固定值在大上下文窗口下可能浪费预算（保留太少）
/// - 固定值在小上下文窗口下可能仍超限（保留太多）
/// - 二分递减自适应：先尝试保留更多，超限才递减
///
/// # 参数
/// - `messages`: 完整消息列表（含 system 消息）
/// - `token_budget`: 总 token 预算
///
/// # 返回
/// 建议的 cutoff 索引（`messages[..cutoff]` 丢弃，`messages[cutoff..]` 保留）。
/// 返回 0 表示无法压缩（消息太少或配对失败）。
pub fn hard_compact_with_binary_decrease(messages: &[ChatMessage], token_budget: usize) -> usize {
    // 过滤掉 system 消息，只对对话消息计算
    let conversation_messages: Vec<&ChatMessage> =
        messages.iter().filter(|m| m.role != "system").collect();
    let active_len = conversation_messages.len();

    // 边界检查
    if active_len <= MIN_TURNS_TO_KEEP {
        return 0;
    }

    // 起始保留轮数：不超过 active_len - 1
    let mut turns_to_keep = RECENT_TURNS_TO_KEEP.min(active_len.saturating_sub(1));

    // R16-DEEP-046: 将消息克隆移到循环外，避免每次迭代都克隆全部消息
    // （消息内容在循环中不变，只有 turns_to_keep/cutoff 变化）
    let active_slice: Vec<ChatMessage> =
        conversation_messages.iter().map(|m| (*m).clone()).collect();

    loop {
        // 计算初步 cutoff（在 conversation_messages 索引空间）
        let initial_cutoff = active_len.saturating_sub(turns_to_keep);

        // 应用 safe_compaction_cutoff 确保 tool_use/tool_result 配对
        // 注意：safe_compaction_cutoff 接收完整的 messages 切片，我们需要构造一个
        // 仅含对话消息的切片，然后在 active 索引空间内计算
        let safe_cutoff = safe_compaction_cutoff(&active_slice, initial_cutoff);

        if safe_cutoff == 0 && initial_cutoff > 0 {
            // 无法安全配对，尝试更大的 turns_to_keep（更小的 cutoff）
            if turns_to_keep >= active_len.saturating_sub(1) {
                return 0; // 已经保留最多仍无法配对
            }
            turns_to_keep = (turns_to_keep + 1).min(active_len.saturating_sub(1));
            continue;
        }

        // 估算保留段的 token 数
        let recent = &active_slice[safe_cutoff..];
        let recent_chars: usize = recent
            .iter()
            .map(|m| m.content.as_text().chars().count())
            .sum();
        let recent_tokens = approx_tokens_from_chars(recent_chars);

        if recent_tokens <= token_budget {
            // 找到合适的 cutoff，返回在原 messages 索引空间的等价位置
            // 由于 messages 可能含 system 消息在前，需要计算偏移
            let system_count = messages.len().saturating_sub(active_len);
            return system_count + safe_cutoff;
        }

        // 仍超预算，二分递减
        if turns_to_keep <= MIN_TURNS_TO_KEEP {
            // 已到下限，返回当前 safe_cutoff（即使仍超预算，至少不破坏配对）
            let system_count = messages.len().saturating_sub(active_len);
            return system_count + safe_cutoff;
        }

        turns_to_keep = (turns_to_keep / 2).max(MIN_TURNS_TO_KEEP);
    }
}

/// 安全压缩截止点（借鉴 jcode `safe_compaction_cutoff`）
///
/// 压缩时将消息分为两段：`[..cutoff]` 为待压缩（丢弃）的前缀，
/// `[cutoff..]` 为保留的近期后缀。若保留段中存在 `tool` 消息，
/// 其对应的 `assistant(tool_calls)` 也必须位于保留段内，否则 API 会因
/// tool_result 缺少配对的 tool_use 而返回 400 错误。
///
/// 本函数扫描保留段中所有 tool_result 的 tool_call_id，若其配对的
/// tool_use 落在被丢弃的前缀中，则将截止点向前移动（减小 cutoff），
/// 直到所有 tool_result 都能在保留段内找到配对的 tool_use。
/// 若无法完全配对（异常消息序列），返回 0 表示不压缩。
///
/// 与 `compact` 中原有的边界调整相比，此函数处理一般情形：
/// 保留段中可能有多个交错 tool_call/tool_result 对，均需成对保留。
pub fn safe_compaction_cutoff(messages: &[ChatMessage], initial_cutoff: usize) -> usize {
    let mut cutoff = initial_cutoff.min(messages.len());

    // 跟踪保留段中已见的 tool_use id 和缺失配对的 tool_result id
    let mut available_tool_ids: HashSet<String> = HashSet::new();
    let mut missing_tool_ids: HashSet<String> = HashSet::new();

    // 扫描保留段 [cutoff..]，收集 tool_use id 并标记缺少配对的 tool_result
    for msg in &messages[cutoff..] {
        if msg.role == "assistant" {
            if let Some(ref tcs) = msg.tool_calls {
                for tc in tcs {
                    available_tool_ids.insert(tc.id.clone());
                    missing_tool_ids.remove(&tc.id);
                }
            }
        } else if msg.role == "tool" {
            if let Some(ref tool_call_id) = msg.tool_call_id {
                if !available_tool_ids.contains(tool_call_id) {
                    missing_tool_ids.insert(tool_call_id.clone());
                }
            }
        }
    }

    if missing_tool_ids.is_empty() {
        return cutoff;
    }

    // 从 cutoff 向前回溯，逐步扩大保留段，直到所有 tool_result 都有配对
    for (idx, msg) in messages[..cutoff].iter().enumerate().rev() {
        if msg.role == "assistant" {
            if let Some(ref tcs) = msg.tool_calls {
                for tc in tcs {
                    available_tool_ids.insert(tc.id.clone());
                    missing_tool_ids.remove(&tc.id);
                }
            }
        } else if msg.role == "tool" {
            if let Some(ref tool_call_id) = msg.tool_call_id {
                if !available_tool_ids.contains(tool_call_id) {
                    missing_tool_ids.insert(tool_call_id.clone());
                }
            }
        }
        if missing_tool_ids.is_empty() {
            cutoff = idx;
            return cutoff;
        }
    }

    // 无法为所有 tool_result 找到配对的 tool_use，放弃压缩
    0
}

/// 按字节截断到最近的 UTF-8 字符边界（借鉴 jcode `truncate_str_boundary`）
///
/// 如果 `max_bytes` 落在多字节字符中间，向前回退到最近的字符边界，
/// 避免切坏 UTF-8 多字节字符（如中文、emoji）。
///
/// 返回安全截断点的字节偏移（可直接用于 `&s[..offset]`）。
pub fn content_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    // 向前找到最近的字符边界
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

/// 安全截断字符串到指定字节上限（不切坏 UTF-8 多字节字符）
///
/// 借鉴 jcode `truncate_str_boundary`：返回截断后的字符串切片。
/// 若 `max_bytes` 落在多字节字符中间，向前回退到最近的字符边界。
pub fn truncate_str_boundary(s: &str, max_bytes: usize) -> &str {
    let boundary = content_char_boundary(s, max_bytes);
    &s[..boundary]
}

/// 安全从尾部截取字符串（不切坏 UTF-8 多字节字符）
///
/// 借鉴 jcode `tail_str_boundary`：向后寻找字符边界。
/// 若 `len - max_bytes` 落在多字节字符中间，向后推进到下一个边界。
pub fn tail_str_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// 头尾保留风格截断（借鉴 MiMo-Code checkpoint.ts truncateVerbatimUserMsg）
///
/// 当内容超过 `head_ratio + tail_ratio` 预算时，保留头部 `head_ratio` 比例 +
/// 尾部 `tail_ratio` 比例，中间插入省略标记。适合截断用户输入、
/// 长文本等需要同时保留"开头意图"和"结尾关键细节"的场景。
///
/// # 参数
/// - `content`: 原始内容
/// - `total_budget`: 总预算字节数
/// - `head_ratio`: 头部保留比例（0.0-1.0），MiMo 默认 0.6
/// - `tail_ratio`: 尾部保留比例（0.0-1.0），MiMo 默认 0.3
/// - `elision_marker`: 中间省略标记
pub fn truncate_with_head_tail(
    content: &str,
    total_budget: usize,
    head_ratio: f64,
    tail_ratio: f64,
    elision_marker: &str,
) -> String {
    if content.len() <= total_budget {
        return content.to_string();
    }
    let head_bytes = content_char_boundary(content, ((total_budget as f64) * head_ratio) as usize);
    let tail_bytes = ((total_budget as f64) * tail_ratio) as usize;
    let tail_slice = tail_str_boundary(content, tail_bytes);
    let truncated = content.len().saturating_sub(head_bytes + tail_slice.len());
    format!(
        "{}\n\n{} (中间省略 {} 字符)\n\n{}",
        &content[..head_bytes],
        elision_marker,
        truncated,
        tail_slice,
    )
}

/// 软裁剪工具输出：保留头 + 尾，中间截断
///
/// 借鉴 MiMo-Code prune.ts SOFT_TRIM 策略：
/// 当输出 > SOFT_TRIM_THRESHOLD (4096) 时，保留头 SOFT_TRIM_KEEP_HEAD (1536)
/// + 尾 SOFT_TRIM_KEEP_TAIL (1536)，中间用截断标记替代。
pub(super) fn soft_trim_tool_output(content: &str) -> String {
    let head_bytes = content_char_boundary(content, MICROCOMPACT_SOFT_HEAD);
    let tail_slice = tail_str_boundary(content, MICROCOMPACT_SOFT_TAIL);
    let truncated = content.len().saturating_sub(head_bytes + tail_slice.len());
    format!(
        "{}\n\n... [中间 {} 字符已省略，保留头尾各 {} 字符] ...\n\n{}",
        &content[..head_bytes],
        truncated,
        MICROCOMPACT_SOFT_HEAD,
        tail_slice,
    )
}

/// 硬截断工具输出：保留头一半 + 尾四分之一
///
/// 借鉴 jcode `emergency_truncated_tool_result`：
/// 当输出极端膨胀（>12KB）时，保留 max/2 头部 + max/4 尾部，
/// 确保 LLM 既能看到关键开头（如错误栈起始、JSON 结构头），
/// 也能看到结尾（如最后一个错误、返回码、汇总行）。
pub(super) fn hard_truncate_tool_output(content: &str, max_chars: usize) -> String {
    let keep_head = max_chars / 2;
    let keep_tail = max_chars / 4;
    let head_bytes = content_char_boundary(content, keep_head);
    let tail_slice = tail_str_boundary(content, keep_tail);
    let truncated = content.len().saturating_sub(head_bytes + tail_slice.len());
    format!(
        "{}\n\n... [中间 {} 字符因紧急压缩被截断] ...\n\n{}",
        &content[..head_bytes],
        truncated,
        tail_slice,
    )
}

/// 微压缩工具输出（三级分级策略）
///
/// Phase 1 精细化（替代旧版简单截断），借鉴 jcode + MiMo-Code：
///
/// 1. **结构化工具输出永不压缩**（read_file/log/diff/search 等）——
///    TOOL_OUTPUT_SKIP_MARKERS 保护，含 optimize 后重写的 "[META:"。
///    R35 已验证：这些输出格式紧凑且 LLM 依赖 META 元信息决策，
///    一旦压缩丢失 total_lines/status 会导致重复 read_file。
///
/// 2. **短输出（< 2KB）**：完全跳过，零开销。
///
/// 3. **中等输出（2KB - 12KB）**：软裁剪（借鉴 MiMo SOFT_TRIM），
///    保留头 1536 + 尾 1536 字符。错误栈的函数签名在头几行、
///    根因错误在尾几行，这两段对 LLM 诊断最关键。
///
/// 4. **长输出（> 12KB）**：硬截断（借鉴 jcode emergency_truncated），
///    保留 max/2 头 + max/4 尾。确保 JSON/表格头部结构可见、
///    汇总行/退出码可见，中间重复数据丢弃。
///
/// 旧版只有"截断到 12000 字符"，瞬间完成但丢失尾部关键信息。
/// 新版在不同压力级别给出不同保真度。
pub(super) fn microcompact_tool_output(content: &str) -> String {
    // 第一层保护：结构化工具输出永不压缩
    for marker in ContextManager::TOOL_OUTPUT_SKIP_MARKERS {
        if content.contains(marker) {
            return content.to_string();
        }
    }

    // v1.0.402 缓存修复：已是 soft/hard 压缩产物的消息必须字节冻结。
    // 旧实现两个非幂等缺陷（实测日志每轮出现"微压缩 2 字符"改写）：
    //   ① soft_trim 的输出（~3.1KB）下一轮仍落在 2KB-12KB 区间，再次 soft_trim
    //      时标记里的"中间 N 字符"随上一轮输出长度变化（4 位数变 2 位数），
    //      消息字节每轮都变 → 其后全部历史的前缀缓存逐轮击穿；
    //   ② hard_truncate 的输出（~9KB）下一轮落入 soft 区间被二次裁剪成 ~3KB，
    //      既超出设计意图丢信息，又继续逐轮改写。
    // 两种标记均出现在消息中部，正常工具输出不会自然包含这些中文片段。
    if content.contains(SOFT_TRIMMED_MARKER) || content.contains(HARD_TRIMMED_MARKER) {
        return content.to_string();
    }

    let len = content.len();

    // 二级：短输出完全跳过
    if len < MICROCOMPACT_SKIP_THRESHOLD {
        return content.to_string();
    }

    // 三级：中等输出 → 软裁剪（头尾各 1536）
    if len < MICROCOMPACT_HARD_MAX {
        return soft_trim_tool_output(content);
    }

    // 四级：长输出 → 硬截断（max/2 头 + max/4 尾）
    hard_truncate_tool_output(content, MICROCOMPACT_HARD_MAX)
}
