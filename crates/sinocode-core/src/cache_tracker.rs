// =============================================================================
// SinoCode Core - 前缀哈希违背检测
// =============================================================================
// 当 provider 不报告 cache token 但实际有自动缓存时（如 Fireworks via
// OpenRouter、DeepSeek、Qwen、Zhipu 等），此模块通过追踪消息前缀哈希
// 来诊断 prompt cache 失效：
//
// 1. 每次请求前计算当前消息列表的前缀哈希序列
// 2. 与上次请求的前缀哈希对比
// 3. 若前缀哈希不匹配，记录 CacheViolation 并归因（已知变更 / harness bust）
//
// 与 `prompt_cache::CacheInvalidationRecord` 互补：
// - CacheInvalidationRecord：被动记录"我们知道发生了什么"的变更
// - CacheTracker：主动检测"我们不知道发生了什么"的 cache miss
// =============================================================================

use chrono::{DateTime, Utc};
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{ChatMessage, ToolDefinition};
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use tracing::{debug, info, warn};

/// 前缀哈希历史记录的最大条数
const MAX_HISTORY: usize = 10;

/// 会话稳定缓存路由键的**唯一格式化点**（OpenAI `prompt_cache_key` /
/// Anthropic `metadata.user_id`）。
///
/// `AgentLoop::prompt_cache_key()` 与压缩等辅助请求必须用同一格式，否则同一会话
/// 的请求会被网关散列到不同缓存区（多一份手写 `format!` 就是一次漂移风险）。
pub(crate) fn session_cache_key(session_id: &str) -> String {
    format!("sinocode-session-{session_id}")
}

/// 工具 schema 的确定性指纹（C2，对齐 Reasonix `CaptureShape` 的 ToolsHash）
///
/// 工具列表是 provider 前缀缓存的一部分（Reasonix 的 PrefixShape 同时哈希
/// system、tools 与消息）。消息前缀哈希（`prefix_hashes_for_messages`）不含
/// 工具 schema —— 若工具列表变化但没人重置 tracker，真实缓存 miss 会被静默
/// 吞掉。本函数对工具列表按「名称 → 描述 → 参数 JSON」三级排序后序列化哈希，
/// 字节序列确定（与 `AgentLoop::deduplicate_tools` 排序语义一致），用于在
/// `record_request` 时检测"工具 schema 意外变化"。
///
/// 传 `None` 表示本次请求不携带工具（如纯对话压缩请求），不参与指纹对比。
pub fn tools_fingerprint(tools: Option<&[ToolDefinition]>) -> Option<u64> {
    let tools = tools?;
    if tools.is_empty() {
        return None;
    }
    // 三级排序（name → description → parameters JSON），保证序列化字节确定
    let mut sorted: Vec<&ToolDefinition> = tools.iter().collect();
    sorted.sort_by(|a, b| {
        a.function
            .name
            .cmp(&b.function.name)
            .then_with(|| a.function.description.cmp(&b.function.description))
            .then_with(|| {
                let a_params = serde_json::to_string(&a.function.parameters).unwrap_or_default();
                let b_params = serde_json::to_string(&b.function.parameters).unwrap_or_default();
                a_params.cmp(&b_params)
            })
    });
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for t in sorted {
        t.function.name.hash(&mut hasher);
        t.function.description.hash(&mut hasher);
        if let Ok(params) = serde_json::to_string(&t.function.parameters) {
            params.hash(&mut hasher);
        }
    }
    Some(hasher.finish())
}

