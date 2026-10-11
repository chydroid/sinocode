// =============================================================================
// CnCoder Tools - 工具完整结果全局保留存储（B1）
// =============================================================================
// 工具输出写入消息流前若被截断/压缩，完整原始内容仍保留于此；模型可调用
// `read_tool_result` 工具按 tool_call_id 分页读取恢复。
// 借鉴 Reasonix `session_tool_result` 机制（截断可恢复 + 本地保留完整结果）。
//
// 存储为进程级全局（与 uri_resolver 的 agent 结果注册表同模式），
// tool_call_id 全局唯一，跨会话/子代理天然隔离；容量上限防止无界增长。
// =============================================================================

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// 最多保留的条目数
const MAX_ENTRIES: usize = 64;
/// 保留内容总字节上限（32MB）
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// 单条超过该上限不参与保留（截断形态通常已含头部语义，模型可重新调用工具获取）
const MAX_SINGLE_BYTES: usize = 1024 * 1024;
/// v1.0.425 P6：保护集（子代理结论 id）上限。
/// 取 MAX_ENTRIES 的 2 倍——足以覆盖最大并发批次（12）外加跨轮残留，
/// 同时保证长期会话中保护集本身不无界增长。
const MAX_PROTECTED: usize = MAX_ENTRIES * 2;

/// v1.0.457：**曾存在过**的键的簿记上限。
///
/// 用途只是「区分从未落盘 vs 落盘后被清理」，因此只需覆盖较近一段时间；
/// 长会话里每次工具调用都写一条，必须设上限以防无界增长（与 `protected` 同思路）。
const MAX_SEEN_KEYS: usize = 256;

/// 内部存储：map 提供 O(1) 索引，order 维护插入顺序以支持确定性 FIFO 淘汰。
#[derive(Default)]
struct StoreInner {
    map: HashMap<String, String>,
    order: VecDeque<String>,
    /// v1.0.457：**曾经写过**的键（含已被清理的）。
    /// 只靠 `map` 无法分辨「键从未存在」与「曾存在但已失效」，
    /// 而这两种情况的处置建议完全相反（编造 id vs 重新调用工具）。
    /// 有界 FIFO，超出后丢弃最老的记忆。
    seen: VecDeque<String>,
    seen_set: std::collections::HashSet<String>,
    /// v1.0.425 P6：受外部登记保护的 id（如并行子代理结论的UUID）。
    /// `retain_only` 清理时跳过这些键——它们的引用来源是聚合消息里的
    /// 取回索引行，而非消息的 tool_call_id。
    protected: std::collections::HashSet<String>,
}

type Store = Mutex<StoreInner>;

fn store() -> &'static Store {
    static GLOBAL: OnceLock<Store> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(StoreInner::default()))
}

/// 在 `seen` 中登记一个曾经存在过的键（有界 FIFO）
fn record_seen(inner: &mut StoreInner, tool_call_id: &str) {
    if inner.seen_set.contains(tool_call_id) {
        return;
    }
    inner.seen.push_back(tool_call_id.to_string());
    inner.seen_set.insert(tool_call_id.to_string());
    while inner.seen.len() > MAX_SEEN_KEYS {
        match inner.seen.pop_front() {
            Some(old) => {
                inner.seen_set.remove(&old);
            }
            None => break,
        }
    }
}

/// 保存一条完整工具结果（按 tool_call_id 索引）
///
/// 容量保护：条目数 / 总字节超限时按插入顺序淘汰最先插入的条目（FIFO）。
///
/// v1.0.425 P6：淘汰时**跳过受保护条目**（子代理结论），
/// 优先淘汰未受保护者。否则并发批次下，先落盘的结论会被后来写入的
/// 普通工具结果挤掉——`protect_ids` 只豁免 `retain_only` 的显式清理，
/// 并不豁免容量淘汰。
pub fn store_result(tool_call_id: &str, content: &str) {
    if content.is_empty() || content.len() > MAX_SINGLE_BYTES {
        return;
    }
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    // v1.0.457：先在 seen 里留下「这个键曾经存在」的痕迹。
    // 必须在容量淘汰**之前**记录：即便本次写入后被自己挤掉，
    // 「曾经存在过」这个事实依然成立（诊断要据此区分编造 id）。
    record_seen(&mut inner, tool_call_id);
    // 更新已有 key 时不改变其插入顺序
    if !inner.map.contains_key(tool_call_id) {
        inner.order.push_back(tool_call_id.to_string());
    }
    while inner.map.len() >= MAX_ENTRIES {
        // 取最老的**未受保护**条目；全受保护时才允许淘汰最老条目
        // （宁可牺牲一条也不能突破上限，否则 store 无界增长）
        let victim = inner
            .order
            .iter()
            .find(|id| !inner.protected.contains(id.as_str()))
            .cloned()
            .or_else(|| inner.order.front().cloned());
        let Some(victim) = victim else { break };
        inner.order.retain(|id| id != &victim);
        inner.map.remove(&victim);
    }
    while inner.map.values().map(|v| v.len()).sum::<usize>() + content.len() > MAX_TOTAL_BYTES {
        let victim = inner
            .order
            .iter()
            .find(|id| !inner.protected.contains(id.as_str()))
            .cloned()
            .or_else(|| inner.order.front().cloned());
        let Some(victim) = victim else { break };
        inner.order.retain(|id| id != &victim);
        inner.map.remove(&victim);
    }
    inner
        .map
        .insert(tool_call_id.to_string(), content.to_string());
}

