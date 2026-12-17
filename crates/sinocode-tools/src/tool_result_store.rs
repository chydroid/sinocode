// =============================================================================
// SinoCode Tools - 工具完整结果全局保留存储（B1）
// =============================================================================
// 工具输出写入消息流前若被截断/压缩，完整原始内容仍保留于此；模型可调用
// `read_tool_result` 工具按 tool_call_id 分页读取恢复。
// 机制（截断可恢复 + 本地保留完整结果）。
//
// 存储为进程级全局（与 uri_resolver 的 agent 结果注册表同模式），
// tool_call_id 全局唯一，跨会话/子代理天然隔离；容量上限防止无界增长。
// =============================================================================

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// 最多保留的条目数
const MAX_ENTRIES: usize = 64;
/// 保留内容总字节上限（32MB）
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// 单条超过该上限不再进内存，但会完整落盘（见 `spill_to_disk`）。
const MAX_SINGLE_BYTES: usize = 1024 * 1024;
/// 落盘目录内保留的文件数上限（与命令输出落盘同思路，避免无界增长）
const MAX_SPILL_FILES: usize = 64;
/// 落盘文件的保留时长（小时）
const MAX_SPILL_AGE_HOURS: u64 = 24;
/// 容量淘汰时只对不小于该字节数的结果落盘：
/// 小结果重取成本低，全部落盘会让每次工具调用都多一次磁盘写。
const SPILL_MIN_BYTES: usize = 8 * 1024;
/// 每写若干个落盘文件触发一次有界清理（避免每次工具调用都 readdir）
const PRUNE_EVERY: usize = 32;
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

// =============================================================================
// 落盘持久化（B1 补强）
// =============================================================================
// 内存 store 有条数/总字节上限，单条 >1MB 时旧实现直接 `return`——但截断提示
// 仍向模型承诺「可用 read_tool_result 取回」，承诺与事实不符。现在超限内容与
// 容量淘汰出内存的大结果都完整写入 `.sinocode/tool-results/<id>.txt`（失败即
// 放弃，不影响工具结果本身），`read_result` 在内存未命中时回读文件。

/// 落盘写入计数：仅在每 `PRUNE_EVERY` 次写后清理一次目录。
static SPILL_WRITES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
fn spill_root() -> Option<PathBuf> {
    // 单元测试共用进程：落到临时目录，避免污染仓库工作区
    Some(std::env::temp_dir().join(format!("cn_tool_results_{}", std::process::id())))
}

#[cfg(not(test))]
fn spill_root() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .map(|dir| dir.join(".sinocode").join("tool-results"))
}

/// 结果落盘文件名：只保留安全字符 + 原 id 的哈希后缀，避免路径穿越与撞名。
fn spill_file_name(tool_call_id: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tool_call_id.hash(&mut hasher);
    let mut safe: String = tool_call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(48)
        .collect();
    if safe.is_empty() {
        safe.push_str("result");
    }
    format!("{}-{:016x}.txt", safe, hasher.finish())
}

fn spilled_path(tool_call_id: &str) -> Option<PathBuf> {
    Some(spill_root()?.join(spill_file_name(tool_call_id)))
}

/// 把完整结果写入落盘目录；失败返回 None（fail-open）。
fn spill_to_disk(tool_call_id: &str, content: &str) -> Option<PathBuf> {
    if content.is_empty() {
        return None;
    }
    let dir = spill_root()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(spill_file_name(tool_call_id));
    if std::fs::write(&path, content).is_err() {
        return None;
    }
    if SPILL_WRITES
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(PRUNE_EVERY)
    {
        prune_spill_dir(&dir);
    }
    Some(path)
}

/// 有界清理：先删超龄文件，再按修改时间淘汰超额文件。best-effort。
fn prune_spill_dir(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff =
        std::time::SystemTime::now() - std::time::Duration::from_secs(MAX_SPILL_AGE_HOURS * 3600);
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if mtime < cutoff {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        files.push((mtime, entry.path()));
    }
    if files.len() <= MAX_SPILL_FILES {
        return;
    }
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, path) in files[MAX_SPILL_FILES..].iter() {
        let _ = std::fs::remove_file(path);
    }
}