/// 单条消息的稳定哈希（u64，使用 FxHasher 风格的快速哈希）
///
/// 对 role + content + name + tool_call_id
/// 计算确定性哈希，确保相同消息始终产生相同哈希值。
fn stable_message_hash(msg: &ChatMessage) -> u64 {
    use std::hash::{Hash, Hasher};
    // 使用 std 默认 hasher（SipHash-1-3），稳定性足够且无需额外依赖
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    msg.role.hash(&mut hasher);
    // content 是 MessageContent，需要序列化后哈希以保证确定性
    msg.content.as_text().hash(&mut hasher);
    if let Some(name) = &msg.name {
        name.hash(&mut hasher);
    }
    if let Some(tool_call_id) = &msg.tool_call_id {
        tool_call_id.hash(&mut hasher);
    }
    // tool_calls 也会影响前缀稳定性
    if let Some(tool_calls) = &msg.tool_calls {
        for tc in tool_calls {
            tc.id.hash(&mut hasher);
            tc.function.name.hash(&mut hasher);
            tc.function.arguments.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 计算消息列表的前缀哈希序列
///
/// 返回一个 Vec<u64>
/// 其中第 i 个元素是前 i+1 条消息的累积哈希。
/// 这样可以精确定位前缀在哪一条消息处发生 divergence。
///
/// 注意：这是**未过滤的原始列表**哈希（含 Tier3 动态系统消息），仅供单测与
/// 纯序列分析使用；生产请求诊断必须用 [`prefix_hashes_for_cache_visible`]。
pub fn prefix_hashes_for_messages(messages: &[ChatMessage]) -> Vec<u64> {
    prefix_hashes_filtered(messages, |_| true)
}

/// 该消息是否会进入 provider 的**线上前缀**。
///
/// - Tier3 动态后缀（`name = sinocode_dynamic`）由 provider 发送层整条移除并
///   重定位到当轮最后一条 user/tool 消息——它逐轮变化，且永远不落在稳定前缀里。
/// - 历史中部的运行时 system 提示（无 `sinocode_dynamic` 标记）同样由 provider
///   发送层提取出来并入动态后缀、重定位到末条 user——原位留在历史里会击穿该点
///   之后的前缀缓存。开头连续 system（Tier1/Tier2 稳定前缀）仍参与前缀哈希。
///
/// 追踪器若把这两类动态系统消息计入前缀哈希，逐轮都会报 divergence（假阳性），
/// 真正的中段改写反而被淹没（2026-11-16 审计实测）。
fn is_cache_visible(messages: &[ChatMessage], index: usize) -> bool {
    let m = &messages[index];
    if m.name.as_deref() == Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME) {
        return false;
    }
    // 开头连续 system 是稳定前缀；首个非 system 之后的 system 是运行时提示，
    // 发送层已提取到动态后缀，不计入线上前缀。
    if m.role == "system" {
        return messages[..index].iter().all(|prev| prev.role == "system");
    }
    true
}

/// 计算「线上真实前缀」的累积哈希序列：跳过 Tier3 动态系统消息与中段 system。
///
/// 生产路径（`AgentLoop` 两条推理分支）统一用本函数记录请求前缀，
/// 与 provider 发送层的实际字节对齐。
pub fn prefix_hashes_for_cache_visible(messages: &[ChatMessage]) -> Vec<u64> {
    prefix_hashes_filtered(messages, |i| is_cache_visible(messages, i))
}

fn prefix_hashes_filtered(messages: &[ChatMessage], keep: impl Fn(usize) -> bool) -> Vec<u64> {
    let mut hashes = Vec::with_capacity(messages.len());
    let mut accumulator: u64 = 0;
    for (index, msg) in messages.iter().enumerate() {
        if !keep(index) {
            continue;
        }
        let msg_hash = stable_message_hash(msg);
        // 累积哈希：rotate + xor，保证顺序敏感
        accumulator = accumulator.wrapping_mul(31).wrapping_add(msg_hash);
        hashes.push(accumulator);
    }
    hashes
}

/// 前缀哈希违背记录
#[derive(Debug, Clone)]
pub struct CacheViolation {
    /// 当前 turn 编号
    pub turn: usize,
    /// 当前消息总数
    pub message_count: usize,
    /// 上次请求的前缀哈希（若存在）
    pub expected_hash: Option<u64>,
    /// 当前请求的前缀哈希
    pub actual_hash: u64,
    /// 违背原因（如 "prefix changed at message N"）
    pub reason: String,
}

/// 缓存追踪器
///
/// 追踪每次请求的消息前缀哈希，检测 provider prompt cache 是否被意外破坏。
/// 进程内全局单例，无需持久化（仅用于实时诊断）。
pub struct CacheTracker {
    /// 上一次请求的完整前缀哈希序列
    previous_prefix_hashes: Option<Vec<u64>>,
    /// 上一次请求的工具 schema 指纹（C2；None = 未记录或已重置）
    previous_tools_fingerprint: Option<u64>,
    /// 历史哈希记录（最近 MAX_HISTORY 条，用于调试）
    hash_history: VecDeque<u64>,
    /// 当前 turn 计数
    turn: usize,
}

impl CacheTracker {
    /// 创建新的 CacheTracker
    pub fn new() -> Self {
        Self {
            previous_prefix_hashes: None,
            previous_tools_fingerprint: None,
            hash_history: VecDeque::with_capacity(MAX_HISTORY),
            turn: 0,
        }
    }

    /// 重置追踪器
    ///
    /// 当工具列表变化、rewind、会话切换等导致 prompt cache 必然失效时调用。
    pub fn reset(&mut self) {
        debug!("CacheTracker 已重置（prompt cache 将在下次请求重建）");
        self.previous_prefix_hashes = None;
        self.previous_tools_fingerprint = None;
        // 保留 hash_history 用于事后调试
    }

    /// 记录一次请求并检测前缀哈希违背（无工具场景）
    pub fn record_request(&mut self, messages: &[ChatMessage]) -> Option<CacheViolation> {
        self.record_request_with_tools(messages, None)
    }

    /// 记录一次请求并检测前缀哈希违背（含工具 schema 指纹对比，C2）
    ///
    /// + `record_prefix_hashes`：
    /// 1. 计算当前消息列表的前缀哈希序列
    /// 2. 与上次请求的前缀哈希对比
    /// 3. 若前缀在某个位置发生 divergence，返回 CacheViolation
    /// 4. 对比工具 schema 指纹（与消息前缀哈希互补，覆盖"工具列表变化"）
    /// 5. 更新 previous_prefix_hashes 和 hash_history
    ///
    /// 返回值：
    /// - `Some(CacheViolation)`：检测到前缀哈希违背
    /// - `None`：前缀稳定（或首次请求）
    pub fn record_request_with_tools(
        &mut self,
        messages: &[ChatMessage],
        tools: Option<&[ToolDefinition]>,
    ) -> Option<CacheViolation> {
        self.turn += 1;
        // 按线上真实前缀计算（跳过 Tier3 动态系统消息，见 prefix_hashes_for_cache_visible）
        let current_hashes = prefix_hashes_for_cache_visible(messages);
        let actual_hash = current_hashes.last().copied().unwrap_or(0);

        // 更新历史记录
        if self.hash_history.len() >= MAX_HISTORY {
            self.hash_history.pop_front();
        }
        self.hash_history.push_back(actual_hash);

        let current_tools_fp = tools_fingerprint(tools);

        // C2：工具 schema 指纹对比（消息前缀不含工具，此处单独检测）
        let tools_violation = match (self.previous_tools_fingerprint, current_tools_fp) {
            (Some(prev), Some(cur)) if prev != cur => Some(CacheViolation {
                turn: self.turn,
                message_count: current_hashes.len(),
                expected_hash: Some(prev),
                actual_hash: cur,
                reason: format!(
                    "工具 schema 指纹变化（expected {:016x} != actual {:016x}）—— 工具列表被修改\
                     但 CacheTracker 未被 reset，真实缓存 miss 被静默。可能来源：MCP 工具刷新/重连、\
                     动态注册、或某处绕过 reset 直接改了 tools",
                    prev, cur
                ),
            }),
            // 工具从「有」变「无」同样是整段前缀失效：请求体里 tools 字段消失，
            // provider 侧缓存必然 miss。旧实现只在两侧都有指纹时比较，这条路径
            // 被静默吞掉（例如 MCP 工具全部掉线、或某处把 tools 传成 None/空表
            // 却忘了 reset）。
            (Some(prev), None) => Some(CacheViolation {
                turn: self.turn,
                message_count: current_hashes.len(),
                expected_hash: Some(prev),
                actual_hash: 0,
                reason: format!(
                    "工具列表从非空变为空/未传（expected {:016x}）—— 请求体 tools 字段消失，\
                     整段 prompt cache 失效但 CacheTracker 未被 reset。可能来源：MCP 工具全部\
                     掉线/重连、动态注册被清空、或调用方传了 None/空表",
                    prev
                ),
            }),
            _ => None,
        };

        let violation = if let Some(ref prev) = self.previous_prefix_hashes {
            // 对比前缀哈希序列，找到第一个 divergence 位置
            let min_len = prev.len().min(current_hashes.len());
            let diverge_at = (0..min_len).find(|&i| prev[i] != current_hashes[i]);

            if let Some(pos) = diverge_at {
                Some(CacheViolation {
                    turn: self.turn,
                    message_count: current_hashes.len(),
                    expected_hash: prev.get(pos).copied(),
                    actual_hash: current_hashes[pos],
                    reason: format!(
                        "前缀哈希在第 {} 条消息处发生 divergence（cache miss 预期）",
                        pos + 1
                    ),
                })
            } else if current_hashes.len() < prev.len() {
                // 前缀变短（如 rewind/compaction），不算违背但需要重置
                debug!(
                    "前缀哈希序列变短（{} -> {}），可能是 rewind/compaction",
                    prev.len(),
                    current_hashes.len()
                );
                None
            } else {
                // 前缀稳定，cache 应该命中
                debug!(
                    "前缀哈希稳定（{} 条消息），cache 应该命中",
                    current_hashes.len()
                );
                None
            }
        } else {
            // 首次请求，无对比基准
            debug!("首次请求，记录前缀哈希（{} 条消息）", current_hashes.len());
            None
        };

        // 工具指纹违背优先报告（工具变化等价于整个前缀缓存失效）
        let violation = tools_violation.or(violation);

        self.previous_prefix_hashes = Some(current_hashes);
        self.previous_tools_fingerprint = current_tools_fp;
        violation
    }

    /// 获取当前 turn 编号
    pub fn turn(&self) -> usize {
        self.turn
    }

    /// 获取历史哈希记录（用于调试）
    pub fn hash_history(&self) -> &VecDeque<u64> {
        &self.hash_history
    }
}

impl Default for CacheTracker {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 进程级全局 CacheTracker（用于 agent/ 等无法直接持有状态的场景）
// =============================================================================

static GLOBAL_TRACKER: Mutex<Option<CacheTracker>> = Mutex::new(None);

/// 上一次请求时间（用于归因时确定时间窗口起点）
///
/// 检测到违背时，只查询自上次请求以来的失效记录
/// 避免使用过期的归因信息（如 1 小时前的 LRU 淘汰不应解释当前的 cache miss）。
static LAST_REQUEST_TIME: Mutex<Option<DateTime<Utc>>> = Mutex::new(None);

/// 默认归因时间窗口（当无上次请求时间时回退使用）
const DEFAULT_ATTRIBUTION_WINDOW_SECS: i64 = 3600; // 1 小时

/// 初始化全局 CacheTracker
pub fn init_global_tracker() {
    // R15-DEEP-035: 与本仓库其他模块（provider_health.rs、event_bus.rs 等）统一约定，
    // Mutex 中毒后必须恢复并记录一次性错误日志，便于排查底层 panic 原因。
    // 原实现 `if let Ok(guard) = ...lock()` 在 Mutex 中毒时静默失败，
    // 导致 CacheTracker 永远无法初始化，prompt-cache 违背检测功能悄无声息地失效。
    let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
        static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "CacheTracker GLOBAL_TRACKER Mutex 中毒（持锁期间发生 panic），已恢复使用内部数据"
            );
        });
        e.into_inner()
    });
    if guard.is_none() {
        *guard = Some(CacheTracker::new());
        debug!("全局 CacheTracker 已初始化");
    }
}

