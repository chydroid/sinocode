// =============================================================================
// SinoCode Core - 上下文压缩预算常量
// =============================================================================
// 统一管理上下文压缩相关的阈值和系数，便于全局调整和测试。
// 对标 DEFAULT_TOKEN_BUDGET / COMPACTION_THRESHOLD /
// CRITICAL_THRESHOLD / EMERGENCY_TOOL_RESULT_MAX_CHARS / CHARS_PER_TOKEN。
//
// 本文件只放纯常量与阈值计算函数，不含任何状态，故可从 `context/mod.rs` 中
// 机械外移而不改变行为。

/// 默认 Token 预算（与 TokenBudget::default 的 total_capacity 对齐）
/// 从 200K 增加到 300K，为大型文件读取和工具输出提供更多空间
pub const DEFAULT_TOKEN_BUDGET: usize = 300_000;

/// 常规压缩阈值比例（0.80 = 80% 触发常规压缩）
///
/// 当 token 使用量达到
/// `total_capacity * 0.80` 时，触发常规压缩（工具结果截断 + 历史裁剪）。
pub const COMPACTION_THRESHOLD_RATIO: f64 = 0.80;

/// 紧急压缩阈值比例（0.95 = 95% 触发紧急截断）
///
/// 当 token 使用量达到
/// `total_capacity * 0.95` 时，触发紧急截断（无视配对关系，强制丢弃最旧消息）。
pub const CRITICAL_THRESHOLD_RATIO: f64 = 0.95;

/// 紧急压缩时单条工具结果的最大字符数
///
/// 紧急压缩时将每条工具结果截断到 4000 字符，最大限度释放空间。
pub const EMERGENCY_TOOL_RESULT_MAX_CHARS: usize = 4_000;

/// 字符到 Token 的估算系数（1 token ≈ 4 字符）
///
/// 用于在没有 tokenizer 时快速估算 token 数。
/// 此系数对英文较准，中文略偏低（中文约 1.5-2 字符/token），
/// 但作为紧急估算的兜底系数已足够稳定。
pub const CHARS_PER_TOKEN: usize = 4;

/// 上下文溢出保护：总占比阈值（90%）
///
/// 当工具输出 projected token
/// 超过 `token_budget * 0.90` 时，对单条输出做截断保护。
pub const CONTEXT_GUARD_THRESHOLD: f64 = 0.90;

/// 上下文溢出保护：单输出占比上限（50%）
///
/// 但增大到 0.50 以允许
/// 更大的单条工具输出（如读取大文件），避免模型频繁因截断而重复读取。
/// 单条工具输出不得超过 `token_budget * 0.50`，否则截断并附说明。
pub const SINGLE_OUTPUT_MAX_FRACTION: f64 = 0.50;

/// 图片固定 token 成本
///
/// 多模态场景下，单张图片对上下文的占用按固定 1600 token 估算，
/// 而非用 base64 长度 / 4（后者会高估约 100 倍，导致 triple compaction bug）。
pub const IMAGE_TOKEN_COST: usize = 1600;

/// hard_compact 起始保留轮数
///
/// 紧急压缩时，初始尝试保留最近 10 条消息（约 5 轮对话），
/// 如果仍超预算则二分递减到 `MIN_TURNS_TO_KEEP`。
pub const RECENT_TURNS_TO_KEEP: usize = 10;

/// hard_compact 最小保留轮数
///
/// 二分递减时的下限：无论预算多紧，至少保留最近 2 条消息，
/// 确保模型能看到最近的 user/assistant 交互。
pub const MIN_TURNS_TO_KEEP: usize = 2;

/// 工具输出历史保留最大字符数
///
/// 工具返回的输出在写入对话历史前，如果超过此阈值则截断并附说明，
/// 保护 prompt cache、远程协议和会话历史。
/// 512KB 对应约 128K tokens，足以容纳合理的 grep/cat 输出。
pub const MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY: usize = 512 * 1024;

// =============================================================================
// 缓存对齐压缩 + 预生成轮次摘要常量
// =============================================================================
/// 压缩经济性下限：折叠区估算 token 低于该值不值得发起摘要调用
///
/// `minFoldTokens = 400`：太小的折叠区
/// 节省的 token 抵不上摘要调用的往返成本与延迟。
pub const MIN_FOLD_TOKENS: usize = 400;

