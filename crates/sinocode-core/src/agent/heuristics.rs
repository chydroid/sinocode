// =============================================================================
// SinoCode Core - Agent 启发式判定与解析辅助函数
// =============================================================================
// P4 模块拆分时从 `agent/mod.rs` 机械外移：纯函数/常量，无状态。
// 所需的类型与工具函数仍由父模块提供，统一经 `use super::*` 引入。

use super::*;

// 任务复杂度枚举定义在 `agent_runtime`（与子代理侧的同名枚举是两套，
// 语义与档位一致但归属不同；这里用主运行时这份）。
use crate::agent_runtime::TaskComplexity;

/// v1.0.436 P1：从流式增量中提取思考内容（**两个并列来源**）。
///
/// 背景（2026-10-06 会话实证）：71 次推理中 56 次 `InferenceComplete.content`
/// 为空，而 `completion_tokens` 高达 677~1466 —— 模型明明输出了大量内容，
/// UI 却几乎看不到任何思考。根因是本函数原先只读 `delta.thinking`，
/// 而 DeepSeek 系模型（dots3-note-prev / space-bunny-alpha，经 Ecloud 等
/// 聚合平台）的推理内容走 `delta.reasoning_content`
/// （原始 JSON 的 `reasoning` 字段由 serde `alias` 并入），两者是**并列**字段，
/// 于是这类模型的思考被整体丢弃。
///
/// 优先级：`thinking` 优先（扩展思考模式的规范字段），缺失时回落
/// `reasoning_content`。两者皆无则返回 `None`（该增量不含思考）。
pub(super) fn extract_stream_thinking(
    delta: &sinocode_models::types::DeltaMessage,
) -> Option<String> {
    match (delta.thinking.as_ref(), delta.reasoning_content.as_ref()) {
        (Some(t), _) => Some(t.clone()),
        (None, Some(r)) => Some(r.clone()),
        (None, None) => None,
    }
}

/// `max_consecutive_no_content_iterations` 的默认值（供 serde 属性使用）。
///
/// 用户规则（2026-12-17）：自动切换模型只允许两类原因——
/// ① 原模型无法提供服务（认证失败 / HTTP 429 / 连通性故障 / 模型不可用）；
/// ② 连续 **64** 次迭代无实质产出。
///
/// 旧默认 8 会把仍在正常推进的思考型模型过早换掉（实测 qwen4-max 在第 8 次
/// 「仅思考/重复工具调用」迭代就被切到 deepseek-v4.1-flash），因此本字段的
/// 阈值只作为「真正卡死」的兜底，不再承担快速止损。
pub(super) fn default_max_consecutive_no_content_iterations() -> u64 {
    64
}

/// 历史默认 `max_consecutive_no_content_iterations = 8`（至 v1.0.665）。
///
/// 与 [`LEGACY_MAX_LOW_OUTPUT_ITERATIONS`] 同因：GUI/CLI 保存配置时会把整份
/// `AgentLoopConfig` 写回文件，serde 的 `default` 只对缺失键生效，旧的 8 会
/// 一直覆盖新默认。配置加载时据此做一次内存迁移（见
/// `AgentLoopConfig::migrate_legacy_no_content_threshold`）。
pub(super) const LEGACY_MAX_CONSECUTIVE_NO_CONTENT_ITERATIONS: u64 = 8;

/// Think-only 连续「无推进」轮数达到该值后开始静默注入递进提示。
///
/// 用户规则（2026-12-04 / 2026-12-17）：第 4 轮开始提醒、第 5..12 轮继续
/// 提醒，力度逐级提升；这些提醒只作为内部 system 消息注入，**不向用户显示
/// 黄字**。第 13 轮起改为可见强指令（要求落地动作），连续复述到
/// [`THINK_ONLY_HARD_STOP_ROUNDS`] 才红字终止。
pub(super) const THINK_ONLY_FIRST_REMINDER: u32 = 4;

/// Think-only 递进提醒的上限轮数（4..=12 静默递进，13 轮起改为可见强指令）。
///
/// 用户规则（2026-12-17）：纯思考只要有新增内容就不算空转，只有**反复复述**
/// 才算。因此 12 轮之后不再终止任务，而是改为每轮注入「必须落地行动」的
/// 强指令；真正的止损交给 [`THINK_ONLY_HARD_STOP_ROUNDS`]。
pub(super) const THINK_ONLY_MAX_RECOVERY_RETRIES: u32 = 12;

/// 纯思考连续「复述」达到该轮数才止损（4 倍于提醒上限）。
///
/// 旧实现在第 13 轮就红字终止，把仍在推进的强模型（多轮长推理、每轮都有
/// 新结论）一并打断。新口径只认「本轮推理在复述更早的推理」；只要出现一轮
/// 新增推理，计数立即清零。40 轮逐字/近似复述已经不可能是在推进任务。
pub(super) const THINK_ONLY_HARD_STOP_ROUNDS: u32 = 40;

/// 低产出只读空转的止损倍数：提醒阈值 × 该倍数才止损。
///
/// 默认 16 轮只提醒 + 强制行动，64 轮仍无任何新目标/新信息才止损——与
/// 「连续 64 次无正文迭代」同一量级，避免把"探索得慢"当成"卡死"。
pub(super) const LOW_OUTPUT_STOP_MULTIPLIER: u64 = 4;

/// Recovery prompt for a non-final assistant step.
///
/// Pure reasoning-only responses are handled differently from incomplete
/// user-facing text: the former may need more thought, while the latter should
/// continue from the partial answer without being pushed prematurely to tools.
pub(super) fn think_only_recovery_prompt(
    retry_number: u32,
    reasoning_only: bool,
) -> Option<&'static str> {
    // 前 3 轮完全静默：给模型足够的自由完成多轮推理/审查。
    if !(THINK_ONLY_FIRST_REMINDER..=THINK_ONLY_MAX_RECOVERY_RETRIES).contains(&retry_number) {
        return None;
    }

    if reasoning_only {
        match retry_number {
            // 4..=6：轻提醒——允许继续推理，只要求聚焦、别复述。
            4..=6 => Some(
                "轻提醒：复杂任务可以继续必要推理，但请保持聚焦——记录已完成的分析，只围绕尚未解决的关键问题继续，避免重复已有推导。",
            ),
            // 7..=9：中提醒——要求明确剩余问题并收敛。
            7..=9 => Some(
                "提醒升级：你已连续多轮只有思考。请先明确当前尚未解决的具体问题，只推进其中一个；若关键判断已经足够，请给出阶段性结论或执行下一项必要操作。",
            ),
            // 10..=12：强提醒——要求立刻收口。
            _ => Some(
                "强烈提醒：连续多轮纯思考已明显拖慢任务。请立即停止重复分析，保留已有结论，只做一个最小的下一步（给出结论、调用工具或说明真实阻碍）。",
            ),
        }
    } else {
        match retry_number {
            // 4..=6：不完整正文——从断点续写。
            4..=6 => Some(
                "你的上一轮答复尚未完成。请从已有内容继续，补全缺失部分；如果只是描述了待执行动作，请现在调用对应工具，不要重做已完成的分析。",
            ),
            7..=9 => Some(
                "你已连续多轮未完成答复。请只补全最关键的一段，然后给出阶段性结论或执行下一项必要操作；不要从头重写。",
            ),
            _ => Some(
                "多次未完成答复已影响任务推进。请立即基于现有内容收口：给出可交付结论，或调用工具完成一个明确的小步骤。",
            ),
        }
    }
}

/// 精确重复的覆盖率阈值：本轮 8-gram 有多大比例在此前推理中出现过。
///
/// 用覆盖率而不是 Jaccard：模型被压缩思考预算后，本轮推理往往是上一轮的截断
/// 子集，Jaccard 会因为并集变大而偏低，覆盖率则能稳定识别「几乎逐句复述」。
///
/// 注意它**只抓近似逐字重复**。2026-12-02 18:13 GUI 会话实测：连续 6 轮各约
/// 5.5 万字符、都在重写同一份方案（difflib 字符重合度 0.93–0.96），但精确
/// 8-gram 覆盖率只有 0.19–0.42——模型会改写措辞和语序。因此长推理还需要下面的
/// 字符分布重合度作为第二判据，不能只靠本阈值。
pub(super) const THINK_ONLY_REPEAT_SIMILARITY: f32 = 0.70;

/// 单轮纯思考推理达到该字符数，视为已把方案整段写进推理预算（过度分析）。
///
/// 上述会话每轮推理约 5.5 万字符，其中很大比例是直接在思考区起草完整实现，
/// 推理被输出上限截断后没有余量再产生正文或工具调用。达到该量级时，恢复提示
/// 必须直接要求「落地最小实现」，而不是继续鼓励分析。
pub(crate) const THINK_ONLY_OVERTHINK_CHARS: usize = 20_000;

/// 触发「字符分布重合」判据的最小推理长度。
///
/// 短推理的字符分布天然受话题词汇影响（实测不同工具轮的 1–3k 字符推理互相
/// 也能到 0.8+），只有长推理上的字符分布重合才足以说明「还在复述同一方案」。
pub(super) const THINK_ONLY_LONG_REASONING_CHARS: usize = 8_000;

/// 长推理的字符分布重合度阈值（difflib quick_ratio 口径）。
///
/// 上述会话相邻长推理为 0.95–0.97；同一任务但已进入不同阶段的 2.5 万字符推理
/// 只有 0.62。取 0.90 可以区分「重写同一份方案」与「进入下一步」。
pub(super) const THINK_ONLY_CHAR_DISTRIBUTION_SIMILARITY: f32 = 0.90;

/// 回溯纯思考轮次的上限（用于判断重复/过度分析）。
pub(super) const THINK_ONLY_STALLED_HISTORY: usize = 8;

/// 进入强制落地模式后，扩展思考预算的上限（token）。
///
/// 重复/过度分析时把单轮思考压到该预算，保证输出窗口里一定有余量产生工具
/// 调用或可见正文；任务正常推进（出现工具调用/正文）后自动恢复原预算。
pub(super) const THINK_ONLY_RETRY_THINKING_BUDGET: u32 = 4_096;

/// 进入强制落地模式后，单轮请求的最大输出 token 上限。
///
/// 这是供应商无关的最后一道保险：部分 OpenAI 兼容网关既不消费
/// `thinking.budget_tokens`，也不支持 `reasoning_effort`，无法从请求参数上压缩
/// 推理。把 `max_tokens` 夹到该值后，单轮最多只能产出约 2.4 万 token，
/// 2026-12-02 会话那种 5.5 万字符级的整段推理会被截断，单轮耗时从约 2 分钟
/// 降到几十秒；同时仍留出足够空间写最小实现，不会把 `write_file` 参数截断。
pub(crate) const THINK_ONLY_RETRY_MAX_OUTPUT_TOKENS: u32 = 24_576;

/// 推理文本归一化：小写，非字母数字/CJK 一律折叠成单个空格。
fn normalize_reasoning_text(text: &str) -> String {
    // 按字符数而不是字节数封顶：中文推理一个字符占 3 字节，按字节封顶会让
    // 5 万余字符的推理只比较到前 2 万字符，容易漏掉后半段的新增内容。
    const MAX_CHARS: usize = 64_000;
    let mut out = String::with_capacity(text.len().min(MAX_CHARS * 2));
    let mut count = 0usize;
    let mut last_space = true;
    for ch in text.chars() {
        let c = ch.to_ascii_lowercase();
        let keep = c.is_ascii_alphanumeric() || c == '_' || is_cjk_char(c);
        if keep {
            out.push(c);
            last_space = false;
            count += 1;
        } else if !last_space {
            out.push(' ');
            last_space = true;
            count += 1;
        }
        if count >= MAX_CHARS {
            break;
        }
    }
    out
}

fn is_cjk_char(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

/// FNV-1a 64 位哈希（不依赖随机种子，跨进程稳定）。
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 单轮推理的字符 8-gram 集合（有界，避免超长推理拖垮比较开销）。
fn reasoning_shingle_set(text: &str) -> std::collections::HashSet<u64> {
    const MAX_CHARS: usize = 48_000;
    const SHINGLE: usize = 8;
    let normalized = normalize_reasoning_text(text);
    let chars: Vec<char> = normalized.chars().take(MAX_CHARS).collect();
    let mut set = std::collections::HashSet::new();
    if chars.len() < SHINGLE {
        if !normalized.is_empty() {
            set.insert(fnv1a_64(normalized.as_bytes()));
        }
        return set;
    }
    let mut buf = [0u8; SHINGLE * 4];
    for window in chars.windows(SHINGLE) {
        let mut n = 0;
        for &c in window {
            let len = c.len_utf8();
            c.encode_utf8(&mut buf[n..n + len]);
            n += len;
        }
        set.insert(fnv1a_64(&buf[..n]));
    }
    set
}

/// 本轮推理相对「更早轮次」的覆盖率：本轮 shingle 中已在此前出现过的比例。
fn reasoning_overlap_with_prior(
    prior_sets: &[&std::collections::HashSet<u64>],
    current: &std::collections::HashSet<u64>,
) -> f32 {
    if current.is_empty() {
        return 0.0;
    }
    let mut prior = std::collections::HashSet::new();
    for set in prior_sets {
        prior.extend(set.iter().copied());
    }
    if prior.is_empty() {
        return 0.0;
    }
    current.intersection(&prior).count() as f32 / current.len() as f32
}

/// 两段文本的字符分布重合度（difflib `quick_ratio` 同口径）。
///
/// 排序后双指针求字符多重集交集：`2 * 交集 / 总字符数`。对长文本，它衡量的是
/// 「用词/字符分布是否几乎相同」，能抓住改写语序后的同方案复述；精确 8-gram
/// 覆盖率对这种改写不敏感。
fn char_distribution_similarity(a: &str, b: &str) -> f32 {
    let na = normalize_reasoning_text(a);
    let nb = normalize_reasoning_text(b);
    let total = na.chars().count() + nb.chars().count();
    if total == 0 {
        return 0.0;
    }
    let mut ca: Vec<char> = na.chars().collect();
    let mut cb: Vec<char> = nb.chars().collect();
    ca.sort_unstable();
    cb.sort_unstable();
    let (mut i, mut j, mut matched) = (0usize, 0usize, 0usize);
    while i < ca.len() && j < cb.len() {
        match ca[i].cmp(&cb[j]) {
            std::cmp::Ordering::Equal => {
                matched += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    2.0 * matched as f32 / total as f32
}

/// 收集消息尾部连续「无正文、无工具调用」的纯思考推理文本（最新在前）。
///
/// 用户消息是轮次边界，不能把上一轮尾巴上的推理算进本轮停滞计数；恢复提示
/// 以 system 注入，会自然跳过。最新一条纯思考轮若没有推理文本，则无从判断，
/// 返回空列表（调用方按「有推进/无法判定」保守处理）。
fn think_only_tail_texts(messages: &[ChatMessage]) -> Vec<&str> {
    let mut texts: Vec<&str> = Vec::new();
    for m in messages.iter().rev() {
        if m.role == "user" {
            break;
        }
        if m.role != "assistant" {
            continue;
        }
        let has_tools = m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty());
        let has_visible = !m.content.as_text_cow().trim().is_empty();
        if has_tools || has_visible {
            break;
        }
        let Some(reasoning) = m
            .reasoning_content
            .as_deref()
            .filter(|r| !r.trim().is_empty())
        else {
            break;
        };
        texts.push(reasoning);
        if texts.len() >= THINK_ONLY_STALLED_HISTORY {
            break;
        }
    }
    texts
}

/// 第 `i` 轮推理（`texts` 最新在前）是否在复述更早的某一轮。
///
/// 两条重复判据：
/// 1. 精确 8-gram 覆盖率——近乎逐字复述；
/// 2. 长推理的字符分布重合——改写措辞/语序后仍在复述同一方案
///    （与紧邻的上一轮比较；实测相邻轮 0.95+，跨阶段 0.62）。
fn think_only_round_repeats(
    texts: &[&str],
    sets: &[std::collections::HashSet<u64>],
    i: usize,
) -> bool {
    if i + 1 >= texts.len() {
        // 没有更早的纯思考轮可比：按「有新增内容」处理。
        return false;
    }
    let prior: Vec<&std::collections::HashSet<u64>> = sets[i + 1..].iter().collect();
    reasoning_overlap_with_prior(&prior, &sets[i]) >= THINK_ONLY_REPEAT_SIMILARITY
        || (texts[i].chars().count() >= THINK_ONLY_LONG_REASONING_CHARS
            && char_distribution_similarity(texts[i], texts[i + 1])
                >= THINK_ONLY_CHAR_DISTRIBUTION_SIMILARITY)
}

fn think_only_shingle_sets(texts: &[&str]) -> Vec<std::collections::HashSet<u64>> {
    texts.iter().map(|t| reasoning_shingle_set(t)).collect()
}

/// 从消息尾部回看纯思考轮，返回 `(连续无推进轮数, 本轮是否过度分析)`。
///
/// 只看「无正文、无工具调用」的连续 assistant 轮；遇到任何带工具调用或正文的
/// assistant 即停止（那是真实推进点）。判断「无推进」有两条独立依据：
/// 1. 本轮推理过长（超过 [`THINK_ONLY_OVERTHINK_CHARS`]）——方案被整段写进
///    推理预算，输出窗口可能已无余量产生工具调用；
/// 2. 本轮推理大部分内容在此前几轮已出现过（近似逐字，或长推理的字符分布
///    与上一轮高度重合）——只是在复述同一份方案。
///
/// 只有**连续**满足（从最新一轮往回数）才计入 `stalled_rounds`；中途出现一轮
/// 有新增内容的推理即停止计数。这样复杂任务里多轮**有推进**的思考不会被误判。
pub(super) fn think_only_progress_signal(messages: &[ChatMessage]) -> (u32, bool) {
    let texts = think_only_tail_texts(messages);
    let Some(current) = texts.first().copied() else {
        return (0, false);
    };
    let sets = think_only_shingle_sets(&texts);
    let mut stalled_rounds = 0u32;
    for i in 0..texts.len() {
        let overthink = texts[i].chars().count() >= THINK_ONLY_OVERTHINK_CHARS;
        if overthink || think_only_round_repeats(&texts, &sets, i) {
            stalled_rounds += 1;
        } else {
            break;
        }
    }
    let overthought = current.chars().count() >= THINK_ONLY_OVERTHINK_CHARS;
    (stalled_rounds, overthought)
}

/// 尾部纯思考轮中，从最新一轮往回数「内容重复」的连续轮数（**不看过度分析**）。
///
/// 与 [`think_only_progress_signal`] 的差别：推理长本身不算停滞——大规模代码
/// 审查确实可能需要多轮长推理。只有「本轮在复述更早的推理」才说明没有新增
/// 结论，才应累加恢复计数。
///
/// 返回 0 表示本轮没有复述更早的推理；调用方还须排除「以行动意图收尾」的
/// 空转轮（见 `step_decide`），再决定是否重置 Think-only 计数。单轮纯思考
/// 没有可比较的历史，同样返回 0，避免第一轮就被计为停滞。
pub(super) fn think_only_repeat_streak(messages: &[ChatMessage]) -> u32 {
    let texts = think_only_tail_texts(messages);
    let sets = think_only_shingle_sets(&texts);
    let mut streak = 0u32;
    for i in 0..texts.len() {
        if think_only_round_repeats(&texts, &sets, i) {
            streak += 1;
        } else {
            break;
        }
    }
    streak
}

/// 本轮（最新一条 assistant）推理是否带来**新增内容**（未复述更早的推理）。
///
/// 用户规则（2026-12-17）：纯思考只要有推进就不算空转，只有"无效地反复思考"
/// 才算。低产出守卫同样按这个口径判定——工具调用轮若推理确有新增结论，即使
/// 全是只读工具、正文很短，也不应计入空转。
///
/// 返回 `false` 表示：没有推理文本，或在窗口内复述了更早的某一轮（近似逐字，
/// 或长推理的字符分布高度重合）。
pub(super) fn reasoning_has_new_content(messages: &[ChatMessage]) -> bool {
    let mut texts: Vec<&str> = Vec::new();
    for m in messages.iter().rev() {
        if m.role == "user" {
            break;
        }
        if m.role != "assistant" {
            continue;
        }
        match m
            .reasoning_content
            .as_deref()
            .filter(|r| !r.trim().is_empty())
        {
            Some(reasoning) => {
                texts.push(reasoning);
                if texts.len() >= THINK_ONLY_STALLED_HISTORY {
                    break;
                }
            }
            // 当前轮（最新一条 assistant）没有推理文本：无从判定新增内容。
            None if texts.is_empty() => return false,
            // 更早的轮次没有推理文本：比较窗口到此为止。
            None => break,
        }
    }
    if texts.is_empty() {
        return false;
    }
    let sets = think_only_shingle_sets(&texts);
    !think_only_round_repeats(&texts, &sets, 0)
}

/// 本次推理是否属于「纯思考轮」：有 reasoning、无可见正文、无工具调用。
///
/// run_loop 用它把纯思考从「无正文迭代数 / 600s 墙钟」守卫中豁免，交给
/// step_decide 的 4..12 递进提醒与第 13 轮上限统一管理。必须同时「无工具
/// 调用」：工具调用轮常常也带 reasoning，若只看 reasoning + 空正文，病态
/// 工具循环会被误当作纯思考放过。
pub(super) fn is_thinking_only_round(
    had_thinking: bool,
    tool_call_count: usize,
    content: Option<&str>,
) -> bool {
    had_thinking && tool_call_count == 0 && content.map(|c| c.trim().is_empty()).unwrap_or(true)
}

/// 当前轮助手消息是否真的携带了非空推理文本。
///
/// `last_inference_had_thinking` 只表示流里出现过思考增量；若思考最终为空、
/// 未落进消息历史，[`think_only_repeat_streak`] 会因为没有可比较文本而返回 0。
/// 若把 0 一律当作「有进展」，计数会每轮重置为 1，13 轮上限永远够不到，形成
/// 无提醒、无硬停的死循环。只有历史里确有推理文本时，才允许按进展重置。
pub(super) fn think_only_current_has_reasoning(messages: &[ChatMessage]) -> bool {
    messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .and_then(|m| m.reasoning_content.as_deref())
        .is_some_and(|r| !r.trim().is_empty())
}

/// 尾部纯思考轮中是否已出现「过度分析」轮（供请求侧压缩思考预算）。
///
/// 与 [`think_only_progress_signal`] 不同，本函数一旦在尾部连续纯思考轮里发现
/// 过长推理就返回 true，**直到出现带正文或工具调用的推进消息才解除**。这样压缩
/// 后的下一轮即使变短，也不会立刻恢复全量思考预算、再次烧掉两分钟。
pub(super) fn last_assistant_overthought(messages: &[ChatMessage]) -> bool {
    for m in messages.iter().rev() {
        // 轮次边界：上一轮的过度分析不应影响本轮请求预算。
        if m.role == "user" {
            return false;
        }
        if m.role != "assistant" {
            continue;
        }
        let has_tools = m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty());
        let has_visible = !m.content.as_text_cow().trim().is_empty();
        if has_tools || has_visible {
            return false;
        }
        if m.reasoning_content
            .as_deref()
            .is_some_and(|r| r.chars().count() >= THINK_ONLY_OVERTHINK_CHARS)
        {
            return true;
        }
    }
    false
}

/// 请求投影：剥离尾部连续纯思考轮的历史 `reasoning_content`，只保留最新一轮。
///
/// **为什么**：推理模型的思考会被 provider 原样写回下一次请求（OpenAI 兼容
/// 路径 `reasoning_content`、Anthropic thinking 块）。空转会话里这等于每轮都
/// 把自己此前 5 万字的方案再喂回去，模型看到「上一轮已经想得这么完整」后继续
/// 在同一份方案上复述——这是 2026-12-02 18:13 会话 14 分钟不落地的放大器。
///
/// **保留最新一轮**：最新推理仍可能是有效方案；全删会让模型从零重推，反而更慢。
/// 只删更早的重复副本，既打断复述循环，又不丢掉当前计划。
///
/// 只在已判定停滞时调用（见 [`think_only_progress_signal`]）；带正文或工具调用的
/// 助手消息一律保留，Anthropic 多轮工具调用所需的 thinking 块也因 `has_tools`
/// 判断而不受影响。返回被剥离的轮数，供日志取证。
pub(super) fn strip_stalled_reasoning(messages: &mut [ChatMessage]) -> usize {
    let mut kept_latest = false;
    let mut stripped = 0usize;
    for m in messages.iter_mut().rev() {
        // 用户消息是轮次边界，不得跨轮删除。
        if m.role == "user" {
            break;
        }
        if m.role != "assistant" {
            continue;
        }
        let has_tools = m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty());
        let has_visible = !m.content.as_text_cow().trim().is_empty();
        if has_tools || has_visible {
            break;
        }
        let has_reasoning = m
            .reasoning_content
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty());
        if !has_reasoning {
            break;
        }
        if !kept_latest {
            kept_latest = true;
            continue;
        }
        m.reasoning_content = None;
        m.thinking_signature = None;
        stripped += 1;
        if stripped >= THINK_ONLY_STALLED_HISTORY {
            break;
        }
    }
    stripped
}