/// 重置全局 CacheTracker
pub fn reset_global_tracker() {
    // R15-DEEP-035: 同 init_global_tracker，Mutex 中毒需恢复并记录日志
    let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
        static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "CacheTracker GLOBAL_TRACKER Mutex 中毒（reset_global_tracker 路径），已恢复"
            );
        });
        e.into_inner()
    });
    if let Some(tracker) = guard.as_mut() {
        tracker.reset();
    }
}

/// 记录一次请求并检测前缀哈希违背（使用全局 CacheTracker）
///
/// + 归因联动：
/// 1. 调用 `CacheTracker::record_request` 检测前缀哈希违背
/// 2. 若检测到违背，自动查询自上次请求以来的 `CacheInvalidationRecord`
/// 3. 调用 `attribute_violation_with_time_window` 进行归因
/// 4. 在日志中同时记录原始违背原因和归因结果
///
/// 返回 CacheViolation 的 reason 字符串（若检测到违背）。
/// 归因结果通过日志输出，不修改返回值以保持向后兼容。
pub fn record_global_request(messages: &[ChatMessage]) -> Option<String> {
    let now = Utc::now();
    // 读取上次请求时间（用于归因时间窗口）
    // R15-DEEP-035: LAST_REQUEST_TIME 同样需要恢复中毒 Mutex
    let last_request_time = LAST_REQUEST_TIME
        .lock()
        .unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker LAST_REQUEST_TIME Mutex 中毒（record_global_request 读取路径），已恢复"
                );
            });
            e.into_inner()
        })
        .as_ref()
        .copied();

    let result = {
        let mut guard = GLOBAL_TRACKER.lock().unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker GLOBAL_TRACKER Mutex 中毒（record_global_request 路径），已恢复"
                );
            });
            e.into_inner()
        });
        if let Some(tracker) = guard.as_mut() {
            tracker.record_request(messages).map(|v| {
                // 集成归因逻辑：使用上次请求时间作为时间窗口起点
                let window_start = last_request_time.unwrap_or_else(|| {
                    now - chrono::Duration::seconds(DEFAULT_ATTRIBUTION_WINDOW_SECS)
                });
                let attributed = attribute_violation_with_time_window(&v.reason, window_start);
                warn!(
                    "Cache 违背检测: turn={}, messages={}, reason={}\n归因: {}",
                    v.turn, v.message_count, v.reason, attributed
                );
                v.reason
            })
        } else {
            None
        }
    };

    // 更新 last_request_time（无论是否检测到违背）
    {
        let mut t = LAST_REQUEST_TIME.lock().unwrap_or_else(|e| {
            static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            LOGGED.get_or_init(|| {
                tracing::error!(
                    "CacheTracker LAST_REQUEST_TIME Mutex 中毒（record_global_request 写入路径），已恢复"
                );
            });
            e.into_inner()
        });
        *t = Some(now);
    }

    result
}