/// 从落盘目录回读完整结果（内存未命中时使用）。
pub fn read_spilled(tool_call_id: &str) -> Option<String> {
    let path = spilled_path(tool_call_id)?;
    std::fs::read_to_string(path).ok()
}

/// 读取完整结果：先查内存，未命中再回读落盘文件。
///
/// 与 `get_result` 的区别：`get_result` 只看内存（旧语义，供测试与诊断用），
/// `read_tool_result` 等取回通道应走本函数。
pub fn read_result(tool_call_id: &str) -> Option<String> {
    if let Some(content) = get_result(tool_call_id) {
        return Some(content);
    }
    read_spilled(tool_call_id)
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
///
/// 单条超 `MAX_SINGLE_BYTES` 时不再直接丢弃：记入 `seen` 后**完整落盘**，
/// 由 `read_result` 回读。淘汰出内存的大条目同样落盘——否则截断提示里
/// 「可用 read_tool_result 取回」的承诺会在淘汰后静默失效。
pub fn store_result(tool_call_id: &str, content: &str) {
    if content.is_empty() {
        return;
    }
    if content.len() > MAX_SINGLE_BYTES {
        {
            let mut inner = store().lock().unwrap_or_else(|e| e.into_inner());
            // 与内存路径一致：先留「曾经存在过」的痕迹，诊断才能区分编造 id。
            record_seen(&mut inner, tool_call_id);
        }
        // 磁盘 IO 不持锁
        spill_to_disk(tool_call_id, content);
        return;
    }
    let mut evicted: Vec<(String, String)> = Vec::new();
    {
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
            if let Some(old) = inner.map.remove(&victim) {
                evicted.push((victim, old));
            }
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
            if let Some(old) = inner.map.remove(&victim) {
                evicted.push((victim, old));
            }
        }
        inner
            .map
            .insert(tool_call_id.to_string(), content.to_string());
    }
    // 只对大条目落盘：小结果重取成本低，全部落盘会让每次工具调用多一次写。
    for (id, old) in evicted {
        if old.len() >= SPILL_MIN_BYTES {
            spill_to_disk(&id, &old);
        }
    }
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
    // 批次登记属于同一批会话级簿记，一并清空避免跨会话串档
    clear_batches();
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

// =============================================================================
// 异步批次（run_subagents_parallel）进度 / 结果登记（v1.0.462）
// =============================================================================
// 【会话实证根因】后台批次一跑就是 2~5 分钟，模型在等待窗口内有真实的
// 「查进度 / 提前取已完成结论」需求。但此前唯一的查询通道 read_tool_result
// 对批次 UUID 一律报「id 取错了」，占位文案又只是更强硬地禁止轮询 ——
// 通道是堵死的，需求不会消失，于是模型反复猜测 id（字面量
// "run_subagents_parallel"、"explore-2"、回执里的批次 UUID）。
// 2026-10-12 20:24 后的会话中，6 起工具失败有 4 起是这同一根因。
//
// 解法不是把「禁止轮询」写得更凶，而是**把查询通道合法化**：
//   派出时 register_batch 登记（含每个子代理的 id/名称/任务）
//   → 子代理完成时 mark_batch_child_done 标记
//   → 整批完成时 complete_batch 写入聚合文本
// read_tool_result 对批次 id 返回 k/N 进度（含已完成子代理的取回 id）
// 或完成后的聚合结果，等待期的每次查询都是有效返回，不再诱发 id 幻觉。
// =============================================================================

/// 批次登记保留的批次数上限（运行中 + 已完成合计）
const MAX_BATCHES: usize = 16;

/// 批次内一个子代理的静态信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchChild {
    /// 子代理 UUID（其完整结论也以此键存于主 store，可直接 read_tool_result）
    pub id: String,
    /// 子代理名称（如 `explore-2`）
    pub name: String,
    /// 派发时的任务描述
    pub description: String,
}

