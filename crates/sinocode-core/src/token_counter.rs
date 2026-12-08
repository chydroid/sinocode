//! 精确 Token 计数模块
//!
//! 基于词级别分析，模拟 BPE 分词行为，精度远优于字符比例估算。
//! 参考 GPT tokenizer 的分词特性：按词边界、标点、空白分割。
//!
//! # 算法概述
//!
//! - ASCII 字母数字按词分组，根据词长估算 token 数
//! - CJK 字符每个约 1.5 token
//! - 标点符号和特殊字符每个约 1 token
//! - 连续空白合并计算，约 0.5 token
//! - 表情符号和其他 Unicode 每个约 2.5 token
//! - 最终结果加 5% 安全余量（宁可多估不可少估）
//!
//! 该算法不依赖特定 tokenizer，提供一个比字符比例更准确的通用估算。

// =============================================================================
// Token 计数器
// =============================================================================

/// B3: 文本级 token 缓存
///
/// 缓存文本哈希 → token 数的映射，避免相同文本（如系统提示词、重复工具结果）重复计算。
/// 使用 OnceLock 全局缓存，无需修改 PromptMessage 结构体或调用方代码。
/// 缓存上限 1024 条。
///
/// 淘汰策略为 FIFO（`VecDeque` 插入序，`pop_front()` 淘汰最旧）：同一文本
/// 的 token 数永不变化，只要容量覆盖工作集，FIFO 与 LRU 命中率等价，却省掉了
/// 命中时把条目移到队尾的 O(n) 开销。原注释误称「真正的 LRU」，实际 `get` 从未
/// 调整顺序。
///
/// 容量按「每条消息一份文本」估算：一条 500 步的会话会产生上千条不同文本，
/// 256 条在长会话里会被逐出到命中率趋零，重复扫描退化为全量词法计算。
static TOKEN_CACHE: std::sync::OnceLock<std::sync::Mutex<TokenCache>> = std::sync::OnceLock::new();

const TOKEN_CACHE_CAPACITY: usize = 1024;

// =============================================================================
// P1-2：tokPerChar 校准（从真实 usage 自适应）
//
// 启发式估算与真实 tokenizer 存在系统性偏差（不同模型/语言差异可达 ±50%）。
// 每次推理后用 API 返回的真实 prompt_tokens 观测值校准全局缩放因子（EMA 平滑，
// 比例限制在 [0.25, 4.0] 防异常样本污染），后续估算自动逼近真实值，
// 压缩触发阈值 / verbatim tail 预算的判定随之更准确。
// =============================================================================

/// 校准因子定点数基数（1_000_000 表示 1.0，避免 AtomicF64 依赖）
const CALIBRATION_FIXED: u64 = 1_000_000;

/// 全局校准因子（定点数），初始 1.0
static TOKEN_CALIBRATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(CALIBRATION_FIXED);

/// 获取当前校准因子
pub fn calibration_factor() -> f64 {
    TOKEN_CALIBRATION.load(std::sync::atomic::Ordering::Relaxed) as f64 / CALIBRATION_FIXED as f64
}

/// 用真实 usage 校准 token 估算
///
/// `estimated`：本地对同一请求消息的估算 token；`actual`：API 返回的 prompt_tokens。
/// EMA 平滑系数 0.2，比例钳制到 [0.25, 4.0]。
pub fn observe_actual_tokens(estimated: usize, actual: usize) {
    use std::sync::atomic::Ordering;
    if estimated == 0 || actual == 0 {
        return;
    }
    let ratio = (actual as f64 / estimated as f64).clamp(0.25, 4.0);
    let current = calibration_factor();
    let next = current * 0.8 + ratio * 0.2;
    // 钳制整体因子范围，防长期漂移到荒谬值
    let next = next.clamp(0.25, 4.0);
    TOKEN_CALIBRATION.store((next * CALIBRATION_FIXED as f64) as u64, Ordering::Relaxed);
}

/// 重置校准因子（测试用）
#[cfg(test)]
pub fn reset_calibration() {
    TOKEN_CALIBRATION.store(CALIBRATION_FIXED, std::sync::atomic::Ordering::Relaxed);
}

/// 一次校准观测的输入对：`(本地估算, 真实输入 token)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalibrationSample {
    pub estimated: usize,
    pub actual: usize,
}

/// 从一次推理的 usage 构造校准样本（纯函数，便于回归测试）。
///
/// 两个口径都容易写错，集中在这里：
/// - `estimated` 必须是**本轮请求发送前**的消息估算。调用方若在
///   `messages.push(assistant_msg)` 之后才估算，会把模型刚生成的输出也算进
///   输入，校准因子被系统性压向「估算偏大 → 比例偏小」，后续压缩阈值判定
///   随之失真。
/// - `actual` 必须用协议感知的 [`Usage::billable_input_tokens`]：Anthropic 的
///   `prompt_tokens` 不含缓存读/写两块，直接用它会让比例被系统性算小；
///   OpenAI/DeepSeek 的 `prompt_tokens` 已含缓存命中，重复相加会翻倍。
///
/// 任一值为 0 时返回 `None`（与 `observe_actual_tokens` 的跳过条件一致）。
pub fn calibration_sample(
    estimated: usize,
    usage: &sinocode_models::types::Usage,
    provider: &sinocode_models::provider::ProviderType,
) -> Option<CalibrationSample> {
    let actual = usage.billable_input_tokens(provider.clone()) as usize;
    if estimated == 0 || actual == 0 {
        return None;
    }
    Some(CalibrationSample { estimated, actual })
}