/// 任务轮预生成摘要：新增区段估算 token 阈值
///
/// 任务轮完成后，只有「自上次摘要水位线以来新增的消息」估算 token 达到该值，
/// 才在后台发起缓存对齐的轮次摘要调用；短对话轮直接跳过，控制成本。
pub const TURN_DIGEST_MIN_TOKENS: usize = 3_000;

/// 预生成摘要合并后的总长度上限（字符）
///
/// 压缩时把多个预生成摘要拼装为一份合并简报，超出上限从最旧开始截断。
pub const PREPARED_DIGESTS_MAX_CHARS: usize = 16_000;

/// 摘要输出 token 预算上限（= 8192）
pub const SUMMARY_OUTPUT_MAX_TOKENS: u32 = 8_192;

/// 压缩记录保留条数上限（只用于审计与恢复，超出从最旧丢弃）
pub(super) const MAX_COMPACTION_RECORDS: usize = 64;

/// 压缩时原样保留的最近对话 token 预算占窗口比例
///
/// 最近的对话原样保留
/// 更早的折叠进摘要；预算按窗口容量 16% 计算（下限 8K、上限 30K 护栏）。
pub const RECENT_TAIL_BUDGET_RATIO: f64 = 0.16;

// =============================================================================
// v1.0.394：压缩死循环治理常量（今晚会话 22 连压实测）
// =============================================================================
/// 压缩后「最近原始对话」保留段预算占 compaction_threshold 的比例。
///
/// v1.0.394 前按窗口容量 16%（clamp 8K-30K）计算：在 100K 阈值 / 200K 窗口下
/// 尾部就独占 30K token，加上 32K 上限的摘要与压缩续行消息，压缩后水位直接
/// 落在 80% LLM 再压缩触发线上——这是「每轮一压、22 连压」的结构性原因。
/// 改为按阈值 15%（clamp 4K-12K），保证压缩后留出 ≥55% 的工作余量。
pub const RECENT_TAIL_THRESHOLD_RATIO: f64 = 0.15;
pub const RECENT_TAIL_MIN_TOKENS: usize = 4_000;
pub const RECENT_TAIL_MAX_TOKENS: usize = 12_000;

/// LLM 压缩摘要的输出 token 绝对上限。
///
/// 旧公式 `0.8 × (容量 × 20%)` 在 200K 窗口下放行 32K token，实测摘要膨胀到
/// 9K-15K 字符（≈14K-22K token），摘要本身成了上下文里最大的一块。6000 是
/// 结构化进展摘要的充足预算（≈4000 汉字），再大只会复述工具输出。
pub const COMPACTION_SUMMARY_MAX_TOKENS: u32 = 6_000;

/// LLM 压缩摘要的字符硬上限（tokenizer 估算偏差的兜底）。
/// 超长时在换行边界截断，绝不把超限摘要原样放回上下文。
pub const COMPACTION_SUMMARY_MAX_CHARS: usize = 6_000;

/// 压缩后确定性达标线：占 compaction_threshold 的比例。
///
/// 第 4 层 LLM 再压缩触发线是阈值的 80%，压缩后必须 ≤60%，
/// 至少留出 20% 阈值的新增内容空间，否则立即再次触发压缩。
pub const POST_COMPACTION_TARGET_RATIO: usize = 60;

/// 压缩被判定为「无效」的水位线（≥70% 阈值）。无效后关闭 LLM 压缩，
/// 本任务后续一律走确定性裁剪，避免再花一次 LLM 调用得到同样结果。
pub const COMPACTION_INEFFECTIVE_RATIO: usize = 70;

/// 压缩冷却闸门：距上次压缩新增 token 不足阈值 20% 时，
/// 不再发起 LLM 压缩（仅做确定性裁剪）。
pub const COMPACTION_COOLDOWN_DELTA_RATIO: usize = 20;

/// 送入 LLM 摘要前，单条历史消息的最大字符数（防单条巨型输出主导摘要）。
pub const COMPACTION_SERIALIZE_MSG_CAP_CHARS: usize = 4_000;