/// 批次内单个子代理的当前状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchChildState {
    pub child: BatchChild,
    /// None = 运行中；Some(成败) = 已完成
    pub success: Option<bool>,
}

/// 批次快照（供 read_tool_result 渲染）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSnapshot {
    pub batch_id: String,
    pub tool_call_id: String,
    pub children: Vec<BatchChildState>,
    /// 是否仍在运行
    pub running: bool,
    /// 批次整体成败（running=true 时无意义）
    pub batch_success: bool,
    /// 完成后的聚合文本
    pub result: Option<String>,
    /// 截至快照时已运行秒数
    pub elapsed_secs: u64,
}

impl BatchSnapshot {
    /// 已完成（含失败）子代理数
    pub fn completed_count(&self) -> usize {
        self.children.iter().filter(|c| c.success.is_some()).count()
    }

    /// 子代理总数
    pub fn total_count(&self) -> usize {
        self.children.len()
    }

    /// 运行中批次的进度文案 —— read_tool_result 命中运行批次时作为**成功**返回。
    ///
    /// 必须让查询本身有正收益：①给出 k/N 与每个子代理状态；
    /// ②已完成者直接给出结论取回 id（等待期就能提前消费先完成的结论）；
    /// ③明确下一步（再查 / 等回填 / 不要猜 id），从根上替代猜测行为。
    pub fn render_running(&self) -> String {
        let k = self.completed_count();
        let n = self.total_count();
        let mut out = String::new();
        out.push_str(&format!(
            "【批次进度】批次 {} 正在后台运行（已运行约 {} 秒）：已完成 {}/{}。\n",
            self.batch_id, self.elapsed_secs, k, n
        ));
        for c in &self.children {
            let desc: String = c.child.description.chars().take(60).collect();
            match c.success {
                Some(true) => out.push_str(&format!(
                    "✅ {} — {}：已完成，完整结论可用 read_tool_result(tool_call_id=\"{}\") 取回。\n",
                    c.child.name, desc, c.child.id
                )),
                Some(false) => out.push_str(&format!(
                    "❌ {} — {}：已失败；如需该结论请缩小范围后重新派发对应子任务。\n",
                    c.child.name, desc
                )),
                None => out.push_str(&format!(
                    "⏳ {} — {}：运行中。\n",
                    c.child.name, desc
                )),
            }
        }
        out.push_str(
            "全部完成后，聚合结果会自动回填到 run_subagents_parallel 的工具结果；\
             你也可以随时用本批次 id 再调一次 read_tool_result 查询最新进度。\
             不要猜测其它 id，也不要用相同参数重复派发本批任务。\n\
             【内部调度提示 — 只给你自己看，不要写进给用户的回复】\
             禁止用 Start-Sleep/循环 sleep 轮询等待子代理；直接结束本轮回复即可，\
             批次完成后系统会自动回填结果并恢复推理。给用户只说一句简短进度，\
             不要说「本轮结束」（用户会误以为会话结束）。",
        );
        out
    }
}

/// 批次登记记录
struct BatchRecord {
    batch_id: String,
    tool_call_id: String,
    children: Vec<BatchChildState>,
    running: bool,
    batch_success: bool,
    result: Option<String>,
    started: std::time::Instant,
}

#[derive(Default)]
struct BatchInner {
    map: HashMap<String, BatchRecord>,
    order: VecDeque<String>,
    /// 最近登记的批次 id（供字面量 "run_subagents_parallel" 查询最近批次）
    latest: Option<String>,
}

fn batch_store() -> &'static Mutex<BatchInner> {
    static GLOBAL: OnceLock<Mutex<BatchInner>> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(BatchInner::default()))
}