/// R10-F15: token 缓存（HashMap + VecDeque 维护插入顺序）
struct TokenCache {
    /// key → token 数
    map: std::collections::HashMap<u64, usize>,
    /// 插入顺序（最旧在前），用于 FIFO 淘汰
    order: std::collections::VecDeque<u64>,
}

impl TokenCache {
    fn new() -> Self {
        Self {
            map: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
        }
    }

    fn get(&self, key: &u64) -> Option<usize> {
        self.map.get(key).copied()
    }

    fn insert(&mut self, key: u64, value: usize, capacity: usize) {
        if !self.map.contains_key(&key) {
            self.order.push_back(key);
        }
        self.map.insert(key, value);
        // LRU 淘汰：超限时移除最旧条目
        while self.order.len() > capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// 计算文本的 FNV-1a 哈希（快速、无碰撞风险低，用于缓存键）
fn text_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Token 计数器
///
/// 提供基于词级别分析的 Token 估算，模拟 BPE 分词行为。
/// 比简单的字符比例估算更精确，适用于中英文混合文本和代码。
pub struct TokenCounter;

impl TokenCounter {
    /// 计算文本的 token 数
    ///
    /// # 算法
    ///
    /// 1. 按词边界分割为单词
    /// 2. 每个英文单词约 1-2 token（长单词更多）
    /// 3. CJK 字符每个约 1.5 token
    /// 4. 标点符号通常 1 token
    /// 5. 代码中的特殊符号（{}[]()<>+= 等）各约 1 token
    pub fn count_tokens(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }

        // P1-2: 应用全局校准因子（缓存/计算均存原始估算，出口统一缩放）
        let apply_calibration = |raw: usize| -> usize {
            let factor = calibration_factor();
            if (factor - 1.0).abs() < f64::EPSILON {
                raw
            } else {
                ((raw as f64) * factor).ceil() as usize
            }
        };

        // B3: 短文本（< 32 字符）不缓存，计算比查表更快
        if text.len() < 32 {
            return apply_calibration(Self::count_tokens_uncached(text));
        }

        // B3: 先去缓存表确认命中；只有未命中才计算（避免双重加锁）
        let key = text_hash(text);
        let cache = TOKEN_CACHE.get_or_init(|| std::sync::Mutex::new(TokenCache::new()));
        let cached = cache.lock().ok().and_then(|c| c.get(&key));
        if let Some(count) = cached {
            return apply_calibration(count);
        }

        let count = Self::count_tokens_uncached(text);

        // B3: 写入缓存（FIFO 淘汰最旧条目）
        if let Ok(mut cache) = cache.lock() {
            cache.insert(key, count, TOKEN_CACHE_CAPACITY);
        }

        apply_calibration(count)
    }

    /// 不带缓存的 token 计数（内部实现）
    ///
    /// 直接按 UTF-8 字节游走：ASCII 段零分配，只有遇到非 ASCII 字节才解码
    /// 一个 `char`。旧实现先 `Vec<char>` 全量展开（4 字节/字符 + 一次分配），
    /// 1MB 工具输出会瞬时占用约 4MB 且实测慢 2× 以上。判据顺序与旧实现
    /// 严格一致（空白 → ASCII 标点 → CJK → 其它），数值结果不变。
    fn count_tokens_uncached(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }

        let bytes = text.as_bytes();
        let n = bytes.len();
        let mut tokens: f64 = 0.0;
        let mut i = 0;

        while i < n {
            let byte = bytes[i];

            if byte.is_ascii_alphanumeric() {
                // 收集连续的 ASCII 字母数字组成单词
                let start = i;
                while i < n && bytes[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                tokens += word_token_count(i - start);
            } else if byte.is_ascii_whitespace() {
                // 连续空白合并计算，约 0.5 token；Unicode 空白也并入同一段
                loop {
                    while i < n && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < n && bytes[i] >= 0x80 {
                        let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
                        if ch.is_whitespace() {
                            i += ch.len_utf8();
                            continue;
                        }
                    }
                    break;
                }
                tokens += 0.5;
            } else if byte < 0x80 {
                // ASCII 标点符号和特殊字符，每个约 1 token
                tokens += 1.0;
                i += 1;
            } else {
                // 非 ASCII：解码一个字符后按原判据分类
                let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
                if ch.is_whitespace() {
                    // 独立出现的 Unicode 空白（前一段不是 ASCII 空白）
                    while i < n {
                        let c = match text[i..].chars().next() {
                            Some(c) => c,
                            None => break,
                        };
                        if !c.is_whitespace() {
                            break;
                        }
                        i += c.len_utf8();
                    }
                    tokens += 0.5;
                } else if is_cjk_char(ch) {
                    // CJK 字符每个约 1.5 token
                    tokens += 1.5;
                    i += ch.len_utf8();
                } else {
                    // 表情符号和其他 Unicode，每个约 2.5 token
                    tokens += 2.5;
                    i += ch.len_utf8();
                }
            }
        }

        // 加 5% 安全余量（宁可多估不可少估）
        let total = tokens * 1.05;
        total.ceil() as usize
    }

    /// 计算单条消息的 token 数（含角色标记开销）
    ///
    /// 每条消息有约 4 token 的固定开销（role + 格式标记）。
    pub fn count_message_tokens(role: &str, content: &str) -> usize {
        // 4 token 固定开销 + 内容 token + 角色名 token
        4 + Self::count_tokens(role) + Self::count_tokens(content)
    }

    /// 计算消息列表的总 token 数
    ///
    /// 包含每条消息的开销 + 3 token 的对话尾部开销。
    ///
    /// 消息格式为 JSON 对象，需包含 `role` 和 `content` 字段。
    /// `content` 可以是字符串或内容块数组（仅统计 `type=text` 块的文本）。
    pub fn count_messages_tokens(messages: &[serde_json::Value]) -> usize {
        let mut total = 0usize;
        for msg in messages {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let content = extract_content_string(msg);
            total += Self::count_message_tokens(role, &content);
        }
        // 对话尾部开销（引导模型回复的标记）
        total + 3
    }

    /// 估算代码文件的 token 数
    ///
    /// 代码中符号密度更高，在通用计数基础上额外加 10% 余量，
    /// 覆盖代码特有的多字符运算符被拆分等情况。
    pub fn count_code_tokens(code: &str) -> usize {
        if code.is_empty() {
            return 0;
        }
        let base = Self::count_tokens(code);
        (base as f64 * 1.10).ceil() as usize
    }

    /// 估算单次模型调用的 USD 成本（集成 models.dev 定价目录）。
    ///
    /// 内部调用 `sinocode_models::pricing::estimate_cost`，定价数据来自
    /// models.dev 24h 磁盘缓存，永不阻塞网络。
    ///
    /// # 参数
    /// - `provider_type`：provider 类型
    /// - `model`：模型 ID
    /// - `input_text`：输入文本（自动估算 token 数）
    /// - `output_text`：输出文本（自动估算 token 数）
    /// - `cache_read_tokens`：缓存读 token 数（可选）
    ///
    /// # 返回
    /// `Some(usd)` 表示有定价可估算；`None` 表示缓存未命中或无该 provider 映射。
    pub fn estimate_call_cost(
        provider_type: &sinocode_models::ProviderType,
        model: &str,
        input_text: &str,
        output_text: &str,
        cache_read_tokens: Option<usize>,
    ) -> Option<f64> {
        let input_tokens = Self::count_tokens(input_text);
        let output_tokens = Self::count_tokens(output_text);
        sinocode_models::pricing::estimate_cost(
            provider_type,
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
        )
    }

    /// 估算消息列表的 USD 成本（集成 models.dev 定价目录）。
    ///
    /// 将消息列表的 `role`+`content` 文本合并估算输入 token 数，
    /// 然后调用 `estimate_cost` 计算成本。适用于预估整段对话的输入成本。
    ///
    /// # 参数
    /// - `provider_type`：provider 类型
    /// - `model`：模型 ID
    /// - `messages`：JSON 消息列表（与 `count_messages_tokens` 相同格式）
    /// - `output_text`：预期的输出文本（用于估算输出成本）
    pub fn estimate_messages_cost(
        provider_type: &sinocode_models::ProviderType,
        model: &str,
        messages: &[serde_json::Value],
        output_text: &str,
    ) -> Option<f64> {
        let input_tokens = Self::count_messages_tokens(messages);
        let output_tokens = Self::count_tokens(output_text);
        sinocode_models::pricing::estimate_cost(
            provider_type,
            model,
            input_tokens,
            output_tokens,
            None,
        )
    }
}

// =============================================================================
// 上下文 Token 估算的「真实 usage 锚定」（v1.0.414，对标 Pi estimate.ts）
// =============================================================================
//
// 全量词法模拟每轮重算整段上下文，且误差依赖单一全局校准因子；压缩/裁剪后
// 因子对新前缀并不敏感。Pi 的做法：以最近一次成功响应中 API 上报的真实
// usage 为锚点（前缀零误差），仅对锚点之后新增的消息做词法增量估算——
// 精度等价于 API 口径，成本从 O(全量) 降到 O(尾部)。
//
// 在 SinoCode 中的一致性保证：
// - 4 层管线对 `self.messages` 就地裁剪后才发请求（agent/ BuildingPrompt），
//   usage 描述的发送集与后续 self.messages 的前缀一致，assistant/工具结果
//   仅追加在尾部；
// - 锚点用「assistant 消息指纹 + rposition 定位」校验，不依赖消息下标：
//   压缩/rewind/历史重建后指纹找不到 → 自动回退全量估算；
// - fewshot 等只随请求发送、不留在 self.messages 的附加段会造成恒定小幅
//   高估（方向安全：压缩只会略提前，绝无漏触发）；
// - 任何显式前缀变更（压缩成功、message_rewind）应主动调用失效，指纹为
//   第二道保险。

/// 锚点 assistant 消息的轻量指纹
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFingerprint {
    /// 正文 UTF-8 字节数
    content_bytes: usize,
    /// 携带的工具调用数
    tool_call_count: usize,
}

impl MessageFingerprint {
    /// 为一条 assistant 消息生成指纹
    pub fn of(msg: &sinocode_models::types::ChatMessage) -> Self {
        Self {
            content_bytes: msg.content.text_len(),
            tool_call_count: msg.tool_calls.as_ref().map(|v| v.len()).unwrap_or(0),
        }
    }
}

/// 上下文 token 锚点：最近一次成功推理的真实 API usage
#[derive(Debug, Clone)]
pub struct ContextTokenAnchor {
    /// 产生该 usage 的 assistant 消息指纹
    pub assistant: MessageFingerprint,
    /// 纯对话历史口径的真实 token（输入含缓存读/写 + 本次输出，再扣除
    /// 建立时刻头部注入段 system/few-shot/envelope 的词法估算）。
    ///
    /// 为什么要扣注入段：BuildingPrompt 每轮把系统提示/few-shot/运行态信封
    /// 装配进 self.messages 头部后发送，下一轮压缩检查在「few-shot 已剥离、
    /// system/envelope 尚未剥离」的中间态进行；锚点只锚定跨轮稳定的对话
    /// 历史，注入段在估算时按检查时刻的实际头部另行加回，避免 few-shot
    /// 恒定高估或动态系统段新旧版本串味。
    pub history_total_tokens: usize,
}

impl ContextTokenAnchor {
    /// 从 assistant 消息与真实 usage 构建锚点。
    ///
    /// - `input_tokens_incl_cache` 取 `Usage::billable_input_tokens(provider)`：
    ///   OpenAI 系 prompt_tokens 已含缓存命中；Anthropic 需另加 cache_read
    ///   与 cache_creation；
    /// - `injected_overhead_tokens` 为建立时刻头部注入段（system/few-shot/
    ///   envelope）的词法估算，由调用方按装配规则计算后传入。
    pub fn new(
        assistant_msg: &sinocode_models::types::ChatMessage,
        usage: &sinocode_models::types::Usage,
        input_tokens_incl_cache: u64,
        injected_overhead_tokens: usize,
    ) -> Self {
        let raw_total = input_tokens_incl_cache as usize + usage.completion_tokens as usize;
        Self {
            assistant: MessageFingerprint::of(assistant_msg),
            history_total_tokens: raw_total.saturating_sub(injected_overhead_tokens),
        }
    }
}

/// 单条 ChatMessage 的词法 token 估算（含 role 固定开销、工具调用参数、思考）
///
/// 与 `count_messages_tokens(serde_json::Value)` 同口径，但直接消费强类型
/// 消息，免去 JSON 构造；工具调用按 name+arguments 原文估算（参数 JSON
/// 是输入的一部分），reasoning_content 历史重发时会计入，保守不遗漏。
pub fn count_chat_message_tokens(msg: &sinocode_models::types::ChatMessage) -> usize {
    // 4 token 固定开销（role + 信封）
    let content = msg.content.as_text_cow();
    let mut tokens =
        4usize + TokenCounter::count_tokens(&msg.role) + TokenCounter::count_tokens(&content);
    if let Some(tcs) = &msg.tool_calls {
        for tc in tcs {
            tokens += 4
                + TokenCounter::count_tokens(&tc.function.name)
                + TokenCounter::count_tokens(&tc.function.arguments);
        }
    }
    if let Some(reasoning) = &msg.reasoning_content {
        tokens += TokenCounter::count_tokens(reasoning);
    }
    if let Some(name) = &msg.name {
        tokens += TokenCounter::count_tokens(name);
    }
    if let Some(id) = &msg.tool_call_id {
        tokens += TokenCounter::count_tokens(id);
    }
    tokens
}

/// 估算当前上下文 token：优先「真实 usage 锚点 + 尾部增量」，锚点失效则回退全量。
///
/// - 锚点命中（最后一条指纹匹配的 assistant 位于 idx）：
///   `history_total_tokens + Σ(estimate(msg[idx+1..])) + current_injected_tokens`；
///   其中 `current_injected_tokens` 是检查时刻仍留在消息头部的注入段
///   （system/envelope，few-shot 已被剥离时自然为不含 few-shot 的值）；
/// - 找不到指纹（压缩/rewind/重建后）或无锚点：全量词法估算 + 3 token
///   尾部开销（全量求和本身已含头部注入段，不再另加）。
pub fn estimate_context_tokens(
    messages: &[sinocode_models::types::ChatMessage],
    anchor: Option<&ContextTokenAnchor>,
    current_injected_tokens: usize,
) -> usize {
    // 热路径刻意不经过 `measure_context`：那条路径要为 `/context` 额外生成
    // per-message 表（一次 Vec 分配）。这里只求和，口径与 `measure_context` 一致，
    // 由 `measure_context_matches_estimate_and_prices_each_message` 锁死。
    if let Some(a) = anchor {
        if let Some(idx) = messages
            .iter()
            .rposition(|m| m.role == "assistant" && MessageFingerprint::of(m) == a.assistant)
        {
            let trailing: usize = messages[idx + 1..]
                .iter()
                .map(count_chat_message_tokens)
                .sum();
            return a.history_total_tokens + trailing + current_injected_tokens;
        }
    }
    messages
        .iter()
        .map(count_chat_message_tokens)
        .sum::<usize>()
        + 3
}

/// 一次上下文计量的完整快照（诊断/展示用，不进入热路径）
///
/// `total` 与 [`estimate_context_tokens`] 完全同口径（锚点优先，缺失回退全量）；
/// `per_message` 是按消息的词法估算，用于 `/context` 找出最大消耗者。
/// 热路径（每轮多次触发）仍只调用 `estimate_context_tokens`，避免这里为
/// per-message 表付出一次 Vec 分配。
#[derive(Debug, Clone, Default)]
pub struct TokenMeasurement {
    /// 与 `estimate_context_tokens` 一致的总量
    pub total: usize,
    /// 每条消息的词法估算（与 messages 平行）
    pub per_message: Vec<usize>,
    /// 是否走了真实 usage 锚点（而非全量词法回退）
    pub anchor_used: bool,
}

/// 计算上下文计量快照
pub fn measure_context(
    messages: &[sinocode_models::types::ChatMessage],
    anchor: Option<&ContextTokenAnchor>,
    current_injected_tokens: usize,
) -> TokenMeasurement {
    let per_message: Vec<usize> = messages.iter().map(count_chat_message_tokens).collect();

    if let Some(a) = anchor {
        if let Some(idx) = messages
            .iter()
            .rposition(|m| m.role == "assistant" && MessageFingerprint::of(m) == a.assistant)
        {
            let trailing: usize = per_message[idx + 1..].iter().sum();
            return TokenMeasurement {
                total: a.history_total_tokens + trailing + current_injected_tokens,
                per_message,
                anchor_used: true,
            };
        }
    }

    TokenMeasurement {
        total: per_message.iter().sum::<usize>() + 3,
        per_message,
        anchor_used: false,
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 根据单词长度估算 token 数
///
/// - 4 字符以下：1 token
/// - 4-8 字符：2 token
/// - 8+ 字符：2 token + 每 4 字符 1 token
fn word_token_count(len: usize) -> f64 {
    if len <= 4 {
        1.0
    } else if len <= 8 {
        2.0
    } else {
        2.0 + ((len - 8) as f64 / 4.0).ceil()
    }
}

/// 从 JSON 消息中提取内容字符串
///
/// 支持两种 `content` 格式：
/// - 字符串：直接返回
/// - 数组：拼接所有 `type=text` 块的 `text` 字段
fn extract_content_string(msg: &serde_json::Value) -> String {
    match msg.get("content") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| {
                if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                    b.get("text").and_then(|t| t.as_str()).map(String::from)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 判断字符是否为 CJK（中日韩）字符
fn is_cjk_char(ch: char) -> bool {
    matches!(ch,
        '\u{4E00}'..='\u{9FFF}'   // CJK Unified Ideographs
        | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
        | '\u{20000}'..='\u{2A6DF}' // CJK Unified Ideographs Extension B
        | '\u{2A700}'..='\u{2B73F}' // CJK Unified Ideographs Extension C
        | '\u{2B740}'..='\u{2B81F}' // CJK Unified Ideographs Extension D
        | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
        | '\u{2F800}'..='\u{2FA1F}' // CJK Compatibility Ideographs Supplement
        | '\u{3000}'..='\u{303F}' // CJK Symbols and Punctuation
        | '\u{3040}'..='\u{309F}' // Hiragana
        | '\u{30A0}'..='\u{30FF}' // Katakana
        | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
    )
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_count_tokens_empty() {
        assert_eq!(TokenCounter::count_tokens(""), 0);
    }

    #[test]
    fn test_count_tokens_english() {
        // "hello world" 真实 BPE 约 2 token
        let tokens = TokenCounter::count_tokens("hello world");
        assert!(
            (2..=8).contains(&tokens),
            "英文文本计数应在合理范围, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_tokens_chinese() {
        // "你好世界" 真实 BPE 约 6-8 token（每汉字约 1.5-2 token）
        let tokens = TokenCounter::count_tokens("你好世界");
        assert!(
            (5..=10).contains(&tokens),
            "中文文本计数应在合理范围, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_tokens_code() {
        let code = r#"fn main() { println!("hello"); }"#;
        let tokens = TokenCounter::count_tokens(code);
        assert!(
            (8..=30).contains(&tokens),
            "代码计数应在合理范围, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_tokens_mixed() {
        let text = "你好 hello 世界 world";
        let tokens = TokenCounter::count_tokens(text);
        assert!(
            (5..=25).contains(&tokens),
            "混合文本计数应在合理范围, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_message_tokens() {
        let tokens = TokenCounter::count_message_tokens("user", "hello world");
        // 4 固定开销 + role token + content token
        assert!(tokens >= 7, "消息计数应含固定开销, 实际: {}", tokens);
    }

    #[test]
    fn test_count_messages_tokens() {
        let messages = vec![
            serde_json::json!({"role": "system", "content": "你是助手"}),
            serde_json::json!({"role": "user", "content": "hello"}),
        ];
        let tokens = TokenCounter::count_messages_tokens(&messages);
        // 每条消息至少 4 开销 + 3 尾部开销
        assert!(tokens >= 11, "消息列表计数应含开销, 实际: {}", tokens);
    }

    #[test]
    fn test_count_tokens_vs_old() {
        // 中文文本：真实 BPE 约 6-8 token（每汉字约 1.5-2 token）
        // 旧算法（字符比例）严重低估：ceil(4/1.5)=3, +15% = 3
        let text = "你好世界";
        let new_count = TokenCounter::count_tokens(text);

        // 新算法应给出 5-10 范围（接近真实 6-8）
        assert!(
            (5..=10).contains(&new_count),
            "新算法计数 {} 应在 5-10 范围",
            new_count
        );

        // 旧算法仅给出 3，新算法更接近真实值
        let old_count = 3usize;
        let expected_mid = 7;
        let new_dist = (new_count as i64 - expected_mid).abs();
        let old_dist = (old_count as i64 - expected_mid).abs();
        assert!(
            new_dist < old_dist,
            "新算法({})应比旧算法({})更接近预期({})",
            new_count,
            old_count,
            expected_mid
        );
    }

    #[test]
    fn test_count_tokens_byte_scan_matches_char_scan() {
        // 字节游走重写必须与旧 `Vec<char>` 实现逐字一致（不受缓存/校准影响，
        // 直接比对内部实现）。覆盖 ASCII 空白、Unicode 空白（含 NBSP/全角空格）、
        // CJK、emoji、ASCII 标点、组合字符等分类边界。
        fn reference(text: &str) -> usize {
            if text.is_empty() {
                return 0;
            }
            let chars: Vec<char> = text.chars().collect();
            let n = chars.len();
            let mut tokens = 0.0f64;
            let mut i = 0;
            while i < n {
                let ch = chars[i];
                if ch.is_ascii_alphanumeric() {
                    let start = i;
                    while i < n && chars[i].is_ascii_alphanumeric() {
                        i += 1;
                    }
                    tokens += super::word_token_count(i - start);
                } else if ch.is_whitespace() {
                    while i < n && chars[i].is_whitespace() {
                        i += 1;
                    }
                    tokens += 0.5;
                } else if ch.is_ascii() {
                    tokens += 1.0;
                    i += 1;
                } else if super::is_cjk_char(ch) {
                    tokens += 1.5;
                    i += 1;
                } else {
                    tokens += 2.5;
                    i += 1;
                }
            }
            (tokens * 1.05).ceil() as usize
        }

        let cases = [
            "",
            "hello world",
            "你好世界",
            "a\tb\n  c",
            "中文 English 123，标点。",
            "emoji 🙂🙃 混排",
            "\u{00A0}\u{3000}\u{2003}",
            "中文\u{3000}English\u{00A0}代码",
            "e\u{301} combining",
            "fn main() { println!(\"hi\"); }\n",
            "！，。？：；",
            "🥲🥲a1b2",
        ];
        for case in cases {
            assert_eq!(
                TokenCounter::count_tokens_uncached(case),
                reference(case),
                "字节扫描与原实现不一致，输入: {:?}",
                case
            );
        }
    }

    #[test]
    fn test_count_tokens_whitespace() {
        // 连续空白应合并计算
        let single = TokenCounter::count_tokens("a b");
        let multiple = TokenCounter::count_tokens("a    b");
        // 多个空格只比单个空格略多（合并计算）
        assert!(
            multiple <= single + 2,
            "连续空白应合并, single={}, multiple={}",
            single,
            multiple
        );
    }

    #[test]
    fn test_count_code_tokens() {
        // "def hello_world():" 真实 BPE 约 6-7 token
        let code = "def hello_world():";
        let tokens = TokenCounter::count_code_tokens(code);
        assert!(
            (5..=25).contains(&tokens),
            "代码 token 计数应在合理范围, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_tokens_array_content() {
        // content 为数组格式（多模态消息）
        let messages = vec![serde_json::json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "text", "text": "world"}
            ]
        })];
        let tokens = TokenCounter::count_messages_tokens(&messages);
        assert!(tokens > 0, "数组格式 content 应正确计数");
    }

    #[test]
    fn test_count_tokens_long_word() {
        // 长单词应被拆分为多个 token
        let short = TokenCounter::count_tokens("test");
        let long = TokenCounter::count_tokens("internationalization");
        assert!(
            long > short,
            "长单词应比短单词 token 多, short={}, long={}",
            short,
            long
        );
    }

    #[test]
    fn test_estimate_call_cost_returns_none_for_local_provider() {
        // 本地 provider（Ollama）无外部定价，应返回 None
        let cost = TokenCounter::estimate_call_cost(
            &sinocode_models::ProviderType::Ollama,
            "llama3",
            "hello world",
            "hi there",
            None,
        );
        assert!(cost.is_none(), "本地 provider 应返回 None");
    }

    #[test]
    fn test_estimate_messages_cost_returns_none_for_local_provider() {
        let messages = vec![
            serde_json::json!({"role": "system", "content": "你是助手"}),
            serde_json::json!({"role": "user", "content": "hello"}),
        ];
        let cost = TokenCounter::estimate_messages_cost(
            &sinocode_models::ProviderType::LMStudio,
            "local-model",
            &messages,
            "response",
        );
        assert!(cost.is_none(), "本地 provider 应返回 None");
    }

    // ── v1.0.414 真实 usage 锚定估算（对标 Pi estimate.ts）──────────────

    use sinocode_models::types::{ChatMessage, Usage};

    fn usage(prompt: u32, completion: u32) -> Usage {
        Usage {
            cache_fields_reported: true,
            prompt_tokens: prompt,
            completion_tokens: completion,
            ..Default::default()
        }
    }

    #[test]
    fn test_anchor_hit_real_usage_plus_trailing() {
        // 上一轮发送集：user + assistant；API 上报输入 1000 / 输出 200
        let assistant_msg = ChatMessage::assistant("好的，我来处理");
        let anchor = ContextTokenAnchor::new(&assistant_msg, &usage(1000, 200), 1000, 0);
        assert_eq!(anchor.history_total_tokens, 1200);

        // assistant 刚入列、尚无工具结果：估算应等于真实 API total
        let messages = vec![
            ChatMessage::user("帮我读一下 README"),
            assistant_msg.clone(),
        ];
        assert_eq!(estimate_context_tokens(&messages, Some(&anchor), 0), 1200);

        // 尾部追加工具结果：仅增量走词法估算
        let mut with_tool = messages.clone();
        let tool_msg = ChatMessage::tool_result("call_1", "命令执行完成，输出 128 行");
        with_tool.push(tool_msg.clone());
        assert_eq!(
            estimate_context_tokens(&with_tool, Some(&anchor), 0),
            1200 + count_chat_message_tokens(&tool_msg)
        );
    }

    #[test]
    fn test_anchor_injected_overhead_deducted_then_readded() {
        // 建立时刻为装配形态：system + fewshot×2 + envelope + 真实历史 + assistant
        let sys = ChatMessage::system("你是 SinoCode，系统提示词（约几百 token）");
        let mut fs1 = ChatMessage::user("few-shot 示例一：演示如何调用 read_file");
        fs1.name = Some("fewshot".to_string());
        let mut fs2 = ChatMessage::user("few-shot 示例二：演示如何调用 edit");
        fs2.name = Some("fewshot".to_string());
        let envelope = ChatMessage::user("【session-context】操作系统: Windows，工作区: e:/demo");
        let task = ChatMessage::user("真实任务：修复登录 bug");
        let assistant_msg = ChatMessage::assistant("已修复并验证");

        // 建立时扣减的注入开销 = system + 2×fewshot + envelope（装配形态）
        let overhead_build: usize = [&sys, &fs1, &fs2, &envelope]
            .iter()
            .map(|m| count_chat_message_tokens(m))
            .sum();
        let anchor =
            ContextTokenAnchor::new(&assistant_msg, &usage(2000, 100), 2000, overhead_build);

        // 压缩检查时刻：few-shot 已被剥离，system/envelope 尚未 drain
        let at_check = vec![
            sys.clone(),
            envelope.clone(),
            task.clone(),
            assistant_msg.clone(),
        ];
        let overhead_check = count_chat_message_tokens(&sys) + count_chat_message_tokens(&envelope);
        let estimated = estimate_context_tokens(&at_check, Some(&anchor), overhead_check);

        // 恒等式：真实 total(2100) − 已剥离 few-shot；不依赖词法器具体数值
        let fewshot_tokens = count_chat_message_tokens(&fs1) + count_chat_message_tokens(&fs2);
        assert_eq!(estimated, 2100 - fewshot_tokens);
        // 且不会把 few-shot 恒定高估进检查口径
        assert!(estimated < 2100);
    }

    #[test]
    fn test_anchor_invalid_after_prefix_rebuild_falls_back() {
        // 旧锚点指纹属于压缩前的 assistant
        let old_assistant = ChatMessage::assistant("压缩前的旧回复，指纹已经消失");
        let anchor = ContextTokenAnchor::new(&old_assistant, &usage(9000, 500), 9000, 0);

        // 压缩后消息整体重建，指纹失配 → 回退全量词法
        let rebuilt = vec![
            ChatMessage::user("【对话摘要】此前讨论了一二三四五"),
            ChatMessage::assistant("继续未竟任务"),
        ];
        let lexical = rebuilt.iter().map(count_chat_message_tokens).sum::<usize>() + 3;
        assert_eq!(
            estimate_context_tokens(&rebuilt, Some(&anchor), 999),
            lexical,
            "指纹失配必须回退全量，且忽略调用方传入的注入开销"
        );
    }

    #[test]
    fn test_no_anchor_full_lexical_path() {
        let messages = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("hello"),
            ChatMessage::assistant("hi"),
        ];
        let lexical = messages
            .iter()
            .map(count_chat_message_tokens)
            .sum::<usize>()
            + 3;
        // 首轮无 usage → 无锚点；注入开销参数不参与全量路径
        assert_eq!(estimate_context_tokens(&messages, None, 999), lexical);
    }

    #[test]
    fn test_anchor_finds_last_matching_assistant() {
        // 存在两个指纹相同（同文本）的 assistant 时，锚定最后一个，
        // 其前同文本 assistant 属于被锚定前缀的一部分，不重复计数
        let shared = "完全相同的回复文本";
        let anchor =
            ContextTokenAnchor::new(&ChatMessage::assistant(shared), &usage(3000, 80), 3000, 0);
        let messages = vec![
            ChatMessage::user("u1"),
            ChatMessage::assistant(shared),
            ChatMessage::tool_result("c1", "r1"),
            ChatMessage::assistant(shared),
        ];
        // idx=3（最后匹配），无 trailing → 恰好真实 total
        assert_eq!(estimate_context_tokens(&messages, Some(&anchor), 0), 3080);
    }

    /// 诊断计量必须与热路径估算同口径，并给出每条消息的价格
    #[test]
    fn measure_context_matches_estimate_and_prices_each_message() {
        let messages = vec![
            ChatMessage::user("hello world"),
            ChatMessage::assistant("hi there"),
        ];
        let measurement = measure_context(&messages, None, 0);
        assert_eq!(
            measurement.total,
            estimate_context_tokens(&messages, None, 0)
        );
        assert_eq!(measurement.per_message.len(), messages.len());
        assert!(measurement.per_message.iter().all(|tokens| *tokens > 0));
        assert!(!measurement.anchor_used);
    }

    /// 校准样本的 actual 必须走协议感知口径：Anthropic 的 prompt_tokens 不含
    /// 缓存读写两块，OpenAI 系已含（重复相加会翻倍）。
    #[test]
    fn calibration_sample_uses_billable_input_per_protocol() {
        use sinocode_models::provider::ProviderType;
        use sinocode_models::types::Usage;

        let anthropic_usage = Usage {
            cache_fields_reported: true,
            prompt_tokens: 1_000,
            completion_tokens: 50,
            total_tokens: 1_050,
            cache_read_input_tokens: 4_000,
            cache_creation_input_tokens: 500,
        };
        let sample = calibration_sample(2_000, &anthropic_usage, &ProviderType::Anthropic)
            .expect("非零样本");
        assert_eq!(sample.estimated, 2_000);
        assert_eq!(sample.actual, 5_500, "Anthropic = prompt + read + creation");

        let openai_usage = Usage {
            cache_fields_reported: true,
            prompt_tokens: 5_500,
            completion_tokens: 50,
            total_tokens: 5_550,
            cache_read_input_tokens: 4_000,
            cache_creation_input_tokens: 0,
        };
        let sample =
            calibration_sample(2_000, &openai_usage, &ProviderType::OpenAI).expect("非零样本");
        assert_eq!(sample.actual, 5_500, "OpenAI 的 prompt 已含缓存命中");
    }

    /// 估算为 0 或真实输入为 0 时不产生样本（与 observe_actual_tokens 的跳过一致）
    #[test]
    fn calibration_sample_skips_zero_inputs() {
        use sinocode_models::provider::ProviderType;
        use sinocode_models::types::Usage;

        let empty = Usage {
            cache_fields_reported: true,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
        };
        assert!(calibration_sample(0, &empty, &ProviderType::OpenAI).is_none());
        assert!(calibration_sample(100, &empty, &ProviderType::OpenAI).is_none());
        let ok = Usage {
            cache_fields_reported: true,
            prompt_tokens: 100,
            completion_tokens: 0,
            total_tokens: 100,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
        };
        assert!(calibration_sample(0, &ok, &ProviderType::OpenAI).is_none());
        assert!(calibration_sample(100, &ok, &ProviderType::OpenAI).is_some());
    }
}