/// 过度分析/重复推理时的恢复提示：直接要求落地动作，而不是继续鼓励思考。
///
/// 与 [`think_only_recovery_prompt`] 的分工：后者用于「推理仍可能是有效推进」
/// 的普通纯思考轮（轻提醒、逐步升级）；本函数用于已判定停滞的轮次，文案禁止
/// 继续分析并要求立即调用工具，把「想清楚」转成「写下来再迭代」。
pub(super) fn think_only_action_prompt(retry_number: u32) -> Option<&'static str> {
    // 与普通提醒同一节奏：前 3 轮静默，4..=12 递进；13 轮起由调用方注入
    // `think_only_hard_directive`。
    if !(THINK_ONLY_FIRST_REMINDER..=THINK_ONLY_MAX_RECOVERY_RETRIES).contains(&retry_number) {
        return None;
    }
    match retry_number {
        4..=6 => Some(
            "（系统提示）上一轮只产生了思考，没有可见答复或工具调用。请不要再把方案继续写在思考里：立即调用一个具体工具推进任务；若还需要落方案，先用 edit_file（content 参数）写出最小可运行骨架，再用 edit_file 局部迭代完善。",
        ),
        7..=9 => Some(
            "（系统提示）连续多轮纯思考且内容重复，任务没有推进。现在禁止继续重复分析：立即调用工具（edit_file：content 整体写入或 old_str/new_str 局部编辑），把已经确定的部分落成最小实现，只做下一步最小改动，之后再增量推进。",
        ),
        _ => Some(
            "（系统提示）连续多轮纯思考仍无推进。请立即执行一个明确的工具动作（edit_file / read_file / run_command）或给出可交付结论；不要再输出纯分析，也不要重复既有方案。若确实存在外部阻碍，请用一句话说明。",
        ),
    }
}

/// 纯思考超过提醒上限（第 13 轮起）的可见强指令：必须落地行动，不再只是提醒。
///
/// 用户规则（2026-12-17）：多轮空转本身已经有提醒，继续下去要的是「强制采取
/// 行动」，而不是终止任务。文案只约束本轮动作，不结束 turn、不改权限。
pub(super) fn think_only_hard_directive(rounds: u32) -> String {
    format!(
        "（系统强指令）你已连续 {rounds} 轮只有思考、没有可见答复或工具调用。\
         现在必须落地一个动作，二选一：\n\
         ① 调用工具推进任务（edit_file 写入最小改动 / run_command 验证 / todo_write 落清单后立即执行）；\n\
         ② 给出可交付的最终结论（含已确认证据与未确认项），结束本轮任务。\n\
         不要再输出纯分析，也不要重复既有方案；若确有外部阻碍，用一句话说明阻碍与建议。"
    )
}

/// `max_low_output_iterations` 的默认值（供 serde 属性使用）。
///
/// v1.0.352：从 16 提至 64，想给复杂任务足够探索时间。
///
/// **v1.0.603 回调至 16**：实证 64 这个值配上"只读轮判定口径"等于永不触发。
/// 2026-11-27 GUI 会话 17:30–17:43 共 94 次工具调用、**0 次文件改动**（34 次
/// git status），按旧口径重放最长连续低产出只有 26 轮 —— 够不到 64 的硬停，
/// 也够不到 32 轮的 stage-0 提示，26 分钟里零干预。同一会话的收敛提示
/// （churn）出现时模型立刻止住了重复读取（"我直接停止重复读取，基于已有信息
/// 做决定"），说明模型接收这类信号是有效的，缺的只是**信号本身**。
///
/// 16 的依据：合法探索（读 4~5 段大文件 + 少量命令）不会连续 16 轮既无写入
/// 又无正文；超过 16 轮无产出在任何真实任务里都已是打转。stage-0 提示因此
/// 落在第 8 轮（`max/2`），比 64 时的第 32 轮早得多，且仍可由
/// `max_consecutive_no_content_iterations` 等其余守卫兜底。
pub(super) fn default_max_low_output_iterations() -> u64 {
    16
}

/// v1.0.352–v1.0.602 期间 `max_low_output_iterations` 的默认值。
///
/// 用户 `config.toml` 里显式写下的 64 多半是旧版默认被持久化的结果，会覆盖
/// v1.0.603 起的新默认 16。配置加载时据此做一次内存迁移（见
/// `AgentLoopConfig::migrate_legacy_low_output_threshold`），避免旧配置让
/// 低产出硬停重新退化成「永不触发」。
pub(super) const LEGACY_MAX_LOW_OUTPUT_ITERATIONS: u64 = 64;

/// `no_mutation_stall_secs` 的默认值（供 serde 属性使用）。
///
/// 「任务要求落盘、但一直只读探索」的墙钟阈值。2026-12-05 21:26 会话实证：
/// 模型在 40 分钟内读了 118 次文件（同一文件 38 次）、0 次写操作，期间既有
/// 只读成功工具刷新墙钟，又有 `todo_write` 清零计数，所有停滞守卫都被绕开。
/// 取 10 分钟：正常实现任务在首次落笔前不会连续只读这么久；达到阈值先注入
/// 一次可见警告，达到两倍再走模型恢复/止损。
pub(super) fn default_no_mutation_stall_secs() -> u64 {
    600
}

/// `no_content_wall_clock_timeout_secs` 的默认值（供 serde 属性使用）
pub(super) fn default_no_content_wall_clock_timeout_secs() -> u64 {
    600
}

/// `thinking_only_timeout_secs` 的默认值（供 serde 属性使用）
///
/// v1.0.460：从 60 恢复为 180。60 是 v1.0.157 一次批量改动中误改的——GUI 设置页
/// 文案与输入框回退值、本文件多处注释均写「默认 180 秒」，三方不一致导致
/// 用户按 180 认知使用、运行时却按 60 生效：推理模型（如 glm-5.3-flash）在
/// 复杂任务上连续思考 60s 属正常产出，却被误判中断、丢弃全部思考进度后重来
/// （2026-10-12 18:23 实测会话两次触发）。
///
/// v1.0.627：默认提高到 600s（配置允许的上限）。大规模代码审查的单轮推理
/// 可能持续数分钟，180s 会在正常的长时间思考中误中断；跨轮空转由 step_decide
/// 的 4..12 递进提醒与第 13 轮上限管理，不依赖单轮超时兜底。
pub(super) fn default_thinking_only_timeout_secs() -> u64 {
    600
}

/// `stream_idle_timeout_secs` 的默认值（供 serde 属性使用）
///
/// 从 180 秒降低：先降到 30 秒，实测对强模型长考仍偏短易误触发，
/// 现定为 60 秒，在"快速检测连接问题"与"容忍 LLM 长考"间取得平衡
pub(super) fn default_stream_idle_timeout_secs() -> u64 {
    60
}

/// `command_idle_timeout_secs` 的默认值函数（供 serde 属性使用）
///
/// v1.0.648：180 → 28800（8 小时）。长构建/科学计算可能很久没有新输出，
/// 3 分钟无输出就转后台会让工具卡片提前结束、用时停止增长，看起来像任务中断。
/// 常驻进程可显式传较小的 `timeout_ms` 或直接用后台模式。
pub(super) fn default_command_idle_timeout_secs() -> u64 {
    28_800
}

/// Windows 默认命令体系：`git_bash`（POSIX 语法）。
pub(super) fn default_shell_kind() -> String {
    "git_bash".to_string()
}

/// `agent_timeout_secs` 的默认值函数（供 serde 属性使用）
///
/// 语义是「产出感知滚动超时」：正文输出或工具有效执行都会重置基准，只有
/// 整个窗口内既无正文也无工具活动才触发。用户规则（2026-12-17）：由 8 小时
/// 提高到 172800s（48 小时）——长任务（整仓重构、夜间批处理）不应被 8 小时
/// 墙钟打断；单条命令仍受 run_command 的 8 小时上限约束，真正的卡死也由停滞
/// 守卫（64 次无正文迭代 / 600s 无有效产出 / 工具超时）更早收敛，这里只是最后兜底。
pub(super) fn default_agent_timeout_secs() -> u64 {
    172_800
}

/// `permission_mode` 的默认值函数（供 serde 属性使用）
///
/// 新安装/旧配置缺该键时必须落回「推荐」而不是空串：空串过不了
/// `AgentLoopConfig::validate()`，GUI 设置页也会四种模式全不选中。
pub(super) fn default_permission_mode() -> String {
    "recommended".to_string()
}

/// `goal_judge_before_stop` 的默认值函数（供 serde 属性使用）
pub(super) fn default_goal_judge_before_stop() -> bool {
    true
}

/// `max_inline_images` 的默认值：单次请求最多内联 4 张图
///
/// 图片按 base64 计入上下文，一张 1MB 的 PNG 约占 1.33M 字符；超过 4 张后
/// 旧图对当前任务的边际价值很低，把它们移出请求、保留原文在会话历史里。
pub(super) fn default_max_inline_images() -> usize {
    4
}

/// `max_inline_image_bytes` 的默认值：单次请求内联图片的 base64 总量上限 2MB
pub(super) fn default_max_inline_image_bytes() -> usize {
    2 * 1024 * 1024
}

/// 产出感知总超时触发后，自动「继续」续跑的最大次数（防真死时无限空转）。
pub(super) const MAX_AUTO_CONTINUE_NUDGES: u32 = 1;

/// 是否为「等待/轮询类」工具。
///
/// 长编译、长批次子代理、后台命令运行期间，模型会反复调用这类工具等待结果。
/// 它们的重复调用属于正常推进，不是"病态工具调用循环"或"只读空转"，
/// 因此不应计入停滞判定（否则会把正常等待误判为模型异常并切换模型）。
pub(super) fn is_wait_polling_tool(name: &str) -> bool {
    matches!(
        name,
        "read_tool_result"
            | "session_tool_result"
            | "check_command"
            | "kill_background_command"
            // 框架自带的作业控制三件套：await 后台编译/测试时模型就是在等结果。
            // 2026-12-09 会话实证：模型等 `cargo test` 期间连续 `job_list`/`job_output`
            // 轮询 20+ 轮，两个工具都是 Low 风险（=只读），于是被当成"只读空转"
            // 计入低产出与只读打转，每隔几轮注入一条过期守卫提示，模型再花一整轮
            // 回复「系统提醒是陈旧的」——等一个 75 秒的测试烧掉了 25 轮上下文。
            | "job_list"
            | "job_output"
    )
}

/// 是否为框架自带的**后台作业控制**工具（`job_list` / `job_output`）。
///
/// 与 [`is_wait_polling_tool`] 分开：`read_tool_result` / `check_command` 的
/// 空轮询本身可能是病态循环（2026-11-16 会话 27 次轮询不存在的批次），仍需
/// 计入重复调用/打转；而 `job_list`/`job_output` 是等真实后台进程的官方姿势，
/// 反复查同一个作业属于正常推进，不应进重复签名窗口。
pub(super) fn is_background_job_tool(name: &str) -> bool {
    matches!(name, "job_list" | "job_output")
}

/// 是否为「记账/等待类」工具：调用它们不代表任务有实质进展。
///
/// Goal Gate 的「拦截后无新工作才放行」闩锁
/// （`gate_block_repeat_without_progress`）必须用**有效工作调用**计数，
/// 不能把 todo 同步与后台批次轮询算作进展——2026-11-16 21:02 会话实证：
/// todo 未清零 + 后台批次在飞时，模型每轮按续写提示调 todo_write、轮询
/// read_tool_result，工具计数持续增长把闩锁永久重开，13 次拦截、58 轮
/// 空转才等到批次完成。注意 `run_subagents_parallel` 不在此列：派发新
/// 批次是真实的新工作，应重开闩锁。
pub(super) fn is_bookkeeping_tool(name: &str) -> bool {
    is_wait_polling_tool(name) || name == "todo_write"
}