/// `read_tool_result` 未命中的**真实**原因（v1.0.457）
///
/// 此前缺这一层：未命中时统一回复「①被压缩清理 ②FIFO 淘汰 ③超 512KB 截断」三条
/// 猜测，而实测会话里这三条全不成立 —— 那次只是模型照 `run_subagents_parallel`
/// 回执里印出的**批次 UUID** 去读，压根不是一个可读取的键。猜测式文案把模型
/// 引向「命令输出要重定向到文件」这类无关动作，错误原地打转。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissReason {
    /// 本会话从未以该键保留过任何结果 —— 极可能是 id 用错了地方
    NeverStored,
    /// 曾经保留过，但已失效（上下文压缩清理 / 容量 FIFO 淘汰 / 上下文重建）
    ClearedAfterStore,
}

/// 判断某个键未命中的原因，供 `read_tool_result` 给出**符合事实**的引导
pub fn diagnose_missing(tool_call_id: &str) -> MissReason {
    let inner = store().lock().unwrap_or_else(|e| e.into_inner());
    if inner.seen_set.contains(tool_call_id) {
        MissReason::ClearedAfterStore
    } else {
        MissReason::NeverStored
    }
}

/// 仅供测试：把一个只存在于簿记中的键登记为「曾经存在过」
///
/// 用途是让 `ClearedAfterStore` 分支在不触碰全局 map 的前提下被测到 ——
/// 并行用例共用同一份进程级 store，任何 `clear_results()` / 批量写入都会
/// 与其它用例 racing（曾导致 3 条分页用例随机失败）。
#[cfg(test)]
fn mark_seen_for_test(tool_call_id: &str) {
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    record_seen(&mut inner, tool_call_id);
}

/// 连同「曾存在过的键」的簿记一起清空（测试隔离 / 会话彻底结束时使用）
///
/// 注意：日常的上下文压缩清理走 `clear_results()`，必须**保留**这份簿记 ——
/// 否则压缩后一切 miss 都会退化成「从未存在」，等于把诊断信息也一起抹掉。
pub fn clear_results_and_history() {
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    inner.map.clear();
    inner.order.clear();
    inner.protected.clear();
    inner.seen.clear();
    inner.seen_set.clear();
}

/// 按 tool_call_id 读取完整结果
pub fn get_result(tool_call_id: &str) -> Option<String> {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map
        .get(tool_call_id)
        .cloned()
}

/// 清空全部保留结果（上下文压缩后调用，避免 stale tool_call_id 引用悬空）
pub fn clear_results() {
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    inner.map.clear();
    inner.order.clear();
    // v1.0.425 P6：保护集必须同步清空，否则测试/会话间互相污染
    //（保护 id 会被 retain_only 跳过，不清就会跨会话残留）
    inner.protected.clear();
}

/// 智能清理：只清掉 tool_call_id 不在 live_ids 里的条目
///
/// 上下文压缩后，tool 消息可能还在（只是内容被截断），其 tool_call_id 也还在消息里。
/// 这种情况下直接 clear_results() 会让消息里的 read_tool_result 引用悬空。
/// 传入压缩后仍在 messages 里的 tool_call_id 列表，只清掉已经完全消失的条目。
///
/// # 参数
/// - `live_ids`: 压缩后 messages 里仍出现的 tool_call_id 集合
pub fn retain_only(live_ids: &std::collections::HashSet<&str>) {
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    // v1.0.425 P6：受保护 id 免于清理。
    // 它们的引用来自聚合消息里的取回索引行而非 tool_call_id，
    // 若一并清掉，已落盘的子代理结论会静默蒸发（详见 protect_ids 文档）。
    //
    // 先克隆一份保护集：闭包里不能再借用 inner（会与 retain 的可变借用冲突）。
    let protected = inner.protected.clone();
    inner
        .map
        .retain(|k, _| live_ids.contains(k.as_str()) || protected.contains(k.as_str()));
    inner
        .order
        .retain(|id| live_ids.contains(id.as_str()) || protected.contains(id.as_str()));
}