// =============================================================================
// 真实 usage 缓存命中率观测（CacheHit/Miss 诊断）
// =============================================================================
// CacheTracker 只对比消息前缀哈希（"我们改了什么"），这里补充 provider 返回的
// 真实缓存命中率信号（"provider 实际命中了多少"）。二者配合：
// - 前缀哈希违背 + 命中率下降 → 已知变更导致的 miss（预期行为）
// - 前缀哈希稳定 + 命中率骤降 → 消息序列被意外修改 或 provider 缓存被外部清空
// 这可以捕获"某处代码悄悄改了消息前缀但没人重置 tracker"的回归（Reasonix 中
// 称为 harness bust）。
// =============================================================================

/// 上一次真实 usage 缓存观测（用于对比命中率变化）
struct CacheUsageObservation {
    hit_tokens: u64,
    total_tokens: u64,
    timestamp: DateTime<Utc>,
}

/// 按 scope（session_id）隔离的命中率观测状态：多 Agent / 子代理并行时
/// 各自对比各自的上一轮，避免 A 的骤降被拿 B 的上一轮来算（交叉污染）。
/// 每 session 仅一条记录（约 40 字节），随会话数线性增长，量级可忽略。
static CACHE_USAGE_OBSERVATION: LazyLock<Mutex<HashMap<String, CacheUsageObservation>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 命中率骤降判定：上一次命中率高于该值时，本次骤降才值得告警
const HIT_RATIO_DROP_FROM: f64 = 0.50;
/// 命中率骤降判定：本次命中率低于该值时触发告警
const HIT_RATIO_DROP_TO: f64 = 0.10;
/// 未提供明确 TTL 时使用的保守自然过期诊断窗口。
const DEFAULT_CACHE_TTL_GAP: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// 解析 provider 当前生效的缓存 TTL，仅用于自然过期诊断。
///
/// Anthropic 的 1h TTL 在能力被 API 拒绝后会由 provider 自行降级；此处读取 provider
/// 的运行时有效值，因此诊断窗口会与后续请求实际采用的 TTL 一致。
pub fn cache_ttl_for_provider(provider: &dyn ModelProvider) -> std::time::Duration {
    std::time::Duration::from_secs(
        provider
            .cache_ttl_secs()
            .max(DEFAULT_CACHE_TTL_GAP.as_secs()),
    )
}