/// 生成工具调用的唯一签名（基于工具名和参数的哈希）
///
/// 用于区分"正常探索进展"（工具调用发生变化 → 重置无正文计数）与
/// "病态工具调用循环"（重复相同工具调用 → 递增计数）。
///
/// v1.0.577：三处收敛，对抗同一调查动作的形态变体——
/// ① `run_command` 收敛到「命令族」（[`command_family`]）而非完整参数：实测
///    （2026-11-16 01:01 会话）模型在 `git diff --stat` / `--stat -- <path>` /
///    `--name-only` 之间轮换空转 48 轮，每轮哈希都不同 → 无正文停滞计数每轮被当
///    "正常进展"清零，无正文超时、低产出计数全部失效；
/// ② 批内调用去重：同一命令在一批里重复 N 次（[diff ×3]）与 [diff ×1] 同签；
/// ③ 批间顺序无关：调用排序不影响签名。
pub(super) fn tool_calls_signature(tcs: &[ToolCall]) -> String {
    use std::hash::{Hash, Hasher};
    let mut parts: Vec<String> = tcs
        .iter()
        .map(
            |tc| match run_command_family_arg(&tc.function.name, &tc.function.arguments) {
                Some(family) => format!("{}:{}", tc.function.name, family),
                None => format!("{}:{}", tc.function.name, tc.function.arguments),
            },
        )
        .collect();
    parts.sort();
    parts.dedup();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for p in &parts {
        p.hash(&mut hasher);
    }
    format!("{:x}", hasher.finish())
}

/// 从 run_command 的参数 JSON 中提取「命令族」；非 run_command 或解析失败返回
/// `None`（回退到完整参数哈希）。
fn run_command_family_arg(tool_name: &str, args_json: &str) -> Option<String> {
    if tool_name != "run_command" {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(args_json).ok()?;
    let cmd = v.get("command")?.as_str()?;
    Some(command_family(cmd))
}

/// 提取 shell 命令的「命令族」：首词 + 首个非旗标参数。
///
/// 变体轮换的来源是旗标与路径参数（`--stat` / `-- <path>` / `-Tail 4`），
/// 丢弃它们才能把同一调查动作聚合到一起：
/// - `git diff --stat` / `git diff --stat -- a.rs` / `git diff --name-only` → `git diff`
/// - `cargo test` / `cargo test --release foo::bar` → `cargo test`
/// - `Get-Content a.log -Tail 4` → `Get-Content a.log`（按目标文件区分，不同文件不同族）
/// - `rg foo src` / `Select-String -Path a.rs pattern` → 按首个非旗标实参区分
pub(super) fn command_family(cmd: &str) -> String {
    // 纯占位命令（echo noop / cd X && echo skip 等）归一为同一个族：
    // 占位文本每轮不同（noop/skip/done/stop…），按「首词+首个实参」聚合会把
    // 每个变体当成新目标，churn 与低产出的 novel_target 判定全部失效
    // （2026-12-26 17:55 会话：60 次占位无一聚合）。
    if is_placeholder_command(cmd) {
        return "noop-placeholder".to_string();
    }
    // v1.0.603：先剥掉纯粹的 `cd <dir>` 前缀段。
    // 实测（2026-11-27 GUI 会话）模型大量写 `cd D:\develop\sinocode; git status ...`、
    // `cd gui && npx tsc ...`。旧实现取「首词 + 首个非旗标参数」，于是
    // `cd X; git status` 与 `git status` 被归成两个族（`cd D:\develop\sinocode;`
    // 与 `git status`），40 次 git status 被拆散、churn 计数凑不满阈值。
    // `cd` 只改变工作目录，不改变"在做什事"，应视为前缀丢弃。
    //
    // 用结构化分段（而不是「下一个 token 是否以字母开头」这类猜测）：同时覆盖
    // `;` 与 `&&` 两种连接符，且不会误判 `cd a b` 这类缺少分隔符的写法。
    let segments = split_command_segments(cmd);
    let effective = segments
        .iter()
        .find(|seg| {
            let first = seg.split_whitespace().next().unwrap_or("");
            !(first == "cd" || first.eq_ignore_ascii_case("pushd"))
        })
        .map(|s| s.as_str())
        .unwrap_or("");

    let tokens: Vec<&str> = effective.split_whitespace().collect();
    if tokens.is_empty() {
        // 整条命令只有 cd：保持旧行为（按首词 + 目标给出命令族，便于诊断）。
        // 注意必须取原始 token 而不是分段结果，否则 `cd D:\develop` 会被当成
        // "cd + 无目标"（反斜杠路径在分段后仍是一个 token，但 effective 为空）。
        let raw: Vec<&str> = cmd.split_whitespace().collect();
        return match raw.as_slice() {
            [] => String::new(),
            [only] => only.to_string(),
            [first, second, ..] => format!("{first} {second}"),
        };
    }
    let first = tokens[0];
    let second = tokens[1..]
        .iter()
        .find(|t| !t.starts_with('-'))
        .copied()
        .unwrap_or_default();
    if second.is_empty() {
        first.to_string()
    } else {
        format!("{first} {second}")
    }
}

/// 判断一条 `run_command` 命令是否属于「只读取证」（低产出守卫据此把它计入只读轮）。
///
/// 【为什么必须看完整命令而不是只看命令族】`command_family` 的职责是「把同一次
/// 调查动作的不同变体聚合成一个身份键」，它会刻意丢弃旗标与路径。用它来做
/// 「是否有副作用」的安全判定是错的：`git branch` 家族既包含 `git branch`（只读）
/// 也包含 `git branch -D feature`（**删分支**），`git diff` 家族包含
/// `git diff --output=patch.diff`（**写文件**）。一旦把这类调用计入只读轮，
/// 模型完全可以用带副作用的命令"刷掉"低产出计数，守卫被绕过。
///
/// 因此本函数对**完整命令行**做保守判定：
/// - 先剥掉可安全忽略的前缀（`cd <dir>` 与 `&&` / `;` 连接符）；
/// - 只认白名单里的**纯读取子命令**；只要出现写剪头（`-D`/`--delete`/`--output`/
///   `--set-upstream`/`rm`/`mv`/`>` 重定向等）一律判为「非只读」；
/// - 多段命令（`a; b`、`a && b`）要求**每一段**都是纯读取，任一段有副作用即整条否决。
///
/// 宁可漏判（少计一次只读轮、守卫晚一点触发）也不能误判（把写操作当只读、
/// 让守卫被绕过）。
pub(super) fn is_readonly_probe_command(cmd: &str) -> bool {
    let mut any_segment = false;
    let mut any_noop = false;
    for segment in split_command_segments(cmd) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        // 无副作用的「前缀/分隔」段直接跳过，它们不构成"要做的事"：
        // - `cd <dir>`：只切换工作目录；
        // - `echo`：只打印分隔标题。会话实证它出现 147 次（
        //   `git status --short; echo '---LOG---'; git log ...`），若要求"每段都
        //   命中白名单"，所有这种最典型的组合命令都会被整条否决，守卫等于失效。
        //
        // 但 `echo x > file` / `echo x >> file` 是真实写操作，必须先否决重定向。
        if tokens
            .iter()
            .any(|t| *t == ">" || *t == ">>" || t.starts_with('>'))
        {
            return false;
        }
        if *first == "cd"
            || first.eq_ignore_ascii_case("pushd")
            || first.eq_ignore_ascii_case("chdir")
            || first.to_lowercase() == "echo"
            || first.to_lowercase() == "write-output"
        {
            any_noop = true;
            continue;
        }
        any_segment = true;
        if !is_readonly_probe_segment(&tokens) {
            return false;
        }
    }
    // v1.0.646：纯 echo/cd 占位轮（无任何真实读取段）也算只读探测。
    // 2026-12-10 22:22 会话实证：模型反复发 `echo "placeholder"` 占位而不真正
    // 调用 deferred 工具，旧实现返回 false → run_loop 的 else 分支每轮重置
    // low_output_iterations，守卫永远不触发。现在纯占位轮进入计数分支，
    // 短输出（<24 字符）非信息性 → 计数递增 → 达到阈值后 nudge 介入。
    any_segment || any_noop
}

/// 判断一条 `run_command` 命令是否为「纯占位」：每一段都是无副作用的
/// echo / Write-Output / cd 之类，**不含任何真实读取或写操作段**。
///
/// 与 [`is_readonly_probe_command`] 的区别：后者对「echo 分隔标题 + 真实读取」
/// 的组合命令也返回 true（那是合法取证）；本函数只认「整条命令什么都没做」。
/// `git status; echo ---` 不是占位；`echo noop` / `cd X && echo skip` 是。
///
/// 2026-12-26 17:55 会话实证：弱模型（thinking low）反复发 `echo noop/skip/
/// placeholder` 占位并在 intent 里宣称「下一条直接调用 memory_search」，
/// 60 次占位 0 次真实调用。doom_loop 只认完全相同签名（参数每轮不同）、
/// churn 按 `echo X` 的 X 区分目标（每个变体都是"新目标"）、低产出计数被
/// 每轮换措辞的「我要停止占位」推理归零——三层守卫全部失效。占位必须被
/// 单独识别：它不产生任何信息，推理再"新"也不算推进。
pub(super) fn is_placeholder_command(cmd: &str) -> bool {
    let segments = split_command_segments(cmd);
    if segments.is_empty() {
        return false;
    }
    // 纯 cd / true / :（无 echo 等输出段）保留原有命令族口径：cd 是合法的
    // 目录切换，v1.0.603 契约要求 `command_family("cd X")` 仍按目标区分。
    // 占位循环的实证形态都带 echo/Write-Output 输出段，这里不扩大打击面。
    let has_output_segment = segments.iter().any(|segment| {
        segment
            .split_whitespace()
            .next()
            .map(|head| {
                let head = head.to_lowercase();
                head == "echo" || head == "write-output" || head == "write-host"
            })
            .unwrap_or(false)
    });
    if !has_output_segment {
        return false;
    }
    for segment in &segments {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let Some(first) = tokens.first() else {
            return false;
        };
        // 引号内可能藏真实动作或分隔符（`echo "noop; Remove-Item x"`），
        // split_command_segments 不感知引号，宁漏判不误判：带引号一律不认占位。
        if segment.contains('"') || segment.contains('\'') || segment.contains('`') {
            return false;
        }
        // 重定向即真实写操作，不是占位（交给写守卫处理）。
        if tokens
            .iter()
            .any(|t| *t == ">" || *t == ">>" || t.starts_with('>'))
        {
            return false;
        }
        // `echo x | Remove-Item` 之类经管道有真实副作用，不算占位。
        if segment.contains('|') {
            return false;
        }
        let first_lower = first.to_lowercase();
        let is_noop_head = *first == "cd"
            || first_lower == "pushd"
            || first_lower == "chdir"
            || first_lower == "echo"
            || first_lower == "write-output"
            || first_lower == "write-host"
            || first_lower == "true"
            || *first == ":";
        if !is_noop_head {
            return false;
        }
    }
    true
}

/// 本轮工具调用批次是否**全部**是占位动作（纯占位命令 / noop 子代理任务）。
///
/// 供低产出与首次落笔两个守卫共用：占位轮的「新推理」（模型每轮换措辞写
/// 「我要停止占位」）不构成推进，不得据此归零计数或复位墙钟。
pub(super) fn is_placeholder_round(tool_calls: &[ToolCall]) -> bool {
    !tool_calls.is_empty()
        && tool_calls.iter().all(|tc| {
            let args: serde_json::Value =
                serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::Value::Null);
            match tc.function.name.as_str() {
                "run_command" => args
                    .get("command")
                    .and_then(|c| c.as_str())
                    .is_some_and(is_placeholder_command),
                "run_subagents_parallel" => {
                    crate::subagent::parse_parallel_tasks(&args).is_ok_and(|tasks| {
                        !tasks.is_empty()
                            && tasks.iter().all(|t| {
                                t.get("prompt")
                                    .and_then(|p| p.as_str())
                                    .is_some_and(is_noop_prompt_text)
                            })
                    })
                }
                _ => false,
            }
        })
}

/// 文本是否为「无操作占位」：noop / no-op / placeholder / skip / 占位 等
/// 单词级变体（可带连字符后缀，如 stop-placeholder-loop）。
///
/// 只认**整段文本就是占位词**的情形，不做子串匹配——正常指令里出现
/// "placeholder" 一词（如「把占位符替换为真实值」）不是占位。
pub(super) fn is_noop_prompt_text(text: &str) -> bool {
    let normalized: String = text
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '`')
        .trim()
        .to_lowercase();
    if normalized.is_empty() {
        return false;
    }
    const NOOP_HEADS: &[&str] = &[
        "noop",
        "no-op",
        "placeholder",
        "skip",
        "占位",
        "空操作",
        "无操作",
    ];
    // 连字符复合占位（stop-placeholder-loop / noop-task）：整段拆词后
    // 每个词素都是占位词或无动作填充词才算；必须含至少一个占位词素——
    // 「replace-the-placeholder」含真实动词 replace，不在其列。
    const FILLER_WORDS: &[&str] = &[
        "stop", "loop", "task", "cmd", "command", "test", "no", "op", "do", "nothing", "idle",
        "switch", "next", "step", "the", "a", "just", "only",
    ];
    if normalized.contains('-') {
        let parts: Vec<&str> = normalized.split('-').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty()
            && parts.iter().any(|p| NOOP_HEADS.contains(p))
            && parts
                .iter()
                .all(|p| NOOP_HEADS.contains(p) || FILLER_WORDS.contains(p))
        {
            return true;
        }
    }
    NOOP_HEADS.iter().any(|head| {
        normalized == *head
            || normalized.strip_prefix(head).is_some_and(|rest| {
                rest.starts_with('-') || rest.starts_with(' ') || rest.starts_with('_')
            })
    })
}

/// 连续多少轮「整批占位」后熔断（拒绝执行并给出真实工具的调用说明）。
///
/// 第 1 轮放行（可能是模型的一次性口误，占位输出本身无害）；第 2 轮起拒绝，
/// 对齐 DSH repeat-tool-reminder「尽早给可执行出路」的取向——占位不产生
/// 任何信息，多放行一轮只是白烧一次往返。
pub(super) const PLACEHOLDER_FUSE_ROUNDS: u64 = 2;

/// 生成占位熔断回执：点名模型宣称要调用的工具并直接给出参数说明。
///
/// `announced`：从 intent/正文里提取、且在注册表（含延迟池）真实存在的
/// 工具名及其参数说明。延迟工具的 schema 不在模型可见清单里，必须把字段
/// 名直接写进回执，否则模型只能继续猜（同 invalid_arguments_feedback 的教训）。
pub(super) fn build_placeholder_fuse_feedback(
    rounds: u64,
    announced: &[(String, String)],
) -> String {
    let mut out = format!(
        "【系统拦截】你已连续 {rounds} 轮只发送占位命令（echo/noop 等），没有任何真实操作，本批占位调用未执行。\
         占位命令不会「避免空转」，恰恰就是空转本身。不要再发任何形式的占位/切换说明命令："
    );
    if announced.is_empty() {
        out.push_str("下一轮直接发起你真正要做的工具调用；若已无事可做，直接输出最终结论收尾。");
    } else {
        out.push_str("你在说明中宣称要调用的工具真实存在，下一轮直接按名发起 tool_call（宿主会自动装载并执行，无需任何前置命令）：");
        for (name, spec) in announced {
            if spec.is_empty() {
                out.push_str(&format!("\n- {name}"));
            } else {
                out.push_str(&format!("\n- {name} 参数：{spec}"));
            }
        }
        out.push_str("\n若决定不调用这些工具，直接输出最终结论收尾，不要再发占位命令。");
    }
    out
}

/// 把命令行拆成「原子段」：按 `;`、`&&`、`||` 切分，逐段判定。
///
/// 管道 `|` 刻意**不**拆：`git log --oneline | head -5` 整体仍是纯读取，
/// 拆开反而要求"每一段都命中白名单"（`head` 也在白名单里，但这样会因
/// `head -5` 这类参数形态而抖动）。管道只影响数据流向，不产生写副作用；
/// 真正的写（重定向 `>`）在 `is_readonly_probe_segment` 里单独否决。
fn split_command_segments(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for serial in cmd.split(';') {
        for and_part in serial.split("&&") {
            for or_part in and_part.split("||") {
                let seg = or_part.trim();
                if !seg.is_empty() {
                    out.push(seg.to_string());
                }
            }
        }
    }
    out
}

/// 单个原子段是否为纯读取。
fn is_readonly_probe_segment(tokens: &[&str]) -> bool {
    let Some(first) = tokens.first().copied() else {
        return false;
    };
    // 重定向即写入：`git log > out.txt`、`cmd >> log`
    if tokens
        .iter()
        .any(|t| *t == ">" || *t == ">>" || t.starts_with('>'))
    {
        return false;
    }

    // 白名单按「可执行名 + 允许的子命令/模式」精确匹配（拒绝死条目与误判）。
    match first.to_lowercase().as_str() {
        "git" => is_readonly_git(tokens),
        "rg" | "find" | "grep" | "ls" | "dir" | "cat" | "head" | "tail" | "wc" | "tree"
        | "type" | "where" | "which" | "get-childitem" | "get-content" | "select-string" => {
            // 这些工具的写剪头显式排除（PowerShell 的 -delete / -Remove 等）
            !tokens.iter().any(|t| {
                let t = t.to_lowercase();
                t == "-delete"
                    || t == "-remove"
                    || t == "-force"
                    || t.starts_with("--output")
                    || t.starts_with("--out")
            })
        }
        _ => false,
    }
}

/// git 子命令级白名单：只认纯读取子命令，并排除带写剪头的变体。
fn is_readonly_git(tokens: &[&str]) -> bool {
    // 取第一个非旗标参数作为子命令
    let Some(sub) = tokens
        .iter()
        .skip(1)
        .find(|t| !t.starts_with('-'))
        .map(|t| t.to_lowercase())
    else {
        return false;
    };
    const READONLY_SUBCOMMANDS: &[&str] = &[
        "status",
        "log",
        "diff",
        "show",
        "rev-parse",
        "describe",
        "blame",
        "grep",
        "ls-files",
        "ls-tree",
        "cat-file",
        "shortlog",
        "whatchanged",
        "for-each-ref",
        "count-objects",
        "stash", // 仅 `git stash list` 见下方额外校验
    ];
    if !READONLY_SUBCOMMANDS.contains(&sub.as_str()) {
        return false;
    }
    // `git stash list` 只读；`git stash drop/apply/save` 不是。
    if sub == "stash" {
        let has_list = tokens
            .iter()
            .skip(2)
            .any(|t| t.eq_ignore_ascii_case("list"));
        if !has_list {
            return false;
        }
    }
    // 带写剪头的变体一律否决：`git diff --output=...`、`git log --output=...`、
    // `git branch`（已不在白名单）、`git rev-parse` 无写剪头。
    !tokens.iter().any(|t| {
        let t = t.to_lowercase();
        t.starts_with("--output") || t.starts_with("--out-file") || t == "--delete" || t == "-d"
    })
}