/// 确定性天花板裁剪：保留段关键状态消息（todo/plan 等）的有界上限。
/// v1.0.394 前这类消息完全豁免截断，子代理报告含 `[x]`/`[ ]` 标记时
/// 可无限驻留上下文；改为有界豁免，既保状态又封顶。
pub const CRITICAL_STATE_MSG_CHARS: usize = 12_000;

// =============================================================================
// Phase 1: 微压缩分级策略常量
// =============================================================================
/// 短输出（<2KB）：完全跳过微压缩，保留原样
pub(super) const MICROCOMPACT_SKIP_THRESHOLD: usize = 2_000;
/// 软裁剪阈值（2KB-12KB）：保留头尾各 1536 字节，中间截断
pub(super) const MICROCOMPACT_SOFT_HEAD: usize = 1_536;
pub(super) const MICROCOMPACT_SOFT_TAIL: usize = 1_536;
/// 硬截断上限（>12KB）：保留 `max/2` 头 + `max/4` 尾
pub(super) const MICROCOMPACT_HARD_MAX: usize = 12_000;

/// 第 1 层工具结果预算截断标记（v1.0.402：同时作为「已截断、字节冻结」的不动点标识）。
/// 与历史版本输出格式保持一致（"[工具输出已截断: 原始 N 字节, 显示 M 字节]"），
/// 旧会话中已存在的截断消息也会被识别并冻结，不再逐轮重截。
pub(super) const BUDGET_TRUNCATED_MARKER: &str = "[工具输出已截断: ";

/// 并行子代理批次聚合结果的结构化标记（v1.0.425）。
///
/// 既是 `agent/` 生成聚合输出的固定前缀，也是 `context/` 保护名单的识别依据，
/// 两处共用同一常量以避免"生成端改了名字、保护端还认旧标记"的静默失效
/// （与 v1.0.412 记下的「HISTORY_GIT_MARKER 双份定义漂移」同类教训一致）。
pub const SUBAGENT_BATCH_MARKER: &str = "[SUBAGENT_BATCH]";

/// 软裁剪不动点标记片段：带此标记的消息已经是 soft_trim 的输出，再次构建必须原样返回。
pub(super) const SOFT_TRIMMED_MARKER: &str = "字节已省略，保留头尾各";
/// 硬截断不动点标记片段：带此标记的消息已经是 hard_truncate 的输出，禁止再次进入
/// soft/hard 压缩（旧实现下一轮因长度落入 2KB-12KB 区间会被 soft 二次裁剪，
/// 把 ~9KB 的紧急截断结果再压到 ~3KB，且标记数字每轮变化击穿前缀缓存）。
pub(super) const HARD_TRIMMED_MARKER: &str = "字节因紧急压缩被截断";

/// 助手消息摘要的不动点标记片段：带此标记的消息已经是 `[摘要] …` 的产物。
///
/// 【为什么需要】第 2 层 `snip_compact_if_needed` 的 `assistant_limit` 随压力等级
/// 收紧（pressure 1→300、2→200、3→120 字符）。一条原本 250 字的助手消息在
/// pressure=1 时被摘要成 300 字以内（改动字节），当上下文压力升到 3 时，同一条
/// 消息又满足 `text.len() > 120`，被二次摘要成更短（字节再次改动）——且这一改动
/// 发生在历史中部，其后所有消息的前缀缓存全部作废。openai 协议的前缀缓存对字节
/// 改动零容忍，这是长会话命中率持续回落的结构性原因之一。
///
/// 与 `SOFT_TRIMMED_MARKER` / `HARD_TRIMMED_MARKER` 同属「已压缩产物字节冻结」
/// 家族，语义相同：压缩一旦发生即视为终态，后续轮次原样返回。
pub(super) const ASSISTANT_SUMMARIZED_MARKER: &str = "[摘要]";

/// 工具结果在第 2 层裁剪中的产物标记：带此标记的消息已按 `tool_limit` 截断过。
/// 与 `ASSISTANT_SUMMARIZED_MARKER` 同理——`tool_limit` 随压力收紧
/// （200→150→80），若无冻结，同一条工具结果会被二次、三次截断，字节逐轮变化。
pub(super) const TOOL_COMPACTED_MARKER: &str = "[工具结果已压缩]";

