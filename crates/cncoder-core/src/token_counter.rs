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
/// 缓存上限 256 条（足够覆盖常见场景），超限时移除最旧条目。
///
/// R10-F15: 修复 LRU 淘汰逻辑。原实现用 `HashMap.keys().next()` 移除条目，
/// 但 HashMap 无序，实际为随机替换而非 LRU。现改用 `VecDeque` 记录插入顺序，
/// 淘汰时 `pop_front()` 移除最旧条目，实现真正的 LRU。
static TOKEN_CACHE: std::sync::OnceLock<std::sync::Mutex<TokenCache>> =
    std::sync::OnceLock::new();

const TOKEN_CACHE_CAPACITY: usize = 256;

// =============================================================================
// P1-2：tokPerChar 校准（借鉴 Reasonix tokPerChar 从真实 usage 自适应）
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
    TOKEN_CALIBRATION.load(std::sync::atomic::Ordering::Relaxed) as f64
        / CALIBRATION_FIXED as f64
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
    TOKEN_CALIBRATION.store(
        CALIBRATION_FIXED,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// R10-F15: token 缓存（HashMap + VecDeque 维护插入顺序）
struct TokenCache {
    /// key → token 数
    map: std::collections::HashMap<u64, usize>,
    /// 插入顺序（最旧在前），用于 LRU 淘汰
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

        // B3: 查询缓存
        let key = text_hash(text);
        let cache = TOKEN_CACHE.get_or_init(|| {
            std::sync::Mutex::new(TokenCache::new())
        });
        if let Ok(cache) = cache.lock() {
            if let Some(count) = cache.get(&key) {
                return apply_calibration(count);
            }
        }

        let count = Self::count_tokens_uncached(text);

        // B3: 写入缓存（R10-F15: 使用 VecDeque 维护 LRU 淘汰顺序）
        if let Ok(mut cache) = cache.lock() {
            cache.insert(key, count, TOKEN_CACHE_CAPACITY);
        }

        apply_calibration(count)
    }

    /// 不带缓存的 token 计数（内部实现）
    fn count_tokens_uncached(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }

        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let mut tokens: f64 = 0.0;
        let mut i = 0;

        while i < n {
            let ch = chars[i];

            if ch.is_ascii_alphanumeric() {
                // 收集连续的 ASCII 字母数字组成单词
                let start = i;
                while i < n && chars[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                tokens += word_token_count(i - start);
            } else if ch.is_whitespace() {
                // 连续空白合并计算，约 0.5 token
                while i < n && chars[i].is_whitespace() {
                    i += 1;
                }
                tokens += 0.5;
            } else if ch.is_ascii() {
                // ASCII 标点符号和特殊字符，每个约 1 token
                tokens += 1.0;
                i += 1;
            } else if is_cjk_char(ch) {
                // CJK 字符每个约 1.5 token
                tokens += 1.5;
                i += 1;
            } else {
                // 表情符号和其他 Unicode，每个约 2.5 token
                tokens += 2.5;
                i += 1;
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
    /// 内部调用 `cncoder_models::pricing::estimate_cost`，定价数据来自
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
        provider_type: &cncoder_models::ProviderType,
        model: &str,
        input_text: &str,
        output_text: &str,
        cache_read_tokens: Option<usize>,
    ) -> Option<f64> {
        let input_tokens = Self::count_tokens(input_text);
        let output_tokens = Self::count_tokens(output_text);
        cncoder_models::pricing::estimate_cost(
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
        provider_type: &cncoder_models::ProviderType,
        model: &str,
        messages: &[serde_json::Value],
        output_text: &str,
    ) -> Option<f64> {
        let input_tokens = Self::count_messages_tokens(messages);
        let output_tokens = Self::count_tokens(output_text);
        cncoder_models::pricing::estimate_cost(
            provider_type,
            model,
            input_tokens,
            output_tokens,
            None,
        )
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
        assert!(
            tokens >= 7,
            "消息计数应含固定开销, 实际: {}",
            tokens
        );
    }

    #[test]
    fn test_count_messages_tokens() {
        let messages = vec![
            serde_json::json!({"role": "system", "content": "你是助手"}),
            serde_json::json!({"role": "user", "content": "hello"}),
        ];
        let tokens = TokenCounter::count_messages_tokens(&messages);
        // 每条消息至少 4 开销 + 3 尾部开销
        assert!(
            tokens >= 11,
            "消息列表计数应含开销, 实际: {}",
            tokens
        );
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
        let messages = vec![
            serde_json::json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "hello"},
                    {"type": "text", "text": "world"}
                ]
            }),
        ];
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
            &cncoder_models::ProviderType::Ollama,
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
            &cncoder_models::ProviderType::LMStudio,
            "local-model",
            &messages,
            "response",
        );
        assert!(cost.is_none(), "本地 provider 应返回 None");
    }
}