/// 记录一次真实缓存命中率并做骤降诊断
///
/// `scope`：观测隔离键（通常传 session_id）。多 Agent / 子代理并行时
/// 各自对比各自的上一轮，避免交叉污染；无 session 时传 "main"。
/// `hit_tokens`：缓存命中的输入 token（`cache_read_input_tokens` /
/// `prompt_cache_hit_tokens` / `cached_tokens` 归并后的值）
/// `Usage::billable_input_tokens`）。
/// `cache_creation_tokens`：本轮缓存写入 token；Anthropic 命中为 0 且写入占总量
/// 半数以上时判为可确认的冷启动。
/// `is_anthropic`：是否为 Anthropic 协议（有显式 cache_creation 字段）。
/// `cache_ttl`：provider 配置的缓存 TTL，用于区分自然过期与异常骤降。
pub fn observe_cache_usage(
    scope: &str,
    hit_tokens: u64,
    total_tokens: u64,
    cache_creation_tokens: u64,
    is_anthropic: bool,
    cache_ttl: std::time::Duration,
) {
    if total_tokens == 0 {
        return;
    }
    // Anthropic 提供显式 cache_creation 信号，可识别首次建缓存；OpenAI 系没有
    // 对应字段，hit=0 既可能是重建也可能是真实失效，不能直接吞掉骤降诊断。
    let cold_start = is_anthropic && hit_tokens == 0 && cache_creation_tokens * 2 >= total_tokens;
    let ambiguous_full_miss = !is_anthropic && hit_tokens == 0;
    let ratio = hit_tokens as f64 / total_tokens as f64;
    let now = Utc::now();
    let mut guard = CACHE_USAGE_OBSERVATION.lock().unwrap_or_else(|e| {
        static LOGGED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "CacheTracker CACHE_USAGE_OBSERVATION Mutex 中毒（observe_cache_usage 路径），已恢复"
            );
        });
        e.into_inner()
    });
    if let Some(prev) = guard.get(scope) {
        if prev.total_tokens > 0 {
            let prev_ratio = prev.hit_tokens as f64 / prev.total_tokens as f64;
            if prev_ratio > HIT_RATIO_DROP_FROM && ratio < HIT_RATIO_DROP_TO {
                // 冷启动抑制：本轮命中=0 且主要是首次写缓存（cache_creation 占
                // 主导）时，命中率「骤降到 0」是正在建缓存而非前缀断裂，
                // 不报 harness bust，避免首轮 / 压缩重建后的首次缓存写入误报。
                if cold_start {
                    tracing::debug!(
                        "缓存命中率回落（{:.0}% → {:.0}%）为冷启动：本轮 cache_read=0、\
                         cache_creation={} 占主导，首次建缓存，无需处理",
                        prev_ratio * 100.0,
                        ratio * 100.0,
                        cache_creation_tokens
                    );
                } else {
                    let gap = now - prev.timestamp;
                    let invalidations =
                        crate::prompt_cache::cache_invalidation_since(prev.timestamp);
                    if !invalidations.is_empty() {
                        tracing::info!(
                            "缓存命中率骤降已归因（{:.0}% → {:.0}%），失效来源: {:?}",
                            prev_ratio * 100.0,
                            ratio * 100.0,
                            invalidations
                                .iter()
                                .map(|r| r.source.as_str())
                                .collect::<Vec<_>>()
                        );
                    } else if gap > chrono::TimeDelta::seconds(cache_ttl.as_secs() as i64) {
                        // 两次观测间隔超过当前 provider 的缓存 TTL：本轮全量重建
                        // 是预期行为，无需按 harness bust 告警。
                        tracing::info!(
                            "缓存命中率回落（{:.0}% → {:.0}%），两次请求间隔 {:.0}min 超过 \
                             当前缓存 TTL（{}min）—— 属自然过期，下轮已重建缓存，\
                             无需处理",
                            prev_ratio * 100.0,
                            ratio * 100.0,
                            gap.num_seconds() as f64 / 60.0,
                            cache_ttl.as_secs() / 60
                        );
                    } else if ambiguous_full_miss {
                        // OpenAI/DeepSeek 没有 cache_creation 字段，无法区分首次重建
                        // 与真实失效；保留诊断但降为 info，避免把低置信度结果当告警。
                        tracing::info!(
                            "缓存命中率全 miss（{:.0}% → {:.0}%；total {} → {}），\
                             OpenAI/DeepSeek 无 cache_creation 信号，可能正在重建缓存，\
                             也可能是 provider 侧缓存被清空",
                            prev_ratio * 100.0,
                            ratio * 100.0,
                            prev.total_tokens,
                            total_tokens
                        );
                    } else {
                        tracing::warn!(
                            "缓存命中率骤降诊断: 命中率 {:.0}% → {:.0}%（total {} → {}），\
                             前缀哈希未见违背、无已知失效记录、且间隔 {:.0}s 未超 TTL —— \
                             疑似消息序列被意外修改或 provider 端缓存被外部清空",
                            prev_ratio * 100.0,
                            ratio * 100.0,
                            prev.total_tokens,
                            total_tokens,
                            gap.num_seconds()
                        );
                    }
                }
            }
        }
    }
    guard.insert(
        scope.to_string(),
        CacheUsageObservation {
            hit_tokens,
            total_tokens,
            timestamp: now,
        },
    );
}