/// 会实际改变工作区状态的工具名单。
///
/// "实质产出"判定（低产出空转守卫）与"只读重读打转"检测共用同一份名单，
/// 避免两处各写一份导致判定口径不一致。
/// v1.0.388：仅保留当前注册表中真实存在的写工具
/// （multi_edit/apply_patch/insert_at_line/create_directory 均已删除）。
pub(super) const MUTATING_TOOL_NAMES: &[&str] =
    &["edit_file", "edit_file", "delete_file", "move_file"];

/// v1.0.389：退化思考流熔断阈值——累计思考字符串长度下限。
///
/// 实测故障（9-25 08:03 会话）：模型思考流退化成重复垃圾（单个 turn 内 1247 条
/// "lock"/"locklock" 增量，共 1263 条 Thinking 事件）。此类流量让连接始终活跃，
/// idle 超时与 HTTP 超时都不触发，只能等 `thinking_only_timeout`（默认 180s）兜底，
/// 用户看到的是"答完一句就没完没了地思考"。
pub(super) const DEGENERATE_THINKING_MIN_LEN: usize = 400;

/// v1.0.389：降级思考流判定——累计思考中出现过的不同字符数上限。
/// 达到 `DEGENERATE_THINKING_MIN_LEN` 长且不同字符不超过该值，即认为已退化。
pub(super) const DEGENERATE_THINKING_MAX_DISTINCT_CHARS: usize = 6;

/// v1.0.389：降级思考流判定——同一思考增量连续重复次数上限。
pub(super) const DEGENERATE_THINKING_MAX_REPEAT: usize = 60;

/// 单轮迭代"实质产出"的正文最小字符数。
///
/// 正文短于该值且未调用任何文件改动/任务规划工具，即视为一次"低产出轮"：
/// 模型只在做只读探索与重复推导，既没有向用户交付结论，也没有推进任何文件。
pub(super) const LOW_OUTPUT_CONTENT_THRESHOLD: usize = 200;

/// `recent_tool_signatures` 的保留窗口长度。
///
/// 原为 10：模型读 40+ 个文件时，同一目标的重读签名会被其他文件的签名挤出
/// 窗口，"只读重读打转"检测永不触发（实测 66 次 read_file_lines 全程零告警）。
/// 扩大到 24 后仍不够：2026-11-20 18:01 GUI 会话里模型在 12+ 个文件间轮换，
/// 同一文件（step_infer.rs）累计被读 15 次，但任意 24 条窗口内最多只有 5 次，
/// 永远够不到阈值 6，churn 检测全程沉默。扩大到 48 让"轮换式慢速重读"也能
/// 在窗口内累积到阈值；阈值本身不变（6），因此"合法分块读 4~5 段"仍不误报。
pub(super) const RECENT_TOOL_SIGNATURE_WINDOW: usize = 48;

/// 只读重读打转阈值：自最近一次文件改动以来，同一【只读目标】被重复只读
/// 达到该次数即注入收敛提示。
///
/// 取 6（而非 4）以避开"合法分块读取大文件"（同一文件按不同行范围读 4~5 段）；
/// 真实打转场景远高于此（实测同一文件被重读 6 次以上）。
pub(super) const READ_ONLY_CHURN_THRESHOLD: usize = 6;

/// 宽泛任务开头"并行派发提醒"的强注入轮数（前 N 轮每轮都注入）。
///
/// 取 3：足够覆盖模型从"开始读文件"到"意识到该并行"的窗口。
pub(super) const PARALLEL_HINT_EARLY_ROUNDS: u32 = 3;

/// 行为纠偏阈值：未派发并行子代理前，累计只读工具调用达到该次数即补注入一次提醒。
///
/// 只靠开头几轮的提醒不够——实测模型常先 list_directory/todo_write，
/// 头几轮一过就退化成"自己一个文件一个文件顺序读"（9-18 14:15 会话实锤）。
/// 因此在模型已大量只读探索却仍未派发并行子代理时按调用量补提醒；
/// 发生写操作（`MUTATING_TOOL_NAMES`）或成功派发并行子代理后计数归零。
pub(super) const PARALLEL_HINT_REINFORCE_READONLY_CALLS: u32 = 8;

/// 宽泛任务全程注入并行派发提醒的次数上限，避免在任务确实不可切分时持续打扰。
pub(super) const PARALLEL_HINT_MAX: u8 = 8;

/// 宽泛任务开头注入的并行派发强提醒（v1.0.331）。
///
/// 只出现在 `step_build_prompt` 的 dynamic_parts 中，逐轮重建不累积；
/// 模型成功派发并行子代理后立即停止注入。
pub(super) const PARALLEL_SUBAGENT_HINT: &str = "【并行派发提醒】这是可切分的宽泛任务：按目录/模块/关注点切成互不重叠区域，\
一次调用 run_subagents_parallel 并行派发（建议 3；单批上限等于当前并发度，默认 4、随推理档位可至 8/12，\
超出会自动分批，不必自己拆多次；\
只读用 explore，边查边改用 general），\
再由你汇总、补漏、统一验证。想好切分后当轮就发出这次调用，不要只输出「即将派发」的占位文本；\
也不要自己逐个文件顺序读全项目来替代派发。\
【补位规则】一批跑完若仍有空闲槽位，可立即再派下一批；\
每个任务完成即独立可用，需要某任务的完整结论时用 read_tool_result 按任务 id 取回。";

/// 判断本轮是否需要向提示词注入"并行派发提醒"（纯函数，便于单元测试）。
///
/// 触发条件（满足其一，且尚未成功派发、未达注入上限）：
/// - 任务开头前 [`PARALLEL_HINT_EARLY_ROUNDS`] 轮（iteration 为 0 基）；
/// - 自最近一次写操作以来累计只读调用已达 [`PARALLEL_HINT_REINFORCE_READONLY_CALLS`]。
pub(super) fn should_inject_parallel_hint(
    applicable: bool,
    dispatched: bool,
    iteration: usize,
    readonly_calls: u32,
    hints_sent: u8,
) -> bool {
    applicable
        && !dispatched
        && hints_sent < PARALLEL_HINT_MAX
        && (iteration < PARALLEL_HINT_EARLY_ROUNDS as usize
            || readonly_calls >= PARALLEL_HINT_REINFORCE_READONLY_CALLS)
}

/// 判断用户任务是否为"单一但可切分的宽泛任务"（纯函数，便于单元测试）。
///
/// 这类任务（全面检查/审查/排查/审计整个项目…）天然可按区域拆成多个互不重叠的子任务
/// 并行执行，但措辞上只有"一件事"，模型容易退化成自己逐个文件顺序读。
/// 判定需要同时命中"范围词"与"动作词"，避免把单文件小改动也误判成宽泛任务。
/// 并行子代理批次的**后台任务体**（v1.0.446）
///
/// 一批子代理的任务图上下文（A2 接线：子任务树 + 依赖）。
///
/// `ids[i]` / `deps[i]` 与提交顺序对齐；`deps[i]` 是**同批内**的 0-based 下标。
/// 由 `AgentLoop::spawn_subagent_task_nodes` 构造，交给后台批次函数分波执行。
#[derive(Clone)]
pub(super) struct SubagentTaskNodes {
    pub(super) sink: std::sync::Arc<dyn crate::task::TaskEventSink>,
    pub(super) ids: Vec<Option<String>>,
    pub(super) deps: Vec<Vec<usize>>,
    /// 已写过 Outcome 的下标。批次 future 被取消时据此只补未收口的节点，
    /// 避免对已终态任务重复写事件（会被回放校验拒绝，徒增日志噪音）。
    finished: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
}

impl SubagentTaskNodes {
    pub(super) fn new(
        sink: std::sync::Arc<dyn crate::task::TaskEventSink>,
        ids: Vec<Option<String>>,
        deps: Vec<Vec<usize>>,
    ) -> Self {
        let finished = vec![false; ids.len()];
        Self {
            sink,
            ids,
            deps,
            finished: std::sync::Arc::new(std::sync::Mutex::new(finished)),
        }
    }

    /// 推进某个子任务的状态（`id` 缺失时静默跳过）。
    fn emit_state(&self, idx: usize, state: crate::task::TaskState) {
        let Some(Some(id)) = self.ids.get(idx) else {
            return;
        };
        let _ = self.sink.emit_event(
            id,
            &crate::task::TaskEvent::StateChanged { state, phase: None },
        );
    }

    /// 子任务收口（`completed` / `failed`）。
    pub(super) fn emit_outcome(&self, idx: usize, outcome: crate::task::TaskOutcome) {
        let Some(Some(id)) = self.ids.get(idx) else {
            return;
        };
        if let Ok(mut finished) = self.finished.lock() {
            if let Some(flag) = finished.get_mut(idx) {
                *flag = true;
            }
        }
        let _ = self
            .sink
            .emit_event(id, &crate::task::TaskEvent::Outcome { outcome });
    }

    /// 兜底收口：批次被取消 / 异常中止、正常分波逻辑没跑到终态的写入时，
    /// 把仍非终态的子任务全部写成 failed，避免任务图永久停在 running。
    pub(super) fn finalize_unfinished(&self, reason: &str) {
        let pending: Vec<usize> = match self.finished.lock() {
            Ok(finished) => finished
                .iter()
                .enumerate()
                .filter(|(idx, done)| !**done && self.ids.get(*idx).is_some_and(|id| id.is_some()))
                .map(|(idx, _)| idx)
                .collect(),
            Err(_) => return,
        };
        for idx in pending {
            self.emit_outcome(idx, crate::task::TaskOutcome::failed(reason));
        }
    }
}

/// 构造一个「未产出」的子代理结果（依赖失败/整波失败等占位用）。
///
/// 不复用 `SubagentManager::make_failed_subagent`：它是 `subagent` 模块私有，
/// 跨模块不可见；这里只需字段齐全，供聚合文本与结果列表使用。
pub(super) fn failed_subagent_result(name: String, err: String) -> crate::subagent::SubagentResult {
    let mut result = crate::subagent::SubagentResult {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        agent_type: crate::subagent::SubagentType::General,
        output: String::new(),
        tokens_used: 0,
        input_tokens_used: 0,
        output_tokens_used: 0,
        iterations: 0,
        success: false,
        error: Some(err),
        duration_ms: 0,
        files_written: Vec::new(),
        write_failures: 0,
        structured: None,
    };
    enrich_failure_reason(&mut result);
    result
}

/// v1.0.670：子代理失败原因加「分类 + 重试话术」，避免父代理把可恢复类失败
/// 当成硬失败直接整批重做。
///
/// 策略函数在 [`crate::subagent::enrich_failure_reason`]（subagent 执行层与
/// agent 分波调度层共用，保证两类失败结果同一口径）。2026-12-17 会话
/// `session_202612172137472360001` 实证：限流类失败只回一句「推理超时/无响应」，
/// 父代理据此原样重派同一批，再次限流、再重派。
pub(super) fn enrich_failure_reason(result: &mut crate::subagent::SubagentResult) {
    let Some(raw) = result.error.as_deref() else {
        return;
    };
    let enriched = crate::subagent::enrich_failure_reason(raw);
    if enriched != raw {
        result.error = Some(enriched);
    }
}

/// 由 `AgentLoop::execute_subagents_parallel_tool` 登记为异步工具任务，
/// 在后台跑完整批子代理，产出聚合文本与 token 明细，交回主循环回填。
///
/// 刻意写成自由函数（不持有 `&self`）：tokio 任务要求 `'static`，
/// 借用 AgentLoop 会把整条主循环拖进后台任务的生命周期。
pub(super) async fn collect_subagent_batch(
    manager: std::sync::Arc<crate::subagent::SubagentManager>,
    router: Option<ModelRouter>,
    configs: Vec<(crate::subagent::SubagentConfig, String)>,
    descriptions: Vec<String>,
    nodes: Option<SubagentTaskNodes>,
) -> crate::async_tool::AsyncToolOutcome {
    let started = std::time::Instant::now();
    let Some(nodes) = nodes else {
        // 任务图未接线：保持历史行为（整批一次并行）。
        return match manager.execute_parallel_with_router(configs, router).await {
            Ok(results) => {
                let (text, input, output) =
                    AgentLoop::build_subagent_batch_text(&results, &descriptions);
                crate::async_tool::AsyncToolOutcome::success(text)
                    .with_elapsed_ms(started.elapsed().as_millis() as u64)
                    .with_tokens(input, output)
            }
            Err(e) => {
                crate::async_tool::AsyncToolOutcome::failure(format!("并行子代理执行错误: {}", e))
                    .with_elapsed_ms(started.elapsed().as_millis() as u64)
            }
        };
    };
    run_subagent_waves(manager, router, configs, descriptions, nodes, started).await
}

/// 与 [`collect_subagent_batch`] 相同，但把聚合结果按 `call_id` 强制收口到批次 store。
///
/// 即使 `apply_async_completion` 因父轮次结束而没有运行，本函数仍保证
/// `read_tool_result(批次id)` 取到的是**真实聚合结果**而非「运行中 k/N」占位。
pub(super) async fn collect_subagent_batch_with_call_id(
    manager: std::sync::Arc<crate::subagent::SubagentManager>,
    router: Option<ModelRouter>,
    configs: Vec<(crate::subagent::SubagentConfig, String)>,
    descriptions: Vec<String>,
    nodes: Option<SubagentTaskNodes>,
    call_id: String,
) -> crate::async_tool::AsyncToolOutcome {
    // 聚合结果无论走哪条返回分支，都必须收口批次登记：否则 `read_tool_result(批次id)`
    // 会永远停在「运行中 k/N」，父代理据此误判子代理仍在跑并提前结束会话。
    // 用 guard 覆盖成功、失败、提前 break 与 panic 之外的全部正常出口。
    struct BatchFinalizer {
        call_id: String,
        outcome: Option<crate::async_tool::AsyncToolOutcome>,
        /// 批次被取消 / future 提前销毁时的兜底：任务图节点没有正常收到 Outcome，
        /// 这里补写 failed，避免面板永久显示 running(in-progress)。
        nodes: Option<SubagentTaskNodes>,
    }
    impl Drop for BatchFinalizer {
        fn drop(&mut self) {
            let Some(outcome) = self.outcome.take() else {
                if let Some(nodes) = &self.nodes {
                    nodes.finalize_unfinished("子代理批次被取消或异常中止，未产出结果");
                }
                return;
            };
            let text = outcome.model_text();
            sinocode_tools::tool_result_store::store_result(&self.call_id, &text);
            sinocode_tools::tool_result_store::complete_batch(
                &self.call_id,
                outcome.success,
                &text,
            );
        }
    }
    let mut finalizer = BatchFinalizer {
        call_id,
        outcome: None,
        nodes: nodes.clone(),
    };
    let outcome = collect_subagent_batch(manager, router, configs, descriptions, nodes).await;
    finalizer.outcome = Some(outcome.clone());
    outcome
}

async fn run_subagent_waves(
    manager: std::sync::Arc<crate::subagent::SubagentManager>,
    router: Option<ModelRouter>,
    configs: Vec<(crate::subagent::SubagentConfig, String)>,
    descriptions: Vec<String>,
    nodes: SubagentTaskNodes,
    started: std::time::Instant,
) -> crate::async_tool::AsyncToolOutcome {
    // A2：按 `depends_on` 分波执行。同一波内的子任务互不依赖，一起并行；
    // 波的边界由「依赖是否全部完成」决定。这样任务图上的子任务不再是
    // 「全部同时 Running」，而是真实反映「谁在等谁」。
    let total = configs.len();
    let mut pending: Vec<Option<(crate::subagent::SubagentConfig, String)>> =
        configs.into_iter().map(Some).collect();
    let mut results: Vec<Option<crate::subagent::SubagentResult>> = vec![None; total];
    let mut finished = vec![false; total];
    let mut failed = vec![false; total];
    let mut last_error: Option<String> = None;
    let mut remaining = total;
    // v1.0.507：跨波总预算。每波各自享有 SUBAGENT_BATCH_WALL_SECS，波数一多就会
    // 线性叠加（N × 3600s），顶穿异步工具等待上限（SUBAGENT_BATCH_MAX_WAIT_SECS）：
    // 到点后批次结果不再回填、聚合整批丢失，任务图节点也永远停在 Running。
    // 这里改为整批共享一个截止时刻，耗尽即把剩余任务显式收口。
    let batch_deadline = std::time::Instant::now()
        + std::time::Duration::from_secs(crate::subagent::SUBAGENT_BATCH_WALL_SECS);
    // 进度口径：分母是整批任务数，起点接续前序波次（避免 3/3 → 1/2 回退）
    let mut progress_offset = 0usize;

    while remaining > 0 {
        // 就绪集：自身未完成且依赖已全部结束（完成或失败）
        let mut ready: Vec<usize> = Vec::new();
        for idx in 0..total {
            if finished[idx] {
                continue;
            }
            if nodes.deps[idx].iter().all(|d| finished[*d]) {
                ready.push(idx);
            }
        }
        if ready.is_empty() {
            // 依赖成环（或自相依赖）：剩下的任务无法被调度，显式收口为失败，
            // 不能留僵尸节点——这与「任何退出都产出终态」的不变式一致。
            for idx in 0..total {
                if !finished[idx] {
                    nodes.emit_outcome(idx, crate::task::TaskOutcome::failed("依赖成环，无法调度"));
                    finished[idx] = true;
                    failed[idx] = true;
                    // 循环随即 break，无需再维护 remaining
                }
            }
            break;
        }

        // 依赖失败的子任务不再执行（AllSettled 下也只跳过下游，不连坐无关任务）
        let (skipped, runnable): (Vec<usize>, Vec<usize>) = ready
            .into_iter()
            .partition(|idx| nodes.deps[*idx].iter().any(|d| failed[*d]));
        for idx in skipped {
            nodes.emit_outcome(
                idx,
                crate::task::TaskOutcome::failed("依赖任务失败，已跳过"),
            );
            results[idx] = Some(failed_subagent_result(
                descriptions.get(idx).cloned().unwrap_or_default(),
                "依赖任务失败，已跳过".to_string(),
            ));
            finished[idx] = true;
            failed[idx] = true;
            remaining -= 1;
        }
        if runnable.is_empty() {
            continue;
        }

        // v1.0.507：整批预算耗尽后不再启动新波。所有未完成任务显式收口为失败，
        // 保证「任何退出都产出终态」，也不给下一次波次留下空跑循环。
        if std::time::Instant::now() >= batch_deadline {
            let msg = format!(
                "子代理整批总预算（{}s）已耗尽，未能启动该任务；已完成子代理的结果已保留",
                crate::subagent::SUBAGENT_BATCH_WALL_SECS
            );
            last_error = Some(msg.clone());
            for idx in 0..total {
                if finished[idx] {
                    continue;
                }
                nodes.emit_outcome(idx, crate::task::TaskOutcome::failed(msg.clone()));
                results[idx] = Some(failed_subagent_result(
                    descriptions.get(idx).cloned().unwrap_or_default(),
                    msg.clone(),
                ));
                finished[idx] = true;
                failed[idx] = true;
            }
            break;
        }

        // 本波开始执行：Waiting → Running（无依赖者初始就是 Running，同态重入合法）
        for idx in &runnable {
            nodes.emit_state(
                *idx,
                crate::task::TaskState::Running {
                    phase: "running".to_string(),
                },
            );
        }

        let mut wave: Vec<(crate::subagent::SubagentConfig, String)> = Vec::new();
        for idx in &runnable {
            if let Some(pair) = pending[*idx].take() {
                wave.push(pair);
            }
        }

        let scope = crate::subagent::ParallelBatchScope {
            deadline: Some(batch_deadline),
            progress_offset,
            progress_total: total,
        };
        match manager
            .execute_parallel_with_router_scoped(wave, router.clone(), scope)
            .await
        {
            Ok(wave_results) => {
                // v1.0.507：缺失槽位必须合成失败并正常收口。旧实现 `continue`
                // 不推进 finished/remaining —— 下一轮 ready 仍含该 idx，但 pending
                // 已被 take 走，wave 为空 → 空任务立即返回 → 无限空转、节点永挂 Running。
                if wave_results.len() < runnable.len() {
                    warn!(
                        "并行波次结果不完整：期望 {} 个，实际 {} 个；缺失槽位按失败收口",
                        runnable.len(),
                        wave_results.len()
                    );
                }
                for (slot, idx) in runnable.iter().enumerate() {
                    let result = match wave_results.get(slot) {
                        Some(result) => result.clone(),
                        None => failed_subagent_result(
                            descriptions.get(*idx).cloned().unwrap_or_default(),
                            "子代理批次未返回该任务结果（批次提前结束），已按失败收口".to_string(),
                        ),
                    };
                    if result.success {
                        nodes.emit_outcome(*idx, crate::task::TaskOutcome::completed());
                    } else {
                        nodes.emit_outcome(
                            *idx,
                            crate::task::TaskOutcome::failed(
                                result
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "子代理失败".to_string()),
                            ),
                        );
                        failed[*idx] = true;
                    }
                    results[*idx] = Some(result);
                    finished[*idx] = true;
                    remaining -= 1;
                }
                progress_offset += runnable.len();
            }
            Err(e) => {
                // 整波执行失败：本波全部收口为失败，下游在下一轮被跳过。
                let msg = format!("并行子代理执行错误: {}", e);
                last_error = Some(msg.clone());
                for idx in &runnable {
                    nodes.emit_outcome(*idx, crate::task::TaskOutcome::failed(msg.clone()));
                    results[*idx] = Some(failed_subagent_result(
                        descriptions.get(*idx).cloned().unwrap_or_default(),
                        msg.clone(),
                    ));
                    finished[*idx] = true;
                    failed[*idx] = true;
                    remaining -= 1;
                }
            }
        }
    }

    let collected: Vec<crate::subagent::SubagentResult> = results
        .into_iter()
        .enumerate()
        .map(|(idx, r)| {
            r.unwrap_or_else(|| {
                failed_subagent_result(
                    descriptions.get(idx).cloned().unwrap_or_default(),
                    "未执行".to_string(),
                )
            })
        })
        .collect();

    if collected.iter().all(|r| !r.success) {
        if let Some(err) = last_error {
            return crate::async_tool::AsyncToolOutcome::failure(err)
                .with_elapsed_ms(started.elapsed().as_millis() as u64);
        }
    }
    let (text, input, output) = AgentLoop::build_subagent_batch_text(&collected, &descriptions);
    crate::async_tool::AsyncToolOutcome::success(text)
        .with_elapsed_ms(started.elapsed().as_millis() as u64)
        .with_tokens(input, output)
}