/// 按字节上限安全截断（不切断 UTF-8）
fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut b = max_bytes;
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    &s[..b]
}

impl BatchRecord {
    fn snapshot(&self) -> BatchSnapshot {
        BatchSnapshot {
            batch_id: self.batch_id.clone(),
            tool_call_id: self.tool_call_id.clone(),
            children: self.children.clone(),
            running: self.running,
            batch_success: self.batch_success,
            result: self.result.clone(),
            elapsed_secs: self.started.elapsed().as_secs(),
        }
    }
}

/// 登记一个刚派出的批次（批次 UUID 即 read_tool_result 的合法查询键）
pub fn register_batch(batch_id: &str, tool_call_id: &str, children: Vec<BatchChild>) {
    let mut inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    if inner.map.contains_key(batch_id) {
        inner.order.retain(|id| id != batch_id);
    }
    inner.order.push_back(batch_id.to_string());
    inner.map.insert(
        batch_id.to_string(),
        BatchRecord {
            batch_id: batch_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            children: children
                .into_iter()
                .map(|child| BatchChildState {
                    child,
                    success: None,
                })
                .collect(),
            running: true,
            batch_success: false,
            result: None,
            started: std::time::Instant::now(),
        },
    );
    inner.latest = Some(batch_id.to_string());

    // 有界化：超上限时优先淘汰最老的**已完成**批次；全部在跑则保留
    //（运行批次数受并发槽位上限约束，本身有界）。
    while inner.map.len() > MAX_BATCHES {
        let victim = inner
            .order
            .iter()
            .find(|id| inner.map.get(*id).map(|r| !r.running).unwrap_or(false))
            .cloned();
        let Some(victim) = victim else { break };
        inner.order.retain(|id| id != &victim);
        inner.map.remove(&victim);
    }
}

/// 标记批次内某个子代理已完成（由批次进度回调驱动）
pub fn mark_batch_child_done(tool_call_id: &str, child_id: &str, success: bool) {
    let mut inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    for record in inner.map.values_mut() {
        if record.tool_call_id != tool_call_id || !record.running {
            continue;
        }
        if let Some(state) = record.children.iter_mut().find(|c| c.child.id == child_id) {
            state.success = Some(success);
        }
    }
}

/// 整批完成：写入聚合文本（供完成后的批次 id 分页读取）
pub fn complete_batch(tool_call_id: &str, success: bool, result: &str) {
    let mut inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    for record in inner.map.values_mut() {
        if record.tool_call_id != tool_call_id {
            continue;
        }
        record.running = false;
        record.batch_success = success;
        // 兜底：若个别子代理的完成进度漏标，按整批成败补标，
        // 保证 completed_count 与最终状态一致。
        for state in record.children.iter_mut() {
            if state.success.is_none() {
                state.success = Some(success);
            }
        }
        record.result = Some(truncate_bytes(result, MAX_SINGLE_BYTES).to_string());
    }
}

/// 关闭一个未产出聚合结果的批次（后台任务被丢弃 / 墙钟卡死的兜底）。
///
/// 与 `complete_batch` 的区别：这里不伪造聚合结论，只把 `running` 置 false 并
/// 把未完成的子代理标成失败，使 `read_tool_result(批次id)` 不再宣称「仍在运行」，
/// 同时保留已落盘的各子代理结论供父代理单独取回。
pub fn close_unfinished_batch(tool_call_id: &str) {
    let mut inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    for record in inner.map.values_mut() {
        if record.tool_call_id != tool_call_id || !record.running {
            continue;
        }
        record.running = false;
        record.batch_success = false;
        for state in record.children.iter_mut() {
            if state.success.is_none() {
                state.success = Some(false);
            }
        }
        // 不写 `record.result`：那会让 read_tool_result(批次id) 返回这段说明，
        // 掩盖已完成子代理的真实结论。running=false + result=None 由父代理
        // 按批次进度中列出的子代理 id 分别取回。
    }
}