/// 重置缓存命中率观测（测试用）
#[cfg(test)]
pub fn reset_cache_usage_observation() {
    CACHE_USAGE_OBSERVATION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// 检查最近是否有已知的 cache 失效记录可以解释当前违背
///
/// "归因"机制：若有 CacheInvalidationRecord 能解释这次违背
/// 则归因为已知变更（非 bug）；否则报警"harness bust"。
pub fn attribute_violation(
    violation_reason: &str,
    invalidations: &[crate::prompt_cache::CacheInvalidationRecord],
) -> String {
    if invalidations.is_empty() {
        return format!(
            "harness bust 警告：检测到 cache 违背（{}），但无已知失效记录可解释。\
             可能是消息序列被意外修改。",
            violation_reason
        );
    }

    let sources: Vec<&str> = invalidations.iter().map(|r| r.source.as_str()).collect();
    info!(
        "Cache 违背已归因（{}），失效来源: {:?}",
        violation_reason, sources
    );
    format!(
        "已知变更导致的 cache miss（{}），失效来源: {:?}。\
         这是预期行为，无需担心。",
        violation_reason, sources
    )
}

/// 带时间窗口的归因
///
/// 从 `since` 到当前时刻的失效记录会被考虑，避免使用过期归因。
/// 适用于 `record_global_request` 自动归因场景：使用上次请求时间作为窗口起点。
pub fn attribute_violation_with_time_window(
    violation_reason: &str,
    since: DateTime<Utc>,
) -> String {
    let invalidations = crate::prompt_cache::cache_invalidation_since(since);
    if invalidations.is_empty() {
        debug!(
            "归因查询窗口 [{} .. 现在] 内无失效记录，触发 harness bust 警告",
            since.to_rfc3339()
        );
    } else {
        debug!(
            "归因查询窗口 [{} .. 现在] 内找到 {} 条失效记录",
            since.to_rfc3339(),
            invalidations.len()
        );
    }
    attribute_violation(violation_reason, &invalidations)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::FunctionDefinition;

    #[test]
    fn stable_message_hash_is_deterministic() {
        let msg = ChatMessage::system("测试消息");
        let hash1 = stable_message_hash(&msg);
        let hash2 = stable_message_hash(&msg);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn stable_message_hash_differs_for_different_content() {
        let msg1 = ChatMessage::system("内容A");
        let msg2 = ChatMessage::system("内容B");
        assert_ne!(stable_message_hash(&msg1), stable_message_hash(&msg2));
    }

    #[test]
    fn stable_message_hash_differs_for_different_roles() {
        let msg1 = ChatMessage::system("相同内容");
        let msg2 = ChatMessage::user("相同内容");
        assert_ne!(stable_message_hash(&msg1), stable_message_hash(&msg2));
    }

    #[test]
    fn prefix_hashes_are_order_sensitive() {
        let msgs1 = vec![ChatMessage::system("系统"), ChatMessage::user("用户")];
        let msgs2 = vec![ChatMessage::user("用户"), ChatMessage::system("系统")];
        let hashes1 = prefix_hashes_for_messages(&msgs1);
        let hashes2 = prefix_hashes_for_messages(&msgs2);
        assert_ne!(hashes1, hashes2);
    }

    #[test]
    fn prefix_hashes_ignore_mid_history_system_message() {
        // 历史中部的运行时 system 提示（重复工具自纠偏等）逐轮出现/消失：
        // provider 发送层把它提取出来并入动态后缀、重定位到末条 user，
        // 不留在历史前缀里。追踪器必须同样跳过，否则每轮都报假阳性 divergence。
        let base = vec![
            ChatMessage::system("static"),
            ChatMessage::user("第一轮"),
            ChatMessage::assistant("回复"),
            ChatMessage::user("第二轮"),
        ];
        let with_mid_system = vec![
            ChatMessage::system("static"),
            ChatMessage::user("第一轮"),
            ChatMessage::assistant("回复"),
            ChatMessage::system("重复工具提醒（第 2 次）"),
            ChatMessage::user("第二轮"),
        ];
        assert_eq!(
            prefix_hashes_for_cache_visible(&base),
            prefix_hashes_for_cache_visible(&with_mid_system),
            "线上可见前缀必须排除历史中部的运行时 system 提示"
        );
        // 对照：未过滤的原始列表哈希确实不同（旧口径会把它算进前缀）
        assert_ne!(
            prefix_hashes_for_messages(&base),
            prefix_hashes_for_messages(&with_mid_system)
        );
        // 开头连续 system 是稳定前缀，必须保留：改动它会改变线上前缀
        let changed_static = vec![
            ChatMessage::system("changed"),
            ChatMessage::user("第一轮"),
            ChatMessage::assistant("回复"),
            ChatMessage::user("第二轮"),
        ];
        assert_ne!(
            prefix_hashes_for_cache_visible(&base),
            prefix_hashes_for_cache_visible(&changed_static)
        );
    }

    #[test]
    fn prefix_hashes_accumulate() {
        let msgs = vec![ChatMessage::system("系统"), ChatMessage::user("用户")];
        let hashes = prefix_hashes_for_messages(&msgs);
        assert_eq!(hashes.len(), 2);
        // 第二个哈希应该包含第一个的信息（累积）
        assert_ne!(hashes[0], hashes[1]);
    }

    #[test]
    fn prefix_hashes_ignore_dynamic_system_message() {
        // Tier3 动态后缀由 provider 发送层移出前缀 → 追踪器必须同样跳过它。
        let mut dynamic = ChatMessage::system("ITER-1 的 todo 进度");
        dynamic.name = Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME.to_string());
        let base = vec![ChatMessage::system("static"), ChatMessage::user("问题")];
        let with_dynamic = vec![
            ChatMessage::system("static"),
            dynamic.clone(),
            ChatMessage::user("问题"),
        ];
        assert_eq!(
            prefix_hashes_for_cache_visible(&base),
            prefix_hashes_for_cache_visible(&with_dynamic),
            "线上可见前缀必须排除动态系统消息"
        );
        // 对照：未过滤的原始列表哈希确实不同（旧口径会把它算进前缀）
        assert_ne!(
            prefix_hashes_for_messages(&base),
            prefix_hashes_for_messages(&with_dynamic)
        );
    }

    #[test]
    fn cache_tracker_ignores_dynamic_system_changes() {
        let mut tracker = CacheTracker::new();
        let dynamic = |text: &str| {
            let mut m = ChatMessage::system(text);
            m.name = Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME.to_string());
            m
        };
        let msgs_iter1 = vec![
            ChatMessage::system("static"),
            dynamic("ITER-1"),
            ChatMessage::user("问题"),
        ];
        let msgs_iter2 = vec![
            ChatMessage::system("static"),
            dynamic("ITER-2"),
            ChatMessage::user("问题"),
        ];
        assert!(tracker.record_request(&msgs_iter1).is_none());
        assert!(
            tracker.record_request(&msgs_iter2).is_none(),
            "动态后缀逐轮变化不得报前缀违背（假阳性会淹没真实改写）"
        );
        // 真实中段改写仍必须检出
        let changed = vec![
            ChatMessage::system("static"),
            dynamic("ITER-2"),
            ChatMessage::user("问题已改写"),
        ];
        assert!(
            tracker.record_request(&changed).is_some(),
            "线上历史真的变了就必须报违背"
        );
    }

    #[test]
    fn cache_tracker_detects_violation_on_content_change() {
        let mut tracker = CacheTracker::new();

        // 首次请求
        let msgs1 = vec![ChatMessage::system("系统指令")];
        assert!(tracker.record_request(&msgs1).is_none());

        // 第二次请求，系统指令变化 → 应检测到违背
        let msgs2 = vec![ChatMessage::system("修改后的系统指令")];
        let violation = tracker.record_request(&msgs2);
        assert!(violation.is_some());
        assert_eq!(violation.unwrap().turn, 2);
    }

    #[test]
    fn cache_tracker_no_violation_on_append() {
        let mut tracker = CacheTracker::new();

        // 首次请求：2 条消息
        let msgs1 = vec![ChatMessage::system("系统"), ChatMessage::user("问题1")];
        assert!(tracker.record_request(&msgs1).is_none());

        // 第二次请求：追加一条消息（前缀不变）→ 无违背
        let msgs2 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
        ];
        assert!(tracker.record_request(&msgs2).is_none());
    }

    #[test]
    fn cache_tracker_detects_violation_on_middle_change() {
        let mut tracker = CacheTracker::new();

        let msgs1 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
        ];
        assert!(tracker.record_request(&msgs1).is_none());

        // 中间消息变化 → 应检测到违背
        let msgs2 = vec![
            ChatMessage::system("系统"),
            ChatMessage::user("修改后的问题"),
            ChatMessage::assistant("回答1"),
        ];
        let violation = tracker.record_request(&msgs2);
        assert!(violation.is_some());
        let v = violation.unwrap();
        assert_eq!(v.turn, 2);
        assert!(v.reason.contains("divergence"));
    }

    #[test]
    fn cache_tracker_reset_clears_previous() {
        let mut tracker = CacheTracker::new();

        let msgs1 = vec![ChatMessage::system("系统")];
        tracker.record_request(&msgs1);

        tracker.reset();

        // 重置后，新请求不应检测到违背（无对比基准）
        let msgs2 = vec![ChatMessage::system("新系统")];
        assert!(tracker.record_request(&msgs2).is_none());
    }

    #[test]
    fn cache_tracker_handles_empty_messages() {
        let mut tracker = CacheTracker::new();
        let msgs: Vec<ChatMessage> = vec![];
        assert!(tracker.record_request(&msgs).is_none());
    }

    #[test]
    fn cache_tracker_history_capped() {
        let mut tracker = CacheTracker::new();
        // 记录超过 MAX_HISTORY 次请求
        for i in 0..(MAX_HISTORY + 5) {
            let msgs = vec![ChatMessage::system(format!("系统 {}", i))];
            tracker.record_request(&msgs);
        }
        assert!(tracker.hash_history().len() <= MAX_HISTORY);
    }

    #[test]
    fn attribute_violation_with_known_invalidation() {
        use chrono::Utc;
        let invalidations = vec![crate::prompt_cache::CacheInvalidationRecord {
            source: "config_reload".to_string(),
            detail: "配置热重载".to_string(),
            timestamp: Utc::now(),
        }];
        let result = attribute_violation("前缀哈希 divergence", &invalidations);
        assert!(result.contains("已知变更"));
    }

    #[test]
    fn attribute_violation_without_invalidation() {
        let result = attribute_violation("前缀哈希 divergence", &[]);
        assert!(result.contains("harness bust"));
    }

    #[test]
    fn attribute_violation_with_time_window_filters_old_records() {
        use chrono::{Duration, Utc};
        // 记录一条失效（source=window_test_old）
        crate::prompt_cache::record_cache_invalidation("window_test_old", "旧记录");
        // 等待时间窗口之外：使用未来的时间作为窗口起点
        let future = Utc::now() + Duration::seconds(60);
        let result = attribute_violation_with_time_window("测试违背", future);
        // 时间窗口在未来，应过滤掉所有记录 → harness bust
        assert!(
            result.contains("harness bust"),
            "未来窗口应过滤掉所有记录，实际: {}",
            result
        );
    }

    #[test]
    fn attribute_violation_with_time_window_includes_recent_records() {
        // 记录一条失效（source=window_test_recent）
        crate::prompt_cache::record_cache_invalidation("window_test_recent", "新记录");
        // 使用 1 小时前作为窗口起点，应包含刚才记录的失效
        let window_start = Utc::now() - chrono::Duration::seconds(DEFAULT_ATTRIBUTION_WINDOW_SECS);
        let result = attribute_violation_with_time_window("测试违背", window_start);
        assert!(
            result.contains("已知变更"),
            "1 小时窗口应包含刚才记录的失效，实际: {}",
            result
        );
        assert!(
            result.contains("window_test_recent"),
            "归因结果应包含失效来源，实际: {}",
            result
        );
    }

    #[test]
    fn record_global_request_updates_last_request_time_and_attributes() {
        init_global_tracker();
        reset_global_tracker();

        // 首次请求：无违背
        let msgs1 = vec![ChatMessage::system("首次系统指令")];
        assert!(record_global_request(&msgs1).is_none());

        // 记录一条失效（模拟系统指令变更）
        crate::prompt_cache::record_cache_invalidation(
            "test_record_global",
            "测试 record_global_request 归因",
        );

        // 第二次请求：系统指令变更 → 应检测到违背并自动归因
        let msgs2 = vec![ChatMessage::system("修改后系统指令")];
        let violation = record_global_request(&msgs2);
        assert!(violation.is_some(), "系统指令变更应触发违背");

        reset_global_tracker();
    }

    #[test]
    fn global_tracker_basic_flow() {
        init_global_tracker();
        let msgs = vec![ChatMessage::system("全局测试")];
        // 首次请求不应返回违背
        assert!(record_global_request(&msgs).is_none());
        reset_global_tracker();
    }

    // =========================================================================
    // C2：工具 schema 指纹测试（对齐 Reasonix `CaptureShape` ToolsHash）
    // =========================================================================

    fn tool_def(name: &str, description: &str, params: serde_json::Value) -> ToolDefinition {
        ToolDefinition {
            tool_type: "function".to_string(),
            function: FunctionDefinition {
                name: name.to_string(),
                description: description.to_string(),
                parameters: params,
            },
            cache_control: None,
        }
    }

    #[test]
    fn tools_fingerprint_stable_across_registration_order() {
        let a = tool_def("b_tool", "描述 B", serde_json::json!({"type": "object"}));
        let b = tool_def(
            "a_tool",
            "描述 A",
            serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}}),
        );
        let c = tool_def(
            "c_tool",
            "描述 C",
            serde_json::json!({"type": "object", "required": ["y"]}),
        );

        let fp_forward = tools_fingerprint(Some(&[a.clone(), b.clone(), c.clone()])).unwrap();
        let fp_reversed = tools_fingerprint(Some(&[c.clone(), b.clone(), a.clone()])).unwrap();
        assert_eq!(fp_forward, fp_reversed, "注册顺序不同时指纹必须一致");

        // 空列表 → None（不参与对比）
        assert!(tools_fingerprint(Some(&[])).is_none());
        assert!(tools_fingerprint(None).is_none());
    }

    #[test]
    fn tools_fingerprint_changes_when_schema_changes() {
        let base = vec![tool_def(
            "read_file",
            "读取",
            serde_json::json!({"type": "object"}),
        )];
        let changed_desc = vec![tool_def(
            "read_file",
            "读取文件",
            serde_json::json!({"type": "object"}),
        )];
        let changed_params = vec![tool_def(
            "read_file",
            "读取",
            serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )];
        let fp_base = tools_fingerprint(Some(&base)).unwrap();
        assert_ne!(
            fp_base,
            tools_fingerprint(Some(&changed_desc)).unwrap(),
            "描述变化应改变指纹"
        );
        assert_ne!(
            fp_base,
            tools_fingerprint(Some(&changed_params)).unwrap(),
            "参数变化应改变指纹"
        );
    }

    #[test]
    fn cache_tracker_detects_tools_fingerprint_violation() {
        let mut tracker = CacheTracker::new();
        let msgs = vec![ChatMessage::system("系统")];
        let tools1 = vec![tool_def(
            "read_file",
            "读取",
            serde_json::json!({"type": "object"}),
        )];

        // 首次：记录基准
        assert!(tracker
            .record_request_with_tools(&msgs, Some(&tools1))
            .is_none());

        // 消息前缀未变，但工具 schema 变化 → 应检测到违背（工具指纹 violation）
        let tools2 = vec![tool_def(
            "read_file",
            "读取文件",
            serde_json::json!({"type": "object"}),
        )];
        let violation = tracker.record_request_with_tools(&msgs, Some(&tools2));
        assert!(violation.is_some(), "工具 schema 变化应触发违背");
        assert!(violation.unwrap().reason.contains("工具 schema 指纹变化"));

        // reset 后不再对比 → 无违背
        tracker.reset();
        assert!(tracker
            .record_request_with_tools(&msgs, Some(&tools2))
            .is_none());
    }

    /// 回归：工具从「有」变「无」（None / 空表）同样是整段前缀失效。
    /// 旧实现只比较「两侧都有指纹」的情形，Some→None 被静默吞掉。
    #[test]
    fn cache_tracker_detects_tools_disappearing() {
        let msgs = vec![ChatMessage::system("系统")];
        let tools = vec![tool_def(
            "read_file",
            "读取",
            serde_json::json!({"type": "object"}),
        )];

        // 先建立基准
        let mut tracker = CacheTracker::new();
        assert!(tracker
            .record_request_with_tools(&msgs, Some(&tools))
            .is_none());

        // 传 None
        let violation = tracker.record_request_with_tools(&msgs, None);
        assert!(violation.is_some(), "Some→None 必须触发违背");
        assert!(violation.unwrap().reason.contains("工具列表从非空变为空"));

        // 空表同样视为「无工具」
        let mut tracker = CacheTracker::new();
        assert!(tracker
            .record_request_with_tools(&msgs, Some(&tools))
            .is_none());
        let violation = tracker.record_request_with_tools(&msgs, Some(&[]));
        assert!(violation.is_some(), "Some→空表必须触发违背");

        // 反向 None→Some 不报（首次出现工具，无基准）
        let mut tracker = CacheTracker::new();
        assert!(tracker.record_request_with_tools(&msgs, None).is_none());
        assert!(tracker
            .record_request_with_tools(&msgs, Some(&tools))
            .is_none());
    }
}