/// 解析 `tasks[i].depends_on` 为**同批内 0-based 下标**（纯函数）。
///
/// 契约：`depends_on` 是数组，元素为**同批任务的 1-based 序号**（`1` = 第一个
/// 子任务），也容忍字符串形式（`"1"`）。越界、自依赖、非数字一律忽略——
/// 派发不该因为一个写错的依赖号而整体失败。
pub(super) fn parse_depends_on_indices(
    task: &serde_json::Value,
    idx: usize,
    total: usize,
) -> Vec<usize> {
    let Some(items) = task.get("depends_on").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out: Vec<usize> = Vec::new();
    for item in items {
        let raw = if let Some(n) = item.as_u64() {
            Some(n as usize)
        } else if let Some(s) = item.as_str() {
            s.trim().parse::<usize>().ok()
        } else {
            None
        };
        let Some(no) = raw else { continue };
        if no == 0 || no > total {
            continue;
        }
        let dep = no - 1;
        if dep != idx && !out.contains(&dep) {
            out.push(dep);
        }
    }
    out
}

/// 按任务难度为用户首条消息定档思考强度（`none|low|medium|high` 的语义层）。
///
/// 设计要点：
/// - **只做定档，不做越权**。返回值仅作为「期望档位」，仍要过
///   `effective_thinking_config` 的模型能力门禁与预算夹取，绝不直接决定
///   `budget_tokens`——否则又会回到「单值适配所有模型」的老问题。
/// - 复用项目已有的中文优先关键词/否定语境判定（与子代理自动选模型同源），
///   不引入新的启发式体系。
/// - 保守取向：拿不准就 Medium。升档比降档危险（多花 token、更慢），
///   故只有在明确命中架构/重构/跨模块等强信号时才给 High。
///
/// 档位映射：
/// - 简单（格式化/重命名/查找/列出）→ Low
/// - 中等 → Medium
/// - 复杂（架构/重构/设计/多文件/全面）或明确的全项目审查 → High
pub(super) fn effort_level_for_task(user_message: &str) -> sinocode_models::types::EffortLevel {
    use sinocode_models::types::EffortLevel;

    // 空输入（如恢复会话的首轮、程序性续跑）不猜测，走默认中档。
    if user_message.trim().is_empty() {
        return EffortLevel::Medium;
    }

    // 「全面检查整个项目」这类任务即使关键词打分不够，也明确需要深思考。
    if is_broad_decomposable_task(user_message) {
        return EffortLevel::High;
    }

    match estimate_task_complexity(user_message) {
        TaskComplexity::Simple => EffortLevel::Low,
        TaskComplexity::Moderate => EffortLevel::Medium,
        TaskComplexity::Complex => EffortLevel::High,
        TaskComplexity::Unknown => EffortLevel::Medium,
    }
}

/// 按本轮实际表现闭环升档（adaptive effort）。
///
/// 输入是「已经按任务难度定好」的档位与运行期信号，输出可能更高的一档。
///
/// 设计要点：
/// - **只升不降**。降档需要"任务变简单"的可靠证据，而现有信号
///   （`consecutive_tool_failures` / `iteration`）只能说明"卡住了"，不能说明
///   "变简单了"。宁可多花一点思考预算，也不要因为误降导致反复试错。
/// - **阈值保守**。连续 3 次工具失败才升一档；同一目标反复失败才升第二档
///   （由调用方传入的 `iteration` 兜底）。单次失败属正常试错，不该升档——
///   否则每个任务都会迅速爬到 High，等于取消了这个机制。
/// - **到达 High 即封顶**，不越 `XHigh`：`XHigh` 在 Claude 侧要 64K 输出额度，
///   绝大多数模型会被夹取，收益递减而风险（400/成本）明显上升。
pub(super) fn escalate_effort_on_stall(
    base: sinocode_models::types::EffortLevel,
    consecutive_tool_failures: u32,
    iteration: usize,
) -> sinocode_models::types::EffortLevel {
    use sinocode_models::types::EffortLevel;

    // 未处于可升档区间（None 表示用户主动关闭思考）直接返回。
    if base == EffortLevel::None || base == EffortLevel::XHigh {
        return base;
    }

    let mut level = base;

    // 第一档：连续工具失败 ≥ 3 —— 明确卡住，加思考深度。
    if consecutive_tool_failures >= 3 {
        level = match level {
            EffortLevel::None => EffortLevel::None,
            EffortLevel::Low => EffortLevel::Medium,
            EffortLevel::Medium => EffortLevel::High,
            EffortLevel::High | EffortLevel::XHigh => EffortLevel::High,
        };
    }

    // 第二档：连续失败 ≥ 6，或同一任务已迭代 ≥ 12 轮仍停在 Low/Medium
    // —— 说明前一次升档没解决问题，再上一层（Medium → High）。
    if consecutive_tool_failures >= 6 || iteration >= 12 {
        level = match level {
            EffortLevel::None => EffortLevel::None,
            EffortLevel::Low | EffortLevel::Medium => EffortLevel::High,
            EffortLevel::High | EffortLevel::XHigh => EffortLevel::High,
        };
    }

    level
}

/// 任务复杂度打分（与 `subagent::impl_select::estimate_complexity` 同一套
/// 加权关键词 + 否定语境 + 规模信号的判定口径）。
///
/// 为何不直接复用子代理那个实现：它是 `SubagentManager` 的方法，主 Agent
/// 在 `step_infer` 里拿不到该实例；且子代理侧用 `Medium` 作默认档，主 Agent
/// 侧用 `Moderate`（`TaskComplexity` 两个枚举本就不同）。这里做一份纯函数
/// 实现，语义与阈值**严格对齐**，两边共用同一份关键词表与打分规则，避免
/// 出现「子代理认为复杂、主 Agent 认为简单」的口径分裂。
/// 若将来要真正合一，应把两侧的 `TaskComplexity` 也统一后再迁移。
pub(super) fn estimate_task_complexity(description: &str) -> TaskComplexity {
    let desc = description.to_lowercase();

    const SIMPLE_KEYWORDS: &[(&str, u32)] = &[
        ("格式化", 1),
        ("重命名", 1),
        ("查找", 1),
        ("列出", 1),
        ("简单", 1),
        ("format", 1),
        ("rename", 1),
        ("find", 1),
        ("list", 1),
        ("simple", 1),
    ];
    const COMPLEX_KEYWORDS: &[(&str, u32)] = &[
        ("架构", 3),
        ("architect", 3),
        ("重构", 3),
        ("refactor", 3),
        ("restructure", 3),
        ("设计", 2),
        ("design", 2),
        ("优化", 2),
        ("optimize", 2),
        ("多文件", 2),
        ("复杂", 2),
        ("complex", 2),
    ];
    const SCALE_KEYWORDS: &[&str] = &[
        "所有",
        "整个",
        "全部",
        "跨模块",
        "多个模块",
        "全面",
        "彻底",
        "all",
        "entire",
        "whole",
        "across modules",
        "multiple files",
        "comprehensive",
        "throughout",
    ];
    const NEGATION_WORDS: &[&str] = &[
        "不", "无需", "不要", "不用", "并非", "没有", "避免", "don't", "no need", "without", "not",
        "never", "avoid",
    ];

    // 关键词命中是否处于否定语境（关键词前 8 个**字符**，按字符切片避免中文 panic）
    let is_negated = |haystack: &str, keyword: &str| -> bool {
        let Some(pos) = haystack.find(keyword) else {
            return false;
        };
        let prefix: String = haystack[..pos]
            .chars()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        NEGATION_WORDS.iter().any(|neg| prefix.contains(neg))
    };

    let simple_score: u32 = SIMPLE_KEYWORDS
        .iter()
        .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
        .map(|(_, w)| *w)
        .sum();

    let mut complex_score: u32 = COMPLEX_KEYWORDS
        .iter()
        .filter(|(kw, _)| desc.contains(kw) && !is_negated(&desc, kw))
        .map(|(_, w)| *w)
        .sum();

    let scale_hits = SCALE_KEYWORDS
        .iter()
        .filter(|kw| desc.contains(*kw) && !is_negated(&desc, kw))
        .count() as u32;
    complex_score += scale_hits * 2;

    if complex_score >= 3 && complex_score > simple_score {
        TaskComplexity::Complex
    } else if simple_score > 0 && complex_score < 3 {
        TaskComplexity::Simple
    } else {
        TaskComplexity::Moderate
    }
}

/// 是否是「验证类」命令：构建 / 测试 / lint / 类型检查。
///
/// 只用于 Goal Gate 的收尾门禁记账（`last_verification_failed`）。刻意**不**
/// 收录 `grep`/`rg`/`git status` 这类探索命令：`rg` 无匹配返回 1 是正常语义，
/// 把它记成"验证失败"会让模型在正常收尾时被无谓拦截。
///
/// 2026-11-30 会话实证：`cargo test` 已 FAILED，模型仍输出"已完成"总结并以
/// Completed 结束；失败退出码只存在于命令输出里，没有任何收尾门禁读取它。
pub(super) fn is_verification_command(command: &str) -> bool {
    let lower = command.to_lowercase();
    const NEEDLES: &[&str] = &[
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo build",
        "npm test",
        "npm run test",
        "npm run typecheck",
        "npm run lint",
        "npx tsc",
        "vitest",
        "playwright test",
        "pytest",
        "go test",
        "dotnet test",
        "mvn test",
        "gradle test",
    ];
    NEEDLES.iter().any(|needle| lower.contains(needle))
}

/// 是否为「验证/复核型」任务：用户要求确认已写代码是否正确、有无问题。
///
/// 这类任务有天然的完成边界（把改动文件各看一眼 + 跑一次编译/类型检查），
/// 但实测模型会把它当成开放式探索：2026-11-27 GUI 会话 17:17–17:43 共 208 次
/// 工具调用、73 次 `git status`、74 次 read_file、**5 次写入**，其中
/// 17:30–17:43 是 94 次调用 0 次写入。模型在 17:40:41 已写下
/// "I need to stop this meaningless repeated reading"，说明它知道该停，
/// 缺的是**停的判据**。本判定用于注入一次性完成判据（见
/// `prompt_sections::VERIFICATION_SCOPE_SECTION`）。
pub(super) fn is_verification_task(user_message: &str) -> bool {
    // 只排除**引擎注入**的脚手架文本，不排除用户插话。
    //
    // 会话实证：`<system-reminder>`（待办撤回 / 压缩恢复）与
    // `=== 原始用户任务目标 ===`（压缩续行提醒）里也写着「请执行对应验证命令
    // 并确认」，若参与判定会把普通编码轮次误标成验证型、并把判据注入进无关任务。
    //
    // 但 `[用户补充信息]` 是**用户的原话**（`name=agent-injected` 只是包装标记），
    // 其中「你现在只要确认你写的代码是否有问题」正是本会话空转的起点，必须
    // 参与判定 —— 不能因为看到 `[` 前缀就整体排除。
    let trimmed = user_message.trim_start();
    const SCAFFOLD_PREFIXES: &[&str] = &[
        "<system-reminder>",
        "<prepare-next-turn-context>",
        "=== 原始用户任务目标 ===",
        "[历史消息摘要",
        "（系统提示）",
        "(系统提示)",
        "[系统提示",
        "进度检查：",
        "请继续当前任务",
        "【Task Gate】",
        "【Goal Gate】",
        "[分支摘要]",
        "[Text Loop Recovery]",
    ];
    if SCAFFOLD_PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
        return false;
    }
    const VERIFY_VERBS: &[&str] = &[
        "确认",
        "检查",
        "复核",
        "审查",
        "核对",
        "验证",
        "看一下",
        "verify",
        "confirm",
        "review",
        "double-check",
        "make sure",
    ];
    const CODE_TARGETS: &[&str] = &[
        "代码",
        "实现",
        "改动",
        "修改",
        "修复",
        "问题",
        "bug",
        "是否正确",
        "有没有问题",
        "是否有问题",
        "code",
        "implementation",
        "change",
        "issue",
    ];
    let msg = user_message.to_lowercase();
    VERIFY_VERBS.iter().any(|w| msg.contains(w)) && CODE_TARGETS.iter().any(|w| msg.contains(w))
}

/// 验证型目标是否同时带有「验证完成后要动手」的后续动作。
///
/// `is_verification_task` 只按「验证动词 + 代码目标」判类；「检查问题出在哪里，
/// 然后修复」也会命中，但它显然是写任务。首次写操作守卫据此排除纯验证任务时，
/// 必须保留带顺序连词的修复请求（然后/并/再/之后/接着/并且/同时）。
///
/// 不能只看向后连词：`请检查并确认当前实现是否有问题` 也含「并」，但只是
/// 复核，不是写任务。这里要求连词后的**同一分句**里出现具体写动作，且该分句
/// 不是疑问/复核句（是否 / 有没有 / 确认 / 核对 …），避免把纯检查误判为写。
pub(super) fn verification_has_write_followup(goal: &str) -> bool {
    const SEQUENCE_MARKERS: &[&str] = &[
        "然后",
        "并",
        "再",
        "之后",
        "接着",
        "并且",
        "同时",
        " then ",
        " and ",
        " after that ",
    ];
    const WRITE_ACTIONS: &[&str] = &[
        "修复",
        "修改",
        "改掉",
        "改成",
        "改为",
        "调整",
        "替换",
        "更新",
        "删除",
        "新增",
        "添加",
        "加上",
        "去掉",
        "重写",
        "补齐",
        "补上",
        "修好",
        "实现",
        "fix",
        "modify",
        "change",
        "implement",
        "update",
        "remove",
        "add",
        "rewrite",
    ];
    const INTERROGATIVE_MARKERS: &[&str] = &[
        "是否",
        "有没有",
        "能否",
        "确认",
        "核对",
        "检查",
        "复核",
        "审查",
        "看一下",
        "吗",
        "whether",
        "confirm",
        "verify",
        "review",
        "check",
    ];
    const CLAUSE_BREAKS: &[char] = &['，', '。', '；', '！', '？', ',', '.', ';', '!', '?', '\n'];
    // 英文按小写匹配；中文不受影响。
    let goal = goal.to_lowercase();
    SEQUENCE_MARKERS.iter().any(|marker| {
        goal.match_indices(marker).any(|(idx, _)| {
            let tail = &goal[idx + marker.len()..];
            let clause = tail
                .split(|c| CLAUSE_BREAKS.contains(&c))
                .next()
                .unwrap_or(tail);
            WRITE_ACTIONS.iter().any(|w| clause.contains(w))
                && !INTERROGATIVE_MARKERS.iter().any(|w| clause.contains(w))
        })
    })
}