/// 按批次 id 查询批次状态
pub fn get_batch(batch_id: &str) -> Option<BatchSnapshot> {
    let inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    inner.map.get(batch_id).map(|r| r.snapshot())
}

/// 所有仍在运行的批次快照（供 `list_agents` 与轮询去重对齐口径）。
pub fn list_running_batches() -> Vec<BatchSnapshot> {
    let inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    inner
        .order
        .iter()
        .filter_map(|id| inner.map.get(id))
        .filter(|r| r.running)
        .map(|r| r.snapshot())
        .collect()
}

/// 最近登记的批次 id（字面量 "run_subagents_parallel" 查询用）
pub fn latest_batch_id() -> Option<String> {
    let inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    inner.latest.clone()
}

/// 最近一个仍在运行的批次（任意 id 未命中时，把运行中批次附在报错后引导）
pub fn latest_running_batch() -> Option<BatchSnapshot> {
    let inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    inner
        .order
        .iter()
        .rev()
        .filter_map(|id| inner.map.get(id))
        .find(|r| r.running)
        .map(|r| r.snapshot())
}

/// 清空全部批次登记（测试隔离 / 会话彻底结束时使用）
pub fn clear_batches() {
    let mut inner = batch_store().lock().unwrap_or_else(|e| e.into_inner());
    inner.map.clear();
    inner.order.clear();
    inner.latest = None;
}

