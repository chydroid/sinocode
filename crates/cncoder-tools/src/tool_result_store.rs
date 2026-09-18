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

/// 内部存储：map 提供 O(1) 索引，order 维护插入顺序以支持确定性 FIFO 淘汰。
#[derive(Default)]
struct StoreInner {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

type Store = Mutex<StoreInner>;

fn store() -> &'static Store {
    static GLOBAL: OnceLock<Store> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(StoreInner::default()))
}

/// 保存一条完整工具结果（按 tool_call_id 索引）
///
/// 容量保护：条目数 / 总字节超限时按插入顺序淘汰最先插入的条目（FIFO）。
pub fn store_result(tool_call_id: &str, content: &str) {
    if content.is_empty() || content.len() > MAX_SINGLE_BYTES {
        return;
    }
    let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
    // 更新已有 key 时不改变其插入顺序
    if !inner.map.contains_key(tool_call_id) {
        inner.order.push_back(tool_call_id.to_string());
    }
    while inner.map.len() >= MAX_ENTRIES {
        let Some(oldest) = inner.order.pop_front() else {
            break;
        };
        inner.map.remove(&oldest);
    }
    while inner.map.values().map(|v| v.len()).sum::<usize>() + content.len() > MAX_TOTAL_BYTES {
        let Some(oldest) = inner.order.pop_front() else {
            break;
        };
        inner.map.remove(&oldest);
    }
    inner
        .map
        .insert(tool_call_id.to_string(), content.to_string());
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
    // 先清 map
    inner.map.retain(|k, _| live_ids.contains(k.as_str()));
    // 再清 order（保持顺序一致）
    inner.order.retain(|id| live_ids.contains(id.as_str()));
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