/// 目标是否更像「解释/说明/分析」类只读请求。
///
/// `goal_has_write_intent` 只做动词包含匹配，「解释一下这个实现」会因「实现」
/// 被误判为写任务。首次写操作停滞守卫会据此误报只读请求，因此额外排除显式
/// 解释/原理类措辞；混合任务（如「分析并修复」）宁可保守不启用守卫，也不
/// 在纯咨询任务上反复催促落笔。
pub(super) fn is_explanatory_task(text: &str) -> bool {
    const EXPLAIN_MARKERS: &[&str] = &[
        "解释",
        "说明",
        "讲一下",
        "讲讲",
        "分析一下",
        "为什么会",
        "为什么",
        "是什么",
        "如何工作",
        "怎么工作",
        "工作原理",
        "原理",
        "explain",
        "what is",
        "why does",
        "why is",
        "how does",
    ];
    let lower = text.to_lowercase();
    EXPLAIN_MARKERS.iter().any(|m| lower.contains(m))
}

pub(super) fn is_broad_decomposable_task(user_message: &str) -> bool {
    /// 范围词：表明任务覆盖整个项目/多个模块，而非单个文件
    const SCOPE_WORDS: &[&str] = &[
        "全面",
        "整体",
        "全项目",
        "本项目",
        "这个项目",
        "该项目",
        "整个项目",
        "项目代码",
        "代码库",
        "所有模块",
        "全部模块",
        "各个模块",
        "各模块",
        "全量",
        "整个代码库",
        "全代码库",
        "整个仓库",
        "全仓",
        "通读",
        "逐个模块",
        "所有文件",
        "全部文件",
    ];
    /// 动作词：表明要做检查/分析类工作，而非单点修改
    const ACTION_WORDS: &[&str] = &[
        "检查", "审查", "排查", "审计", "巡检", "体检", "梳理", "重构", "review", "audit",
    ];

    let msg = user_message.to_lowercase();
    SCOPE_WORDS.iter().any(|w| msg.contains(w)) && ACTION_WORDS.iter().any(|w| msg.contains(w))
}

/// 判断单轮迭代是否属于"只读空转轮"（纯函数，便于单元测试）。
///
/// 只读空转 = 本轮至少发起了一次工具调用，且这些调用**全部**是只读工具、
/// **不含任何会改动工作区的工具**，同时向用户输出的正文短于
/// [`LOW_OUTPUT_CONTENT_THRESHOLD`]。
///
/// `todo_write` 自 v1.0.631 起不再豁免：它只是把计划写下来，不改变工作区。
/// 2026-12-05 21:26 会话里模型正是用一次 `todo_write` 同时清零了低产出与
/// 推理量两条守卫，随后又继续只读 20 多轮。计划动作只有在后续真正落笔时才
/// 算进展。
///
/// - `tools`：本轮全部工具调用，元素为 `(工具名, 是否只读工具)`。
/// - `content_chars`：本轮正文（trim 后）字符数。
///
/// 纯思考轮（无工具调用）不在此计数：那属于 `max_consecutive_no_content_iterations`
/// 的职责，避免同一现象被两条守卫重复处罚。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn is_low_output_iteration(tools: &[(&str, bool)], content_chars: usize) -> bool {
    is_low_output_iteration_with(tools, content_chars, &[])
}

/// 与 [`is_low_output_iteration`] 同义，但把调用方指定的「纯只读取证命令」也视为
/// 只读。
///
/// 【为什么需要】`run_command` 注册为 `RiskLevel::High`（可能含写副作用），因此
/// `is_readonly_tool("run_command")` 恒为 false。模型每轮跑一次 `git status` 这类
/// 纯读取命令，都会把 `low_output_iterations` 归零，低产出守卫因此永不计数：
/// 2026-11-27 GUI 会话 17:30–17:43 共 94 次调用、0 次写入，按现行口径重放最长
/// 连续低产出只有 26 轮，够不到 64 的硬停，26 分钟没有任何收敛提示。
///
/// - `tools`：本轮全部工具调用，元素为 `(工具名, 是否只读工具)`；
/// - `readonly_probes`：本轮**经参数确认**为纯只读取证的调用下标集合
///   （由调用方用 [`is_readonly_probe_command`] 判定后传入）。
pub(super) fn is_low_output_iteration_with(
    tools: &[(&str, bool)],
    content_chars: usize,
    readonly_probes: &[usize],
) -> bool {
    if tools.is_empty() {
        return false;
    }
    let has_mutation = tools.iter().any(|(n, _)| MUTATING_TOOL_NAMES.contains(n));
    let all_readonly = tools
        .iter()
        .enumerate()
        .all(|(i, (_, readonly))| *readonly || readonly_probes.contains(&i));
    !has_mutation && all_readonly && content_chars < LOW_OUTPUT_CONTENT_THRESHOLD
}

/// 工具结果被视为「提供了信息」的最低长度（排除纯状态噪声/空行）。
///
/// 2026-12-06 00:02–00:09 会话实证：低产出守卫只数「轮次 + 只读工具 + 正文
/// 字符数」，于是新模型（agnes-3.0-flash）切换后连续 8 轮读到了
/// chat_doc.rs / render.rs / textutil.rs 等真实源码，仍被判为「无实质产出」
/// 并注入第 1 阶段收敛提示。反观弱模型 dots3-note-prev 的空转轮，
/// `search_files` 返回的多是 "no matches"（23–50 字符）。
///
/// 因此判定按「是否带来新信息」而不是「字数多少」：一次普通的
/// `read_file`/`search_files` 命中就是有效探索。只有空结果、`no matches`、
/// 重复结果抑制、后台运行占位才不算。
pub(super) const MIN_INFORMATIVE_TOOL_RESULT_CHARS: usize = 24;

/// 单条工具结果是否提供了新信息。
pub(super) fn tool_result_is_informative(text: &str) -> bool {
    let t = text.trim();
    if t.chars().count() < MIN_INFORMATIVE_TOOL_RESULT_CHARS {
        return false;
    }
    if t.starts_with("[重复工具结果已省略")
        || t.starts_with("[重复轮询已抑制")
        || t.starts_with("[工具调用结果缺失")
        || t.contains("结果尚未生成")
    {
        return false;
    }
    let lower = t.to_lowercase();
    !(lower.starts_with("no matches") || lower.starts_with("0 matches"))
}

/// 上一轮工具结果是否带来了新信息（纯函数，便于单元测试）。
///
/// 从历史尾部向前找紧邻的上一轮 tool 结果块（跳过当前轮刚写入的
/// assistant(tool_calls)），只要其中任意一条结果通过
/// [`tool_result_is_informative`] 即视为有信息量。
pub(super) fn recent_tool_results_are_informative(messages: &[ChatMessage]) -> bool {
    let mut i = messages.len();
    // 跳过尾部消息直到遇到 tool 结果：正常情况下尾部是当前轮的
    // assistant(tool_calls)；若遇到 user/system/非工具 assistant，说明上一轮
    // 没有可判定的工具结果。
    while i > 0 {
        match messages[i - 1].role.as_str() {
            "tool" => break,
            "assistant" => i -= 1,
            _ => return false,
        }
    }
    if i == 0 {
        return false;
    }
    while i > 0 && messages[i - 1].role == "tool" {
        let text = messages[i - 1].content.as_text_cow();
        if tool_result_is_informative(&text) {
            return true;
        }
        i -= 1;
    }
    false
}

/// 框架自己写出、会持续追加的后台命令日志路径。
///
/// 回执首选 `job_output`，`read_file` 读日志是兜底且官方认可的进度查看方式
/// （日志随进程推进而增长），不能被「相同参数重复读」提示当成静态源码的重复
/// 读取（2026-12-06 00:08 会话：轮询 `bg-1.log` 第 3 次即被提示）。
pub(super) fn is_background_log_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized.contains(".sinocode/background/") && normalized.ends_with(".log")
}

/// 只读调用的「调查目标」键，用于区分有效多轮探索与重复探索。
///
/// - `read_file` / `list_directory`：文件或目录路径；
/// - `search_files`：查询词 + 搜索根；
/// - `run_command`：命令族（`git diff` 的旗标/路径变体归一）；
/// - 其它只读工具返回 `None`（由调用方按"结果是否有实质信息"兜底）。
///
/// 键不含 offset/limit：同一文件翻页仍属同一目标，重复翻已读过的页应被识别为
/// 重复探索；反过来，读到新文件/新查询才说明探索在推进。
pub(super) fn readonly_call_target(tool_name: &str, args_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args_json).ok()?;
    let get = |k: &str| v.get(k).and_then(|x| x.as_str());
    match tool_name {
        "read_file" | "list_directory" => get("file_path")
            .or_else(|| get("path"))
            .map(|p| format!("{tool_name}:{p}")),
        "search_files" => {
            let q = get("content")
                .or_else(|| get("pattern"))
                .or_else(|| get("query"))?;
            let root = get("path").unwrap_or("");
            Some(format!("search_files:{q}@{root}"))
        }
        "run_command" => get("command").map(|c| format!("run_command:{}", command_family(c))),
        _ => None,
    }
}

/// 当前批次是否只是在读框架自己的后台命令日志（合法的进度轮询）。
pub(super) fn is_background_log_poll(tool_calls: &[ToolCall]) -> bool {
    !tool_calls.is_empty()
        && tool_calls.iter().all(|tc| {
            if tc.function.name != "read_file" {
                return false;
            }
            serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                .ok()
                .and_then(|v| {
                    v.get("file_path")
                        .or_else(|| v.get("path"))
                        .and_then(|p| p.as_str())
                        .map(str::to_string)
                })
                .is_some_and(|p| is_background_log_path(&p))
        })
}

/// 本轮是否**真的在等后台任务**，而不是「后台恰好在飞」时顺手空转。
///
/// 只有这种轮次才配豁免停滞守卫：等待类工具轮询（`read_tool_result` /
/// `check_command` / `job_*`），以及读框架自己写的后台日志（`read_file` 或
/// `run_command tail/Get-Content` 读 `.sinocode/background/*.log`）。
///
/// 2026-12-12 会话实证：3 个子代理批次在飞期间（思考关闭，模型只发 tool_call、
/// 无正文），主代理把所有停滞计数都当成「等待中」清零，于是与等待毫无关系的
/// `git status --short; git log --oneline -1` 被原样重复 20 次、约 3 分钟没有
/// 任何守卫介入，最后由用户手动停止。后台在飞 ≠ 本轮在等。
pub(super) fn is_background_wait_round(tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    if is_background_log_poll(tool_calls) {
        return true;
    }
    tool_calls.iter().all(|tc| {
        let name = tc.function.name.as_str();
        if is_wait_polling_tool(name) {
            return true;
        }
        // 后台命令的日志也允许用 run_command 读：`.sinocode/background/` 由本
        // 进程独占，命令里出现该路径即等价于读后台日志。
        name == "run_command"
            && serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                .ok()
                .and_then(|v| {
                    v.get("command")
                        .and_then(|c| c.as_str())
                        .map(|cmd| cmd.replace('\\', "/"))
                })
                // 命令尾部常带 `-Tail 4` / `| head` 之类的管道与旗标，不能用
                // `ends_with(".log")`：只要引用了框架后台日志路径并且确实在读日志。
                .is_some_and(|cmd| {
                    cmd.contains(".sinocode/background/") && cmd.to_lowercase().contains(".log")
                })
    })
}

/// 「任务要求落盘、但首次写操作迟迟没有发生」的守卫动作。
///
/// 升级节奏（用户规则 2026-12-17：先提醒、再强制行动，最后才止损）：
/// 1×阈值提示 → 2×阈值强指令（可见警告，不终止）→ 4×阈值止损。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MutationStallAction {
    /// 未到阈值，或本轮无需动作。
    None,
    /// 到达阈值：注入一次提示，要求立即落笔或说明阻碍。
    Advise,
    /// 到达两倍阈值：可见强指令，要求本轮必须落最小改动（不终止）。
    Direct,
    /// 到达四倍阈值：止损（不再切换模型，见 2026-12-17 切换策略）。
    Stop,
}

/// 根据已流逝墙钟与阈值决定首次写操作停滞守卫的动作（纯函数）。
///
/// - `threshold_secs == 0` 表示用户禁用该守卫；
/// - 1× 提示、2× 强指令、4× 止损：与低产出守卫同一套升级节奏。
///
/// # 升级顺序必须被强制（2026-12-20 会话事故）
///
/// 旧实现只看 `elapsed_secs`：只要跨过 4× 阈值就直接 `Stop`，`advisory_sent`
/// 仅用来抑制 `Advise` 的重复。而 `elapsed_secs` 是**墙钟**——阻塞等待后台
/// 子代理批次（本次 3228s）期间主循环不迭代，等批次回填后的第一次迭代
/// `elapsed` 就从 0 一步跳到 2932s，直接命中 `Stop`：用户看到的
/// 「已给出收敛提示仍无落笔」是假的，模型**一次提示都没收到**。
///
/// 现在把「先提醒、再强制、最后止损」写成硬约束：`Stop` 只在提示与强指令
/// 都已投递之后才允许返回；越级到达高阈值时按顺序补发最靠前的一档。
pub(super) fn mutation_stall_action(
    elapsed_secs: u64,
    threshold_secs: u64,
    advisory_sent: bool,
    directive_sent: bool,
) -> MutationStallAction {
    if threshold_secs == 0 {
        return MutationStallAction::None;
    }
    // 提示是止损的前置：没提示过就绝不 Stop，先补提示。
    if !advisory_sent {
        return if elapsed_secs >= threshold_secs {
            MutationStallAction::Advise
        } else {
            MutationStallAction::None
        };
    }
    // 强指令是止损的第二个前置：2× 阈值起补强指令。
    if !directive_sent {
        return if elapsed_secs >= threshold_secs.saturating_mul(2) {
            MutationStallAction::Direct
        } else {
            MutationStallAction::None
        };
    }
    if elapsed_secs >= threshold_secs.saturating_mul(4) {
        MutationStallAction::Stop
    } else {
        MutationStallAction::None
    }
}

/// 本轮只读调用的调查目标（与低产出守卫同一提取器）。
///
/// 供「首次写操作停滞守卫」判断「是否读到了此前没查过的目标」。
pub(super) fn readonly_targets_of(tool_calls: &[ToolCall]) -> Vec<String> {
    tool_calls
        .iter()
        .filter_map(|tc| readonly_call_target(&tc.function.name, &tc.function.arguments))
        .collect()
}

/// 「首次写操作停滞守卫」的推进指纹（纯函数，便于单元测试）。
///
/// # 为什么不能只看墙钟（2026-12-20 会话事故）
///
/// 事故现场：派出 4 个只读审计子代理 → 主代理输出收尾文本 → `Responding`
/// 分支阻塞等待批次 3228s → 批次回填后第一次迭代 `elapsed` 从 0 跳到 2932s
/// → 直接命中 4× 阈值硬停，且提示一次都没发过。
///
/// 用户口径（2026-12-20）：「只要有推进就算有推进，时间应及时重置」——
/// 推进不限于落盘，至少包含：
/// 1. 推理在深入（本轮推理不是复述更早轮次的方案）；
/// 2. 只读探索读到了**此前没查过**的目标，且上一轮工具结果确有信息量。
///
/// `reasoning_progress` 由调用方传入：同一轮的低产出守卫已经算过同一件事，
/// 这里复用结果，避免对 8×48K 字符的推理做两遍 shingle 哈希。
///
/// 返回值语义：
/// - `Some(fp)`：本轮存在实质推进，`fp` 是推进内容的指纹（变化即复位计时）；
/// - `None`：本轮没有可判定的推进（保持计时累计）。
///
/// 指纹只用于「是否变化」的比较，不参与任何用户可见文案。
pub(super) fn mutation_progress_fingerprint(
    messages: &[ChatMessage],
    targets: &[String],
    seen_targets: &std::collections::HashSet<String>,
    reasoning_progress: bool,
) -> Option<String> {
    // ① 推理推进：与低产出守卫共用同一份判据，避免两套口径。
    if reasoning_progress {
        if let Some(reasoning) = messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.reasoning_content.as_deref())
            .filter(|r| !r.trim().is_empty())
        {
            return Some(format!("reasoning:{}", fnv1a_64(reasoning.as_bytes())));
        }
    }

    // ② 只读探索推进：新目标 + 上一轮结果有信息量。
    if targets.is_empty() {
        return None;
    }
    let novel: Vec<&String> = targets
        .iter()
        .filter(|t| !seen_targets.contains(*t))
        .collect();
    if novel.is_empty() || !recent_tool_results_are_informative(messages) {
        return None;
    }
    let mut keys: Vec<String> = novel.into_iter().cloned().collect();
    keys.sort();
    Some(format!("readonly:{}", keys.join("|")))
}

/// 生成「任务要求落盘、却一直只读」的守卫提示（纯函数，便于单元测试）。
///
/// 明确给出三条出路（立即落最小改动 / 只补读最小片段后动手 / 说明证据并收尾），
/// 避免模型把它理解成「继续分析」的新指令。文案不结束 turn、不改权限。
pub(super) fn build_mutation_stall_reminder(elapsed_secs: u64, rounds: u64) -> String {
    format!(
        "（系统守卫提示，不是用户的新任务）任务要求修改代码，但已连续约 {elapsed_secs} 秒、\
         {rounds} 轮只读探索，尚未成功修改任何文件。现在停止扩大调查范围：\
         ① 若已能确认至少一处改动，立即用 edit_file 落地最小改动；\
         ② 若还缺关键信息，只补读决定下一步所必需的最小片段，然后立即动手；\
         ③ 若确认无需改动，直接说明已读证据与结论并收尾。\
         不要重复读取已有结果，也不要把方案继续写在思考里。"
    )
}

/// 从"最近工具签名"窗口中找出只读重读打转的目标（纯函数，便于单元测试）。
///
/// 计数口径：自最近一次文件改动工具出现以来，同一【只读目标】（签名中 `:` 之后的
/// 部分，通常是 file_path/command）被重复只读的次数；一旦出现
/// [`MUTATING_TOOL_NAMES`] 中的工具即清零重算——只惩罚"自最近一次改动之后的重复
/// 只读"，既不放过打转，也不会把"改一点、读一点"的正常交替误判成打转。
///
/// v1.0.577：`run_command` 按「命令族」（[`command_family`]）聚合计入，不再要求
/// registry 只读——否则 `git diff --stat` 的旗标/路径变体轮换永远凑不满阈值。
///
/// - `signatures`：按时间先后排列的工具签名。
/// - `is_readonly`：判定工具名是否为只读工具的谓词（调用方传
///   `AgentLoop::is_readonly_tool`）。
///
/// 返回首个达到 [`READ_ONLY_CHURN_THRESHOLD`] 的目标及其次数。
/// 去掉工具身份键末尾的区分参数指纹段。
///
/// 身份键由 [`sinocode_tools::executor::normalize_tool_identity`] 产出，格式为
/// `<tool>:<归一化目标>[:<16位hex指纹>]`。归一化目标自身可能含冒号（Windows
/// 盘符，如 `e:/a.rs`），因此指纹只能从右端按"恰好 16 位 ASCII hex"识别，
/// 不能按冒号切割取值；无指纹段时原样返回。
pub(super) fn identity_without_fingerprint(sig: &str) -> &str {
    match sig.rsplit_once(':') {
        Some((prefix, suffix))
            if suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            prefix
        }
        _ => sig,
    }
}