/// 第 2 层裁剪产生的历史折叠摘要标记。
///
/// 生产路径用它在裁剪时识别并「钉住」历史头部的合成摘要（见
/// `snip_compact_if_needed`）：这些消息必须原字节保留，重新生成会改写
/// 历史头部、击穿其后全部前缀缓存。
pub(super) const COLLAPSED_SUMMARY_MARKER: &str = "[历史消息摘要: ";

/// 第 2 层裁剪产生的文件读取记录汇总消息标记（同样是需钉住的合成消息）。
pub(super) const META_SUMMARY_MARKER: &str = "[文件读取记录汇总]";

/// 计算第 1 层截断标记所需预留的字节数（用 max_result_bytes 作为切点数字的上界，
/// 保证拼接标记后的总长度不超过预算，从而下一轮构建不再触发截断 → 幂等不动点）。
pub(super) fn budget_truncation_marker_room(original_len: usize, max_result_bytes: usize) -> usize {
    format!(
        "\n\n{}原始 {} 字节, 显示 {} 字节]",
        BUDGET_TRUNCATED_MARKER, original_len, max_result_bytes
    )
    .len()
}

// =============================================================================
// MiMo 增强：工具级保护 + tail-digest
// =============================================================================
/// PRUNE_PROTECTED_TOOLS：工具结果永不被 prune 的工具名
///
/// 某些工具结果对后续交互至关重要，即使在压力最高时也不能裁剪。
/// v1.0.388：列表只保留当前注册表中真实存在的工具（此前塞满了已删除的
/// codegraph_* / file_index / dir_list / search_in_file 等死名，导致保护
/// 实际上从未命中过真实工具）：
/// - skill：技能加载结果（影响后续可用能力）
/// - run_command：命令执行结果（退出码/最后几行日志决定是否成功）
/// - list_directory：目录结构（后续定位文件的依据）
/// - search_files：代码搜索结果（后续 read_file 决策依据）
/// - web_search：外部资料检索结果
pub(super) const PRUNE_PROTECTED_TOOLS: &[&str] = &[
    "skill",
    "run_command",
    "list_directory",
    "search_files",
    "web_search",
];

/// 计算"达到常规压缩阈值"时的 token 数
///
/// `threshold = total_capacity * COMPACTION_THRESHOLD_RATIO`
pub fn compaction_threshold_tokens(total_capacity: usize) -> usize {
    ((total_capacity as f64) * COMPACTION_THRESHOLD_RATIO) as usize
}

/// 压缩后的确定性天花板（token）。
///
/// 与 `finalize_llm_compaction` 的 `recent_ceiling` 同口径（阈值 ×
/// [`POST_COMPACTION_TARGET_RATIO`]），并保留同一道 `.max(2_000)` 下限——
/// `enforce_context_ceiling` 的收敛性证明以「ceiling ≥ 2000 token」为前提。
/// 区别在于不扣 system/summary 估计：本函数供不经 `finalize_llm_compaction`
/// 的调用方（TUI 规则压缩后、Server 推理循环内）对**整段 messages** 兜底使用；
/// system 消息在 ceiling 各级都被保护（不丢弃、不截断），因此整段传入是安全的。
pub fn post_compaction_ceiling_tokens(total_capacity: usize) -> usize {
    (compaction_threshold_tokens(total_capacity) * POST_COMPACTION_TARGET_RATIO / 100).max(2_000)
}

/// 计算"达到紧急压缩阈值"时的 token 数
///
/// `threshold = total_capacity * CRITICAL_THRESHOLD_RATIO`
pub fn critical_threshold_tokens(total_capacity: usize) -> usize {
    ((total_capacity as f64) * CRITICAL_THRESHOLD_RATIO) as usize
}

/// 从字符数快速估算 token 数（兜底估算，非精确）
///
/// `chars / CHARS_PER_TOKEN`.
pub fn approx_tokens_from_chars(chars: usize) -> usize {
    chars / CHARS_PER_TOKEN
}
