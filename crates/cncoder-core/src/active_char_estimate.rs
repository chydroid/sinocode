// =============================================================================
// CnCoder Core - 活动字符数增量估算（借鉴 jcode `ActiveCharEstimate`）
// =============================================================================
// 维护会话活动消息的字符数估算，避免每次需要时都 O(n) 全量扫描。
//
// 核心设计：
// 1. `cached_chars` 缓存最近一次计算的字符总数
// 2. `dirty` 标志绑定值的新鲜度：dirty=true 表示 cached_chars 已过期
// 3. `value()` 在 dirty 时重算并自动清 flag；非 dirty 时直接返回缓存
// 4. 支持增量更新 `add_delta()` / `sub_delta()`，适用于追加/删除单条消息
// 5. 任何会改变消息内容的操作（编辑、压缩、rewind）都应调用 `mark_dirty()`
//
// 设计目的：
// - 替代每次 `is_critical_threshold_reached()` 等检查时的全量扫描
// - 为 ProviderFailoverPrompt 的 estimated_input_chars 提供低成本来源
// - 与 TokenBudget.used 配合，提供"字符级"的实时上下文占用视图
// =============================================================================

use cncoder_models::types::ChatMessage;

/// 活动字符数增量估算（借鉴 jcode `ActiveCharEstimate`）
///
/// 维护一个 dirty flag 绑定的字符数缓存：
/// - 当消息列表仅追加（不修改既有消息）时，使用 `add_delta` 增量更新
/// - 当消息被编辑/删除/压缩时，调用 `mark_dirty()` 使缓存失效
/// - 调用 `value()` 时若 dirty 则触发一次重算
///
/// # 线程安全
///
/// 本结构非线程安全。如需跨线程共享，使用 `Mutex<ActiveCharEstimate>`。
/// 设计上不持有消息引用，仅缓存数值，便于在 agent 状态机中内联存放。
#[derive(Debug, Clone)]
pub struct ActiveCharEstimate {
    /// 缓存的字符总数（仅当 `dirty == false` 时有效）
    cached_chars: usize,
    /// 脏标志：true 表示缓存已过期，下次 `value()` 调用将触发重算
    dirty: bool,
    /// 上次重算时的消息条数（用于诊断和断言）
    last_message_count: usize,
    /// 累计重算次数（用于观测/调试）
    recompute_count: u64,
}

impl Default for ActiveCharEstimate {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveCharEstimate {
    /// 创建一个新的空估算器（初始 dirty=true，cached_chars=0）
    pub fn new() -> Self {
        Self {
            cached_chars: 0,
            dirty: true,
            last_message_count: 0,
            recompute_count: 0,
        }
    }

    /// 创建一个已知初始值的估算器（dirty=false）
    ///
    /// 用于从持久化状态恢复，或调用方已自行计算了初始值的情况。
    pub fn with_initial(chars: usize, message_count: usize) -> Self {
        Self {
            cached_chars: chars,
            dirty: false,
            last_message_count: message_count,
            recompute_count: 0,
        }
    }

    /// 标记缓存为脏（已过期）
    ///
    /// 任何修改既有消息内容、删除消息、压缩、rewind 等操作后必须调用。
    /// 仅追加新消息时不需要调用（使用 `add_delta` 增量更新即可）。
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 查询当前缓存是否为脏
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 获取缓存的字符数（不触发重算）
    ///
    /// 返回值在 `dirty == true` 时可能过期，仅用于"展示性"用途。
    /// 若需要精确值，请使用 `value()`。
    pub fn cached_value(&self) -> usize {
        self.cached_chars
    }

    /// 获取上一次重算时的消息条数
    pub fn last_message_count(&self) -> usize {
        self.last_message_count
    }

    /// 获取累计重算次数（诊断用）
    pub fn recompute_count(&self) -> u64 {
        self.recompute_count
    }

    /// 从消息列表重算字符总数（O(n)）
    ///
    /// 内部使用 `ChatMessage::content.as_text()` 的 `chars().count()`，与 prompt_cache 的
    /// 估算口径保持一致（仅统计消息文本内容，不含 role/tool_calls 等元数据）。
    /// 对于多模态消息（Blocks 变体），仅统计 Text 块拼接后的字符数。
    fn compute_messages_chars(messages: &[ChatMessage]) -> usize {
        messages
            .iter()
            .map(|m| m.content.as_text().chars().count())
            .sum()
    }