/// 仅供测试：全局簿记（结果 + 批次）的**唯一**跨模块串行锁。
///
/// 结果与批次都是进程级全局，且 `clear_results_and_history()` 会联动
/// `clear_batches()` —— 两组用例会互相清空对方正在用的数据。本 crate 的
/// `tool_result_store` / `executor` 两个测试模块编进同一个测试二进制并行
/// 执行，因此**所有**读写全局簿记的用例都必须共用这一把锁；曾经这里另有一把
/// `TEST_LOCK` 只保护结果存储，导致 batch 用例偶发 `get_batch(..).unwrap()` panic。
#[cfg(test)]
pub(crate) fn test_batch_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_and_get_roundtrip() {
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
        clear_results();

        store_result("keep_me", "x");
        store_result("drop_me", "y");
        protect_ids(&["keep_me".to_string()]);

        let live: std::collections::HashSet<&str> = std::collections::HashSet::from(["keep_me"]);
        retain_only(&live);

        assert!(get_result("keep_me").is_some(), "受保护的应存活");
        assert!(
            get_result("drop_me").is_none(),
            "未受保护且不在 live_ids 的应被清理"
        );

        clear_results();
    }

    /// clear_results 必须同步清空保护集，避免测试/会话间污染
    #[test]
    fn test_clear_results_clears_protection() {
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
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
        let _guard = test_batch_lock();
        clear_results();
        let huge = "x".repeat(MAX_SINGLE_BYTES + 1);
        store_result("call_huge", &huge);
        assert_eq!(get_result("call_huge"), None);
        clear_results();
    }

    #[test]
    fn test_entry_cap_evicts_oldest() {
        let _guard = test_batch_lock();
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

    /// 单条超 1MB 不再静默丢弃：内存 miss，但落盘副本可回读，且诊断记得它。
    #[test]
    fn test_oversize_result_spills_to_disk_and_reads_back() {
        let _guard = test_batch_lock();
        clear_results_and_history();
        let id = "cn-overflow-key-v1";
        let huge = "x".repeat(MAX_SINGLE_BYTES + 1);
        store_result(id, &huge);
        // 内存不占额度（旧语义保持：超大条目永不进内存）
        assert_eq!(get_result(id), None);
        // 但完整内容可从落盘文件回读
        let full = read_result(id).expect("超限结果必须完整落盘并可回读");
        assert_eq!(full.len(), MAX_SINGLE_BYTES + 1);
        assert_ne!(diagnose_missing(id), MissReason::NeverStored);
        let _ = std::fs::remove_file(spilled_path(id).expect("spill root"));
        clear_results_and_history();
    }

    /// 容量淘汰出内存的大条目仍可回读（截断提示的承诺不在淘汰后失效）。
    #[test]
    fn test_evicted_large_result_reads_from_disk() {
        let _guard = test_batch_lock();
        clear_results_and_history();
        let big_id = "cn-evicted-large-v1";
        let big = "y".repeat(SPILL_MIN_BYTES + 64);
        store_result(big_id, &big);
        // 顶满条目数，把 big_id 挤出去
        for i in 0..MAX_ENTRIES + 5 {
            store_result(&format!("cn-churn-{}", i), "small");
        }
        assert_eq!(get_result(big_id), None, "大条目应已被淘汰出内存");
        assert_eq!(
            read_result(big_id).as_deref(),
            Some(big.as_str()),
            "被淘汰的大条目必须能从落盘副本回读"
        );
        let _ = std::fs::remove_file(spilled_path(big_id).expect("spill root"));
        clear_results_and_history();
    }

    // ── 异步批次登记测试（v1.0.462）──

    fn make_child(seq: usize) -> BatchChild {
        BatchChild {
            id: format!("child-id-{seq}"),
            name: format!("explore-{seq}"),
            description: format!("任务 {seq}"),
        }
    }

    /// 完整生命周期：登记 → 运行中快照/进度标记 → 完成聚合文本
    #[test]
    fn test_batch_lifecycle_running_then_complete() {
        let _guard = test_batch_lock();
        clear_batches();

        register_batch(
            "batch-life-1",
            "call-tool-1",
            vec![make_child(1), make_child(2)],
        );

        // 登记后即运行中，0/2
        let snap = get_batch("batch-life-1").expect("批次应可按 batch_id 查到");
        assert!(snap.running);
        assert_eq!(snap.completed_count(), 0);
        assert_eq!(snap.total_count(), 2);
        assert_eq!(latest_batch_id().as_deref(), Some("batch-life-1"));

        // 一个子代理完成 → 1/2，且渲染文案给出已完成者的取回 id
        mark_batch_child_done("call-tool-1", "child-id-1", true);
        let snap = get_batch("batch-life-1").unwrap();
        assert!(snap.running);
        assert_eq!(snap.completed_count(), 1);
        let rendered = snap.render_running();
        assert!(rendered.contains("已完成 1/2"), "{}", rendered);
        assert!(
            rendered.contains("child-id-1"),
            "已完成子代理必须给出取回 id: {}",
            rendered
        );
        assert!(rendered.contains("运行中"), "{}", rendered);

        // 运行中批次可被 latest_running_batch 找到
        assert!(latest_running_batch().is_some());

        // 整批完成（模拟第 2 个子代理的进度漏标，complete 必须兜底补标）
        complete_batch("call-tool-1", true, "聚合结果正文");
        let snap = get_batch("batch-life-1").unwrap();
        assert!(!snap.running, "完成后不应再是运行中");
        assert_eq!(snap.completed_count(), 2, "漏标的子项应被兜底补标");
        assert_eq!(snap.result.as_deref(), Some("聚合结果正文"));
        assert!(latest_running_batch().is_none(), "完成后无运行批次");

        clear_batches();
    }

    /// 字面量 "run_subagents_parallel" 查询 → 最近批次（运行中）
    #[test]
    fn test_latest_batch_pointer_tracks_newest() {
        let _guard = test_batch_lock();
        clear_batches();

        register_batch("batch-a", "call-a", vec![make_child(1)]);
        complete_batch("call-a", true, "A 结果");
        register_batch("batch-b", "call-b", vec![make_child(2)]);

        assert_eq!(latest_batch_id().as_deref(), Some("batch-b"));
        // 最近批次运行中 → latest_running_batch 命中 B
        assert_eq!(latest_running_batch().unwrap().batch_id, "batch-b");
        // 已完成批次仍可按 id 取到聚合结果
        assert_eq!(
            get_batch("batch-a").unwrap().result.as_deref(),
            Some("A 结果")
        );

        clear_batches();
    }

    /// 聚合任务永远不返回时，父轮次结束必须能把批次收口为「非运行中」，
    /// 否则 `read_tool_result(批次id)` 永远宣称「仍在运行 k/N」，父代理据此
    /// 误判还有子代理在跑并提前结束会话（2026-11-28 10:32 会话实证）。
    #[test]
    fn test_close_unfinished_batch_stops_reporting_running() {
        let _guard = test_batch_lock();
        clear_batches();

        register_batch(
            "batch-stalled",
            "call-stalled",
            vec![make_child(1), make_child(2)],
        );
        mark_batch_child_done("call-stalled", "child-id-1", true);
        assert!(list_running_batches()
            .iter()
            .any(|b| b.batch_id == "batch-stalled"));

        close_unfinished_batch("call-stalled");

        let snap = get_batch("batch-stalled").unwrap();
        assert!(!snap.running, "未返回聚合结果的批次也必须收口");
        assert!(!list_running_batches()
            .iter()
            .any(|b| b.batch_id == "batch-stalled"));
        assert_eq!(snap.completed_count(), 2, "未完成子项应显式标失败");
        assert!(
            snap.result.is_none(),
            "未产出聚合结果时不得伪造聚合正文，掩盖子代理真实结论"
        );
        clear_batches();
    }

    /// 进度标记只认所属 tool_call_id，不能更新到其它并发批次
    #[test]
    fn test_mark_child_scoped_to_tool_call() {
        let _guard = test_batch_lock();
        clear_batches();

        register_batch("batch-x", "call-x", vec![make_child(1)]);
        register_batch("batch-y", "call-y", vec![make_child(1)]);

        mark_batch_child_done("call-x", "child-id-1", true);

        assert_eq!(get_batch("batch-x").unwrap().completed_count(), 1);
        assert_eq!(
            get_batch("batch-y").unwrap().completed_count(),
            0,
            "不能误更新其它批次的子项"
        );

        clear_batches();
    }

    /// 批次登记有界：超上限淘汰最老的已完成批次，运行中批次不被淘汰
    #[test]
    fn test_batch_registry_is_bounded_prefers_running() {
        let _guard = test_batch_lock();
        clear_batches();

        // 一个长期运行的批次
        register_batch("batch-running", "call-running", vec![make_child(0)]);
        // 再登记超过上限数量的已完成批次
        for i in 0..MAX_BATCHES + 4 {
            let id = format!("batch-done-{i}");
            let call = format!("call-done-{i}");
            register_batch(&id, &call, vec![make_child(i + 10)]);
            complete_batch(&call, true, "done");
        }

        assert!(
            get_batch("batch-running").is_some(),
            "运行中批次绝不能被容量淘汰"
        );
        assert!(
            get_batch("batch-done-0").is_none(),
            "最老的已完成批次应被淘汰"
        );
        // 总数不超过「上限 + 运行中」
        // （map 为私有，靠可查询的键间接验证：latest 与 running 都在）
        assert_eq!(latest_batch_id().as_deref(), Some("batch-done-19"));

        clear_batches();
    }

    /// 聚合结果超上限按字节安全截断（不切断 UTF-8）
    #[test]
    fn test_complete_batch_caps_result() {
        let _guard = test_batch_lock();
        clear_batches();

        register_batch("batch-cap", "call-cap", vec![make_child(1)]);
        let huge = "中".repeat(MAX_SINGLE_BYTES / 3 + 100);
        complete_batch("call-cap", true, &huge);

        let snap = get_batch("batch-cap").unwrap();
        let stored = snap.result.unwrap();
        assert!(stored.len() <= MAX_SINGLE_BYTES, "结果超上限未截断");
        assert!(stored.chars().all(|c| c == '中'), "截断切断了 UTF-8 字符");

        clear_batches();
    }
}