pub(super) fn find_readonly_churn(
    signatures: &[String],
    is_readonly: impl Fn(&str) -> bool,
) -> Option<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in signatures {
        if let Some(pos) = s.find(':') {
            let (name, rest) = (&s[..pos], &s[pos + 1..]);
            // 剥掉区分参数指纹：读同一文件的不同区段（offset/limit 不同）必须
            // 聚合到同一目标，否则翻页阅读会彻底绕过 churn 检测。
            let target = identity_without_fingerprint(rest);
            if MUTATING_TOOL_NAMES.contains(&name) {
                counts.clear();
            } else if name == "run_command" {
                // v1.0.577：run_command 按命令族聚合计入 churn（registry 风险是
                // High，不走 is_readonly 门）。实测 2026-11-16 01:01 会话：模型
                // 以 git diff --stat 的旗标/路径变体轮换 48 轮，完整命令各自为
                // 目标、计数永远到不了阈值，churn 检测全程沉默。命中只注入收敛
                // 提示（不强停），对"改一点跑一次"的正常交替无害。
                let family = command_family(target);
                if !family.is_empty() {
                    *counts.entry(family).or_insert(0) += 1;
                }
            } else if !target.is_empty() && is_readonly(name) {
                *counts.entry(target.to_string()).or_insert(0) += 1;
            }
        }
    }
    counts
        .iter()
        .find(|(_, c)| **c >= READ_ONLY_CHURN_THRESHOLD)
        .map(|(target, cnt)| (target.clone(), *cnt))
}

/// 低产出空转的**分阶段**收敛提示检查点。
///
/// 单一 nudge 的缺陷（2026-11-20 18:01 GUI 会话实证）：旧文案在同一句里并列
/// "先列出结论" / "直接开始修改" / "给出最终结论" 三个指令，没有强制顺序与
/// 决策门。模型可以直接挑"改代码"执行——该会话在 18:23 试修 B1，18:38 又回滚，
/// 多耗约 15 分钟。分阶段把"交付结论并明确决策"与"按决策行动"拆开。
///
/// - stage 0：**最多 16 轮**（旧口径是硬停阈值的一半，历史配置里 `max=64` 时
///   要等到第 32 轮才提示；2026-11-29 15:50 会话前 10 轮重复搜索零干预，
///   第 32 轮才出第一条提醒，太晚）。取 `min(max/2, 16)`：默认 `max=16` 仍是
///   第 8 轮，历史配置 `max=64` 提前到第 16 轮。
/// - stage n≥1：`stage0 + n * gap`，`gap = max(stage0/2, 2)`，直至硬停阈值。
///
/// 2026-12-05 11:50 会话补充：旧口径 stage-1 恒为硬停阈值的 3/4，历史配置
/// `max=64` 时 stage-0（16 轮）到 stage-1（48 轮）之间有 **32 轮干预空窗**；
/// 该会话模型收到 stage-0 后仍继续只读探索了 16 轮才开始改文件。现将后续
/// 提示改为固定步长递进（`max=64` → 16/24/32/40/48/56），任何一轮仍空转都能
/// 在 8 轮内再收到一次可执行的收敛要求，而不是干等到硬停。
///
/// 返回 `Some(轮数)` 表示该阶段应触发；`None` 表示阈值过小或已无早于硬停的检查点。
pub(super) fn low_output_nudge_checkpoint(max_consecutive: u64, stage: u8) -> Option<u64> {
    if max_consecutive < 2 {
        return None;
    }
    let stage0 = (max_consecutive / 2).clamp(1, 16);
    let gap = (stage0 / 2).max(2);
    let at = stage0.saturating_add(u64::from(stage).saturating_mul(gap));
    // 提示区间一直延伸到止损阈值：`max_consecutive` 轮本身不再止损，而是
    // 触发 stage 1+ 的「必须落地行动」强指令（用户规则 2026-12-17）。
    if at < low_output_stop_threshold(max_consecutive) {
        Some(at)
    } else {
        None
    }
}

/// 低产出只读空转的止损阈值（提醒阈值的 [`LOW_OUTPUT_STOP_MULTIPLIER`] 倍）。
pub(super) fn low_output_stop_threshold(max_consecutive: u64) -> u64 {
    max_consecutive.saturating_mul(LOW_OUTPUT_STOP_MULTIPLIER)
}

/// 生成低产出空转的分阶段收敛提示正文（纯函数，便于单元测试）。
///
/// stage 0 建立决策门并**要求同轮开始执行**：先写可核验结论 + 明确"立即修"还是
/// "交付报告"，再用 todo_write 把决策落成任务清单并立即动手。
///
/// 2026-12-05 11:54 会话实证：旧文案末尾的「本轮不要修改文件——先把结论和决定
/// 讲清楚，下一步再按决定行动」与"继续推进任务"的运行时提醒直接冲突。模型在
/// 收到提示后花了一整轮 14k 字符反复权衡两条指令，随后又继续只读探索 16 轮
/// 才动笔。新版把「说明结论/决定」与「立即执行」放进同一轮，并明确本条不是
/// 用户的新任务；同时要求用 todo_write 外化计划，既能让守卫计数归零，也避免
/// 后续每轮重新推导同一方案。
///
/// stage 1+ 要求兑现决策：按上一条声明的清单行动或收尾，禁止回到只读探查。
pub(super) fn build_low_output_nudge(stage: u8, rounds: u64) -> String {
    match stage {
        0 => format!(
            "（系统守卫提示，不是用户的新任务）你已连续 {rounds} 轮只读探查，尚未产生任何文件改动。\
             现在停止扩大探查范围，按以下顺序执行，不要再复述已知事实（正文控制在 10 行内）：\
             ① 用可核验证据（file:line / 命令输出）列出已确认结论，并单独标出未确认项；\
             ② 明确决定：立即修改某个已确认问题，还是分析已完成、直接交付最终报告；\
             ③ 若决定修改：先用 todo_write 把 1–3 个具体改动写成任务清单，\
             然后在同一轮内开始 edit_file 执行第一项；\
             ④ 不要重复读取已经读过的文件；只补读决定下一步所必需的最小片段。"
        ),
        _ => format!(
            "（系统守卫提示）你已连续 {rounds} 轮没有实质推进，且此前已要求你交付结论并做出决定。\
             现在不要再读取文件或复述方案：按上一条消息声明的任务清单立即执行下一个未完成项，\
             只做已确认的改动；若确实无法推进，用一句话说明阻碍并输出最终报告。\
             不得回到只读探查。"
        ),
    }
}

/// 守卫提示的去重指纹：数字归一后取哈希。
///
/// 守卫阈值是「持续区间」而不是一次性事件（例如「已连续约 N 秒、M 轮只读」），
/// 每秒的数字都在变。若按原文去重，同一条提示会每隔几轮换一次数字重新投递，
/// 模型仍把它读成新的指令并逐轮复述。把连续数字折叠成 `#` 后，同一族的提示
/// 共享一个指纹，一次 run 内只投递一次。
pub(super) fn guard_nudge_fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut in_digits = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                '#'.hash(&mut hasher);
            }
            in_digits = true;
        } else {
            in_digits = false;
            if ch.is_whitespace() {
                ' '.hash(&mut hasher);
            } else {
                ch.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// 单次 run 内最多注入多少次「完全相同工具调用」自纠偏提示。///
/// 对标 ZCode `ModelAnomalyGuardConfig.maxBudgetWarningsPerTurn`（默认 3）与
/// DSH `repeat-tool-reminder` 的 `[3, 5, 8]` 梯度：提示是给模型的自纠偏信号，
/// 不是无限复读的日志。超过次数后不再注入，避免守卫本身把上下文变成噪音。
pub(super) const MAX_REPEAT_TOOL_ADVISORIES: usize = 3;

/// 生成「完全相同的工具调用连续重复」提示正文（纯函数，便于单元测试）。
///
/// 对标 ZCode `buildRepeatedToolCallReminderBody` 与 DSH `repeat-tool-reminder`：
/// 重复调用首先是**模型自纠偏**信号，提示必须给出三条出路——使用已有结果、
/// 换一个明确不同的下一步、说明阻碍并收尾；同时明确「不是用户的新任务」，
/// 防止模型把它当成新的用户指令重新规划。
///
/// `stage` 从 0 递增，前两次逐步收紧，第 3 次是最后提示；之后由
/// [`MAX_REPEAT_TOOL_ADVISORIES`] 静默。与 DSH「跨过最高阈值后不再提醒」一致。
pub(super) fn build_repeat_tool_reminder(
    stage: u8,
    tool_name: &str,
    repeat_count: usize,
) -> String {
    let head = format!(
        "（系统守卫提示，不是用户的新任务）你刚以完全相同的参数连续调用 `{tool_name}` {repeat_count} 次。"
    );
    match stage {
        0 => format!(
            "{head}如果这几次的结果没有带来新信息，不要原样重试：\
             ① 直接使用已有结果进入下一步；\
             ② 只读工具换一个目标或参数，写入工具先核对上次结果是否已生效；\
             ③ 若确实无法推进，用一句话说明阻碍并输出最终结论。"
        ),
        1 => format!(
            "{head}重复仍在继续。停止原样重试，立即执行上一条提示中尚未完成的下一步；\
             若已没有任何新信息可获取，现在就收尾，不要再用相同调用确认。"
        ),
        _ => format!(
            "{head}这是最后一次自纠偏提示：下一步只允许二选一——\
             ① 换一个明确不同的操作并立即执行；② 输出最终结论与阻碍。\
             不得再次发起完全相同的调用。"
        ),
    }
}

/// 把 `todo_write` 维护的任务清单压缩成收敛提示的附录（纯函数）。
///
/// 对标 DSH `todo-reminder`：模型反复推理的常见原因之一是每轮重新推导计划。
/// 把已经外化的清单直接贴回提示，能让它按未完成项行动，而不是重新权衡全局。
/// 只列前 12 项，避免提示本身膨胀；状态优先取 `todo_write` 的真实状态，
/// 缺失时退回 `task_current` 的口径。
pub(super) fn build_task_plan_anchor(
    steps: &[String],
    statuses: &[String],
    current: usize,
) -> Option<String> {
    if steps.is_empty() {
        return None;
    }
    let mut out = String::from("\n\n已外化的任务清单（直接按未完成项执行，不要重新规划）：");
    for (i, step) in steps.iter().take(12).enumerate() {
        let mark = match statuses.get(i).map(String::as_str) {
            Some("completed") => "[x]",
            Some("in_progress") => "[>]",
            _ if i < current => "[x]",
            _ => "[ ]",
        };
        out.push_str(&format!("\n{mark} {step}"));
    }
    if steps.len() > 12 {
        out.push_str(&format!("\n… 另有 {} 项", steps.len() - 12));
    }
    Some(out)
}

/// 根据已失败的方案生成策略调整提示
pub(super) fn generate_strategy_hint(failed_approaches: &[String]) -> String {
    let mut result = String::new();
    result.push_str("\n【策略调整提示】\n");
    result.push_str("之前的尝试遇到了困难。不要只换一个参数重试：\n");
    for (i, approach) in failed_approaches.iter().enumerate() {
        result.push_str(&format!("{}. {}\n", i + 1, approach));
    }
    // E7：两次以上同族失败，优先怀疑"依赖模型不完整"，而不是参数写错。
    if failed_approaches.len() >= 2 {
        result.push_str(
            "注意：两次以上同族失败通常说明你的**依赖模型不完整**，不是某个参数写错。\n\
             请先列出该问题的完整依赖层（底层前提 → 主开关 → 辅助项 → 反向覆盖源），\n\
             逐层标『已确认/待确认/不适用』，再决定下一步。\n",
        );
    }
    result.push_str("建议：\n");
    result.push_str("  - 如果文件操作失败，先检查文件是否存在或路径是否正确\n");
    result.push_str("  - 如果搜索没有结果，尝试不同的关键词或更宽泛的搜索\n");
    result.push_str("  - 如果命令执行失败，检查命令语法、权限或依赖是否安装\n");
    result.push_str("  - 考虑使用更直接的工具替代多步骤组合\n");
    result.push_str("  - 如果以上方法都无效，请向用户说明问题并请求更多上下文\n");
    result
}

// =============================================================================
// System-reminder 注入（防止自主循环中的"乐观停止"）
// =============================================================================

/// 构建自主循环提醒
///
/// 在自主循环模式（多轮迭代）中每轮注入，告诉 Agent"你还在循环中，继续干活别停"。
/// autonomousLoopReminder。
pub(super) fn build_autonomous_loop_reminder(iteration: usize, max_iterations: usize) -> String {
    format!(
        "<system-reminder>\n\
         自主循环第 {current}/{max} 轮：处理上方工具结果并继续下一步，任务未真正完成前不要停止。\n\
         </system-reminder>",
        current = iteration + 1,
        max = max_iterations
    )
}

/// 构建停止前提醒
///
/// 当 Agent 尝试停止但任务可能未完成时注入，强制它检查任务进度。
/// stopReminder。
pub(super) fn build_stop_reminder(focus_task_id: Option<&str>) -> String {
    let task_hint = if let Some(id) = focus_task_id {
        format!("请查阅任务 {} 的进度记录（progress.md）。", id)
    } else {
        "请查阅最近活跃任务的进度记录。".to_string()
    };
    format!(
        "<system-reminder>\n\
         上一助手回合以停止结束。再次停止前，{task_hint}\n\
         对照任务规格与进度记录：未完成就继续下一步；只有规格真正满足，或需要你无法推断的用户信息时才停。\n\
         </system-reminder>",
        task_hint = task_hint
    )
}

/// 语义级写工具重复失败熔断阈值（对齐 Reasonix `repeatFailureBreakThreshold = 2`）
///
/// edit_file/multi_edit 以「old_string 锚点」为语义签名：同一条 old_string 失败
/// 达到该次数即阻塞。Read 不重置该预算——重读不会让过期的写锚点变得有效。
pub(super) const WRITE_FAILURE_FUSE_THRESHOLD: u8 = 2;

/// 写工具「重复成功」循环熔断阈值（对齐 Reasonix `repeatSuccessBreakThreshold`）
///
/// 与失败熔断不同，此处针对 **同参写工具连续成功** 的循环：即使每次写入都成功，
/// 同一写工具以相同参数在同轮内重复执行 N 次，往往是模型陷入空转（反复写同一文件、
/// 反复执行相同写入型命令）。达到该次数即在执行前阻塞，提示模型换策略。
pub(super) const WRITE_SUCCESS_FUSE_THRESHOLD: u8 = 3;

/// 将 old_strings 安全 join 成语义签名子串（`\u{1}` 分隔，替换内容内置分隔符）
pub(super) fn sanitize_join_failed_old_strings(old_strings: &[String]) -> String {
    let seps = |s: &str| s.replace(['\u{1}', '\u{0}'], " ");
    old_strings
        .iter()
        .map(|s| seps(s))
        .collect::<Vec<_>>()
        .join("\u{1}")
}

/// 判断一条 shell 命令是否属于「写入文件型」命令（对齐 Reasonix `isShellFileWriteCommand`）
///
/// 覆盖 POSIX 与 Windows/PowerShell 的常见写文件形态：
/// - 重定向写：`>` / `>>` / `1>` 等
/// - 写文件子命令：`cat >`、`echo >`、`printf >`、`tee -a`
/// - PowerShell 卷标：`Set-Content`、`Add-Content`、`Out-File`（含 `> file`）
/// - 追加/写入类：`New-Item -ItemType File` 等
///
/// 仅检测「命令本身要写文件」，避免把纯读操作误判为写型循环工具。
pub(super) fn is_shell_file_write_command(cmd: &str) -> bool {
    let lower = cmd.trim().to_lowercase();
    // 归一化空白便于检测 `> file` 与 `>> file`
    let compact: String = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.contains(" >") || compact.starts_with('>') {
        return true;
    }
    // 常见写文件子命令（允许命令后有重定向或直接写入）
    for pat in [
        "cat >",
        "cat >>",
        "echo >",
        "echo >>",
        "printf >",
        "printf >>",
        "tee ",
        "set-content",
        "add-content",
        "out-file",
        "set-content -path",
        "new-item -itemtype file",
        "copy-nowrite",
    ] {
        if compact.contains(pat) {
            return true;
        }
        if compact.starts_with(pat.trim_start()) {
            return true;
        }
    }
    false
}

/// 归一化 shell 写入命令：压缩空白、去首尾空格，用于生成稳定的成功签名
pub(super) fn normalize_shell_command(cmd: &str) -> String {
    cmd.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 判断命令串是否包含**写操作**（已假定入参为小写）
///
/// # 为什么单独抽成函数（v1.0.426）
///
/// 原先这段判据内联在配置文件保护分支里，无法被单元测试覆盖。
/// 而一旦把 `|`（管道）从链式操作符中移除，本列表就升级为拦截
/// 「以只读命令开头、管道后面偷偷写文件」的**唯一防线** ——
/// 漏一个 cmdlet 就是一条实际可利用的绕过路径。
///
/// # 必须穷尽的原因（一个真实漏洞）
///
/// 原先只列了 `tee `（带空格，bash 风格），PowerShell 的写法却是
/// `Tee-Object`（连字符）。若不补 `tee-object`，命令
///
/// ```powershell
/// Get-Content .env | Tee-Object -FilePath .env
/// ```
///
/// 既不含写操作符，又以 `get-content` 开头被判为只读 → **直接放行，.env 被覆写**。
/// 这类 cmdlet 必须在列表中显式补齐；宁可多拦，不可漏拦。
pub(super) fn has_shell_write_operator(cmd_lower: &str) -> bool {
    [
        // ── 重定向 ──
        ">",
        ">>",
        // ── Unix 工具 ──
        "tee ",
        "tee-object",
        "sed -i",
        "dd of=",
        "install -m",
        "rsync",
        "tar -x",
        "cpio",
        "cp ",
        "copy ",
        "mv ",
        "move ",
        "rm ",
        "del ",
        // ── Git 还原类 ──
        "git checkout",
        "git restore",
        // ── PowerShell 写 content ──
        "set-content",
        "add-content",
        "clear-content",
        "out-file",
        // ── PowerShell 导出类 ──
        "export-csv",
        "export-clixml",
        // ── PowerShell 对象写 operations ──
        "new-item",
        "remove-item",
        "copy-item",
        "move-item",
        "rename-item",
        "clear-item",
        // ── PowerShell 危险执行 ──
        "invoke-expression",
        "start-process",
        // ── .NET IO 直接写 ──
        "[io.file]::writealltext",
        "[io.file]::appendalltext",
        "[io.file]::copy",
        "[io.file]::move",
        "[io.file]::delete",
        "[system.io.file]::writealltext",
        "[system.io.file]::appendalltext",
        "[system.io.file]::copy",
        "[system.io.file]::move",
        "[system.io.file]::delete",
    ]
    .iter()
    .any(|p| cmd_lower.contains(p))
}

/// 剥掉 PowerShell 命令开头的变量赋值前缀，返回「实际执行的命令」部分。
///
/// # 为什么要剥（v1.0.426）
///
/// 只读判定用 `starts_with("get-content ")` 这类前缀匹配，而 PowerShell 里
/// 「先存进变量再处理」是极常见写法：
///
/// ```powershell
/// $c = Get-Content .env -ErrorAction SilentlyContinue
/// ```
///
/// 此时命令以 `$c = ` 开头，前缀匹配必然失败 → 纯只读命令被误判为「非只读」
/// → 配置文件保护把合法的读取请求拦下。
///
/// # 处理的两种形式
///
/// - 标量赋值：`$c = Get-Content ...`、`$x=$y = cmd ...`
/// - 命令式赋值（PowerShell 特有）：`@(Get-Content ...) = ...` 这类**输出流**
///   赋值写法。注意其括号内才是真正要执行的命令。
///
/// # 不处理的情况（宁严勿松）
///
/// 剥不出上述前缀时**原样返回** —— 只读白名单仍只认已知的只读命令，
/// 因此放行范围不会因为本函数而扩大；真正的写操作仍由
/// [`has_shell_write_operator`] 与 `has_chain_operator` 拦截。
/// 判定一条命令是否为**纯只读**（入参须已小写）
///
/// # 与「一刀切拒绝链式命令」的区别
///
/// 旧逻辑见到 `;` / `|` / 换行就拒绝整条命令，代价是把
/// `$c = Get-Content .env; if ($c) { ... }` 这类最常见的 PowerShell 排查写法
/// 一并拒掉。这里改为**按语句逐个判定**：每个语句都必须落在只读白名单里。
///
/// # 两道防线
///
/// 1. **间接执行黑名单**：`python`、`node`、`iex` 等能在不出现任何写关键字的
///    情况下执行任意代码。这不是冗余 —— 它们是绕过 `has_shell_write_operator`
///    关键字扫描的主要途径。
/// 2. **逐语句只读白名单**：每条语句要么是只读命令，要么是控制流关键字。
///    控制块内部由第 1 道 + `has_shell_write_operator` 交叉兜住。
pub(super) fn command_is_read_only(cmd_lower: &str) -> bool {
    // ── 防线一：间接执行（命中即否）──────────────────────────────────────
    // 这些解释器/宿主能在语句内部执行任意代码而不出现任何写关键字，
    // 是绕过 has_shell_write_operator 关键字扫描的主要途径。
    const INDIRECT_EXEC: &[&str] = &[
        "python",
        "perl",
        "ruby",
        "php ",
        "node ",
        "deno ",
        "lua ",
        "osascript",
        "curl ",
        "wget ",
        "bash ",
        "sh ",
        "zsh ",
        "pwsh",
        "powershell",
        "cmd ",
        "cmd.exe",
        "eval ",
        "iex ",
        "wscript",
        "cscript",
    ];
    if INDIRECT_EXEC.iter().any(|p| cmd_lower.contains(p)) {
        return false;
    }

    const READONLY_VERBS: &[&str] = &[
        "cat ",
        "ls ",
        "type ",
        "head ",
        "tail ",
        "get-content ",
        "get-childitem ",
        "get-item ",
        "show-content ",
        "grep ",
        "findstr ",
        "file ",
        "stat ",
        "wc ",
        "dir ",
        "more ",
        "less ",
        "echo ",
        "write-host ",
        "write-output ",
    ];

    // PowerShell / bash 控制流：本身不改文件，块内写操作由防线一与写关键字扫描兜底
    const CONTROL_KEYWORDS: &[&str] = &[
        "if ", "if(", "else", "elseif", "for ", "for(", "foreach ", "foreach(", "while ", "while(",
        "do ", "switch ", "switch(", "try ", "try{", "catch", "finally",
    ];

    for stmt in cmd_lower.split([';', '\n', '\r']) {
        // `&&` / `||` 与 `;` 同为语句分隔符；注意必须在拆 `|` 之前处理 `||`
        for stmt in stmt.split("&&").flat_map(|s| s.split("||")) {
            let core = strip_powershell_assignment(stmt.trim()).trim_start();
            if core.is_empty() {
                continue;
            }
            let ok = READONLY_VERBS.iter().any(|v| core.starts_with(v))
                || CONTROL_KEYWORDS.iter().any(|k| core.starts_with(k));
            if !ok {
                return false;
            }
        }
    }
    true
}

pub(super) fn strip_powershell_assignment(cmd: &str) -> &str {
    let s = cmd.trim_start();

    // 形式一：`@(...) = ` —— 命令式赋值，命令在括号内
    // 用手写扫描找与 `@(` 配对的 `)`，避免误切嵌套括号。
    if s.starts_with("@(") {
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut close = None;
        // 跳过字符串字面量，避免 `')'` 之类内容干扰括号配对
        let mut in_str: Option<u8> = None;
        for (i, &b) in bytes.iter().enumerate() {
            match in_str {
                Some(q) => {
                    if b == q {
                        in_str = None;
                    }
                }
                None => match b {
                    b'\'' | b'"' => in_str = Some(b),
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(i);
                            break;
                        }
                    }
                    _ => {}
                },
            }
        }
        if let Some(ci) = close {
            // 仅当`) `之后紧跟赋值号时才认定为命令式赋值
            let after = s[ci + 1..].trim_start();
            if after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>") {
                let inner = s[2..ci].trim();
                if !inner.is_empty() {
                    return strip_powershell_assignment(inner);
                }
            }
        }
        return s;
    }

    // 形式二：`$name = `（可连续：`$a = $b = cmd`）
    // 必须校验 `$` 后紧跟合法变量名，且跳过空格后才见 `=`，
    // 以免把 `$env:PATH` 之类的引用或比较表达式误当成赋值。
    let mut rest = s;
    loop {
        let t = rest.trim_start();
        let Some(after_dollar) = t.strip_prefix('$') else {
            return rest;
        };
        let name_len = after_dollar
            .char_indices()
            .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
            .map(|(i, c)| i + c.len_utf8())
            .last()
            .unwrap_or(0);
        if name_len == 0 {
            return rest;
        }
        let after_name = &after_dollar[name_len..];
        let after_eq = after_name.trim_start();
        // 单个 `=` 才是赋值；`==` 是比较，`=>` 不是 PowerShell 语法
        if !after_eq.starts_with('=') || after_eq.starts_with("==") || after_eq.starts_with("=>") {
            return rest;
        }
        let cmd_part = after_eq[1..].trim_start();
        if cmd_part.is_empty() {
            return rest;
        }
        rest = cmd_part;
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 截断字符串到指定长度（字符级别，UTF-8 安全）
pub(super) fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

/// 将各维度审查结果汇总为一段紧凑的 Markdown 小结（auto_review 回写用）。
///
/// - 每个维度一行评分 + 问题数；
/// - 只展开 critical/high/medium 问题（low/info 仅计数），每维度最多 5 条，
///   防止问题过多撑爆上下文；
/// - `changed_files` 非空时在开头列出审查作用域。
pub(super) fn format_review_summary(results: &[ReviewResult], changed_files: &[String]) -> String {
    let mut md = String::from("### 自动代码审查小结\n");
    if changed_files.is_empty() {
        md.push_str("> 作用域：未定位到本轮变更文件，已对全项目做只读审查（耗时/成本更高）\n");
    } else {
        md.push_str(&format!(
            "> 作用域：本轮变更文件 {} 个（git 工作区/最近提交）\n",
            changed_files.len()
        ));
    }

    let mut total_real_issues = 0usize;
    for r in results {
        let serious = r
            .issues
            .iter()
            .filter(|i| {
                matches!(
                    i.severity.to_lowercase().as_str(),
                    "critical" | "high" | "medium"
                )
            })
            .count();
        total_real_issues += serious;
        md.push_str(&format!(
            "\n**{}**：评分 {}/10，问题 {} 个（严重/高/中 {}）\n",
            r.dimension,
            r.score,
            r.issues.len(),
            serious
        ));
        for issue in r
            .issues
            .iter()
            .filter(|i| {
                matches!(
                    i.severity.to_lowercase().as_str(),
                    "critical" | "high" | "medium"
                )
            })
            .take(5)
        {
            let loc = match (&issue.file_path, issue.line_number) {
                (Some(p), Some(n)) => format!("`{}:{}` ", p, n),
                (Some(p), None) => format!("`{}` ", p),
                _ => String::new(),
            };
            md.push_str(&format!(
                "- [{}] {}{}",
                issue.severity.to_uppercase(),
                loc,
                issue.description
            ));
            if let Some(fix) = &issue.fix_suggestion {
                md.push_str(&format!("（建议：{}）", fix));
            }
            md.push('\n');
        }
    }

    if total_real_issues == 0 {
        md.push_str("\n未发现严重/高/中等级问题。");
    } else {
        md.push_str("\n请在交付前确认以上问题；如需修复可直接要求处理。");
    }
    md
}

/// 从子代理输出中解析审查结果
///
/// 尝试从 LLM 的文本输出中提取结构化的审查信息。
/// 如果解析失败，将原始输出作为建议返回。
pub(super) fn parse_review_output(dimension: &ReviewDimension, output: &str) -> ReviewResult {
    let mut score: u8 = 8;
    let mut issues: Vec<ReviewIssue> = Vec::new();
    let mut suggestions: Vec<String> = Vec::new();

    // 尝试提取评分
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## 评分") || trimmed.starts_with("# 评分") {
            // 尝试从 "## 评分: X/10" 或 "## 评分：X/10" 中提取数字
            // 同时支持 ASCII 冒号和全角冒号
            let after_label = if let Some(pos) = trimmed.find('：') {
                &trimmed[pos + '：'.len_utf8()..]
            } else if let Some(pos) = trimmed.find(':') {
                &trimmed[pos + 1..]
            } else {
                continue;
            };
            let num_str: String = after_label
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(s) = num_str.parse::<u8>() {
                if (1..=10).contains(&s) {
                    score = s;
                }
            }
        }
    }

    // 解析问题行（格式: - [严重程度] 文件:行号 - 描述 (修复建议)）
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("- [") {
            // 提取严重程度
            if let Some(end_bracket) = trimmed.find(']') {
                let severity = trimmed[3..end_bracket].trim().to_string();
                let rest = &trimmed[end_bracket + 1..].trim_start();

                // 尝试提取文件路径和行号
                let (file_path, line_number, description, fix_suggestion) =
                    parse_issue_detail(rest);

                issues.push(ReviewIssue {
                    severity,
                    file_path,
                    line_number,
                    description,
                    fix_suggestion,
                });
            }
        } else if trimmed.starts_with("- ") && !trimmed.starts_with("- [") {
            // 普通建议行
            suggestions.push(trimmed[2..].trim().to_string());
        }
    }

    ReviewResult {
        dimension: dimension.to_string(),
        issues,
        score,
        suggestions,
    }
}