/// 保护一组"由外部登记、必须免于 `retain_only` 清理"的 id（v1.0.425 P6 修复）
///
/// # 背景
/// `run_subagents_parallel` 把每条子代理结论以**子代理自身 UUID** 存进本store，
/// 供 `read_tool_result` 取回。但这些 UUID **不会**出现在消息的 `tool_call_id` 里，
/// 于是上下文重建时的 `retain_only` 会把它们全部删掉——结论静默蒸发，
/// 主代理读到 None 后会重派子代理重查，已花掉的 token 凭空消失且无任何报错。
///
/// # 为什么不用放宽 `retain_only`
/// `retain_only` 的语义是"清理已从消息消失的 tool_call_id 引用，防止悬空"。
/// 在其中放宽条件会把真正悬空的引用也留下，风险外溢到所有调用方。
/// 故新增这一独立入口，由调用方显式登记需要长期保留的 id，
/// 语义清晰、可单独测试与回退。
///
/// 登记的 id 同样受容量上限保护（超限时仍按 FIFO 淘汰）。
pub fn protect_ids(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        if !inner.protected.contains(id.as_str()) {
            inner.protected.insert(id.clone());
        }
    }
    // 有界化：保护集若超过上限，说明这些结论早已脱离当前工作集
    // （条目本身也会被容量淘汰）。只保留最近的若干个，避免长期会话
    // 无限增长导致内存泄漏 —— 保护集只对"仍然存在的条目"有意义。
    while inner.protected.len() > MAX_PROTECTED {
        // HashSet 无序，取任意一个最久远的代价过高；
        // 借助 order 的插入顺序找一个已登记但最靠前的 id 移除
        let victim = inner
            .order
            .iter()
            .find(|id| inner.protected.contains(id.as_str()))
            .cloned();
        match victim {
            Some(v) => {
                inner.protected.remove(&v);
            }
            None => break,
        }
    }
}