    /// 重算并刷新缓存（强制，即使不 dirty）
    ///
    /// 返回重算后的字符数。
    pub fn recompute(&mut self, messages: &[ChatMessage]) -> usize {
        let total = Self::compute_messages_chars(messages);
        self.cached_chars = total;
        self.last_message_count = messages.len();
        self.dirty = false;
        self.recompute_count = self.recompute_count.saturating_add(1);
        total
    }

    /// 获取当前字符数（若 dirty 则自动重算）
    ///
    /// 这是主要查询入口。在 dirty 时会触发一次 O(n) 重算，
    /// 后续调用直到下次 `mark_dirty` 之前都是 O(1)。
    pub fn value(&mut self, messages: &[ChatMessage]) -> usize {
        if self.dirty {
            self.recompute(messages);
        }
        self.cached_chars
    }

    /// 增量追加字符数（不触发重算）
    ///
    /// 适用于向消息列表追加一条新消息后调用。
    /// 注意：若消息列表同时也被修改（非纯追加），应改用 `mark_dirty()`。
    ///
    /// # 参数
    /// - `delta`: 新增的字符数
    /// - `message_count_delta`: 新增的消息条数（通常为 1）
    pub fn add_delta(&mut self, delta: usize, message_count_delta: usize) {
        // R13-012-003 修复：增量只对"已知有效"的缓存才有意义。
        // 若 dirty 已被置位（mark_dirty/new/reset 后、或既有消息被改动），
        // cached_chars 是旧基线，在此之上叠加增量会得到错误结果，
        // 不能因此清除 dirty，否则 value() 会一直返回错误值。
        // 此时保持 dirty，交由 value() 触发全量重算。
        if self.dirty {
            return;
        }
        self.cached_chars = self.cached_chars.saturating_add(delta);
        self.last_message_count = self
            .last_message_count
            .saturating_add(message_count_delta);
        // 增量更新后，缓存仍是有效的
        self.dirty = false;
    }

    /// 增量扣减字符数（不触发重算）
    ///
    /// 适用于从消息列表尾部弹出一条消息（如 rewind）。
    /// 若中间消息被删除，应改用 `mark_dirty()`。
    ///
    /// # 参数
    /// - `delta`: 扣减的字符数
    /// - `message_count_delta`: 扣减的消息条数
    pub fn sub_delta(&mut self, delta: usize, message_count_delta: usize) {
        // R13-012-003 修复：同 add_delta，脏缓存上的增量不成立，保持 dirty 由 value() 重算
        if self.dirty {
            return;
        }
        self.cached_chars = self.cached_chars.saturating_sub(delta);
        self.last_message_count = self
            .last_message_count
            .saturating_sub(message_count_delta);
        // 扣减后缓存仍有效（仅在尾部弹出场景下成立）
        self.dirty = false;
    }

    /// 重置为初始状态（0 字符，dirty=true）
    ///
    /// 用于会话切换或清空场景。
    pub fn reset(&mut self) {
        self.cached_chars = 0;
        self.dirty = true;
        self.last_message_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_models::types::ChatMessage;

    fn user_msg(content: &str) -> ChatMessage {
        ChatMessage::user(content)
    }

    fn assistant_msg(content: &str) -> ChatMessage {
        ChatMessage::assistant(content)
    }

    #[test]
    fn test_new_starts_dirty() {
        let est = ActiveCharEstimate::new();
        assert!(est.is_dirty());
        assert_eq!(est.cached_value(), 0);
        assert_eq!(est.last_message_count(), 0);
    }

    #[test]
    fn test_with_initial_not_dirty() {
        let est = ActiveCharEstimate::with_initial(1234, 5);
        assert!(!est.is_dirty());
        assert_eq!(est.cached_value(), 1234);
        assert_eq!(est.last_message_count(), 5);
    }

    #[test]
    fn test_value_triggers_recompute_when_dirty() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("hello world")]; // 11 chars
        assert!(est.is_dirty());
        let v = est.value(&messages);
        assert_eq!(v, 11);
        // 重算后应清除 dirty
        assert!(!est.is_dirty());
        assert_eq!(est.recompute_count(), 1);
        assert_eq!(est.last_message_count(), 1);
    }

    #[test]
    fn test_value_returns_cache_when_not_dirty() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc")];
        let _ = est.value(&messages);
        assert_eq!(est.recompute_count(), 1);