/// 解析问题详情
pub(super) fn parse_issue_detail(
    rest: &str,
) -> (Option<String>, Option<u32>, String, Option<String>) {
    // 尝试匹配 "文件:行号 - 描述 (修复建议)" 格式
    let rest = rest.trim_start_matches('-').trim();

    // 尝试提取修复建议（括号内的内容）
    let (main_part, fix_suggestion) = if let Some(start) = rest.rfind('(') {
        if let Some(end) = rest.rfind(')') {
            if start < end {
                let fix = rest[start + 1..end].trim().to_string();
                let main = rest[..start].trim().to_string();
                (main, Some(fix))
            } else {
                (rest.to_string(), None)
            }
        } else {
            (rest.to_string(), None)
        }
    } else {
        (rest.to_string(), None)
    };

    // 尝试从 main_part 中提取文件路径和行号
    let dash_pos = main_part.find(" - ");
    if let Some(pos) = dash_pos {
        let location_part = main_part[..pos].trim();
        let description = main_part[pos + 3..].trim().to_string();

        // 尝试解析 "文件:行号" 格式
        if let Some(colon_pos) = location_part.rfind(':') {
            let file_str = location_part[..colon_pos].trim().to_string();
            let line_str = &location_part[colon_pos + 1..];
            let line_num = line_str.trim().parse::<u32>().ok();
            (Some(file_str), line_num, description, fix_suggestion)
        } else {
            (
                Some(location_part.to_string()),
                None,
                description,
                fix_suggestion,
            )
        }
    } else {
        (None, None, main_part, fix_suggestion)
    }
}

/// 从子代理输出中解析简化结果
///
/// 尝试从 LLM 的文本输出中提取结构化的简化信息。
pub(super) fn parse_simplify_output(file_path: &str, output: &str) -> SimplifyResult {
    let mut complexities: Vec<ComplexityIssue> = Vec::new();
    let mut suggestions: Vec<SimplifySuggestion> = Vec::new();
    let mut lines_savable: u32 = 0;

    // 第一遍：解析复杂性问题，但跳过简化建议区域的行
    let mut in_suggestions_section = false;
    for line in output.lines() {
        let trimmed = line.trim();

        // 跟踪是否进入简化建议区域
        if trimmed.starts_with("## 简化建议") {
            in_suggestions_section = true;
            continue;
        }
        if trimmed.starts_with("## ") && in_suggestions_section {
            in_suggestions_section = false;
        }

        // 解析复杂性问题（格式: - [类型] 位置 - 描述），跳过简化建议区域
        if !in_suggestions_section && trimmed.starts_with("- [") && !trimmed.contains("位置") {
            if let Some(end_bracket) = trimmed.find(']') {
                let issue_type = trimmed[3..end_bracket].trim().to_string();
                let rest = &trimmed[end_bracket + 1..].trim_start();
                let rest = rest.trim_start_matches('-').trim();

                let dash_pos = rest.find(" - ");
                if let Some(pos) = dash_pos {
                    let location = rest[..pos].trim().to_string();
                    let description = rest[pos + 3..].trim().to_string();
                    complexities.push(ComplexityIssue {
                        issue_type,
                        location,
                        description,
                    });
                } else {
                    complexities.push(ComplexityIssue {
                        issue_type,
                        location: String::new(),
                        description: rest.to_string(),
                    });
                }
            }
        }

        // 解析可节省行数（同时支持 ASCII 冒号和全角冒号）
        if trimmed.contains("可节省行数") {
            let num_str = if let Some(pos) = trimmed.find('：') {
                let after = &trimmed[pos + '：'.len_utf8()..];
                after
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            } else if let Some(pos) = trimmed.find(':') {
                let after = &trimmed[pos + 1..];
                after
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            } else {
                String::new()
            };
            if let Ok(n) = num_str.parse::<u32>() {
                lines_savable = n;
            }
        }
    }

    // 将非问题、非元数据的行作为简化建议
    let mut in_suggestions = false;
    let mut current_suggestion: Option<SimplifySuggestion> = None;

    for line in output.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with("## 简化建议") {
            in_suggestions = true;
            continue;
        }
        if trimmed.starts_with("## ") && in_suggestions {
            in_suggestions = false;
            if let Some(s) = current_suggestion.take() {
                suggestions.push(s);
            }
            continue;
        }

        if in_suggestions && trimmed.starts_with("- [") {
            // 保存之前的建议
            if let Some(s) = current_suggestion.take() {
                suggestions.push(s);
            }

            if let Some(end_bracket) = trimmed.find(']') {
                let suggestion_type = trimmed[3..end_bracket].trim().to_string();
                let description = trimmed[end_bracket + 1..]
                    .trim_start_matches('-')
                    .trim()
                    .to_string();
                current_suggestion = Some(SimplifySuggestion {
                    suggestion_type,
                    description,
                    original: None,
                    simplified: None,
                });
            }
        } else if in_suggestions {
            if let Some(ref mut s) = current_suggestion {
                if trimmed.starts_with("原始:") || trimmed.starts_with("原始：") {
                    let code = trimmed
                        .trim_start_matches("原始:")
                        .trim_start_matches("原始：")
                        .trim();
                    s.original = Some(
                        code.trim_start_matches('`')
                            .trim_end_matches('`')
                            .to_string(),
                    );
                } else if trimmed.starts_with("简化:") || trimmed.starts_with("简化：") {
                    let code = trimmed
                        .trim_start_matches("简化:")
                        .trim_start_matches("简化：")
                        .trim();
                    s.simplified = Some(
                        code.trim_start_matches('`')
                            .trim_end_matches('`')
                            .to_string(),
                    );
                }
            }
        }
    }

    // 保存最后一个建议
    if let Some(s) = current_suggestion.take() {
        suggestions.push(s);
    }

    SimplifyResult {
        file_path: file_path.to_string(),
        complexities,
        suggestions,
        lines_savable,
    }
}

/// 判断一条用户消息是否为「元反馈 / 情绪表达」而不是新任务。
///
/// 会话 B 实证：用户说 `你可真是太蠢了`，下一轮压缩把它写成
/// `=== 原始用户任务目标 ===`，并据此续行 3 次。根目标不能被这类消息覆盖。
/// 规则刻意保守：只认短消息里的明确情绪词或纯反馈短语；
/// 长消息即使带情绪（"这个蠢设计怎么修"）仍视为真实任务。
pub(super) fn is_meta_feedback_message(msg: &str) -> bool {
    let t = msg.trim();
    let chars: usize = t.chars().count();
    if chars == 0 || chars > 30 {
        return false;
    }
    // 带疑问/求解意图的长短句（"这个蠢设计怎么修？"）仍是真实任务，不是纯情绪。
    if t.contains('?')
        || t.contains('？')
        || t.contains("怎么")
        || t.contains("如何")
        || t.contains("为什么")
    {
        return false;
    }
    const EMOTION: &[&str] = &[
        "蠢",
        "笨",
        "垃圾",
        "废物",
        "傻子",
        "你到底",
        "搞什么",
        "什么玩意",
        "没用",
        "不行",
        "又不行",
        "烦",
        "气死",
    ];
    const FEEDBACK: &[&str] = &[
        "不对",
        "重来",
        "你在干嘛",
        "认真点",
        "别问了",
        "快点",
        "真蠢",
        "太蠢",
    ];
    EMOTION.iter().any(|k| t.contains(k)) || FEEDBACK.iter().any(|k| t.contains(k))
}