/// 清除受保护集合（会话结束/测试隔离时调用，避免跨会话泄漏）
pub fn clear_protected() {
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    inner.protected.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本模块的存储在进程内全局共享，而 cargo test 默认多线程并行，
    /// 用例之间的 clear_results() 会互相清空数据导致断言随机失败，故串行执行。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_store_and_get_roundtrip() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();
        store_result("call_1", "完整内容");
        assert_eq!(get_result("call_1").as_deref(), Some("完整内容"));
        assert_eq!(get_result("call_missing"), None);
        clear_results();
        assert_eq!(get_result("call_1"), None);
    }

    /// v1.0.425 P6 回归：子代理结论（键 = 子代理 UUID）必须免于`retain_only` 清理。
    ///
    /// 事故背景：`retain_only` 的 `live_ids` 只由消息里出现过的 tool_call_id 构成，
    /// 子代理 UUID 永不在其中 → 上下文重建时已落盘结论被**静默删除**，
    /// `read_tool_result` 返回 None，主代理会误判"结论不存在"而重派子代理，
    /// 已花的 token 凭空蒸发且无任何报错。
    #[test]
    fn test_protected_ids_survive_retain_only() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();

        // 模拟一次并行批次：3 个子代理各自落盘 + 登记保护
        let subagent_ids: Vec<String> = (0..3).map(|i| format!("subagent-uuid-{i}")).collect();
        for id in &subagent_ids {
            store_result(id, &format!("{}的完整结论", id));
            protect_ids(std::slice::from_ref(id));
        }
        // 同时存一个普通 tool_call_id 作为对照
        store_result("call_abc", "普通工具结果");

        // 上下文重建：消息里只剩 tool_call_abc（子代理 UUID 不在 live_ids 里）
        let live: std::collections::HashSet<&str> = std::collections::HashSet::from(["call_abc"]);
        retain_only(&live);

        // 子代理结论必须全部存活 —— 这是修复的核心断言
        for id in &subagent_ids {
            assert_eq!(
                get_result(id).as_deref(),
                Some(format!("{}的完整结论", id).as_str()),
                "子代理结论 {} 被 retain_only 静默删除了",
                id
            );
        }
        // 对照项同样存活
        assert_eq!(get_result("call_abc").as_deref(), Some("普通工具结果"));

        clear_results();
    }

    /// 未登记保护的条目仍应被正常清理（确认保护机制没有破坏原语义）
    #[test]
    fn test_unprotected_still_retained_only_by_live_ids() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();

        store_result("keep_me", "x");
        store_result("drop_me", "y");
        protect_ids(&["keep_me".to_string()]);

        let live: std::collections::HashSet<&str> = std::collections::HashSet::from(["keep_me"]);
        retain_only(&live);

        assert!(get_result("keep_me").is_some(), "受保护的应存活");
        assert!(get_result("drop_me").is_none(), "未受保护且不在 live_ids 的应被清理");

        clear_results();
    }

    /// clear_results 必须同步清空保护集，避免测试/会话间污染
    #[test]
    fn test_clear_results_clears_protection() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();
        store_result("id1", "内容");
        protect_ids(&["id1".to_string()]);
        clear_results();
        // 重新落盘后不再受保护，应可被清理
        store_result("id1", "内容2");
        let empty: std::collections::HashSet<&str> = std::collections::HashSet::new();
        retain_only(&empty);
        assert!(get_result("id1").is_none(), "clear_results 后不应再有豁免");
        clear_results();
    }

    /// v1.0.425 P6：容量淘汰必须优先牺牲**未受保护**条目，
    /// 否则并发批次下先落盘的子代理结论会被后来写入的普通结果挤掉
    /// （protect_ids 只豁免 retain_only 的显式清理，不豁免容量淘汰）。
    #[test]
    fn test_capacity_eviction_prefers_unprotected() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();

        // 先落盘并保护 3 个"子代理结论"
        let kept: Vec<String> = (0..3).map(|i| format!("keep-{i}")).collect();
        for id in &kept {
            store_result(id, "重要结论");
            protect_ids(std::slice::from_ref(id));
        }
        // 再连续写入大量未受保护的条目，把容量顶满
        for i in 0..MAX_ENTRIES + 10 {
            store_result(&format!("churn-{i}"), "临时结果");
        }

        // 三个受保护条目必须都还在
        for id in &kept {
            assert!(
                get_result(id).is_some(),
                "受保护条目 {} 被容量淘汰挤掉了（保护未覆盖容量路径）",
                id
            );
        }
        clear_results();
    }

    /// v1.0.457：未命中时必须能分辨「从未存在」与「曾存在但已失效」。
    ///
    /// # 这条在防什么
    /// `read_tool_result` 未命中时曾统一抛出「①压缩清理 ②FIFO 淘汰 ③超 512KB 截断」
    /// 三条猜测。会话实证：真实原因是模型拿批次 UUID 当键在读，三条全不成立，
    /// 模型被引向无关处置。没有这层簿记，就给不出符合事实的建议。
    #[test]
    fn test_miss_reason_distinguishes_never_stored_from_cleared() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results_and_history();

        // ① 从未写入过的键（用唯一键，避免与其它并行用例撞名）
        let never = "cn-store-never-stored-key-v1457";
        assert_eq!(
            diagnose_missing(never),
            MissReason::NeverStored,
            "从未写过必须报 NeverStored，否则会把「id 用错」误导为「被清理」"
        );

        // ② 曾在 seen 里登记过、但已不在 map 中（模拟被清理后的状态）
        //
        // 用 `mark_seen_for_test` 而不是 store+clear：本模块的 store 是
        // **进程级全局**，`clear_results()` 会把其它并行用例正要用到的条目一起清掉
        // （v1.0.457 首次实现时正是这样把 executor 的 3 条分页用例跑红了）。
        let cleared = "cn-store-cleared-key-v1457";
        mark_seen_for_test(cleared);
        assert_eq!(get_result(cleared), None, "该键本就不应在 map 里");
        assert_eq!(
            diagnose_missing(cleared),
            MissReason::ClearedAfterStore,
            "压缩清理后必须仍记得「曾经存在过」，否则诊断信息随之一并被抹掉"
        );
    }

    /// v1.0.457：seen 簿记必须有界（长会话每次工具调用都会登记一个键）
    #[test]
    fn test_seen_history_is_bounded() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 同样只用簿记登记，不写入/consuming 任何真实条目（理由同上）
        for i in 0..MAX_SEEN_KEYS + 32 {
            mark_seen_for_test(&format!("cn-store-bounded-{i}"));
        }
        let inner = store().lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            inner.seen.len() <= MAX_SEEN_KEYS,
            "seen 簿记超出上限 {}，长会话会无界增长（实际 {}）",
            MAX_SEEN_KEYS,
            inner.seen.len()
        );
        drop(inner);
    }

    #[test]
    fn test_single_size_cap_skips_huge() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();
        let huge = "x".repeat(MAX_SINGLE_BYTES + 1);
        store_result("call_huge", &huge);
        assert_eq!(get_result("call_huge"), None);
        clear_results();
    }

    #[test]
    fn test_entry_cap_evicts_oldest() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_results();
        for i in 0..MAX_ENTRIES + 10 {
            store_result(&format!("call_{}", i), &format!("content_{}", i));
        }
        // 超出上限后最早的条目被淘汰
        assert_eq!(get_result("call_0"), None);
        // 最新条目仍在
        assert!(get_result(&format!("call_{}", MAX_ENTRIES + 9)).is_some());
        clear_results();
    }
}