        // 第二次调用不应触发重算（dirty=false）
        let _ = est.value(&messages);
        assert_eq!(est.recompute_count(), 1);
    }

    #[test]
    fn test_value_recomputes_after_mark_dirty() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc")];
        let _ = est.value(&messages);
        assert_eq!(est.recompute_count(), 1);

        est.mark_dirty();
        assert!(est.is_dirty());

        let _ = est.value(&messages);
        assert!(!est.is_dirty());
        assert_eq!(est.recompute_count(), 2);
    }

    #[test]
    fn test_add_delta_no_recompute() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc")]; // 3 chars
        let _ = est.value(&messages);
        assert_eq!(est.cached_value(), 3);
        assert_eq!(est.recompute_count(), 1);

        // 增量追加：模拟追加一条 5 字符的新消息
        est.add_delta(5, 1);
        assert!(!est.is_dirty());
        assert_eq!(est.cached_value(), 8);
        assert_eq!(est.last_message_count(), 2);
        // 不应触发重算
        assert_eq!(est.recompute_count(), 1);
    }

    #[test]
    fn test_add_delta_then_value_matches_full_recompute() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc")]; // 3 chars
        let _ = est.value(&messages);

        // 追加一条 "hello"（5 chars）
        let mut messages = messages.clone();
        messages.push(assistant_msg("hello"));
        est.add_delta(5, 1);

        // 此时 cached=8，与完整重算一致
        let v = est.value(&messages);
        assert_eq!(v, 8);
    }

    #[test]
    fn test_sub_delta_no_recompute() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc"), assistant_msg("hello")]; // 8 chars
        let _ = est.value(&messages);
        assert_eq!(est.cached_value(), 8);

        // 弹出最后一条消息（5 chars）
        est.sub_delta(5, 1);
        assert!(!est.is_dirty());
        assert_eq!(est.cached_value(), 3);
        assert_eq!(est.last_message_count(), 1);
    }

    #[test]
    fn test_sub_delta_saturating_to_zero() {
        let mut est = ActiveCharEstimate::with_initial(3, 1);
        // 扣减超过缓存值时应饱和到 0，不 panic
        est.sub_delta(100, 1);
        assert_eq!(est.cached_value(), 0);
        assert_eq!(est.last_message_count(), 0);
    }

    #[test]
    fn test_recompute_after_modification() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc"), assistant_msg("hello")]; // 8 chars
        let _ = est.value(&messages);
        assert_eq!(est.cached_value(), 8);

        // 模拟压缩：修改既有消息内容
        let modified = vec![user_msg("compressed")]; // 10 chars
        est.mark_dirty();
        let v = est.value(&modified);
        assert_eq!(v, 10);
        assert_eq!(est.last_message_count(), 1);
    }

    #[test]
    fn test_reset() {
        let mut est = ActiveCharEstimate::with_initial(1234, 5);
        est.reset();
        assert!(est.is_dirty());
        assert_eq!(est.cached_value(), 0);
        assert_eq!(est.last_message_count(), 0);
    }

    #[test]
    fn test_empty_messages() {
        let mut est = ActiveCharEstimate::new();
        let v = est.value(&[]);
        assert_eq!(v, 0);
        assert_eq!(est.last_message_count(), 0);
        assert!(!est.is_dirty());
    }

    #[test]
    fn test_unicode_chars_counted_correctly() {
        let mut est = ActiveCharEstimate::new();
        // "你好世界" 是 4 个字符（rust str.chars().count() 返回字符数）
        let messages = vec![user_msg("你好世界")];
        let v = est.value(&messages);
        assert_eq!(v, 4);
    }

    #[test]
    fn test_multiple_messages_summed() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![
            user_msg("abc"),       // 3
            assistant_msg("def"),  // 3
            user_msg("ghij"),      // 4
        ];
        let v = est.value(&messages);
        assert_eq!(v, 10);
        assert_eq!(est.last_message_count(), 3);
    }

    #[test]
    fn test_recompute_count_increments() {
        let mut est = ActiveCharEstimate::new();
        let messages = vec![user_msg("abc")];

        est.recompute(&messages);
        assert_eq!(est.recompute_count(), 1);

        est.recompute(&messages);
        assert_eq!(est.recompute_count(), 2);

        est.mark_dirty();
        est.value(&messages);
        assert_eq!(est.recompute_count(), 3);
    }

    #[test]
    fn test_default_impl_matches_new() {
        let default_est = ActiveCharEstimate::default();
        let new_est = ActiveCharEstimate::new();
        assert_eq!(default_est.is_dirty(), new_est.is_dirty());
        assert_eq!(default_est.cached_value(), new_est.cached_value());
        assert_eq!(
            default_est.last_message_count(),
            new_est.last_message_count()
        );
    }
}
