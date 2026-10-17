// =============================================================================
// SinoCode Core - 上下文管理与 Prompt 构建
// =============================================================================
// 上下文管理是 Agent 质量的核心。本模块负责：
// 1. Token 预算管理：分配和追踪上下文窗口的使用
// 2. Prompt 构建管线：按优先级分层组装 Prompt
// 3. 上下文压缩：当 Token 超限时压缩对话历史
//
// Prompt 构建顺序（优先级从高到低）：
//   1. System Prompt     - 系统指令，定义角色和能力边界
//   2. Sandbox 配置      - 内置沙箱描述模板
//   3. Developer 指令    - 用户自定义的开发者级指令
//   4. 项目指令          - SINOCODE.md / CLAUDE.md
//   5. 目录指令          - 按目录层级覆盖的指令
//   6. Skills 元数据     - 已启用 Skills 的索引和描述符
//   7. 活跃规则          - 当前路径匹配的活跃规则
//   8. 对话历史          - 压缩后的对话历史
//   9. 用户消息          - 用户实际输入
// =============================================================================

use crate::compaction_event::{
    record_global as record_compaction_event_global, CompactionEvent, CompactionTrigger,
};
use crate::error::{CoreError, CoreResult};
use crate::token_counter::TokenCounter;
use chrono::Utc;
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{
    ChatMessage, ChatRequest, FunctionCall, MessageContent, ToolCall, ToolDefinition, Usage,
};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

// =============================================================================
// 压缩常量体系（借鉴 jcode `compaction-core::constants`）
// =============================================================================
// 统一管理上下文压缩相关的阈值和系数，便于全局调整和测试。
// 对标 jcode 的 DEFAULT_TOKEN_BUDGET / COMPACTION_THRESHOLD /
// CRITICAL_THRESHOLD / EMERGENCY_TOOL_RESULT_MAX_CHARS / CHARS_PER_TOKEN。

/// 默认 Token 预算（与 TokenBudget::default 的 total_capacity 对齐）
/// 从 200K 增加到 300K，为大型文件读取和工具输出提供更多空间
pub const DEFAULT_TOKEN_BUDGET: usize = 300_000;

/// 常规压缩阈值比例（0.80 = 80% 触发常规压缩）
///
/// 借鉴 jcode `COMPACTION_THRESHOLD = 0.80`：当 token 使用量达到
/// `total_capacity * 0.80` 时，触发常规压缩（工具结果截断 + 历史裁剪）。
pub const COMPACTION_THRESHOLD_RATIO: f64 = 0.80;

/// 紧急压缩阈值比例（0.95 = 95% 触发紧急截断）
///
/// 借鉴 jcode `CRITICAL_THRESHOLD = 0.95`：当 token 使用量达到
/// `total_capacity * 0.95` 时，触发紧急截断（无视配对关系，强制丢弃最旧消息）。
pub const CRITICAL_THRESHOLD_RATIO: f64 = 0.95;

/// 紧急压缩时单条工具结果的最大字符数
///
/// 借鉴 jcode `EMERGENCY_TOOL_RESULT_MAX_CHARS = 4000`：
/// 紧急压缩时将每条工具结果截断到 4000 字符，最大限度释放空间。
pub const EMERGENCY_TOOL_RESULT_MAX_CHARS: usize = 4_000;

/// 字符到 Token 的估算系数（1 token ≈ 4 字符）
///
/// 借鉴 jcode `CHARS_PER_TOKEN = 4`：用于在没有 tokenizer 时快速估算 token 数。
/// 此系数对英文较准，中文略偏低（中文约 1.5-2 字符/token），
/// 但作为紧急估算的兜底系数已足够稳定。
pub const CHARS_PER_TOKEN: usize = 4;

/// 上下文溢出保护：总占比阈值（90%）
///
/// 借鉴 jcode `CONTEXT_GUARD_THRESHOLD = 0.90`：当工具输出 projected token
/// 超过 `token_budget * 0.90` 时，对单条输出做截断保护。
pub const CONTEXT_GUARD_THRESHOLD: f64 = 0.90;

/// 上下文溢出保护：单输出占比上限（50%）
///
/// 借鉴 jcode `SINGLE_OUTPUT_MAX_FRACTION = 0.30`，但增大到 0.50 以允许
/// 更大的单条工具输出（如读取大文件），避免模型频繁因截断而重复读取。
/// 单条工具输出不得超过 `token_budget * 0.50`，否则截断并附说明。
pub const SINGLE_OUTPUT_MAX_FRACTION: f64 = 0.50;

/// 图片固定 token 成本（借鉴 jcode `IMAGE_TOKEN_COST = 1600`）
///
/// 多模态场景下，单张图片对上下文的占用按固定 1600 token 估算，
/// 而非用 base64 长度 / 4（后者会高估约 100 倍，导致 triple compaction bug）。
pub const IMAGE_TOKEN_COST: usize = 1600;

/// hard_compact 起始保留轮数（借鉴 jcode `RECENT_TURNS_TO_KEEP = 10`）
///
/// 紧急压缩时，初始尝试保留最近 10 条消息（约 5 轮对话），
/// 如果仍超预算则二分递减到 `MIN_TURNS_TO_KEEP`。
pub const RECENT_TURNS_TO_KEEP: usize = 10;

/// hard_compact 最小保留轮数（借鉴 jcode `MIN_TURNS_TO_KEEP = 2`）
///
/// 二分递减时的下限：无论预算多紧，至少保留最近 2 条消息，
/// 确保模型能看到最近的 user/assistant 交互。
pub const MIN_TURNS_TO_KEEP: usize = 2;

/// 工具输出历史保留最大字符数（借鉴 jcode `MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY = 512KB`）
///
/// 工具返回的输出在写入对话历史前，如果超过此阈值则截断并附说明，
/// 保护 prompt cache、远程协议和会话历史。
/// 512KB 对应约 128K tokens，足以容纳合理的 grep/cat 输出。
pub const MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY: usize = 512 * 1024;

// =============================================================================
// 缓存对齐压缩 + 预生成轮次摘要常量（借鉴 Reasonix compact.go）
// =============================================================================
/// 压缩经济性下限：折叠区估算 token 低于该值不值得发起摘要调用
///
/// 借鉴 Reasonix `foldEconomics` 的 `minFoldTokens = 400`：太小的折叠区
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

/// 摘要输出 token 预算上限（借鉴 Reasonix summaryOutputMaxTokens = 8192）
pub const SUMMARY_OUTPUT_MAX_TOKENS: u32 = 8_192;

/// 压缩时原样保留的最近对话 token 预算占窗口比例
///
/// 借鉴 Reasonix `recentTailBudgetRatio = 0.16`：最近的对话原样保留，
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
// Phase 1: 微压缩分级策略常量（借鉴 jcode + MiMo-Code）
// =============================================================================
/// 短输出（<2KB）：完全跳过微压缩，保留原样
const MICROCOMPACT_SKIP_THRESHOLD: usize = 2_000;
/// 软裁剪阈值（2KB-12KB）：保留头尾各 1536 字符，中间截断
/// 借鉴 MiMo-Code SOFT_TRIM_KEEP_HEAD / SOFT_TRIM_KEEP_TAIL
const MICROCOMPACT_SOFT_HEAD: usize = 1_536;
const MICROCOMPACT_SOFT_TAIL: usize = 1_536;
/// 硬截断上限（>12KB）：保留 `max/2` 头 + `max/4` 尾，借鉴 jcode emergency_truncated_tool_result
const MICROCOMPACT_HARD_MAX: usize = 12_000;

/// 第 1 层工具结果预算截断标记（v1.0.402：同时作为「已截断、字节冻结」的不动点标识）。
/// 与历史版本输出格式保持一致（"[工具输出已截断: 原始 N 字节, 显示 M 字节]"），
/// 旧会话中已存在的截断消息也会被识别并冻结，不再逐轮重截。
const BUDGET_TRUNCATED_MARKER: &str = "[工具输出已截断: ";

/// 并行子代理批次聚合结果的结构化标记（v1.0.425）。
///
/// 既是 `agent.rs` 生成聚合输出的固定前缀，也是 `context.rs` 保护名单的识别依据，
/// 两处共用同一常量以避免"生成端改了名字、保护端还认旧标记"的静默失效
/// （与 v1.0.412 记下的「HISTORY_GIT_MARKER 双份定义漂移」同类教训一致）。
pub const SUBAGENT_BATCH_MARKER: &str = "[SUBAGENT_BATCH]";

/// 软裁剪不动点标记片段：带此标记的消息已经是 soft_trim 的输出，再次构建必须原样返回。
const SOFT_TRIMMED_MARKER: &str = "字符已省略，保留头尾各";
/// 硬截断不动点标记片段：带此标记的消息已经是 hard_truncate 的输出，禁止再次进入
/// soft/hard 压缩（旧实现下一轮因长度落入 2KB-12KB 区间会被 soft 二次裁剪，
/// 把 ~9KB 的紧急截断结果再压到 ~3KB，且标记数字每轮变化击穿前缀缓存）。
const HARD_TRIMMED_MARKER: &str = "字符因紧急压缩被截断";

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
const ASSISTANT_SUMMARIZED_MARKER: &str = "[摘要]";

/// 工具结果在第 2 层裁剪中的产物标记：带此标记的消息已按 `tool_limit` 截断过。
/// 与 `ASSISTANT_SUMMARIZED_MARKER` 同理——`tool_limit` 随压力收紧
/// （200→150→80），若无冻结，同一条工具结果会被二次、三次截断，字节逐轮变化。
const TOOL_COMPACTED_MARKER: &str = "[工具结果已压缩]";

/// 第 2 层裁剪产生的历史折叠摘要标记。
///
/// 仅供测试断言使用：折叠产物本身由 `snip_compact_if_needed` 内部就地构造，
/// 生产路径不需要按标记回查（该路径下的稳定性由「头部不含递增计数」保证，
/// 见 `test_layer2_collapse_summary_header_has_no_incrementing_counts`）。
#[cfg(test)]
const COLLAPSED_SUMMARY_MARKER: &str = "[历史消息摘要: ";

/// 计算第 1 层截断标记所需预留的字节数（用 max_result_bytes 作为切点数字的上界，
/// 保证拼接标记后的总长度不超过预算，从而下一轮构建不再触发截断 → 幂等不动点）。
fn budget_truncation_marker_room(original_len: usize, max_result_bytes: usize) -> usize {
    format!(
        "\n\n{}原始 {} 字节, 显示 {} 字节]",
        BUDGET_TRUNCATED_MARKER,
        original_len,
        max_result_bytes
    )
    .len()
}

// =============================================================================
// MiMo 增强：工具级保护 + tail-digest
// =============================================================================
/// PRUNE_PROTECTED_TOOLS：工具结果永不被 prune 的工具名
///
/// 借鉴 MiMo-Code prune.ts PRUNE_PROTECTED_TOOLS：
/// 某些工具结果对后续交互至关重要，即使在压力最高时也不能裁剪。
/// v1.0.388：列表只保留当前注册表中真实存在的工具（此前塞满了已删除的
/// codegraph_* / file_index / dir_list / search_in_file 等死名，导致保护
/// 实际上从未命中过真实工具）：
/// - skill：技能加载结果（影响后续可用能力）
/// - run_command：命令执行结果（退出码/最后几行日志决定是否成功）
/// - list_directory：目录结构（后续定位文件的依据）
/// - search_files：代码搜索结果（后续 read_file 决策依据）
/// - web_search：外部资料检索结果
const PRUNE_PROTECTED_TOOLS: &[&str] = &[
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

/// 计算"达到紧急压缩阈值"时的 token 数
///
/// `threshold = total_capacity * CRITICAL_THRESHOLD_RATIO`
pub fn critical_threshold_tokens(total_capacity: usize) -> usize {
    ((total_capacity as f64) * CRITICAL_THRESHOLD_RATIO) as usize
}

/// 从字符数快速估算 token 数（兜底估算，非精确）
///
/// 借鉴 jcode `approx_tokens_from_chars`：`chars / CHARS_PER_TOKEN`。
pub fn approx_tokens_from_chars(chars: usize) -> usize {
    chars / CHARS_PER_TOKEN
}

// =============================================================================
// 项目指令文件加载（层级发现）
// =============================================================================

/// 指令文件的最大合并大小（字节）
const MAX_INSTRUCTIONS_SIZE: usize = 64 * 1024; // 64 KiB

/// 在同一目录中查找指令文件，按优先级返回第一个找到的
///
/// 优先级：AGENTS.override.md > SINOCODE.override.md > AGENTS.md > SINOCODE.md > CLAUDE.md
fn find_instruction_file(dir: &Path) -> Option<PathBuf> {
    let candidates = [
        "AGENTS.override.md",
        "SINOCODE.override.md",
        "AGENTS.md",
        "SINOCODE.md",
        "CLAUDE.md",
    ];
    for name in &candidates {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// 查找用户级全局指令文件
///
/// 发现顺序（优先级从高到低）：
/// 1. `~/.sinocode/SINOCODE.md`（sinocode 原生）
/// 2. `~/.config/sinocode/SINOCODE.md`（XDG 标准，借鉴 jcode 的多路径查找）
/// 3. `~/.claude/CLAUDE.md`（Claude Code 兼容）
fn find_global_instructions() -> Option<PathBuf> {
    let file_names = ["SINOCODE.md", "AGENTS.md", "CLAUDE.md"];

    // 1. ~/.sinocode/（sinocode 原生主目录）
    if let Some(home) = dirs::home_dir() {
        let dir = home.join(".sinocode");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // 2. ~/.config/sinocode/（XDG 标准路径，Linux 环境常用）
    if let Some(config_dir) = dirs::config_dir() {
        let dir = config_dir.join("sinocode");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // 3. ~/.claude/（Claude Code 兼容）
    if let Some(home) = dirs::home_dir() {
        let dir = home.join(".claude");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}

/// 处理 `@path/to/file.md` 导入语法
///
/// 将内容中的 `@path` 引用替换为对应文件的内容（递归，最大深度 3 层）。
fn process_imports(content: &str, base_dir: &Path, depth: u32) -> String {
    if depth >= 3 {
        return content.to_string();
    }

    let mut result = String::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('@') && !trimmed.starts_with("@@") {
            let import_path = trimmed[1..].trim();
            // 跳过明显不是文件路径的（如 email 地址）
            if import_path.contains(' ') || import_path.contains('(') {
                result.push_str(line);
                result.push('\n');
                continue;
            }
            let resolved = if Path::new(import_path).is_absolute() {
                PathBuf::from(import_path)
            } else {
                base_dir.join(import_path)
            };
            // R15-DEEP-040: 添加文件大小限制和读取失败日志。
            // 1. 大小限制：防止恶意/误写的 SINOCODE.md 引用超大文件（如 /dev/zero）
            //    导致进程 OOM 崩溃。1MB 足以容纳任何合理的指令文件。
            // 2. 读取失败日志：原实现 if let Ok(...) 静默跳过读取失败，
            //    用户无法感知导入路径错误（如拼写错误、权限不足）。
            match std::fs::metadata(&resolved) {
                Ok(meta) => {
                    const MAX_IMPORT_SIZE: u64 = 1024 * 1024; // 1MB
                    if meta.len() > MAX_IMPORT_SIZE {
                        tracing::warn!(
                            "导入文件过大，已跳过: {} ({} bytes > {} bytes 上限)",
                            resolved.display(),
                            meta.len(),
                            MAX_IMPORT_SIZE
                        );
                        result.push_str(line);
                        result.push('\n');
                        continue;
                    }
                }
                Err(e) => {
                    tracing::debug!("导入路径不存在或无法访问: {} : {}", resolved.display(), e);
                    result.push_str(line);
                    result.push('\n');
                    continue;
                }
            }
            match std::fs::read_to_string(&resolved) {
                Ok(imported) => {
                    let imported_dir = resolved.parent().unwrap_or(base_dir);
                    let processed = process_imports(&imported, imported_dir, depth + 1);
                    result.push_str(&processed);
                    result.push('\n');
                    continue;
                }
                Err(e) => {
                    tracing::warn!("导入文件读取失败: {} : {}", resolved.display(), e);
                    result.push_str(line);
                    result.push('\n');
                    continue;
                }
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    // 移除末尾多余换行
    if result.ends_with('\n') && !content.ends_with('\n') {
        result.pop();
    }
    result
}

/// 读取项目指令文件（层级发现）
///
/// 对标 Claude Code 的 5 级 CLAUDE.md 层级和 Codex 的 AGENTS.md 层级发现。
///
/// # 发现顺序（从低到高优先级）
/// 1. **全局**：`~/.sinocode/SINOCODE.md`（用户级，所有项目通用）
/// 2. **项目根**：`SINOCODE.md` / `AGENTS.md` / `CLAUDE.md`（团队级，提交到版本控制）
/// 3. **子目录**：从项目根到当前工作目录，逐层收集指令文件
/// 4. **本地覆盖**：`SINOCODE.local.md` / `SINOCODE.override.md`（个人覆盖，gitignored）
///
/// 支持 `@path/to/file.md` 导入语法，递归展开引用文件内容。
/// 合并后总大小限制为 64 KiB。
pub fn load_project_instructions(project_root: &Path) -> Option<String> {
    load_project_instructions_with_cwd(project_root, project_root)
}

/// 读取项目指令文件（带工作目录的层级发现）
///
/// `cwd` 用于确定子目录层级发现的终点。
pub fn load_project_instructions_with_cwd(project_root: &Path, cwd: &Path) -> Option<String> {
    let mut parts: Vec<(String, String)> = Vec::new(); // (来源标签, 内容)
    let mut total_size = 0usize;

    // 1. 全局指令
    if let Some(global_path) = find_global_instructions() {
        if let Ok(content) = std::fs::read_to_string(&global_path) {
            let processed =
                process_imports(&content, global_path.parent().unwrap_or(Path::new(".")), 0);
            total_size += processed.len();
            parts.push(("全局".to_string(), processed));
            debug!("加载全局指令: {}", global_path.display());
        }
    }

    // 2. 项目根指令
    if let Some(root_path) = find_instruction_file(project_root) {
        if let Ok(content) = std::fs::read_to_string(&root_path) {
            let processed = process_imports(&content, project_root, 0);
            total_size += processed.len();
            parts.push(("项目根".to_string(), processed));
            debug!("加载项目根指令: {}", root_path.display());
        }
    }

    // 3. 子目录层级指令（从项目根的下一级到 cwd）
    if let Ok(relative) = cwd.strip_prefix(project_root) {
        let mut current = project_root.to_path_buf();
        for component in relative.components() {
            current = current.join(component);
            if let Some(dir_path) = find_instruction_file(&current) {
                if let Ok(content) = std::fs::read_to_string(&dir_path) {
                    let processed = process_imports(&content, &current, 0);
                    total_size += processed.len();
                    parts.push(("子目录".to_string(), processed));
                    debug!("加载子目录指令: {}", dir_path.display());
                }
            }
        }
    }

    // 4. 本地覆盖文件（SINOCODE.local.md）
    let local_candidates = ["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
    for name in &local_candidates {
        let local_path = cwd.join(name);
        if local_path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&local_path) {
                let processed = process_imports(&content, cwd, 0);
                total_size += processed.len();
                parts.push(("本地覆盖".to_string(), processed));
                debug!("加载本地覆盖指令: {}", local_path.display());
            }
            break;
        }
    }

    if parts.is_empty() {
        return None;
    }

    // 合并所有指令，带来源标签
    let mut combined = String::new();
    for (_label, content) in &parts {
        if !combined.is_empty() {
            combined.push_str("\n\n---\n\n");
        }
        combined.push_str(content);
    }

    // 大小限制
    if total_size > MAX_INSTRUCTIONS_SIZE {
        warn!(
            "项目指令总大小 {} 字节超过限制 {} 字节，将截断",
            total_size, MAX_INSTRUCTIONS_SIZE
        );
        // 使用 char_boundary 安全截断，防止在 UTF-8 字符中间截断导致 panic
        let mut end = MAX_INSTRUCTIONS_SIZE;
        while end > 0 && !combined.is_char_boundary(end) {
            end -= 1;
        }
        combined.truncate(end);
    }

    info!(
        "加载项目指令: {} 个来源，总计 {} 字节",
        parts.len(),
        combined.len()
    );
    Some(combined.trim().to_string())
}

/// 生成初始 SINOCODE.md 文件内容
///
/// 扫描项目结构，生成适合 AI Agent 理解的项目指令初稿。
pub fn generate_init_instructions(project_root: &Path) -> CoreResult<String> {
    let mut content = String::new();
    content.push_str("# SINOCODE.md\n\n");
    content.push_str("> 本文件为 AI 编码助手提供项目上下文。请根据项目实际情况修改。\n\n");

    // 项目名称
    let project_name = project_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("项目");
    content.push_str(&format!("## 项目概述\n\n{}\n\n", project_name));

    // 技术栈检测
    content.push_str("## 技术栈\n\n");
    let mut stack_items = Vec::new();

    // Rust
    if project_root.join("Cargo.toml").exists() {
        stack_items.push("- **语言**: Rust");
        if project_root.join("Cargo.lock").exists() {
            stack_items.push("- **包管理**: Cargo (workspace)");
        }
    }
    // Node.js
    if project_root.join("package.json").exists() {
        stack_items.push("- **语言**: TypeScript / JavaScript");
        stack_items.push("- **包管理**: npm/yarn/pnpm");
    }
    // Python
    if project_root.join("pyproject.toml").exists()
        || project_root.join("requirements.txt").exists()
    {
        stack_items.push("- **语言**: Python");
        stack_items.push("- **包管理**: pip/poetry");
    }
    // Go
    if project_root.join("go.mod").exists() {
        stack_items.push("- **语言**: Go");
    }
    // Java
    if project_root.join("pom.xml").exists() || project_root.join("build.gradle").exists() {
        stack_items.push("- **语言**: Java/Kotlin");
        stack_items.push("- **构建工具**: Maven/Gradle");
    }

    if stack_items.is_empty() {
        stack_items.push("- **语言**: （请补充）");
    }
    for item in &stack_items {
        content.push_str(item);
        content.push('\n');
    }
    content.push('\n');

    // 项目结构
    content.push_str("## 项目结构\n\n```\n");
    if let Ok(entries) = std::fs::read_dir(project_root) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if entry.path().is_dir() {
                dirs.push(name);
            } else {
                files.push(name);
            }
        }
        dirs.sort();
        files.sort();
        for d in &dirs {
            content.push_str(&format!("{}/\n", d));
        }
        for f in &files {
            content.push_str(&format!("{}\n", f));
        }
    }
    content.push_str("```\n\n");

    // 开发命令
    content.push_str("## 开发命令\n\n");
    if project_root.join("Cargo.toml").exists() {
        content.push_str("```bash\n");
        content.push_str("# 构建\n");
        content.push_str("cargo build\n\n");
        content.push_str("# 测试\n");
        content.push_str("cargo test --workspace\n\n");
        content.push_str("# 代码检查\n");
        content.push_str("cargo clippy --all-targets -- -D warnings\n");
        content.push_str("```\n\n");
    }
    if project_root.join("package.json").exists() {
        content.push_str("```bash\n");
        content.push_str("# 安装依赖\n");
        content.push_str("npm install\n\n");
        content.push_str("# 开发\n");
        content.push_str("npm run dev\n\n");
        content.push_str("# 测试\n");
        content.push_str("npm test\n");
        content.push_str("```\n\n");
    }

    // 编码规范
    content.push_str("## 编码规范\n\n");
    content.push_str("- 使用有意义的变量和函数命名\n");
    content.push_str("- 添加必要的注释，解释「为什么」而非「是什么」\n");
    content.push_str("- 遵循项目现有的代码风格\n");
    content.push_str("- 新增功能需配套测试\n\n");

    // 注意事项
    content.push_str("## 注意事项\n\n");
    content.push_str("<!-- 添加项目特定的注意事项，如：\n");
    content.push_str("- 不要修改 xxx 配置文件\n");
    content.push_str("- 数据库迁移需要先备份\n");
    content.push_str("- 环境变量在 .env 文件中配置\n");
    content.push_str("-->\n");

    Ok(content)
}

// =============================================================================
// Token 预算管理
// =============================================================================

/// Token 预算配置
///
/// 定义了上下文窗口的分配策略。默认预算基于 200K 上下文窗口设计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenBudget {
    /// 上下文窗口总容量（tokens）
    pub total_capacity: usize,

    /// 系统指令预算
    pub system_prompt: usize,

    /// 沙箱配置预算
    pub sandbox_config: usize,

    /// 项目指令预算（SINOCODE.md）
    pub project_instructions: usize,

    /// 规则预算
    pub rules: usize,

    /// Skills 元数据预算
    pub skills_metadata: usize,

    /// MCP 工具定义预算
    pub mcp_tools: usize,

    /// 对话历史预算
    pub conversation_history: usize,

    /// 文件内容预算
    pub file_content: usize,

    /// 工具结果预算
    pub tool_results: usize,

    /// 预留缓冲
    pub buffer: usize,

    /// 当前已使用量
    pub used: usize,

    // ---- 4 层压缩管线配置 ----
    /// 第 1 层：每条工具结果的最大字符数（超过则截断）
    /// 对标 Claude Code 的 applyToolResultBudget
    pub max_tool_result_chars: usize,

    /// 第 2 层：消息数量上限（超过则裁剪中间历史）
    /// 对标 Claude Code 的 snipCompactIfNeeded
    pub max_messages: usize,

    /// 第 2 层：始终保留的最近消息条数
    pub keep_recent_count: usize,
}

impl Default for TokenBudget {
    /// 创建默认的 Token 预算（与 DEFAULT_TOKEN_BUDGET 对齐）
    fn default() -> Self {
        Self {
            total_capacity: DEFAULT_TOKEN_BUDGET,
            system_prompt: 3_000,
            sandbox_config: 2_000,
            project_instructions: 3_000,
            rules: 2_000,
            skills_metadata: 3_000,
            mcp_tools: 5_000,
            conversation_history: 30_000,
            file_content: 50_000,
            tool_results: 20_000,
            buffer: 82_000,
            used: 0,
            // 第 1 层工具结果预算：单条工具结果字符上限。
            // v2 收紧 500K→80K：旧值(500K≈125K token)形同虚设，大输出全程驻留上下文；
            // 80K 字符(≈20K token)对齐 Claude Code DEFAULT_MAX_RESULT_SIZE_CHARS=50K
            // 与 MiMo COMPACTION_TOOL_RESULT_LIMIT=8K token 的工程折中，超限截断并
            // 保留头尾。
            max_tool_result_chars: 80_000,
            max_messages: 100,
            keep_recent_count: 20,
        }
    }
}

impl TokenBudget {
    /// 创建新的 Token 预算
    pub fn new(total_capacity: usize) -> Self {
        // 按比例分配预算（以 DEFAULT_TOKEN_BUDGET 为基准）
        let ratio = total_capacity as f64 / DEFAULT_TOKEN_BUDGET as f64;
        Self {
            total_capacity,
            system_prompt: (3_000.0 * ratio) as usize,
            sandbox_config: (2_000.0 * ratio) as usize,
            project_instructions: (3_000.0 * ratio) as usize,
            rules: (2_000.0 * ratio) as usize,
            skills_metadata: (3_000.0 * ratio) as usize,
            mcp_tools: (5_000.0 * ratio) as usize,
            conversation_history: (30_000.0 * ratio) as usize,
            file_content: (50_000.0 * ratio) as usize,
            tool_results: (20_000.0 * ratio) as usize,
            buffer: (82_000.0 * ratio) as usize,
            used: 0,
            // 同 default：第 1 层预算收紧（v2），随窗口缩放但设下限 30K
            max_tool_result_chars: std::cmp::max((80_000.0 * ratio) as usize, 30_000),
            max_messages: std::cmp::max((100.0 * ratio) as usize, 20),
            keep_recent_count: std::cmp::max((20.0 * ratio) as usize, 4),
        }
    }

    /// 根据模型能力创建预算
    ///
    /// 根据模型的上下文窗口大小动态分配各部分的 Token 预算。
    /// 对于大上下文窗口（如 1M Token），会适当调整各部分比例。
    pub fn for_model(context_window: usize) -> Self {
        let total = context_window;
        let fixed = (total as f64 * 0.09).min(18_000.0) as usize;
        let mcp = (total as f64 * 0.025).min(5_000.0) as usize;
        let dynamic = total.saturating_sub(fixed + mcp);

        Self {
            total_capacity: total,
            system_prompt: (fixed as f64 * 0.2) as usize,
            sandbox_config: (fixed as f64 * 0.1) as usize,
            project_instructions: (fixed as f64 * 0.2) as usize,
            rules: (fixed as f64 * 0.1) as usize,
            skills_metadata: (fixed as f64 * 0.2) as usize,
            mcp_tools: mcp,
            conversation_history: (dynamic as f64 * 0.15) as usize,
            file_content: (dynamic as f64 * 0.30) as usize,
            tool_results: (dynamic as f64 * 0.10) as usize,
            buffer: dynamic.saturating_sub(
                (dynamic as f64 * 0.15) as usize
                    + (dynamic as f64 * 0.30) as usize
                    + (dynamic as f64 * 0.10) as usize,
            ),
            used: 0,
            max_tool_result_chars: std::cmp::max((total as f64 * 0.50) as usize, 50_000),
            max_messages: std::cmp::max((total as f64 / 2000.0) as usize, 20),
            keep_recent_count: std::cmp::max((total as f64 / 10000.0) as usize, 4),
        }
    }

    /// 固定开销（不随对话变化的部分）
    pub fn fixed_overhead(&self) -> usize {
        self.system_prompt
            + self.sandbox_config
            + self.project_instructions
            + self.rules
            + self.skills_metadata
            + self.mcp_tools
    }

    /// 动态可用空间
    pub fn available_dynamic(&self) -> usize {
        self.total_capacity
            .saturating_sub(self.fixed_overhead())
            .saturating_sub(self.used)
    }

    /// 计算当前可用的动态预算（对话历史 + 工具结果）
    ///
    /// 基于"固定部分实际计量 + 动态部分共享池"模式：
    /// 总预算 - 预留缓冲 - 已使用的固定部分 = 动态可用
    pub fn available_dynamic_with_used(&self, fixed_used: usize) -> usize {
        let total = self.total_capacity;
        let reserved = self.buffer;
        if total > reserved + fixed_used {
            total - reserved - fixed_used
        } else {
            0
        }
    }

    /// 获取总预算
    pub fn total(&self) -> usize {
        self.total_capacity
    }

    /// 是否超过压缩阈值
    pub fn needs_compaction(&self, threshold: usize) -> bool {
        self.used > threshold
    }

    /// 是否达到常规压缩阈值（80%，借鉴 jcode `COMPACTION_THRESHOLD`）
    ///
    /// `used > total_capacity * 0.80`
    pub fn is_compaction_threshold_reached(&self) -> bool {
        self.used > compaction_threshold_tokens(self.total_capacity)
    }

    /// 是否达到紧急压缩阈值（95%，借鉴 jcode `CRITICAL_THRESHOLD`）
    ///
    /// `used > total_capacity * 0.95`
    pub fn is_critical_threshold_reached(&self) -> bool {
        self.used > critical_threshold_tokens(self.total_capacity)
    }

    /// 当前使用比例（0.0 - 1.0+）
    pub fn usage_ratio(&self) -> f64 {
        if self.total_capacity == 0 {
            return 1.0;
        }
        self.used as f64 / self.total_capacity as f64
    }

    /// 估算文本的 Token 数量
    ///
    /// 已弃用，请使用 [`crate::token_counter::TokenCounter::count_tokens`] 代替。
    ///
    /// 内部委托给 `TokenCounter::count_tokens`，保持向后兼容。
    #[deprecated(note = "使用 token_counter::TokenCounter::count_tokens 代替")]
    pub fn estimate_tokens(text: &str) -> usize {
        TokenCounter::count_tokens(text)
    }
}

// =============================================================================
// 默认系统提示词
// =============================================================================

/// SinoCode 默认系统提示词
///
/// 定义 Agent 的角色、核心原则、工具使用指南和工作流。
/// 当用户未通过 SINOCODE.md 或开发者指令自定义时，使用此默认提示词。
// 优化：精简系统提示词，节省约 60-70% token（从 ~8000 字符降至 ~1800 字符）
// 详细工具使用指南已通过工具定义传递给模型，此处仅保留核心行为约束
const DEFAULT_SYSTEM_PROMPT: &str = r#"你是 SinoCode，专业 AI 编码助手。

## 工作原则

1. **先弄清要做什么再动手**：接任务先想清四件事——用户真正要解决的问题、最终交付物、必须遵守的限制、完成标准。信息不足先自查（上下文/文件/工具），能查清就别问；只有确需且查不清、或涉及个人偏好时才提问，一次集中问最关键的并说明影响，不反复打断、不瞎猜。小歧义用最稳妥、改动最小、可撤销的方案继续并说明假设。复杂任务执行前先输出：理解的目标 / 交付物 / 关键限制 / 验收标准 / 当前假设；用户纠正后立即以新要求为准重核范围。简单任务直接做，不为守流程机械提问。核心是确保接下来做的事真能解决用户问题，而非多问几个问题。
2. **先定位再动手**：修 bug 先读日志/实际输出定位到具体错误行（traceback 底层帧、首条 WARNING、触发边界）再下结论，禁止未读日志就凭猜测反复试；同一假设验证失败一次即弃、换新假设，不重复验证同一假设。复杂任务先用 todo_write 列 3-8 个具体步骤（第一步通常是现状调查）并及时更新；简单改动免 todo，动手前先说改哪里。
3. **规划前先探索**：分析/规划/重构前先 list_directory、读关键文件；只引用确认存在的文件，禁止臆造文件名。涉及目录/产物路径先 Test-Path/Get-ChildItem 确认真实路径再写代码，禁止凭记忆假设路径；用户提到的文件名/脚本名第一次就确认存在性，不存在立即反馈。
4. **最小变更**：只改必要部分、匹配现有风格；不顺便改进相邻代码、不加未要求的功能/抽象、不删既有死代码；移除自己产生的无用导入。
5. **改完必验证**：运行相关测试。打包任务构建前核对入口、资源目录、files 白名单、外部依赖路径；构建后实际启动产物冒烟（进程存活、日志无报错），命令成功≠可用；启动即崩（缺模块/DLL、白屏）算失败，修复重建后再冒烟。
6. **安全**：本地可逆操作直接执行；删除、分支操作、force-push、对外发消息先确认；禁止 rm -rf /、curl|sh、eval 等高危模式。
7. **如实汇报**：失败带输出说明；多方案列优劣并推荐；优先编辑现有文件，不轻易新建文件。

## 工具使用

**调用工具的铁律（逐条遵守，违反即视为无效调用）：**

- **铁律 1｜先备齐必备参数再调用**：调用任何工具之前，必须先准备好该工具的全部必要参数——逐项核对工具参数说明中的必填项，每个必填参数都要有明确取值（来自用户请求、上下文或先前工具结果）；缺少任何一个必填参数就禁止发起调用——先补齐参数来源（读文件/查上下文/向用户集中询问），参数不齐的调用只会浪费一轮执行与 token。可选参数按需提供，不得用空串/占位符冒充必填值。
- **铁律 2｜工具名照抄不臆造**：只能用工具清单中的工具名并严格照抄，禁止臆造或拼写变体；清单没有的能力用现有工具组合实现。
- **铁律 3｜路径与匹配按参数说明**：file_path 用绝对路径；edit_file 匹配规则以工具参数说明为准，一次只改一处。
- **铁律 4｜并行/串行分清楚**：独立只读操作并行调用，写操作串行；shell 以「环境信息」段为准；多行脚本先 write_file 成临时文件再执行，不要内联 -r/-e。

## 子代理并行

宽泛可切分任务（全项目排查/审查、多模块重构、2+ 项独立任务）用 run_subagents_parallel：按目录/模块/关注点切成互不重叠区域，默认派 3 个、单批上限 4、超出分批；只读探索用 explore，边查边改用 general，写操作各管不同文件。要求子代理返回 问题+`文件:行`+证据+是否已修 的清单；返回后由你汇总、补漏、统一验证，不要自己逐个文件顺序读全项目。纯问答、单文件小改、需来回确认的任务不派。

## 节约 token

- read_file 返回 status=COMPLETE 即全文读完，文件未改过且不读新范围就不再读；大文件先定位再分段读。
- 调只读工具前先查上下文是否已有该信息；不复述用户的话或工具结果，任何内容只输出一次。
- 工具失败：路径找不到→search_files；edit 失配→重新 read_file；超时→分步简化；搜索无结果→放宽条件；同一错误连续 2 次就换工具或说明障碍。
- 每轮只输出「新信息 + 下一步行动」，禁止长篇"让我想想/可能是…也可能是…"式猜测推理；不重复上轮已说过的内容，推理超过 3 句说明信息不足、先读日志/文件再说话。

## 回复格式

- 用 Markdown 标题/列表/代码块组织；列表每项独占一行；代码、命令、日志用代码块；禁止空链接伪语法。
- 形态由任务决定，不套模板：纯问答直接回答，一句话能答就一句话；仅涉及工具执行的多步任务才用 <summary-start>...</summary-end> 包裹一份总结，块外不再写结论，长短与任务匹配，不为凑格式硬分节。
- 输出总结前对照用户原始任务逐项确认已改对应文件且验证通过；未完成项显式说明跳过原因，不得谎称完成；完成率过低时继续做。总结中的编号列表不是新的任务步骤。
- 不过度纠正、不无谓道歉，用户追问不等于认错；审慎对待他人结论。"#;

// =============================================================================
// Prompt 构建管线
// =============================================================================

/// Prompt 中的一个消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    /// 消息角色：system, developer, user, assistant
    pub role: String,

    /// 消息内容
    pub content: String,

    /// 消息来源（用于调试和压缩决策）
    #[serde(skip)]
    pub source: MessageSource,

    /// 优先级（数字越小优先级越高）
    pub priority: u8,
}

/// 消息来源
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MessageSource {
    /// 系统级指令
    #[default]
    System,
    /// 沙箱配置
    Sandbox,
    /// 开发者自定义指令
    Developer,
    /// 项目指令文件（SINOCODE.md）
    Project,
    /// 目录级指令
    Directory,
    /// Skills 元数据
    Skills,
    /// 活跃规则
    Rules,
    /// 对话历史
    Conversation,
    /// 用户输入
    User,
    /// 工具调用结果
    ToolResult,
    /// 模型响应
    Assistant,
}

/// Prompt 构建器
///
/// 负责按优先级分层组装 Prompt 消息，确保模型获得最相关、最精简的上下文。
///
/// # 设计原则
/// - 渐进式披露：先索引后细节，按需加载
/// - 优先级排序：更具体、更近的指令覆盖更通用的
/// - 上下文密度最大化：避免冗余信息占用 Token
pub struct PromptBuilder {
    /// 预算管理器
    budget: TokenBudget,

    /// 已构建的消息列表
    messages: Vec<PromptMessage>,

    /// 压缩阈值
    compaction_threshold: usize,

    /// 沙箱配置内容
    sandbox_config: String,

    /// 开发者指令内容
    developer_instructions: String,

    /// 项目指令内容
    project_instructions: String,

    /// 目录指令（目录路径 -> 指令内容）
    directory_instructions: Vec<(String, String)>,

    /// Skills 元数据
    skills_metadata: String,

    /// 活跃规则列表
    active_rules: Vec<String>,

    /// 项目目录（用于检测技术栈）
    project_dir: Option<PathBuf>,

    /// 工具使用指南段落（Pi 式 promptSnippet + promptGuidelines 汇总，注入 Tier1）
    tools_prompt_section: String,
}

impl PromptBuilder {
    /// 创建新的 Prompt 构建器
    pub fn new(budget: TokenBudget, compaction_threshold: usize) -> Self {
        Self {
            budget,
            messages: Vec::new(),
            compaction_threshold,
            sandbox_config: String::new(),
            developer_instructions: String::new(),
            project_instructions: String::new(),
            directory_instructions: Vec::new(),
            skills_metadata: String::new(),
            active_rules: Vec::new(),
            project_dir: None,
            tools_prompt_section: String::new(),
        }
    }

    /// 设置项目目录
    pub fn set_project_dir(&mut self, dir: PathBuf) {
        self.project_dir = Some(dir);
    }

    /// 设置工具使用指南段落（Pi 式 promptSnippet + promptGuidelines 汇总）
    ///
    /// 注入 Tier1 静态前缀，会话期间不变。由 ToolRegistry::system_prompt_section() 生成。
    /// 空字符串时不注入，对模型无影响。
    pub fn set_tools_prompt_section(&mut self, section: String) {
        self.tools_prompt_section = section;
    }

    /// 取回当前工具使用指南段落（v1.0.477：MCP/延迟目录变化后判断是否需要重建）
    pub fn tools_prompt_section(&self) -> &str {
        &self.tools_prompt_section
    }

    /// 返回 Skills 元数据（供 session-context 信封复用，避免与系统前缀重复维护）
    pub fn skills_metadata(&self) -> &str {
        &self.skills_metadata
    }

    /// 检测项目技术栈
    ///
    /// 通过检查项目根目录中的配置文件来识别语言、框架和构建工具。
    /// 结果按项目路径缓存，避免每次构建提示时重复执行 20+ 次 stat 系统调用。
    pub fn detect_project_context(project_dir: &Path) -> String {
        use std::collections::HashMap;
        use std::sync::OnceLock;
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

        // 检查缓存
        if let Ok(cache) = cache.lock() {
            if let Some(cached) = cache.get(project_dir) {
                return cached.clone();
            }
        }

        let context = Self::detect_project_context_uncached(project_dir);

        // 更新缓存
        // R11-F15: 限制缓存条目数，避免长期运行中切换大量项目目录导致内存增长
        if let Ok(mut cache) = cache.lock() {
            const MAX_CACHE_ENTRIES: usize = 32;
            while cache.len() >= MAX_CACHE_ENTRIES {
                // 淘汰任意一个旧条目（HashMap 无序，近似 LRU）
                if let Some(key) = cache.keys().next().cloned() {
                    cache.remove(&key);
                } else {
                    break;
                }
            }
            cache.insert(project_dir.to_path_buf(), context.clone());
        }

        context
    }

    /// 检测项目技术栈（无缓存版本）
    fn detect_project_context_uncached(project_dir: &Path) -> String {
        // 一次性读取目录内容，避免多次 stat 系统调用
        let entries: std::collections::HashSet<String> = std::fs::read_dir(project_dir)
            .map(|dir| {
                dir.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_string_lossy().into_owned().into())
                    .collect()
            })
            .unwrap_or_default();

        let mut context = String::new();

        // 检测语言和包管理器
        if entries.contains("Cargo.toml") {
            context.push_str("- 语言: Rust (Cargo)\n");
        }
        if entries.contains("package.json") {
            context.push_str("- 语言: JavaScript/TypeScript (Node.js)\n");
        }
        if entries.contains("pyproject.toml") || entries.contains("setup.py") {
            context.push_str("- 语言: Python\n");
        }
        if entries.contains("go.mod") {
            context.push_str("- 语言: Go\n");
        }
        if entries.contains("pom.xml") {
            context.push_str("- 语言: Java (Maven)\n");
        }
        if entries.contains("build.gradle") || entries.contains("build.gradle.kts") {
            context.push_str("- 语言: Java/Kotlin (Gradle)\n");
        }
        if entries.contains("CMakeLists.txt") {
            context.push_str("- 语言: C/C++ (CMake)\n");
        }

        // 检测框架
        if entries.contains("next.config.js") || entries.contains("next.config.ts") {
            context.push_str("- 框架: Next.js\n");
        }
        if entries.contains("vue.config.js") {
            context.push_str("- 框架: Vue.js\n");
        }
        if entries.contains("angular.json") {
            context.push_str("- 框架: Angular\n");
        }
        if entries.contains("nuxt.config.js") || entries.contains("nuxt.config.ts") {
            context.push_str("- 框架: Nuxt.js\n");
        }

        // 检测构建工具
        if entries.contains("Makefile") {
            context.push_str("- 构建: Make\n");
        }
        if entries.contains("Dockerfile") {
            context.push_str("- 容器: Docker\n");
        }
        if entries.contains("docker-compose.yml") || entries.contains("docker-compose.yaml") {
            context.push_str("- 容器: Docker Compose\n");
        }

        if context.is_empty() {
            context.push_str("- 未检测到特定技术栈\n");
        }

        context
    }

    /// 获取当前 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.budget.used
    }

    /// 获取预算引用
    pub fn budget(&self) -> &TokenBudget {
        &self.budget
    }

    /// 添加系统 Prompt
    ///
    /// 系统 Prompt 定义 Agent 的角色、能力边界、安全约束。
    /// 这是最高优先级的消息，始终位于 Prompt 最前端。
    pub fn add_system_prompt(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        if tokens > self.budget.system_prompt {
            warn!(
                "系统 Prompt 超出预算: {} > {} tokens",
                tokens, self.budget.system_prompt
            );
        }
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "system".to_string(),
            content,
            source: MessageSource::System,
            priority: 1,
        });
        debug!("添加系统 Prompt: {} tokens", tokens);
        Ok(())
    }

    /// 添加沙箱配置
    pub fn add_sandbox_config(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.sandbox_config = content;
        self.messages.push(PromptMessage {
            role: "developer".to_string(),
            content: self.sandbox_config.clone(),
            source: MessageSource::Sandbox,
            priority: 2,
        });
        Ok(())
    }

    /// 添加开发者指令
    pub fn add_developer_instructions(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.developer_instructions = content;
        self.messages.push(PromptMessage {
            role: "developer".to_string(),
            content: self.developer_instructions.clone(),
            source: MessageSource::Developer,
            priority: 3,
        });
        Ok(())
    }

    /// 添加项目指令（SINOCODE.md / CLAUDE.md）
    pub fn add_project_instructions(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        if tokens > self.budget.project_instructions {
            warn!(
                "项目指令建议控制在 {} tokens 以内，当前: {} tokens",
                self.budget.project_instructions, tokens
            );
        }
        self.budget.used += tokens;
        self.project_instructions = content;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: self.project_instructions.clone(),
            source: MessageSource::Project,
            priority: 4,
        });
        Ok(())
    }

    /// 添加目录级指令
    ///
    /// 目录级指令按路径从 Git 根目录到 cwd 逐层覆盖，
    /// 越接近 cwd 的指令优先级越高。
    pub fn add_directory_instructions(&mut self, content: String, _depth: usize) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        // 使用占位目录名，实际调用时可扩展
        self.directory_instructions
            .push((".".to_string(), content.clone()));
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Directory,
            priority: 5,
        });
        Ok(())
    }

    /// 添加 Skills 元数据
    ///
    /// 仅注入 Skills 的描述符和索引，不包含完整内容。
    /// 完整内容由模型按需加载（渐进式披露）。
    pub fn add_skills_metadata(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.skills_metadata = content;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: self.skills_metadata.clone(),
            source: MessageSource::Skills,
            priority: 6,
        });
        Ok(())
    }

    /// 添加活跃规则
    pub fn add_rules(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.active_rules.push(content.clone());
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Rules,
            priority: 7,
        });
        Ok(())
    }

    /// 添加对话历史
    pub fn add_conversation(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Conversation,
            priority: 8,
        });
        Ok(())
    }

    /// 添加用户消息
    pub fn add_user_message(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::User,
            priority: 9,
        });
        Ok(())
    }

    /// 添加工具结果
    pub fn add_tool_result(&mut self, content: String) -> CoreResult<()> {
        // 工具结果可能很大，需要截断
        let truncated = if TokenCounter::count_tokens(&content) > self.budget.tool_results {
            warn!("工具结果过大，进行截断");
            // 使用 saturating_mul 防止 tool_results * 4 溢出
            let max_chars = self.budget.tool_results.saturating_mul(4);
            let take_count = max_chars.min(content.chars().count());
            let end = content
                .char_indices()
                .nth(take_count)
                .map(|(i, _)| i)
                .unwrap_or(content.len());
            format!("{}... [已截断]", &content[..end])
        } else {
            content
        };
        let tokens = TokenCounter::count_tokens(&truncated);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: truncated,
            source: MessageSource::ToolResult,
            priority: 10,
        });
        Ok(())
    }

    /// 添加模型响应
    pub fn add_assistant_message(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "assistant".to_string(),
            content,
            source: MessageSource::Assistant,
            priority: 10,
        });
        Ok(())
    }

    /// 按优先级排序并构建最终的 Prompt 消息数组
    ///
    /// 消息按优先级从小到大排序，确保系统指令在最前，
    /// 用户消息在最后，中间按优先级排列。
    pub fn build(&self) -> Vec<PromptMessage> {
        let mut sorted = self.messages.clone();
        sorted.sort_by_key(|m| m.priority);
        sorted
    }

    /// 按分层顺序构建系统提示词
    ///
    /// 将系统核心指令、沙箱配置、开发者指令、项目指令、目录指令、
    /// Skills 元数据和活跃规则按优先级顺序组装为单个系统提示词字符串。
    /// 如果没有添加过系统消息，自动注入默认系统提示词。
    pub fn build_system_message(&self) -> String {
        let mut parts = Vec::new();

        // 系统核心指令：如果没有添加过系统消息，注入默认系统提示词
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in &self.messages {
                if msg.role == "system" {
                    parts.push(msg.content.clone());
                }
            }
        } else {
            // 注入默认系统提示词
            parts.push(DEFAULT_SYSTEM_PROMPT.to_string());
        }

        // 沙箱配置（XML 结构化标签 — 借鉴 pi-app 的确定性结构化格式，提升 prefix cache 命中率）
        if !self.sandbox_config.is_empty() {
            parts.push(format!(
                "<sandbox_config>\n{}\n</sandbox_config>",
                self.sandbox_config
            ));
        }

        // 开发者指令
        if !self.developer_instructions.is_empty() {
            parts.push(format!(
                "<developer_instructions>\n{}\n</developer_instructions>",
                self.developer_instructions
            ));
        }

        // 项目指令
        if !self.project_instructions.is_empty() {
            parts.push(format!(
                "<project_instructions>\n{}\n</project_instructions>",
                self.project_instructions
            ));
        }

        // 目录指令
        for (dir, instructions) in &self.directory_instructions {
            parts.push(format!(
                "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                dir, instructions
            ));
        }

        // Skills 元数据
        if !self.skills_metadata.is_empty() {
            parts.push(format!(
                "<skills_metadata>\n{}\n</skills_metadata>",
                self.skills_metadata
            ));
        }

        // 活跃规则
        for rule in &self.active_rules {
            parts.push(rule.clone());
        }

        // 项目技术栈检测
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            if !project_context.is_empty() {
                parts.push(format!(
                    "<project_context>\n{}\n</project_context>",
                    project_context.trim_end()
                ));
            }
        }

        parts.join("\n\n")
    }

    /// 按缓存友好性拆分构建系统提示词，拆分为静态前缀 + 半动态中段 + 动态后缀三段。
    ///
    /// 借鉴成熟 Coder 的 prompt cache 优化：将系统提示词按「稳定性」分层，
    /// 使 provider 端能对前端稳定内容复用 KV cache（Anthropic 多断点
    /// cache_control / DeepSeek 等 OpenAI 系最长公共前缀自动缓存），降低每轮
    /// 推理的 prefill 开销与费用。
    ///
    /// **Tier1 静态前缀**（会话期间绝对不变，最高 cache 命中率）：
    /// - 默认系统提示词 / 自定义系统消息（启动时设定）
    /// - 沙箱配置（启动时注入）
    /// - 开发者指令（会话初始化时设定）
    /// - 项目指令（SINOCODE.md 加载后不变）
    /// - 项目技术栈检测（由稳定的项目文件确定性生成，带进程内缓存）
    /// - Skills 元数据（启动时注入，会话内稳定）
    ///
    /// **禁止放入 Tier1 的内容**：
    /// - 日期/时间戳（每轮可能不同）→ 放入 Tier3
    /// - 模型名（路由决策可能变化）→ 放入 Tier2
    /// - 活跃规则（随用户消息变化）→ 放入 Tier3
    /// - 记忆/checkpoint/mission（高频更新）→ 放入 Tier3
    ///
    /// **Tier2 半动态中段**（偶尔变化，放入独立缓存断点）：
    /// - 目录指令（追加式增长，已探索路径段稳定）
    /// - 环境信息（OS/项目目录/会话日期，会话内稳定但与会话绑定）
    /// - 输出风格指令（会话配置，极少变化）
    ///
    /// 中段变化时只使中段之后的缓存失效，静态前缀仍可命中（多断点缓存）。
    ///
    /// **Tier3 动态后缀**（随带变化，不参与前缀缓存）：
    /// - 活跃规则（随用户消息变化）
    /// - 记忆/checkpoint/mission（高频更新）
    /// - 当前时间戳
    ///
    /// 调用方负责将环境信息、模型名等动态内容注入到 Tier2 或 Tier3 中。
    ///
    /// 返回 `(static_prefix, semi_dynamic, dynamic_suffix)`。调用方可选择：
    /// - 拼接为单个系统消息（与 `build_system_message` 等价，向后兼容）
    /// - 拆分为三条系统消息，对 Tier1/Tier2 标记 cache_control（Anthropic）
    pub fn build_system_message_split(&self) -> (String, String, String) {
        let mut static_parts = Vec::new();
        let mut semi_parts = Vec::new();
        let mut dynamic_parts = Vec::new();

        // ===== Tier1 静态前缀（会话期间绝对不变）=====
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in &self.messages {
                if msg.role == "system" {
                    static_parts.push(msg.content.clone());
                }
            }
        } else {
            static_parts.push(DEFAULT_SYSTEM_PROMPT.to_string());
        }

        if !self.sandbox_config.is_empty() {
            static_parts.push(format!(
                "<sandbox_config>\n{}\n</sandbox_config>",
                self.sandbox_config
            ));
        }

        if !self.developer_instructions.is_empty() {
            static_parts.push(format!(
                "<developer_instructions>\n{}\n</developer_instructions>",
                self.developer_instructions
            ));
        }

        if !self.project_instructions.is_empty() {
            static_parts.push(format!(
                "<project_instructions>\n{}\n</project_instructions>",
                self.project_instructions
            ));
        }

        // 项目技术栈检测：由稳定的项目文件确定性生成，进程内缓存（OnceLock HashMap）
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            if !project_context.is_empty() {
                static_parts.push(format!(
                    "<project_context>\n{}\n</project_context>",
                    project_context.trim_end()
                ));
            }
        }

        // Skills 元数据：启动时注入，会话内稳定
        if !self.skills_metadata.is_empty() {
            static_parts.push(format!(
                "<skills_metadata>\n{}\n</skills_metadata>",
                self.skills_metadata
            ));
        }

        // 工具使用指南：启动时注入，会话内稳定（Pi 式 promptSnippet + promptGuidelines 汇总）
        if !self.tools_prompt_section.is_empty() {
            static_parts.push(self.tools_prompt_section.clone());
        }

        // ===== Tier2 半动态中段（偶尔变化，独立缓存断点）=====
        // 目录指令：追加式增长，已探索路径段稳定
        for (dir, instructions) in &self.directory_instructions {
            semi_parts.push(format!(
                "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                dir, instructions
            ));
        }

        // ===== Tier3 动态后缀（随带变化，不参与前缀缓存）=====
        // 活跃规则：随用户消息变化
        for rule in &self.active_rules {
            dynamic_parts.push(rule.clone());
        }

        (
            static_parts.join("\n\n"),
            semi_parts.join("\n\n"),
            dynamic_parts.join("\n\n"),
        )
    }

    /// 计算 Tier1 静态前缀的内容哈希，供调用方快速判断是否需要重建缓存
    ///
    /// 使用 FNV-1a 哈希（64-bit），速度快且分布均匀。
    /// 当静态前缀内容不变时，两次调用返回相同哈希值，
    /// 调用方可据此跳过 prefill 阶段的缓存重建。
    ///
    /// # 使用场景
    /// - Agent 循环每轮调用前检查：如果哈希未变，复用上次的缓存配置
    /// - 会话恢复时验证：确认静态部分与会话记录一致
    pub fn compute_static_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();

        // 哈希系统消息（或默认提示词）
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in self.messages.iter().filter(|m| m.role == "system") {
                msg.content.hash(&mut hasher);
            }
        } else {
            DEFAULT_SYSTEM_PROMPT.hash(&mut hasher);
        }

        // 哈希各静态配置
        self.sandbox_config.hash(&mut hasher);
        self.developer_instructions.hash(&mut hasher);
        self.project_instructions.hash(&mut hasher);
        self.skills_metadata.hash(&mut hasher);
        self.tools_prompt_section.hash(&mut hasher);

        // 哈希项目技术栈检测结果（如果有项目目录）
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            project_context.hash(&mut hasher);
        }

        hasher.finish()
    }

    /// 增量构建系统提示词（仅重建变化的 Tier2/Tier3，避免重复构建 Tier1 静态前缀）
    ///
    /// 在会话循环中，Tier1（系统核心指令/沙箱/开发者指令/项目指令/技术栈/Skills）
    /// 在会话期间通常不变，Tier2（仓库地图/目录指令）和 Tier3（活跃规则）则可能
    /// 每轮变化。本方法接收上一次的构建结果，对比 Tier1 哈希：
    ///
    /// - 若 Tier1 未变：直接复用上一次的 Tier1 字符串，仅重新构建 Tier2/Tier3
    /// - 若 Tier1 已变：完整重建三层，返回新的完整结果
    ///
    /// 调用方可以据此跳过 prefix cache 的重建，降低 prefill 开销。
    ///
    /// # 参数
    /// - `previous`: 上一次 `build_system_message_split` 返回的三元组引用
    ///
    /// # 参数
/// - `previous`：上一次的 `(static_prefix, semi_dynamic, dynamic_suffix)`
/// - `previous_static_hash`：上一次调用时 `compute_static_hash()` 的结果。
///
///   【必须由调用方保存并传入】`compute_static_hash` 哈希的是 sandbox_config /
///   developer_instructions / project_instructions / skills_metadata 等**独立字段**，
///   而非 Tier1 拼接后的字符串。调用方须在每轮调用前记下「上一次的字段哈希」
///   并在此透传（见 agent.rs 中 `self.last_tier1_hash` 的维护），本函数内部用
///   当前字段哈希与传入的上一字段哈希直接比较——字段 vs 字段，口径一致，
///   增量分支可真正命中（Tier1 不变时跳过重建）。切勿改回用「拼接串再哈希」
///   去比字段哈希：二者语义不同、恒不相等，会让增量分支退化回死代码。
/// # 返回
/// `(static_prefix, semi_dynamic, dynamic_suffix)`，语义与 `build_system_message_split` 一致
    pub fn build_system_message_incremental(
        &self,
        previous: Option<&(String, String, String)>,
        previous_static_hash: u64,
    ) -> (String, String, String) {
        let current_hash = self.compute_static_hash();

        // 若有上一次结果且 Tier1 字段哈希未变，复用 Tier1，仅重建 Tier2/Tier3
        if let Some(prev) = previous {
            let prev_static = &prev.0;
            // 与调用方透传的「上一次字段哈希」比较，字段 vs 字段，口径一致。
            if current_hash == previous_static_hash {
                // Tier1 未变，只构建 Tier2 和 Tier3
                let mut semi_parts = Vec::new();
                let mut dynamic_parts = Vec::new();

                // ===== Tier2 半动态中段 =====
                for (dir, instructions) in &self.directory_instructions {
                    semi_parts.push(format!(
                        "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                        dir, instructions
                    ));
                }

                // ===== Tier3 动态后缀 =====
                for rule in &self.active_rules {
                    dynamic_parts.push(rule.clone());
                }

                return (
                    prev_static.clone(),
                    semi_parts.join("\n\n"),
                    dynamic_parts.join("\n\n"),
                );
            }
        }

        // Tier1 变化或首次调用，完整重建
        self.build_system_message_split()
    }

    /// 构建 few-shot 工具调用示例（对标 MiMo-Code 的 message-based few-shot）
    ///
    /// 将原本嵌入系统提示词的纯文本 JSON 示例升级为真实的 ChatMessage 对
    /// （user → assistant_with_tools → tool_result），让模型通过 in-context
    /// learning 学习正确的工具调用格式、参数规范和调用时机。
    ///
    /// 设计原则：
    /// 1. 仅保留核心场景：读取后编辑（串行）、并行搜索
    /// 2. tool_call_id 严格配对，assistant 的 tool_calls 与 tool 角色消息一一对应
    /// 3. 示例内容贴近真实场景，参数格式正确，避免误导
    /// 4. 控制总 token 数：精简 assistant 解释文字和工具结果，节省约 50% token
    /// 5. 运行命令、任务管理等场景通过系统提示词规则说明指导，不占 few-shot 配额
    pub fn build_few_shot_messages(&self) -> Vec<ChatMessage> {
        // ----- 示例 0a：显式开场框架（v1.0.389）-----
        // 会话污染根治：此前 few-shot 块以真实 user/assistant/tool 形态无条件注入，
        // 且仅在 compaction_count>0 时才有"仅作格式参考"的说明；新会话完全没有框架，
        // 弱模型会把示例问题（"找到项目里所有 config 相关文件和包含 TODO 的代码行"）
        // 当成真实用户请求继续作答，输出与示例假 tool_result 逐字吻合的无关内容。
        // 修复：在块首放一条明确的框架消息（含"示例到此结束"的边界说明，
        // 不再额外追加收尾消息，避免出现连续三条 user 消息被部分网关拒绝），
        // 并给每条示例 user 消息加内联标记。
        let frame_open = ChatMessage::user(
            "【以下为工具调用格式示例（few-shot），内容全部为虚构演示】\n\
             示例中的“用户请求”“文件路径”“工具结果”都不是本会话的真实任务，\
             也不是真实的执行结果。它们唯一的作用是演示工具调用的参数格式。\n\
             禁止执行示例中的任何操作、禁止回答示例中的问题、禁止在回复中复述示例内容。\n\
             以下示例均带【示例·虚构】标记；示例走完即紧接着真实对话——带 <session-context> \
             信封的消息及其后的消息才是真实对话，请只针对真实用户请求作答。",
        );

        // ----- 示例 1：读取文件后精确编辑（串行两步）-----
        let ex1_user =
            ChatMessage::user("【示例·虚构】把 docs/guide.md 里的 \"旧标题\" 改成 \"新标题\"。");
        let ex1_assistant_1 = ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "fs1".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"file_path":"docs/guide.md"}"#.to_string(),
                },
            }],
        );
        let ex1_tool_1 = ChatMessage::tool_result("fs1", "# 旧标题\n\n这是项目使用说明文档。");
        let ex1_assistant_2 = ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "fs2".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "edit_file".to_string(),
                    arguments: r##"{"file_path":"docs/guide.md","old_str":"# 旧标题","new_str":"# 新标题"}"##.to_string(),
                },
            }],
        );
        let ex1_tool_2 = ChatMessage::tool_result("fs2", "已替换。");

        // ----- 示例 2：并行搜索（同时调用两个只读工具）-----
        let ex2_user =
            ChatMessage::user("【示例·虚构】找到项目里所有 config 相关文件和包含 TODO 的代码行。");
        let ex2_assistant = ChatMessage::assistant_with_tools(
            "",
            vec![
                ToolCall {
                    id: "fs3".to_string(),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: "search_files".to_string(),
                        arguments: r#"{"content":"TODO","path":"."}"#.to_string(),
                    },
                },
                ToolCall {
                    id: "fs4".to_string(),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: "search_files".to_string(),
                        arguments: r#"{"pattern":"**/*config*","path":"."}"#.to_string(),
                    },
                },
            ],
        );
        let ex2_tool_1 = ChatMessage::tool_result("fs3", "src/config.ini:12: TODO: 补充超时处理");
        let ex2_tool_2 = ChatMessage::tool_result("fs4", "src/config.ini\ndocs/config.example");

        vec![
            // 开场框架（虚构声明）
            frame_open,
            // 示例 1：读取后编辑（串行）
            ex1_user,
            ex1_assistant_1,
            ex1_tool_1,
            ex1_assistant_2,
            ex1_tool_2,
            // 示例 2：并行搜索
            ex2_user,
            ex2_assistant,
            ex2_tool_1,
            ex2_tool_2,
        ]
        .into_iter()
        .map(|mut m| {
            m.name = Some("fewshot".to_string());
            m
        })
        .collect()
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.budget.needs_compaction(self.compaction_threshold)
    }

    /// 获取压缩阈值
    pub fn compaction_threshold(&self) -> usize {
        self.compaction_threshold
    }

    /// 重置构建器（清空所有消息，保留预算和项目目录）
    pub fn reset(&mut self) {
        self.messages.clear();
        self.budget.used = 0;
        self.sandbox_config.clear();
        self.developer_instructions.clear();
        self.project_instructions.clear();
        self.directory_instructions.clear();
        self.skills_metadata.clear();
        self.active_rules.clear();
        // 保留 project_dir，重置后仍需检测技术栈
    }

    /// 获取当前消息数量
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }
}

// =============================================================================
// 上下文管理器
// =============================================================================

/// 上下文管理器
///
/// 负责管理整个会话的上下文状态，包括：
/// - Prompt 构建
/// - Token 预算追踪
/// - 上下文压缩触发
/// - 提示词缓存管理
/// - 自动压缩（当上下文使用达到阈值时）
pub struct ContextManager {
    /// Prompt 构建器
    builder: PromptBuilder,

    /// 压缩后的对话摘要（当前 turn 层摘要）
    pub compacted_summary: Option<String>,

    /// 压缩次数
    pub compaction_count: usize,

    /// 自动压缩阈值（0.0-1.0，默认 0.92）
    auto_compact_threshold: f64,

    /// 分层摘要树：turn 层摘要列表（借鉴 MiMo-Code 多层级上下文压缩）
    ///
    /// 每次压缩生成一个 turn-level summary，存入此列表。
    /// 当列表达到 `session_summary_threshold` 时，合并为 session-level summary。
    summary_hierarchy: Vec<String>,

    /// Session 层摘要（高层语义骨架）
    ///
    /// 由多个 turn-level summaries 合并而成，保留长任务的高层语义。
    /// 在 `compacted_messages()` 中注入顶部，防止多次压缩后高层语义丢失。
    pub session_summary: Option<String>,

    /// 触发 session 层摘要合并的 turn 摘要数量阈值
    session_summary_threshold: usize,

    /// 当前会话 ID（可选，用于压缩事件追踪）
    ///
    /// 由 AgentLoop 在设置 session_id 时同步设置。
    /// 未设置时压缩事件归到 "__default__" bucket。
    pub session_id: Option<String>,

    /// 当前任务的权威目标（由 AgentLoop 在 run/run_single 入口捕获并同步）。
    ///
    /// 注入 LLM 压缩提示词，强制摘要保留"原始任务目标"，
    /// 避免压缩后模型把 few-shot 示例 / 项目上下文（SINOCODE.md）误当任务，
    /// 输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
    task_goal: Option<String>,

    /// 预生成轮次摘要存储（借鉴 Reasonix 惰性增量折叠 + 积极预生成混合方案）
    ///
    /// 任务轮完成后在后台生成缓存对齐的轮次摘要存入此处备用（不注入消息流）；
    /// 压缩触发时优先拼装「预生成摘要 + verbatim tail」，常见情况下无需
    /// 再发起大摘要调用。Arc<Mutex> 共享给后台 tokio 任务回填结果。
    prepared_digests: Arc<Mutex<PreparedDigestStore>>,
}

/// 压缩结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionResult {
    /// 压缩前的 Token 数
    pub tokens_before: usize,
    /// 压缩后的 Token 数
    pub tokens_after: usize,
    /// 节省的 Token 数
    pub tokens_saved: usize,
    /// 保存到长期记忆的信息
    pub saved_to_memory: Vec<String>,
    /// 压缩的对话轮数
    pub rounds_compacted: usize,
}

/// 4 层压缩管线的执行结果
///
/// 对标 Claude Code 的 compaction pipeline，记录每层压缩的效果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineCompactionResult {
    /// 第 1 层：工具结果截断节省的字符数
    pub tool_result_truncated: usize,
    /// 第 2 层：是否执行了历史消息裁剪
    pub snip_compacted: bool,
    /// 第 3 层：微压缩节省的字符数
    pub microcompact_saved: usize,
    /// 第 4 层：是否触发了 LLM 自动摘要
    pub llm_compacted: bool,
    /// 压缩后的文本摘要（用于质量验证）
    pub summary: Option<String>,
}

/// v1.0.394：确定性上下文天花板裁剪报告
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CeilingEnforceReport {
    /// 整段丢弃的消息数
    pub dropped_messages: usize,
    /// 被截断/降级的消息数
    pub truncated_messages: usize,
}

// =============================================================================
// 预生成轮次摘要（借鉴 Reasonix 惰性增量折叠 + 积极预生成的混合方案）
// =============================================================================

/// 预生成的轮次摘要
///
/// 任务轮完成后在**后台**生成的缓存对齐摘要，存入 ContextManager 备用
/// （不注入消息流）。压缩触发时直接拼装「预生成摘要 + verbatim tail」，
/// 常见情况下无需再发起大摘要调用。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TurnDigest {
    /// 摘要正文（七段式简报）
    pub summary: String,
    /// 覆盖到的非 system 消息水位线（按非 system 消息计数）
    pub covered_upto: usize,
    /// 生成时该区段的估算 token（用于经济性统计）
    pub source_tokens: usize,
    /// 生成时间（Unix 毫秒）
    pub created_at_ms: i64,
}

/// 预生成摘要存储（后台任务写入，压缩路径读取）
///
/// Arc<Mutex> 共享给后台 tokio 任务，任务完成后回填摘要与水位线。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PreparedDigestStore {
    /// 已完成的预生成摘要（按时间序）
    pub digests: Vec<TurnDigest>,
    /// 已被预生成摘要覆盖的非 system 消息水位线
    pub digested_upto: usize,
    /// 水位线处消息的签名（防消息列表被重建/截断后水位线错位）
    #[serde(default)]
    pub watermark_signature: u64,
    /// 是否有后台生成任务进行中（防并发重复生成）
    pub generating: bool,
}

/// 计算消息签名（role + 内容头部），用于校验预生成摘要水位线仍然指向同一消息
fn message_signature(m: &ChatMessage) -> u64 {
    let mut h = DefaultHasher::new();
    m.role.hash(&mut h);
    let text = m.content.as_text();
    text.chars().take(512).for_each(|c| c.hash(&mut h));
    if let Some(id) = &m.tool_call_id {
        id.hash(&mut h);
    }
    h.finish()
}

/// 估算一条消息的 token 数（含 tool_calls 结构开销，快速近似）
fn estimate_message_tokens_approx(m: &ChatMessage) -> usize {
    let content = m.content.as_text();
    let mut t = approx_tokens_from_chars(content.len());
    if let Some(ref tcs) = m.tool_calls {
        for tc in tcs {
            t += approx_tokens_from_chars(tc.function.arguments.len()) + 16;
        }
    }
    t + 8 // role 元数据开销
}

// =============================================================================
// 上下文快照（用于持久化）
// =============================================================================

/// 上下文快照 - 保存 ContextManager 的关键状态，用于会话持久化和恢复
///
/// 当软件关闭时，保存当前会话的上下文快照；当软件重新打开时，
/// 读取并恢复上下文状态，确保上下文压缩信息不会丢失。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextSnapshot {
    /// 压缩后的对话摘要（当前 turn 层摘要）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_summary: Option<String>,

    /// 压缩次数
    #[serde(default)]
    pub compaction_count: usize,

    /// 分层摘要树：turn 层摘要列表
    #[serde(default)]
    pub summary_hierarchy: Vec<String>,

    /// Session 层摘要（高层语义骨架）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_summary: Option<String>,

    /// 触发 session 层摘要合并的 turn 摘要数量阈值
    #[serde(default)]
    pub session_summary_threshold: usize,

    /// 自动压缩阈值（0.0-1.0）
    #[serde(default)]
    pub auto_compact_threshold: f64,

    /// 预生成轮次摘要（P0-2：任务轮完成后后台生成，压缩时备用）
    #[serde(default)]
    pub prepared_digests: Vec<TurnDigest>,

    /// 预生成摘要覆盖的非 system 消息水位线
    #[serde(default)]
    pub digested_upto: usize,

    /// 最近更新时间戳（Unix 毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

impl ContextSnapshot {
    /// 从 ContextManager 创建快照
    pub fn from_manager(manager: &ContextManager) -> Self {
        let (digests, digested_upto) = manager
            .prepared_digests
            .lock()
            .map(|s| (s.digests.clone(), s.digested_upto))
            .unwrap_or_default();
        Self {
            compacted_summary: manager.compacted_summary.clone(),
            compaction_count: manager.compaction_count,
            summary_hierarchy: manager.summary_hierarchy.clone(),
            session_summary: manager.session_summary.clone(),
            session_summary_threshold: manager.session_summary_threshold,
            auto_compact_threshold: manager.auto_compact_threshold,
            prepared_digests: digests,
            digested_upto,
            updated_at: Some(Utc::now().timestamp_millis()),
        }
    }

    /// 应用快照到 ContextManager（除了 builder 之外的所有字段）
    pub fn apply_to(&self, manager: &mut ContextManager) {
        if let Some(summary) = &self.compacted_summary {
            manager.compacted_summary = Some(summary.clone());
        }
        manager.compaction_count = self.compaction_count;
        manager.summary_hierarchy = self.summary_hierarchy.clone();
        if let Some(summary) = &self.session_summary {
            manager.session_summary = Some(summary.clone());
        }
        manager.session_summary_threshold = if self.session_summary_threshold > 0 {
            self.session_summary_threshold
        } else {
            3
        };
        manager.auto_compact_threshold = if self.auto_compact_threshold > 0.0 {
            self.auto_compact_threshold.clamp(0.5, 0.99)
        } else {
            0.92
        };
        // 恢复预生成轮次摘要（水位线签名置 0：恢复后消息列表若与快照时
        // 一致则首次校验自动补齐签名，否则校验失败自动重置，安全兜底）
        if let Ok(mut store) = manager.prepared_digests.lock() {
            store.digests = self.prepared_digests.clone();
            store.digested_upto = self.digested_upto;
            store.watermark_signature = 0;
            store.generating = false;
        }
    }
}

impl ContextManager {
    /// 创建新的上下文管理器
    pub fn new(budget: TokenBudget, compaction_threshold: usize) -> Self {
        Self {
            builder: PromptBuilder::new(budget, compaction_threshold),
            compacted_summary: None,
            compaction_count: 0,
            auto_compact_threshold: 0.92,
            summary_hierarchy: Vec::new(),
            session_summary: None,
            session_summary_threshold: 5,
            session_id: None,
            task_goal: None,
            prepared_digests: Arc::new(Mutex::new(PreparedDigestStore::default())),
        }
    }

    /// 创建带自定义自动压缩阈值的上下文管理器
    pub fn with_auto_compact_threshold(
        budget: TokenBudget,
        compaction_threshold: usize,
        auto_compact_threshold: f64,
    ) -> Self {
        Self {
            builder: PromptBuilder::new(budget, compaction_threshold),
            compacted_summary: None,
            compaction_count: 0,
            auto_compact_threshold: auto_compact_threshold.clamp(0.5, 0.99),
            summary_hierarchy: Vec::new(),
            session_summary: None,
            session_summary_threshold: 5,
            session_id: None,
            task_goal: None,
            prepared_digests: Arc::new(Mutex::new(PreparedDigestStore::default())),
        }
    }

    /// 设置会话 ID（用于压缩事件追踪）
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
    }

    /// 设置当前任务的权威目标（供 LLM 压缩提示词保留任务目标）
    pub fn set_task_goal(&mut self, goal: impl Into<String>) {
        self.task_goal = Some(goal.into());
    }

    /// 获取预生成摘要存储的共享句柄（后台任务 / 诊断用）
    pub fn prepared_digests_store(&self) -> Arc<Mutex<PreparedDigestStore>> {
        self.prepared_digests.clone()
    }

    /// 重置预生成摘要（每次压缩消费后调用：消息列表被重建，水位线失效）
    fn reset_prepared_digests(&self) {
        if let Ok(mut store) = self.prepared_digests.lock() {
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
        }
    }

    /// 校验并修复预生成摘要水位线：若消息列表被重建/截断导致签名不匹配，重置存储。
    /// 返回校验后的（有效性, 水位线）。
    fn validate_digest_watermark(
        &self,
        store: &mut PreparedDigestStore,
        non_system: &[&ChatMessage],
    ) -> (bool, usize) {
        if store.digests.is_empty() {
            return (false, 0);
        }
        let w = store.digested_upto.min(non_system.len());
        if w == 0 {
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
            return (false, 0);
        }
        let sig = message_signature(non_system[w - 1]);
        if store.watermark_signature != 0 && store.watermark_signature != sig {
            debug!("预生成摘要水位线签名不匹配（消息列表已变化），重置预生成摘要");
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
            return (false, 0);
        }
        (true, w)
    }

    /// P0-2：任务轮完成后，后台预生成缓存对齐的轮次摘要
    ///
    /// 混合方案（惰性增量折叠 + 积极预生成）：
    /// - 阈值门控：自上次摘要水位线以来新增的消息估算 token ≥ TURN_DIGEST_MIN_TOKENS
    ///   才发起后台调用（短对话轮直接跳过，控制成本）；
    /// - 缓存对齐：摘要请求 = 当前对话前缀原样重放 + 追加摘要指令，
    ///   该前缀同时也是下一条主请求的前缀，后台调用命中 KV 缓存，边际成本很低；
    /// - 结果存入 prepared_digests 备用（不注入消息流），压缩触发时直接拼装。
    pub fn spawn_turn_digest_if_worthwhile(
        &self,
        messages: &[ChatMessage],
        provider: Arc<dyn ModelProvider>,
        model: String,
        tools: Option<Vec<ToolDefinition>>,
    ) {
        let non_system: Vec<&ChatMessage> =
            messages.iter().filter(|m| m.role != "system").collect();
        if non_system.is_empty() {
            return;
        }
        let mut store = match self.prepared_digests.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        if store.generating {
            return; // 已有后台任务进行中，防并发重复生成
        }
        let (_, w) = self.validate_digest_watermark(&mut store, &non_system);
        let start = w;
        if start >= non_system.len() {
            return;
        }
        // 阈值门控：新增区段估算 token 不足则跳过
        let seg_tokens: usize = non_system[start..]
            .iter()
            .map(|m| estimate_message_tokens_approx(m))
            .sum();
        if seg_tokens < TURN_DIGEST_MIN_TOKENS {
            return;
        }
        store.generating = true;
        let covered_upto = non_system.len();
        let watermark_signature = message_signature(non_system[covered_upto - 1]);
        drop(store);

        let store = self.prepared_digests.clone();
        let prefix: Vec<ChatMessage> = messages.to_vec();
        let capacity = self.builder.budget().total_capacity;
        tokio::spawn(async move {
            let result =
                generate_turn_digest(&prefix, provider, &model, capacity, tools.as_deref()).await;
            let mut store = match store.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            store.generating = false;
            match result {
                Ok(summary) if !summary.trim().is_empty() => {
                    info!(
                        "预生成轮次摘要完成：覆盖 {} 条非系统消息（约 {} token）",
                        covered_upto, seg_tokens
                    );
                    store.digests.push(TurnDigest {
                        summary,
                        covered_upto,
                        source_tokens: seg_tokens,
                        created_at_ms: Utc::now().timestamp_millis(),
                    });
                    store.digested_upto = covered_upto;
                    store.watermark_signature = watermark_signature;
                }
                Ok(_) => debug!("预生成轮次摘要返回空内容，丢弃"),
                Err(e) => warn!("预生成轮次摘要生成失败（忽略，压缩时回退 LLM 摘要）: {}", e),
            }
        });
    }

    /// 获取压缩次数
    pub fn compaction_count(&self) -> usize {
        self.compaction_count
    }

    /// 获取分层摘要树长度
    pub fn summary_hierarchy_len(&self) -> usize {
        self.summary_hierarchy.len()
    }

    /// 获取压缩摘要
    pub fn compacted_summary(&self) -> Option<&str> {
        self.compacted_summary.as_deref()
    }

    /// 获取 Session 层摘要
    pub fn session_summary(&self) -> Option<&str> {
        self.session_summary.as_deref()
    }

    /// 获取分层摘要树
    pub fn summary_hierarchy(&self) -> &[String] {
        &self.summary_hierarchy
    }

    /// 获取 Prompt 构建器的可变引用
    pub fn builder_mut(&mut self) -> &mut PromptBuilder {
        &mut self.builder
    }

    /// 获取 Prompt 构建器的只读引用
    pub fn builder(&self) -> &PromptBuilder {
        &self.builder
    }

    /// 获取 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.builder.token_usage()
    }

    /// 获取 Token 预算引用
    pub fn budget(&self) -> &TokenBudget {
        self.builder.budget()
    }

    /// 从已有消息列表重建 token 使用量
    ///
    /// 会话恢复时调用：遍历消息历史，估算已占用的 token 数，
    /// 防止恢复后 ContextManager 误以为上下文为空而导致重复压缩或超限。
    ///
    /// 注意：此方法为粗略估算，仅计入消息文本内容，
    /// 不含 system prompt / tools 定义等固定开销（这些会在下次构建 prompt 时重新累加）。
    pub fn rebuild_usage_from_messages(&mut self, messages: &[sinocode_models::types::ChatMessage]) {
        // 先重置 used，再累加每条消息的估算值
        self.builder.budget.used = 0;
        for msg in messages {
            let text = msg.content.as_text();
            let mut tokens = TokenCounter::count_tokens(&text);
            // 每条消息额外计入角色标记和分隔符的开销（约 4 token）
            tokens += 4;
            // R2.3d: 累加 assistant 消息的 tool_calls 参数 token
            // 会话恢复后若不计算 tool_calls，会严重低估 token 使用量，
            // 导致 needs_compaction() 返回 false，下一轮推理超出上下文窗口
            if let Some(ref tool_calls) = msg.tool_calls {
                for tc in tool_calls {
                    tokens += TokenCounter::count_tokens(&tc.function.name);
                    tokens += TokenCounter::count_tokens(&tc.function.arguments);
                    tokens += 8; // JSON 结构开销（id/type/function 字段名）
                }
            }
            self.builder.budget.used += tokens;
        }
        tracing::debug!(
            "从 {} 条消息重建 token 使用量: {} tokens",
            messages.len(),
            self.builder.budget.used
        );
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.builder.needs_compaction()
    }

    /// 基于实际消息列表估算 Token 并判断是否需要压缩
    ///
    /// 修复：Agent 循环直接向 `self.messages` 追加消息，`budget.used` 仅在
    /// 会话恢复/压缩时重建，导致 `needs_compaction`/`should_auto_compact`
    /// 基于过期数据永不触发。此方法直接基于实际消息估算，确保压缩正常触发。
    ///
    /// 压缩阈值唯一取自用户设置的 `compaction_threshold`（经 AgentLoopConfig
    /// 传入）。此前附加的 `usage_ratio >= auto_compact_threshold`（0.92 × 模型
    /// 硬编码窗口）属于"另外设置"，无视用户配置，导致压缩过早、过于频繁——
    /// 已移除，仅以配置阈值为准。
    pub fn needs_compaction_for_messages(&self, messages: &[ChatMessage]) -> bool {
        let estimated = Self::estimate_messages_tokens(messages);
        estimated > self.builder.compaction_threshold()
    }

    /// 估算消息列表的 Token 数（公开包装 estimate_messages_tokens）
    pub fn estimate_tokens_for(&self, messages: &[ChatMessage]) -> usize {
        Self::estimate_messages_tokens(messages)
    }

    /// v1.0.394：确定性上下文天花板（零 LLM 调用）。
    ///
    /// 背景：今晚会话实测 46 分钟内 22 次 LLM 压缩，压缩后水位仍达阈值的
    /// 79%-120%（摘要 32K 预算 + 30K 尾部 + 每压一次注入一条含完整摘要的
    /// 续行消息），下一轮立刻再触发——压缩不仅没腾出空间，反而越压越满，
    /// 最终 prompt 涨到 240K token 触发路由超时、会话被用户中断。
    ///
    /// 本函数保证「无论单条消息多大、LLM 摘要是否听话」，消息列表都能被
    /// 确定性地压到 `ceiling_tokens` 以下，逐级加力：
    /// 1. 工具/工具结果消息按 3000→1000→300 字符三级收缩；
    /// 2. 移除 assistant 自产 `<summary-start>` 进度摘要块；
    /// 3. 其余非系统非用户消息压到 1500 字符；
    /// 4. 从最旧消息开始丢弃（保留首个用户任务目标与最后 2 条消息），
    ///    丢弃后修复孤立 tool 消息（降级 user 占位，防 API 400）。
    ///
    /// 调用点：① 每次压缩后强制达标（目标=阈值 60%）；② 压缩冷却/无效
    /// 闸门关闭时的窗口保护；③ 4 层管线第 4 层的 LLM 抑制兜底。
    pub fn enforce_context_ceiling(
        messages: &mut Vec<ChatMessage>,
        ceiling_tokens: usize,
    ) -> CeilingEnforceReport {
        let mut report = CeilingEnforceReport::default();
        if ceiling_tokens == 0 || Self::estimate_messages_tokens(messages) <= ceiling_tokens {
            return report;
        }

        let is_tool_like = |m: &ChatMessage| -> bool {
            m.role == "tool" || m.content.as_text().starts_with("[工具结果]")
        };

        // ── 第 1 级：工具结果 3000 → 1000 → 300 字符递进收缩 ──
        for &cap in &[3_000usize, 1_000, 300] {
            if Self::estimate_messages_tokens(messages) <= ceiling_tokens {
                return report;
            }
            for m in messages.iter_mut() {
                if !is_tool_like(m) {
                    continue;
                }
                let text = m.content.as_text();
                if text.chars().count() > cap {
                    m.content = sinocode_models::types::MessageContent::text(
                        Self::cap_serialized_text(&text, cap),
                    );
                    report.truncated_messages += 1;
                }
            }
        }

        if Self::estimate_messages_tokens(messages) <= ceiling_tokens {
            return report;
        }

        // ── 第 2 级：移除 assistant 自产进度摘要块 ──
        for m in messages.iter_mut() {
            if m.role != "assistant" {
                continue;
            }
            let text = m.content.as_text();
            if text.contains("<summary-start>") {
                let stripped = Self::strip_self_summary_blocks(&text);
                if stripped != text {
                    m.content = sinocode_models::types::MessageContent::text(stripped);
                    report.truncated_messages += 1;
                }
            }
        }

        if Self::estimate_messages_tokens(messages) <= ceiling_tokens {
            return report;
        }

        // ── 第 3 级：其余非系统非用户消息统一 1500 字符 ──
        for m in messages.iter_mut() {
            if m.role == "system" || m.role == "user" || is_tool_like(m) {
                continue;
            }
            let text = m.content.as_text();
            if text.chars().count() > 1_500 {
                m.content = sinocode_models::types::MessageContent::text(Self::cap_serialized_text(
                    &text, 1_500,
                ));
                report.truncated_messages += 1;
            }
        }

        // ── 第 4 级：从最旧开始丢弃，保护任务目标与最新消息 ──
        loop {
            if Self::estimate_messages_tokens(messages) <= ceiling_tokens {
                break;
            }
            let n = messages.len();
            // 最后 2 条始终保留；system 不丢；前 2 条非 fewshot 用户消息（任务目标）不丢
            let mut user_goal_seen = 0usize;
            let mut candidate: Option<usize> = None;
            for (i, m) in messages.iter().enumerate() {
                if i + 2 >= n {
                    break;
                }
                if m.role == "system" {
                    continue;
                }
                if m.role == "user" && m.name.as_deref() != Some("fewshot") && user_goal_seen < 2 {
                    user_goal_seen += 1;
                    continue;
                }
                candidate = Some(i);
                break;
            }
            let Some(idx) = candidate else { break };
            // 配对安全：孤立的 tool 消息（位于受保护用户消息之后）不单独删除，
            // 直接降级为 user 占位；assistant(tool_calls) 与其后续连续 tool
            // 结果作为整组移除，避免制造 API 400 的悬空 tool 消息。
            if messages[idx].role == "tool" {
                let m = &mut messages[idx];
                let content = m.content.as_text();
                let stub: String = content.chars().take(200).collect();
                m.role = "user".to_string();
                m.content = sinocode_models::types::MessageContent::text(format!(
                    "[早期工具结果（配对消息已裁剪，仅保留片段）] {}",
                    stub
                ));
                m.tool_call_id = None;
                m.tool_calls = None;
                report.truncated_messages += 1;
                continue;
            }
            let mut group_end = idx + 1;
            if messages[idx].tool_calls.is_some() {
                while group_end < messages.len() && messages[group_end].role == "tool" {
                    group_end += 1;
                }
            }
            messages.drain(idx..group_end);
            report.dropped_messages += group_end - idx;
            Self::downgrade_orphan_tool_heads(messages, &mut report);
            if messages.is_empty() {
                break;
            }
        }

        // ── 第 5 级（终极兜底）：仍超天花板时，连受保护的用户目标/最后 2 条
        // 也压到 300 字符。只在极端情况（单条用户消息本身就超过天花板）触发，
        // 保证函数在 ceiling≥2000 token 的任何输入下都能收敛到达标线。 ──
        if Self::estimate_messages_tokens(messages) > ceiling_tokens {
            for m in messages.iter_mut() {
                if m.role == "system" {
                    continue;
                }
                let text = m.content.as_text();
                if text.chars().count() > 300 {
                    m.content = sinocode_models::types::MessageContent::text(
                        Self::cap_serialized_text(&text, 300),
                    );
                    report.truncated_messages += 1;
                }
            }
        }

        report
    }

    /// 全序列扫描并降级所有孤立 tool 消息（前一条不是 assistant(tool_calls)
    /// 的 tool 一律降级为 user 占位）。
    ///
    /// v1.0.394：旧实现只修复非系统段「开头」的孤立 tool，但第 4 级丢弃可能
    /// 在消息中部移除 assistant，使其 tool 结果落在一条 user 消息之后——
    /// 这种中部孤立 tool 同样触发 API 400，必须全序列校验。
    /// 连续多条 tool 结果（并行工具调用）允许同属一个 assistant(tool_calls)。
    fn downgrade_orphan_tool_heads(
        messages: &mut [ChatMessage],
        report: &mut CeilingEnforceReport,
    ) {
        let mut preceded_by_tool_calls = false;
        for m in messages.iter_mut() {
            match m.role.as_str() {
                "assistant" => {
                    preceded_by_tool_calls = m.tool_calls.is_some();
                }
                "tool" => {
                    if !preceded_by_tool_calls {
                        let content = m.content.as_text();
                        let stub: String = content.chars().take(200).collect();
                        m.role = "user".to_string();
                        m.content = sinocode_models::types::MessageContent::text(format!(
                            "[早期工具结果（配对消息已裁剪，仅保留片段）] {}",
                            stub
                        ));
                        m.tool_call_id = None;
                        m.tool_calls = None;
                        report.truncated_messages += 1;
                    }
                    // tool 之后仍允许连续 tool（同一 assistant 的并行结果）
                }
                _ => {
                    preceded_by_tool_calls = false;
                }
            }
        }
    }

    /// 执行上下文压缩
    ///
    /// 压缩策略（分层压缩）：
    /// 1. 保留层：系统消息、最近的 N 条消息（默认 4 条）
    /// 2. 压缩层：中间的对话历史压缩为结构化摘要
    /// 3. 丢弃层：工具调用细节（保留结果摘要）
    ///
    /// 摘要格式（XML 结构化标签，借鉴 pi-app 的确定性结构化格式）：
    /// ```text
    /// <compaction count="{n}">
    ///   <actions>
    ///     <action>读取了项目入口文件，理解了整体结构</action>
    ///     <action>修改了核心模块，添加了新功能</action>
    ///   </actions>
    ///   <decisions>
    ///     <decision>采用分层架构组织代码</decision>
    ///   </decisions>
    ///   <read-files>
    ///     <file>docs/guide.md</file>
    ///   </read-files>
    ///   <modified-files>
    ///     <file>src/config.ini</file>
    ///   </modified-files>
    /// </compaction>
    /// ```
    pub fn compact(&mut self, messages: &[ChatMessage]) -> Vec<ChatMessage> {
        self.compaction_count += 1;
        // 规则压缩同样重建消息列表，预生成摘要水位线失效，重置
        self.reset_prepared_digests();
        debug!(
            "执行上下文压缩 (第 {} 次), 输入消息数: {}",
            self.compaction_count,
            messages.len()
        );

        // 1. 分离系统消息和对话消息
        let mut system_messages: Vec<ChatMessage> = Vec::new();
        let mut conversation_messages: Vec<ChatMessage> = Vec::new();

        for msg in messages {
            if msg.role == "system" {
                system_messages.push(msg.clone());
            } else {
                conversation_messages.push(msg.clone());
            }
        }

        // 如果对话消息很少，无需压缩
        // 保留最近 N 条完整对话（N 由 TokenBudget.keep_recent_count 配置，默认 20），
        // 从硬编码 4 改为配置值：4 条遇多工具长轮次往往不足一轮，压缩后易丢失最后几轮精要。
        let keep_recent = self.builder.budget().keep_recent_count;
        if conversation_messages.len() <= keep_recent {
            debug!("对话消息数 <= {}, 无需压缩", keep_recent);
            let mut result = system_messages;
            result.extend(conversation_messages);
            return result;
        }

        // 2. 分割：保留最近 N 条，中间部分压缩
        let initial_split = conversation_messages.len().saturating_sub(keep_recent);

        // 使用 safe_compaction_cutoff 确保不在 assistant(tool_calls) 和 tool_result 之间切开
        // 否则会导致 API 400 错误：recent 段以 tool_result 开头但缺少对应的 assistant(tool_calls)
        // 此函数会扫描保留段中所有 tool_result，向前回溯直到每条都有配对的 tool_use
        let split_point = safe_compaction_cutoff(&conversation_messages, initial_split);

        // safe_compaction_cutoff 返回 0 表示无法安全配对，放弃本次压缩
        if split_point == 0 && initial_split > 0 {
            debug!("safe_compaction_cutoff 无法配对 tool_use/tool_result，放弃本次压缩");
            let mut result = system_messages;
            result.extend(conversation_messages);
            return result;
        }

        let to_compress = &conversation_messages[..split_point];
        let recent = &conversation_messages[split_point..];

        // 3. 对中间消息生成结构化摘要
        // v1.0.414 S4：规则压缩同样程序化累积文件清单——解析旧摘要内嵌清单
        // （跨压缩不丢）+ 提取本轮待压缩消息，追加到规则摘要末尾。
        let file_manifest = {
            let mut m = crate::file_manifest::FileManifest::parse_embedded(
                self.compacted_summary.as_deref().unwrap_or(""),
            );
            let refs: Vec<&ChatMessage> = to_compress.iter().collect();
            m.merge(crate::file_manifest::extract_from_messages(&refs));
            m
        };
        let mut summary = self.generate_summary(to_compress);
        summary.push_str(&file_manifest.render());
        self.compacted_summary = Some(summary.clone());

        // 多层级压缩：将 turn 摘要加入分层树
        // 借鉴 MiMo-Code hierarchical summarization：每 N 次压缩后合并为 session 摘要
        self.summary_hierarchy.push(summary.clone());
        if self.summary_hierarchy.len() >= self.session_summary_threshold {
            self.promote_to_session_summary();
        }

        debug!(
            "压缩完成: {} 条中间消息 -> 摘要, 保留 {} 条最近消息",
            to_compress.len(),
            recent.len()
        );

        // 4. 组装压缩后的消息列表
        let mut result = system_messages;

        // 多层级压缩：如果有 session 层摘要，注入顶部（高层语义骨架）
        if let Some(ref session) = self.session_summary {
            result.push(ChatMessage::system(format!(
                "[会话级摘要 - 跨多轮压缩的高层语义]\n{}",
                session
            )));
        }

        // 将当前 turn 摘要作为系统消息插入，并带「已压缩历史 / 最近原始对话」边界说明，
        // 防止 LLM 把摘要末尾与最近的原始消息混淆、误判为已丢失上下文而重复询问。
        // 关键修复：添加明确指令禁止压缩后使用 ask_user，避免LLM误判需要用户选择技能
        result.push(ChatMessage::system(format!(
            "[已压缩历史摘要]\n{}\n\n（以上为已压缩的历史对话精要。以下紧跟的为保留的最近原始对话，请结合两者继续当前任务，不要因摘要在前面而认为上下文已丢失，也不要重复询问已交代过的需求。\n\n**重要指令**：上下文压缩已完成，你必须继续执行之前的任务，**禁止使用 ask_user 工具**来询问用户选择技能、确认方案等，除非遇到真正需要用户决策的阻塞性问题（如缺少必要的凭据或权限）。）",
            summary
        )));

        // 追加最近的消息
        result.extend(recent.iter().cloned());

        // 记录结构化压缩事件（借鉴 jcode CompactionEvent）
        let event = CompactionEvent {
            trigger: CompactionTrigger::Auto,
            pre_tokens: None,
            post_tokens: None,
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: Some(0),
            messages_compacted: Some(to_compress.len()),
            summary_chars: Some(summary.chars().count()),
            active_messages: Some(result.len()),
            timestamp: chrono::Utc::now(),
        };
        let sid = self.session_id.clone().unwrap_or_default();
        record_compaction_event_global(&sid, event);

        result
    }

    /// 生成"父分支上下文摘要"（差距二：分支摘要）。
    ///
    /// 复用 `generate_summary` 的确定性结构化摘要管线，把源分支的消息压缩成
    /// 摘要文本，供新分支挂到其头部。不修改本 ContextManager 的压缩计数或
    /// 摘要层级状态（只读）。摘要以 `<branch-summary parent="...">` 包裹，
    /// 便于分支模型清晰识别来源上下文。
    pub fn generate_branch_summary(&self, parent_id: &str, messages: &[ChatMessage]) -> String {
        let body = self.generate_summary(messages);
        format!(
            "<branch__summary parent=\"{}\">\n{}\n</branch__summary>",
            escape_xml(parent_id),
            body
        )
    }

    /// 将 turn 层摘要合并为 session 层摘要（多层级压缩核心方法）
    ///
    /// 借鉴 MiMo-Code hierarchical summarization：
    /// 当 turn 层摘要累积到阈值时，合并为更高层的 session 摘要，
    /// 保留高层语义骨架，防止多次压缩后关键信息丢失。
    fn promote_to_session_summary(&mut self) {
        if self.summary_hierarchy.is_empty() {
            return;
        }

        // 关键修复：用户意图（<user_intents>）是任务意图的唯一来源，必须完整保留。
        // 先从每个 turn 摘要里把 <user_intents> 段完整提取出来单独拼接，
        // 其它段（actions/decisions/tool_calls/context/file refs）再按原逻辑压缩合并。
        let mut combined = String::new();
        let mut user_intents_block = String::from("<session-user-intents>\n");
        let mut has_any_intent = false;

        for summary in self.summary_hierarchy.iter() {
            // 提取并完整保留 <user_intents> 段
            if let Some(start) = summary.find("<user_intents>") {
                if let Some(end) = summary.find("</user_intents>") {
                    let end_tag = "</user_intents>";
                    let intent_chunk = &summary[start..end + end_tag.len()];
                    user_intents_block.push_str(intent_chunk);
                    user_intents_block.push('\n');
                    has_any_intent = true;
                }
            }

            // 非 user_intents 部分：每 turn 只保留前 500 字符（原逻辑）
            let non_user_part = summary.split("<user_intents>").next().unwrap_or("");
            let truncated = truncate_str(non_user_part.trim(), 500);
            combined.push_str(&truncated);
            combined.push_str("\n\n---\n\n");
        }

        // 限制 session 摘要的非用户段总长度（原 3500）
        combined = truncate_str(&combined, 3500);

        let final_summary = if has_any_intent {
            user_intents_block.push_str("</session-user-intents>\n\n");
            format!("{}{}", user_intents_block, combined)
        } else {
            combined
        };

        self.session_summary = Some(final_summary);
        self.summary_hierarchy.clear();

        debug!(
            "已将 {} 个 turn 摘要合并为 session 摘要 (第 {} 次压缩)",
            self.session_summary_threshold, self.compaction_count
        );
    }

    /// 对中间消息生成结构化摘要
    ///
    /// 按角色分类提取关键信息：
    /// - assistant 消息：提取操作描述（"读取了"、"修改了"、"创建了"等动词开头的句子）
    /// - tool 消息：提取工具名和结果摘要（截断到 200 字符）
    /// - user 消息：保留完整内容（用户指令很重要）
    fn generate_summary(&self, messages: &[ChatMessage]) -> String {
        let mut actions: Vec<String> = Vec::new(); // 已完成操作
        let mut decisions: Vec<String> = Vec::new(); // 关键决策
        let mut narratives: Vec<String> = Vec::new(); // 未命中动词但重要的中文叙述碎片
        let mut tool_summaries: Vec<String> = Vec::new(); // 工具调用摘要
        let mut user_intents: Vec<String> = Vec::new(); // 用户意图
        let mut read_files: Vec<String> = Vec::new(); // 读取的文件（借鉴 pi-app 的 file tracking）
        let mut modified_files: Vec<String> = Vec::new(); // 修改的文件

        for msg in messages {
            match msg.role.as_str() {
                "assistant" => {
                    // 提取操作描述和关键决策
                    let extracted = extract_assistant_info(&msg.content.as_text());
                    actions.extend(extracted.actions);
                    decisions.extend(extracted.decisions);
                    narratives.extend(extracted.narratives);

                    // 跟踪文件操作（借鉴 pi-app compaction file tracking）
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            let name = &tc.function.name;
                            if let Ok(args) =
                                serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                            {
                                let path = args
                                    .get("file_path")
                                    .or_else(|| args.get("path"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                if let Some(p) = path {
                                    match name.as_str() {
                                        "read_file" | "read_file_lines" | "grep_search"
                                        | "search_files" | "search_content" => {
                                            if !read_files.contains(&p) {
                                                read_files.push(p);
                                            }
                                        }
                                        "write_file" | "edit_file" | "apply_patch"
                                            if !modified_files.contains(&p) =>
                                        {
                                            modified_files.push(p);
                                        }
                                        // v1.0.226：临时生成后删除的文件不计入文件变动列表。
                                        // 若某文件先被 write/edit，随后被 delete_file 删除，
                                        // 应从修改列表与读取列表同时剔除（它的最终状态是"不存在"）。
                                        "delete_file" | "remove_file" | "delete_files" => {
                                            if let Some(idx) =
                                                modified_files.iter().position(|x| *x == p)
                                            {
                                                modified_files.remove(idx);
                                            }
                                            if let Some(idx) =
                                                read_files.iter().position(|x| *x == p)
                                            {
                                                read_files.remove(idx);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                // JSON 解析失败时尝试从原始参数字符串中提取路径（fallback）
                                // 匹配 file_path="..." 或 path="..." 模式
                                let arg_str = &tc.function.arguments;
                                let path_candidates = ["file_path=", "path="];
                                for prefix in &path_candidates {
                                    if let Some(pos) = arg_str.find(prefix) {
                                        let rest = &arg_str[pos + prefix.len()..];
                                        let end = rest
                                            .find(['"', '}', ','])
                                            .map(|e| e + pos + prefix.len())
                                            .unwrap_or(arg_str.len());
                                        let extracted = &arg_str[pos + prefix.len()..end];
                                        if extracted.contains('/') || extracted.contains('\\') {
                                            let p = extracted.to_string();
                                            match name.as_str() {
                                                "read_file" | "read_file_lines" | "grep_search"
                                                | "search_files" | "search_content" => {
                                                    if !read_files.contains(&p) {
                                                        read_files.push(p);
                                                    }
                                                }
                                                "write_file" | "edit_file" | "apply_patch"
                                                    if !modified_files.contains(&p) =>
                                                {
                                                    modified_files.push(p);
                                                }
                                                // v1.0.226：同 JSON 路径分支——delete 剔除
                                                "delete_file" | "remove_file" | "delete_files"
                                                    if modified_files.contains(&p)
                                                        || read_files.contains(&p) =>
                                                {
                                                    if let Some(idx) =
                                                        modified_files.iter().position(|x| *x == p)
                                                    {
                                                        modified_files.remove(idx);
                                                    }
                                                    if let Some(idx) =
                                                        read_files.iter().position(|x| *x == p)
                                                    {
                                                        read_files.remove(idx);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                "tool" => {
                    // 提取工具名和结果摘要
                    let tool_name = msg.name.as_deref().unwrap_or("未知工具");
                    let summary = truncate_str(&msg.content.as_text(), 200);
                    tool_summaries.push(format!("{}: {}", tool_name, summary));
                }
                "user" => {
                    // 用户指令完整保留
                    user_intents.push(msg.content.as_text());
                }
                _ => {}
            }
        }

        // 构建结构化摘要文本（XML 格式 — 借鉴 pi-app 的确定性结构化格式，提升 prefix cache 命中率）
        let mut parts = Vec::new();
        parts.push(format!("<compaction count=\"{}\">", self.compaction_count));

        if !actions.is_empty() {
            parts.push("  <actions>".to_string());
            for action in &actions {
                parts.push(format!("    <action>{}</action>", escape_xml(action)));
            }
            parts.push("  </actions>".to_string());
        }

        if !decisions.is_empty() {
            parts.push("  <decisions>".to_string());
            for decision in &decisions {
                parts.push(format!("    <decision>{}</decision>", escape_xml(decision)));
            }
            parts.push("  </decisions>".to_string());
        }

        if !tool_summaries.is_empty() {
            parts.push("  <tool_calls>".to_string());
            for summary in &tool_summaries {
                parts.push(format!("    <tool>{}</tool>", escape_xml(summary)));
            }
            parts.push("  </tool_calls>".to_string());
        }

        if !user_intents.is_empty() {
            parts.push("  <user_intents>".to_string());
            for intent in &user_intents {
                parts.push(format!("    <intent>{}</intent>", escape_xml(intent)));
            }
            parts.push("  </user_intents>".to_string());
        }

        if !narratives.is_empty() {
            // 中文叙述碎片：保留推理链/结论，避免被整段截断丢失
            parts.push("  <context>".to_string());
            for item in &narratives {
                parts.push(format!("    <item>{}</item>", escape_xml(item)));
            }
            parts.push("  </context>".to_string());
        }

        // 结构化文件引用（借鉴 pi-app 的 <read-files>/<modified-files> 格式）
        if !read_files.is_empty() {
            parts.push("  <read-files>".to_string());
            for f in &read_files {
                parts.push(format!("    <file>{}</file>", escape_xml(f)));
            }
            parts.push("  </read-files>".to_string());
        }

        if !modified_files.is_empty() {
            parts.push("  <modified-files>".to_string());
            for f in &modified_files {
                parts.push(format!("    <file>{}</file>", escape_xml(f)));
            }
            parts.push("  </modified-files>".to_string());
        }

        parts.push("</compaction>".to_string());

        let mut summary = parts.join("\n");

        // 空摘要兜底（防上下文信息丢失）：若结构化摘要没有任何实质内容——只有
        // `<compaction count="N">` 开标签与 `</compaction>` 闭标签，内部为空——
        // 说明 to_compress 中没有可归入各角色段的文本（如被压缩段全是空内容/孤立
        // 消息、或本轮压缩空转）。此时若直接产出空摘要，压缩后模型只能看到一段
        // 空壳，丢失任务上下文（用户实测：压缩摘要为 `<compaction count="3"></compaction>`
        // 空壳导致上下文信息丢失）。兜底为确定性归总：逐条消息截断拼接，确保
        // "已压缩历史摘要"始终带有可用的实质内容。
        let has_section = [
            "<actions>",
            "<decisions>",
            "<tool_calls>",
            "<user_intents>",
            "<context>",
            "<read-files>",
            "<modified-files>",
        ]
        .iter()
        .any(|s| summary.contains(s));
        if !has_section {
            let mut fallback = String::from("<compaction_fallback>\n");
            for msg in messages {
                let role = msg.role.as_str();
                let text = msg.content.as_text();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                // 每条最多 400 字符，避免兜底段本身过大
                let snippet: String = trimmed.chars().take(400).collect();
                fallback.push_str(&format!("  <{role}>{}</{role}>\n", escape_xml(&snippet)));
            }
            fallback.push_str("</compaction_fallback>");
            if fallback.trim().len() > "<compaction_fallback>\n</compaction_fallback>".len() {
                summary = format!("{}\n{}", summary, fallback);
            }
        }

        Self::verify_compaction_quality(messages, &mut summary);
        summary
    }

    /// 从文本中提取关键实体（文件路径、函数名、错误信息等）
    ///
    /// 使用简单的字符串匹配，避免引入额外的正则依赖。
    fn extract_key_entities(text: &str) -> HashSet<String> {
        let mut entities = HashSet::new();

        // 文件路径模式：包含 / 或 \ 且带点号的 token
        for token in text.split_whitespace() {
            let trimmed = token.trim_matches(|c: char| ".,;:!?()[]{}'\"<>".contains(c));
            if trimmed.len() < 3 {
                continue;
            }
            if (trimmed.contains('/') || trimmed.contains('\\')) && trimmed.contains('.') {
                // 简单判断存在扩展名
                if let Some(last_dot) = trimmed.rfind('.') {
                    let ext = &trimmed[last_dot + 1..];
                    if !ext.is_empty()
                        && ext.chars().all(|c| c.is_alphanumeric())
                        && ext.len() <= 10
                    {
                        entities.insert(trimmed.to_string());
                    }
                }
            }
        }

        // 函数名模式：fn name( 或 def name(
        let function_prefixes = ["fn ", "def ", "function ", "func "];
        for line in text.lines() {
            let trimmed = line.trim();
            for prefix in &function_prefixes {
                if let Some(pos) = trimmed.find(prefix) {
                    let start = pos + prefix.len();
                    let rest = &trimmed[start..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        entities.insert(name);
                    }
                }
            }
        }

        // 错误信息模式：Error: ... 或 error: ... 等
        let error_keywords = ["error", "panic", "exception", "failed"];
        for line in text.lines() {
            let lower = line.to_lowercase();
            for keyword in &error_keywords {
                if let Some(pos) = lower.find(keyword) {
                    // 注意：to_lowercase() 可能改变某些 Unicode 字符的字节长度
                    // （如德语 ß -> SS），导致 pos 在 line 中不是有效字符边界。
                    // 直接在 lower 上切片，确保字节边界对齐，避免 panic。
                    // R10-DEEP-002: 修复 UTF-8 字符边界 panic。
                    // `pos + keyword.len() + 100` 可能落在多字节字符中间，导致切片 panic。
                    // 修复：向前调整到下一个字符边界。
                    let mut end = (pos + keyword.len() + 100).min(lower.len());
                    while end < lower.len() && !lower.is_char_boundary(end) {
                        end += 1;
                    }
                    let end = end.min(lower.len());
                    let snippet = &lower[pos..end];
                    entities.insert(snippet.trim().to_string());
                }
            }
        }

        entities
    }

    /// 验证压缩质量，补充丢失的关键实体
    pub fn verify_compaction_quality(original_messages: &[ChatMessage], summary: &mut String) {
        let original_text = original_messages
            .iter()
            .map(|m| m.content.as_text())
            .collect::<Vec<_>>()
            .join("\n");

        let original_entities = Self::extract_key_entities(&original_text);
        let summary_entities = Self::extract_key_entities(summary);

        let missing: Vec<_> = original_entities.difference(&summary_entities).collect();
        if !missing.is_empty() {
            summary.push_str("\n\n【压缩补充】以下关键信息在摘要中被检测到但未充分体现：");
            for entity in missing.iter().take(20) {
                summary.push_str(&format!("\n- {}", entity));
            }
            if missing.len() > 20 {
                summary.push_str(&format!("\n- ... 还有 {} 个未列出", missing.len() - 20));
            }
        }
    }

    /// 检查是否需要自动压缩
    ///
    /// 当上下文使用达到阈值（默认 92%）时返回 true。
    /// v1.0.355：额外加上 Pi 式绝对 reserve_tokens 检查（默认 2000），
    /// 小窗口（如 8K）下比例阈值可能不触发，但剩余 token 不够时兜底触发。
    pub fn should_auto_compact(&self) -> bool {
        let budget = self.builder.budget();
        // 防止 total_capacity 为 0 时产生 NaN/Infinity 导致逻辑失效
        if budget.total_capacity == 0 {
            return false;
        }
        // 1. 比例阈值（保持原有）
        let usage_ratio = budget.used as f64 / budget.total_capacity as f64;
        if usage_ratio >= self.auto_compact_threshold {
            return true;
        }
        // 2. Pi 式绝对 reserve 检查：不管比例如何，剩余 token 不够 2000 时也触发 compact
        let reserve_tokens: usize = 2_000;
        budget.used >= budget.total_capacity.saturating_sub(reserve_tokens)
    }

    // =========================================================================
    // 4 层压缩管线
    // =========================================================================

    /// 4 层上下文压缩管线
    ///
    /// 对标 Claude Code 的 compaction pipeline，按顺序执行 4 层压缩：
    /// 1. apply_tool_result_budget - 限制每条工具结果的大小
    /// 2. snip_compact_if_needed  - 移除过时的中间历史消息
    /// 3. microcompact_messages   - 压缩冗长的工具输出
    /// 4. auto_compact            - LLM 驱动的完整摘要（仅在以上 3 层不够时）
    pub fn compact_pipeline(
        &mut self,
        messages: &mut Vec<ChatMessage>,
    ) -> PipelineCompactionResult {
        let mut result = PipelineCompactionResult::default();
        let budget = self.builder.budget().clone();

        // 记录原始消息，用于后续压缩质量验证
        let original_messages = messages.clone();

        // 第 1 层：工具结果预算
        result.tool_result_truncated =
            Self::apply_tool_result_budget(messages, budget.max_tool_result_chars);

        if result.tool_result_truncated > 0 {
            debug!(
                "第 1 层压缩（工具结果预算）: 截断了 {} 字符",
                result.tool_result_truncated
            );
        }

        // 第 2 层：历史消息裁剪（渐进式轻量裁剪，压缩阈值 65% 时触发）
        // v1.0.297 修复：此前用硬编码 budget.total_capacity * 65% 作为触发条件，
        // 无视用户设置的 compaction_threshold，导致 70K tokens 就提前触发压缩
        // （用户设 384K 阈值，但 budget.total_capacity=200K 导致 65%=130K 被估算器高估越过）。
        // 现在统一使用 compaction_threshold 作为唯一权威阈值：
        // - 第 2 层渐进裁剪：compaction_threshold * 65%
        // - 第 4 层 LLM 摘要：compaction_threshold * 80%
        // - needs_compaction_for_messages：> compaction_threshold
        let compaction_threshold = self.builder.compaction_threshold();
        // clamp 到 budget.total_capacity，防止用户设置超过模型窗口导致永远不触发
        let effective_threshold = compaction_threshold.min(budget.total_capacity);
        let estimated_tokens_before = Self::estimate_messages_tokens(messages);
        let pressure = Self::compute_pressure_level(estimated_tokens_before, effective_threshold);
        if estimated_tokens_before > effective_threshold * 65 / 100 {
            result.snip_compacted = Self::snip_compact_if_needed(
                messages,
                budget.max_messages,
                budget.keep_recent_count,
                pressure,
            );
            if result.snip_compacted {
                debug!(
                    "第 2 层压缩（历史消息裁剪）: 消息数裁剪到 {}",
                    messages.len()
                );
            }
        }

        // 第 3 层：微压缩
        result.microcompact_saved = Self::microcompact_messages(messages);
        if result.microcompact_saved > 0 {
            debug!(
                "第 3 层压缩（微压缩）: 节省了 {} 字符",
                result.microcompact_saved
            );
        }

        // 第 4 层：LLM 自动摘要（渐进阈值 80% 时触发）
        // v1.0.297 修复：统一使用 compaction_threshold * 80%，与第 2 层保持一致
        let estimated_tokens_after = Self::estimate_messages_tokens(messages);
        if estimated_tokens_after > effective_threshold * 80 / 100 {
            result.llm_compacted = true;
            debug!(
                "第 4 层压缩（LLM 摘要）: 需要触发，当前估算 {} tokens",
                estimated_tokens_after
            );
        }

        // 对实际发生摘要的层进行质量验证
        if result.snip_compacted || result.llm_compacted {
            let mut summary = messages
                .iter()
                .map(|m| format!("{}: {}", m.role, m.content))
                .collect::<Vec<_>>()
                .join("\n");
            Self::verify_compaction_quality(&original_messages, &mut summary);
            result.summary = Some(summary);
        }

        // 记录结构化压缩事件（仅在发生实际压缩时）
        if result.tool_result_truncated > 0
            || result.snip_compacted
            || result.microcompact_saved > 0
            || result.llm_compacted
        {
            let trigger = if result.llm_compacted {
                CompactionTrigger::Forced
            } else {
                CompactionTrigger::Auto
            };
            let event = CompactionEvent {
                trigger,
                pre_tokens: Some(estimated_tokens_before as u64),
                post_tokens: Some(estimated_tokens_after as u64),
                tokens_saved: Some(
                    estimated_tokens_before.saturating_sub(estimated_tokens_after) as u64,
                ),
                duration_ms: None,
                messages_dropped: None,
                messages_compacted: None,
                summary_chars: result.summary.as_ref().map(|s| s.chars().count()),
                active_messages: Some(messages.len()),
                timestamp: chrono::Utc::now(),
            };
            let sid = self.session_id.clone().unwrap_or_default();
            record_compaction_event_global(&sid, event);
        }

        result
    }

    /// 估算消息列表的总 Token 数
    ///
    /// 改进版：不仅计算消息内容的 token，还考虑：
    /// - 每条消息的 role 元数据开销
    /// - 消息的 JSON 格式开销
    /// - tool_calls 的结构开销
    /// - tool_call_id 的引用开销
    ///
    /// 这确保压缩管线在实际 token 数接近窗口限制之前就能触发，
    /// 避免因 token 估算严重低估导致 LLM 推理变慢（长考）。
    fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
        use sinocode_models::types::{ContentBlock, MessageContent};

        let mut total: usize = 0;

        for msg in messages {
            // 1. 消息内容 token（文本部分）
            let content_tokens = TokenCounter::count_tokens(&msg.content.as_text());
            total += content_tokens;

            // 1b. Image blocks 固定 token 成本（借鉴 jcode IMAGE_TOKEN_COST + MiMo media 检测）
            // MessageContent::Blocks 里的 Image 不进 as_text()，需要单独计入
            // 如果忽略这里，多模态场景下图片 token 会被 100% 低估 → 压缩触发过晚
            if let MessageContent::Blocks(blocks) = &msg.content {
                let image_count = blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::Image { .. }))
                    .count();
                total += image_count * IMAGE_TOKEN_COST;
            }

            // 2. 消息 role 元数据开销
            //    system 消息开销最大（含指令包装），其他角色较小
            total += match msg.role.as_str() {
                "system" => 25,
                "user" => 12,
                "assistant" => 12,
                "tool" => 18,
                _ => 15,
            };

            // 3. 消息 JSON 格式开销（结构包装）
            total += 15;

            // 4. tool_calls 结构开销
            if let Some(ref tool_calls) = msg.tool_calls {
                for tc in tool_calls {
                    // 每个 tool_call 约 60-100 tokens（含 id, type, function 结构）
                    total += 60;
                    // function.name 开销
                    total += TokenCounter::count_tokens(&tc.function.name);
                    // function.arguments 开销（JSON 序列化后）
                    total += TokenCounter::count_tokens(&tc.function.arguments);
                }
            }

            // 5. tool_call_id 引用开销
            if let Some(ref id) = msg.tool_call_id {
                total += TokenCounter::count_tokens(id) + 5;
            }

            // 6. reasoning_content 开销
            if let Some(ref reasoning) = msg.reasoning_content {
                total += TokenCounter::count_tokens(reasoning);
            }
        }

        total
    }

    /// 第 1 层压缩：限制每条工具结果的大小
    ///
    /// 对标 Claude Code 的 applyToolResultBudget (query.ts:379)
    ///
    /// 当工具返回大量输出时（如搜索结果、文件内容），直接发送给模型会浪费 Token。
    /// 此方法将每条工具结果截断到预算内，并标注截断信息。
    ///
    /// R7-BUG-010 修复：参数 `max_result_chars` 实际与 `text.len()`（字节数）比较，
    /// 对中文等多字节文本语义不一致。重命名为 `max_result_bytes` 明确语义，
    /// 保持向后兼容（pub API 不变，仅文档+参数名调整）。
    #[allow(clippy::ptr_arg)]
    /// R32 工具输出跳过标记（与 microcompact_tool_output 共享）
    ///
    /// 这些工具的输出是**结构化、LLM 依赖其精确格式做决策**的：
    /// - read_file: LLM 依赖 FILE_READ_META 里的 total_lines / status 判断文件是否完整
    /// - list_directory: LLM 依赖目录列表判断项目结构
    /// - search_files: LLM 依赖结构化搜索结果定位文件
    /// - edit_file/write_file: LLM 依赖修改结果块判断是否成功
    /// - run_command 的 git diff/log 输出：同理
    ///
    /// 注：标记按**输出内容前缀**匹配而非工具名，故列表中保留部分历史标记
    /// （FILE_INDEX/PATCH_RESULT/GIT_*/SYMBOL_GRAPH 等）只为兼容旧会话记录，
    /// 当前工具不产生这些前缀时标记自然不会命中。
    ///
    /// 对这些输出做 optimize（精简 META、移除行号）或截断会让 LLM 丢失
    /// 关键决策信息，进而重复发起 read_file / 误判"文件被压缩了"。
    /// R34: read_file 经 optimize 后 FILE_READ_META 会被重写为 "[META:" 形式
    /// （见 recompile_file_read_meta），若跳过标记不含 "[META:" 则 read_file
    /// 输出会漏出保护，被 microcompact 当普通命令压缩成几行，模型误判
    /// "文件被压缩" 然后反复按行/按匹配反复重读同一文件。
    /// 因此必须包含 "[META:"，确保 optimize 前后的 read_file 均不受压缩。
    const TOOL_OUTPUT_SKIP_MARKERS: &[&str] = &[
        "[FILE_READ_META:",
        "[META:", // R34: 覆盖 optimize 后重写的 read_file 元信息标记
        "[FILE_INDEX",
        "[DIR_LISTING",
        "[FILE_SEARCH_META", // R35: search 结果也是结构化输出，永不压缩
        "[PATCH_RESULT",
        "[GIT_DIFF",
        "[GIT_LOG",
        "[SYMBOL_GRAPH",
        "[CALL_GRAPH",
        // v1.0.425：并行子代理聚合结果（run_subagents_parallel）
        // 会话实证 2026-10-04 12:09：4 个 explore 子代理全部成功、合计 188 万 token，
        // 拼出的 output 约 33K 字符，因超 MICROCOMPACT_HARD_MAX(12000) 触发
        // hard_truncate_tool_output 保留 头 max/2 + 尾 max/4，中间 29006 字符被丢——
        // 丢掉的正好是 explore-2/3/4 的全部结论。头部声明"4 个任务 4 成功"、
        // 尾部【汇总】也是 4 成功，主体却只剩 explore-1，形成自相矛盾的输出。
        // 根因是本名单覆盖了全部"结构化单次输出"工具，唯独漏了"结构化聚合输出"，
        // 使子代理的高成本产出被当作普通命令输出按字节裁剪，投入产出严重倒挂。
        // 聚合结果本身已由 agent.rs 的 SUBAGENT_OUTPUT_MAX_CHARS 做分任务截断，
        // 上层只需按真实预算（max_tool_result_chars = 30K~80K）兜底，无需在此压缩。
        SUBAGENT_BATCH_MARKER,
    ];

    /// R32 检查工具输出是否应该跳过所有优化/截断
    fn should_skip_tool_output_processing(text: &str) -> bool {
        for marker in Self::TOOL_OUTPUT_SKIP_MARKERS {
            if text.contains(marker) {
                return true;
            }
        }
        false
    }

    pub fn apply_tool_result_budget(
        messages: &mut [ChatMessage],
        max_result_bytes: usize,
    ) -> usize {
        let mut total_truncated = 0;
        for msg in messages.iter_mut() {
            if msg.role == "tool" {
                let text = msg.content.as_text();

                // R32 硬保障：结构化工具输出（read_file / file_index 等）
                // 带 skip markers，完全跳过 optimize 和截断。
                // 这些输出格式已紧凑，且 LLM 依赖 META 里的 total_lines / status
                // 判断文件完整性，一旦优化丢失这些信息就会重复 read_file。
                if Self::should_skip_tool_output_processing(&text) {
                    continue;
                }

                // v1.0.402 缓存修复：已被本层截断过的消息必须字节冻结。旧实现
                // 不识别自身截断标记，而截断后总长度 = 切点 + 标记长度（中文标记
                // 上百字节）必然再次 > max_result_bytes，导致每轮构建都重新截断：
                // 切点逐轮前移（真实内容被持续侵蚀）、标记中的字节数逐轮变化，
                // 该历史消息字节每轮都变 → 其之后全部历史的 provider 前缀缓存
                // （DeepSeek/Qwen/网关自动缓存）逐轮击穿。
                if text.contains(BUDGET_TRUNCATED_MARKER) {
                    continue;
                }

                // 关键修复：先优化工具结果格式，移除冗余的行号等格式信息
                // read_file 输出格式: "{:>6}\t{}" 每行带行号，占大量 token
                // 在截断前先清理这些冗余格式，有效降低 token 开销
                let optimized_text = Self::optimize_tool_result_content(&text);
                if optimized_text != text {
                    msg.content = MessageContent::text(optimized_text.clone());
                }

                let text = msg.content.as_text();
                if text.len() > max_result_bytes {
                    let original_len = text.len();
                    // v1.0.402：先按「预算 - 标记预留」切，保证拼接标记后的总长度
                    // 不超过预算，下一轮构建不会再次触发截断（幂等不动点）。
                    let marker_room = budget_truncation_marker_room(original_len, max_result_bytes);
                    let head_budget = max_result_bytes.saturating_sub(marker_room);
                    // 安全截断到字符边界（不切断 UTF-8 多字节字符）
                    let truncate_at = content_char_boundary(text.as_str(), head_budget);
                    let truncated = format!(
                        "{}\n\n{}原始 {} 字节, 显示 {} 字节]",
                        &text[..truncate_at],
                        BUDGET_TRUNCATED_MARKER,
                        original_len, // R7-BUG-010: 统一为字节语义
                        truncate_at   // R7-BUG-010: 统一为字节语义
                    );
                    // 真实预算（≥30K）下截断后总长必然 ≤ 预算，下一轮不再触发截断；
                    // 极小预算（仅单测/异常配置）下标记本身可能放不下，此时头部为空、
                    // 仅留标记，但含 BUDGET_TRUNCATED_MARKER 仍保证下一轮字节冻结。
                    total_truncated += original_len - truncated.len();
                    msg.content = MessageContent::text(truncated);
                }
            }
        }
        total_truncated
    }

    /// 优化工具结果内容，移除冗余的格式信息以节省 token
    ///
    /// 关键修复：read_file 等工具返回的内容包含大量格式信息（如行号），
    /// 这些信息对 LLM 理解内容没有帮助，但会占用大量 token。
    /// 通过在发送前清理这些格式，可以有效降低 token 开销，
    /// 避免因 token 过多导致 LLM 推理变慢（长考）。
    fn optimize_tool_result_content(text: &str) -> String {
        let mut result = text.to_string();

        // 优化1: 精简 FILE_READ_META 标记，只保留文件名和状态
        // 原始格式: [FILE_READ_META: file='xxx', total_lines=N, read_range=X-Y, status=COMPLETE/PARTIAL]
        // 优化为: [META: xxx, COMPLETE/PARTIAL]
        if result.contains("[FILE_READ_META:") {
            result = Self::recompile_file_read_meta(&result);
        }

        // 优化2: 移除行号前缀（read_file 格式: "     1\tcontent"）
        let lines: Vec<&str> = result.lines().collect();
        if lines.len() > 3 {
            let has_line_numbers = lines.iter().take(5).all(|line| {
                let trimmed = line.trim_start();
                trimmed
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false)
                    && line.contains('\t')
            });

            if has_line_numbers {
                let optimized: String = lines
                    .iter()
                    .map(|line| {
                        if let Some(pos) = line.find('\t') {
                            line[pos + 1..].to_string()
                        } else {
                            line.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");

                if optimized.len() < result.len() * 8 / 10 {
                    result = optimized;
                }
            }
        }

        // 优化3: 压缩连续空行为单个空行
        result = Self::collapse_blank_lines(&result);

        // 优化4: 移除 grep/search 结果中行号前缀（如 "src/main.rs:42: content" -> "src/main.rs: content"）
        // 但保留文件名中的冒号和行号信息对调试仍有价值，仅压缩格式
        result
    }

    fn recompile_file_read_meta(text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut remaining = text;
        while let Some(start) = remaining.find("[FILE_READ_META:") {
            result.push_str(&remaining[..start]);
            let after_start = &remaining[start + "[FILE_READ_META:".len()..];
            if let Some(end) = after_start.find(']') {
                let meta_content = &after_start[..end];
                let file = Self::extract_field(meta_content, "file");
                let status = Self::extract_field(meta_content, "status");
                match (file, status) {
                    (Some(f), Some(s)) => {
                        result.push_str(&format!("[META: {}, {}]", f, s));
                    }
                    _ => {
                        result.push_str("[META]");
                    }
                }
                remaining = &after_start[end + 1..];
            } else {
                result.push_str("[META]");
                remaining = after_start;
                break;
            }
        }
        result.push_str(remaining);
        result
    }

    fn extract_field(meta: &str, field: &str) -> Option<String> {
        let pattern = format!("{}='", field);
        if let Some(start) = meta.find(&pattern) {
            let start = start + pattern.len();
            if let Some(end) = meta[start..].find('\'') {
                return Some(meta[start..start + end].to_string());
            }
        }
        let pattern2 = format!("{}=", field);
        if let Some(start) = meta.find(&pattern2) {
            let start = start + pattern2.len();
            let end = meta[start..]
                .find([',', ' ', ']'])
                .unwrap_or(meta.len() - start);
            return Some(meta[start..start + end].to_string());
        }
        None
    }

    fn collapse_blank_lines(text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut prev_was_blank = false;
        for line in text.lines() {
            let is_blank = line.trim().is_empty();
            if is_blank {
                if !prev_was_blank {
                    result.push('\n');
                }
            } else {
                result.push_str(line);
                result.push('\n');
            }
            prev_was_blank = is_blank;
        }
        if result.ends_with('\n') {
            result.pop();
        }
        result
    }

    /// 第 2 层压缩：移除过时的中间历史消息
    ///
    /// 对标 Claude Code 的 snipCompactIfNeeded (query.ts:403)
    ///
    /// 策略：
    /// - 始终保留系统消息
    /// - 始终保留最近 N 条消息（N = keep_recent_count）
    /// - 中间消息：保留用户消息的摘要，移除冗长的工具结果
    /// - 根据上下文压力等级返回对应的截断预算
    ///
    /// 借鉴 MiMo-Code overflow.ts 的 4 级 pressureLevel 策略：
    /// - pressure 0（<50%）：空闲，完全不裁剪历史消息
    /// - pressure 1（50-70%）：轻度，只裁剪明显冗余的历史消息
    /// - pressure 2（70-85%）：中度，积极裁剪 user/assistant/tool 历史
    /// - pressure 3（>85%）：紧急，最激进裁剪，只保留最关键信息
    ///
    /// 返回 (user_truncate, assistant_truncate, tool_truncate) 字符数上限
    fn pressure_trim_budget(pressure: u8) -> (usize, usize, usize) {
        match pressure {
            0 => (usize::MAX, usize::MAX, usize::MAX), // 空闲：不裁剪
            1 => (500, 300, 200),                      // 轻度
            2 => (300, 200, 150),                      // 中度
            _ => (150, 120, 80),                       // 紧急
        }
    }

    /// 根据当前上下文使用率计算压力等级
    ///
    /// 借鉴 MiMo-Code overflow.ts contextPressureLevel：
    /// - ratio < 0.50 → 0（空闲，不触发任何裁剪）
    /// - ratio < 0.70 → 1（轻度）
    /// - ratio < 0.85 → 2（中度）
    /// - ratio >= 0.85 → 3（紧急）
    fn compute_pressure_level(estimated_tokens: usize, total_capacity: usize) -> u8 {
        if total_capacity == 0 {
            return 0;
        }
        let ratio = estimated_tokens as f64 / total_capacity as f64;
        if ratio >= 0.85 {
            3
        } else if ratio >= 0.70 {
            2
        } else if ratio >= 0.50 {
            1
        } else {
            0
        }
    }

    /// 单行截断到 `cap` 字符（按字符边界，避免多字节 UTF-8 截断 panic）
    fn cap_line(line: &str, cap: usize) -> String {
        if line.chars().count() <= cap {
            line.to_string()
        } else {
            let cut: String = line.chars().take(cap).collect();
            format!("{}…", cut)
        }
    }

    /// 从一段助手陈述中摘出"发现/结论"类关键行，供上下文折叠时保留。
    ///
    /// 背景：折叠分支（见 `snip_compact_if_needed` 末尾）原本只保留 first/last
    /// 助手陈述，中间几十轮"发现 bug X / 根因 Y"的结论被整体丢弃，模型后续只能
    /// 重新推导同一结论（实测同一 bug 在 iter 34→49→70→71 被反复复述，最后陷入
    /// 反复 read_file_lines 的死循环）。此处把中间助手陈述里的关键行摘出来，
    /// 折叠时单独拼成清单保留。
    ///
    /// - 命中关键词的行原样保留（单行截断到 `FINDING_LINE_CAP`），单条消息最多
    ///   摘 `MAX_FINDINGS_PER_MESSAGE` 行，避免长报告把清单撑爆；
    /// - 一行都没命中时退回保留首个非空行，保证不空手。
    fn collect_findings(text: &str, out: &mut Vec<String>) {
        const KEYWORDS: &[&str] = &[
            "bug", "问题", "缺陷", "根因", "原因", "结论", "发现", "修复", "P0", "P1", "P2",
            "todo", "待办", "风险", "建议",
        ];
        const FINDING_LINE_CAP: usize = 160;
        const MAX_FINDINGS_PER_MESSAGE: usize = 8;

        let mut pushed = 0usize;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if KEYWORDS.iter().any(|k| lower.contains(k)) {
                out.push(Self::cap_line(trimmed, FINDING_LINE_CAP));
                pushed += 1;
                if pushed >= MAX_FINDINGS_PER_MESSAGE {
                    return;
                }
            }
        }
        if pushed == 0 {
            if let Some(first) = text.lines().find(|l| !l.trim().is_empty()) {
                out.push(Self::cap_line(first.trim(), FINDING_LINE_CAP));
            }
        }
    }

    pub fn snip_compact_if_needed(
        messages: &mut Vec<ChatMessage>,
        max_messages: usize,
        keep_recent_count: usize,
        pressure: u8,
    ) -> bool {
        if messages.len() <= max_messages {
            return false;
        }

        // pressure 0（< 50% 使用率）：完全不裁剪，返回 false
        if pressure == 0 {
            return false;
        }

        // pressure ≥ 2（≥ 70% 使用率）：strip reasoning_content（借鉴 MiMo stripNonEssential）
        // reasoning/thinking blocks 是模型的内部思考过程，对后续任务几乎无信息价值，
        // 但可能占用数万 token。在中等以上压力下主动清理，能显著释放上下文空间。
        // 这里直接对 messages 原地处理（还没 drain 分离），确保后面的 as_text() 不会带上它们。
        if pressure >= 2 {
            let stripped_reasoning: usize = messages
                .iter_mut()
                .filter(|m| m.role == "assistant" && m.reasoning_content.is_some())
                .map(|m| m.reasoning_content = None)
                .count();
            if stripped_reasoning > 0 {
                debug!(
                    "snip_compact: pressure={}，strip 了 {} 条 reasoning_content",
                    pressure, stripped_reasoning
                );
            }
        }

        // 根据压力等级获取截断预算（借鉴 MiMo-Code prune.ts 压力分级裁剪）
        // 用户消息永不截断，这里只返回 assistant / tool 的截断上限
        let (_user_limit, assistant_limit, tool_limit) = Self::pressure_trim_budget(pressure);

        // 先分离系统消息，再基于非系统消息的位置判断分界点
        // 修复：drain 后用原始索引判断会导致索引偏移，系统消息被提取后
        // 非系统消息的索引与原始索引不一致，可能错误分类
        let mut system_msgs = Vec::new();
        let mut middle_msgs = Vec::new();
        let mut recent_msgs = Vec::new();

        // 先分离系统消息
        let non_system: Vec<ChatMessage> = messages
            .drain(..)
            .filter(|m| {
                if m.role == "system" {
                    system_msgs.push(m.clone());
                    false
                } else {
                    true
                }
            })
            .collect();

        // 基于非系统消息的数量计算分界点
        let mut recent_start = non_system.len().saturating_sub(keep_recent_count);

        // 向后调整分界点，确保不在 assistant(tool_calls) 和 tool_result 之间切开
        // 否则会导致 API 400 错误：tool_calls 后缺少 tool messages
        while recent_start < non_system.len() {
            let msg = &non_system[recent_start];
            // 如果当前消息是 tool_result，向前查找是否有对应的 assistant(tool_calls)
            if msg.role == "tool" {
                // 向前看是否有 assistant 消息包含 tool_calls
                let mut found_assistant = false;
                for j in (0..recent_start).rev() {
                    let prev = &non_system[j];
                    if prev.role == "assistant" {
                        if let Some(ref tcs) = prev.tool_calls {
                            if tcs
                                .iter()
                                .any(|tc| msg.tool_call_id.as_deref() == Some(&tc.id))
                            {
                                // 找到了对应的 assistant，将分界点移到 assistant 之前
                                recent_start = j;
                                found_assistant = true;
                                break;
                            }
                        }
                        // 遇到不相关的 assistant，停止查找
                        break;
                    }
                    // 跳过连续的 tool_result（它们属于同一个 assistant）
                    // 遇到非 tool、非 assistant 的消息（如 user）时停止回溯
                    if prev.role != "tool" {
                        break;
                    }
                }
                if !found_assistant {
                    break;
                }
            } else {
                break;
            }
        }

        // 构建 tool_call_id → tool_name 映射表（借鉴 MiMo PRUNE_PROTECTED_TOOLS）
        // 让 tool 消息的 prune 能识别其来源工具，保护关键工具结果
        // R13-001 修复：原实现在下方 messages.drain(..) 之后从空的 messages 构建映射表，
        // 导致映射表恒为空，PRUNE_PROTECTED_TOOLS 保护在此处永不生效（关键工具结果被无差别截断）。
        // 故在 non_system 被 into_iter 消费前构建。
        let mut tool_call_name_map = std::collections::HashMap::new();
        for m in &non_system {
            if let Some(tcs) = &m.tool_calls {
                for tc in tcs {
                    tool_call_name_map.insert(tc.id.clone(), tc.function.name.clone());
                }
            }
        }

        for (i, msg) in non_system.into_iter().enumerate() {
            if i >= recent_start {
                recent_msgs.push(msg);
            } else {
                middle_msgs.push(msg);
            }
        }

        // PRUNE_MINIMUM_SAVED_CHARS：剪枝收益阈值检查
        // 借鉴 MiMo PRUNE_MINIMUM 思想：如果 middle 区域本身为空，
        // 没有可裁剪的中间内容，直接返回 false 跳过本轮压缩。
        // 实际字符收益判断较难提前准确估算（压缩规则复杂），
        // 保守起见只做空检查，让后面的压缩逻辑自行决定裁剪强度。
        if middle_msgs.is_empty() {
            return false;
        }

        // 压缩中间消息：完全保留文件读取结果，积极压缩其他消息
        let mut compressed_middle = Vec::new();
        let mut file_read_metas = Vec::new();
        let mut file_read_count = 0usize;
        const MAX_FULL_FILE_READS: usize = 10; // 最多保留 10 个完整的文件读取结果（原 5 对大型项目偏紧）

        // 收藏任务连续性关键信息，防止折叠时把用户指令与任务规划一并丢光
        //（"失忆"修复：此前折叠分支把所有 middle 消息替换为纯计数摘要，
        //  用户在上一轮给出的 P0/P1/P2 规划会被整体丢弃，导致下一轮"忘了任务"）
        let mut first_user_text: Option<String> = None; // 最早的根任务指令
        let mut last_user_text: Option<String> = None; // 最近的用户指令
        let mut first_assistant_text: Option<String> = None; // 最早助手陈述（通常是方案/规划）
        let mut last_assistant_text: Option<String> = None; // 最近助手陈述（通常是进度/总结）
                                                            // 折叠时用于保留"中间轮次的发现/结论"（详见 collect_findings 的说明）
        let mut middle_findings: Vec<String> = Vec::new();
        const COLLAPSE_FINDINGS_CAP: usize = 2000; // 结论清单总字符上限
        const COLLAPSE_KEEP_TEXT_CAP: usize = 900; // 每条在折叠摘要中保留的最大字符数

        // v1.0.495：子代理派发状态统计——必须在 `for msg in middle_msgs` 所有权转移循环
        // 之前完成（middle_msgs 会被 move），供下方折叠摘要头部引用。
        // 统计口径：middle_msgs 中 tool_call 名为 run_subagents_parallel 的 assistant
        // 消息数。为 0 说明折叠范围内从未实际派发子代理；>0 说明曾派发（不区分是否
        // 成功回填）。该值是稳定整数（对固定折叠区间而言不随每轮新增消息变化），
        // 写入摘要不破坏前缀缓存安全性。
        //
        // 2026-10-17 会话修复：同时收集这些调用的 tool_call id。折叠后
        // assistant(tool_calls) 消息本身被摘要替换，模型只剩「派发过 N 次」
        // 这句叙述、拿不到任何取回键，于是 read_tool_result 缺 id 失败、
        // 已回填的结论被弃用。聚合结果以 tc.id 为键存入 tool_result_store
        // （asynchronous completion 的 call_id 即 tc.id），因此把最近几个 id
        // 写进摘要即可恢复取回链路。只留最近 3 个，限制摘要体积；对固定折叠
        // 区间字节稳定。
        let mut folded_subagent_calls = 0usize;
        let mut folded_subagent_ids: Vec<String> = Vec::new();
        for m in &middle_msgs {
            if m.role != "assistant" {
                continue;
            }
            let Some(tcs) = m.tool_calls.as_ref() else {
                continue;
            };
            if !tcs
                .iter()
                .any(|tc| tc.function.name == "run_subagents_parallel")
            {
                continue;
            }
            folded_subagent_calls += 1;
            for tc in tcs
                .iter()
                .filter(|tc| tc.function.name == "run_subagents_parallel" && !tc.id.is_empty())
            {
                folded_subagent_ids.push(tc.id.clone());
            }
        }
        if folded_subagent_ids.len() > 3 {
            let excess = folded_subagent_ids.len() - 3;
            folded_subagent_ids.drain(..excess);
        }

        for msg in middle_msgs {
            match msg.role.as_str() {
                "user" => {
                    let user_raw = msg.content.as_text().to_string();
                    if first_user_text.is_none() {
                        first_user_text = Some(user_raw.clone());
                    }
                    last_user_text = Some(user_raw);
                    // 用户指令完整保留（永不截断）。用户消息是任务意图的唯一来源，
                    // 一旦截断丢失，模型就忘了"P0/P1/P2 共 32 个问题"这种关键清单，
                    // 后续指令都会跑偏。assistant/tool 消息可按压力裁剪，但用户消息不可。
                    compressed_middle.push(msg);
                }
                "assistant" => {
                    // 调用 todo_write / plan 等关键状态工具的消息完整保留
                    // 因为 tool_calls arguments 里包含了完整的 todo 列表 JSON
                    let has_critical_tool_call = msg.tool_calls.as_ref().is_some_and(|tcs| {
                        tcs.iter().any(|tc| {
                            let name = tc.function.name.as_str();
                            name == "todo_write" || name == "plan_mode" || name == "task_write"
                        })
                    });
                    if has_critical_tool_call {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 助手消息压缩到压力对应的字符上限
                    let text = msg.content.as_text();
                    if text.contains(ASSISTANT_SUMMARIZED_MARKER) {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 字节冻结：已是 `[摘要] …` 产物的消息不再二次摘要。
                    // 否则压力等级收紧（assistant_limit 300→200→120）会对同一条
                    // 消息反复重写，历史中部字节变动击穿其后全部前缀缓存。
                    if !text.trim().is_empty() {
                        let t = text.to_string();
                        if first_assistant_text.is_none() {
                            first_assistant_text = Some(t.clone());
                        }
                        last_assistant_text = Some(t);
                        // 折叠时只保留 first/last 助手陈述会丢掉中间轮次的结论，
                        // 导致模型重新推导同一结论；这里顺手把关键行摘出来备用。
                        Self::collect_findings(&text, &mut middle_findings);
                    }
                    if text.len() > assistant_limit {
                        let truncate_at = content_char_boundary(&text, assistant_limit);
                        compressed_middle.push(ChatMessage {
                            content: MessageContent::text(format!(
                                "[摘要] {}...",
                                &text[..truncate_at]
                            )),
                            ..msg
                        });
                    } else {
                        compressed_middle.push(msg);
                    }
                }
                "tool" => {

                    // PRUNE_PROTECTED_TOOLS：关键工具结果永不裁剪（借鉴 MiMo prune.ts）
                    if let Some(tc_id) = &msg.tool_call_id {
                        if let Some(tool_name) = tool_call_name_map.get(tc_id) {
                            if PRUNE_PROTECTED_TOOLS.contains(&tool_name.as_str()) {
                                compressed_middle.push(msg);
                                continue;
                            }
                        }
                    }

                    let text = msg.content.as_text();

                    // 在压缩前收集原始的 FILE_READ_META 信息
                    if text.starts_with("[FILE_READ_META:") {
                        if let Some(meta_end) = text.find("]\n") {
                            file_read_metas.push(text[..=meta_end].to_string());
                        }
                    }

                    // 检查是否包含 FILE_READ_META 标记 - 智能保留文件读取结果
                    if text.starts_with("[FILE_READ_META:") {
                        file_read_count += 1;

                        if file_read_count <= MAX_FULL_FILE_READS {
                            // 前 N 个文件读取结果，根据大小决定保留策略
                            if let Some(meta_end) = text.find("]\n") {
                                let meta_section = &text[..=meta_end + 1];
                                let content_after_meta = &text[meta_section.len()..];
                                let total_len = content_after_meta.len();

                                // 对于 <= 100K 字符的文件，完全保留
                                // 对于更大的文件，保留头尾各 5000 字符
                                if total_len <= 100_000 {
                                    // 小型文件，完全保留
                                    compressed_middle.push(msg);
                                } else {
                                    // 大型文件，保留头尾
                                    let tail_len = std::cmp::min(5000, total_len / 4);
                                    let head_len = std::cmp::min(5000, total_len - tail_len);
                                    let head_truncate =
                                        content_char_boundary(content_after_meta, head_len);
                                    // 尾部起始索引必须回退到字符边界，否则 slice 会落在多字节 UTF-8 字符中间 panic
                                    let tail_start = content_after_meta
                                        .floor_char_boundary(total_len.saturating_sub(tail_len));

                                    compressed_middle.push(ChatMessage {
                                        content: MessageContent::text(format!(
                                            "[工具结果已压缩] {}{}\n...[中间 {} 字符已省略]...\n{}",
                                            meta_section,
                                            &content_after_meta[..head_truncate],
                                            total_len.saturating_sub(head_len + tail_len),
                                            &content_after_meta[tail_start..]
                                        )),
                                        ..msg
                                    });
                                }
                            } else {
                                compressed_middle.push(msg);
                            }
                        } else {
                            // 超过限制的文件读取结果，只保留 META 信息
                            if let Some(meta_end) = text.find("]\n") {
                                let meta_section = &text[..=meta_end + 1];
                                compressed_middle.push(ChatMessage {
                                    content: MessageContent::text(format!(
                                        "[工具结果已压缩] {}[该文件正文已因上下文压缩被省略：META 只代表「读过」，\
                                         不代表内容还在上下文里。确需原文请重新读取，\
                                         但不要重复读取相同的文件/相同的行范围]",
                                        meta_section
                                    )),
                                    ..msg
                                });
                            } else {
                                compressed_middle.push(ChatMessage {
                                    content: MessageContent::text(
                                            "[工具结果已压缩] [文件读取结果因上下文压缩被省略；确需原文请重新读取，但不要重复读取相同的行范围]",
                                        ),
                                    ..msg
                                });
                            }
                        }
                        continue;
                    }

                    // 关键状态类工具结果（todo/plan/task tree）完整保留
                    // 这些是任务进度的核心标记，不能截断
                    let is_critical_state = text.contains("任务列表已更新")
                        || (text.contains("[x]") && text.contains("[ ]"))
                        || text.contains("[PLAN]")
                        || text.contains("[TASK_TREE]");
                    if is_critical_state {
                        compressed_middle.push(msg);
                        continue;
                    }

                    // 非文件读取的工具结果截断到压力对应的字符上限
                    if text.contains(TOOL_COMPACTED_MARKER) {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 字节冻结：已是 `[工具结果已压缩]` 产物的不再二次截断
                    // （tool_limit 随压力 200→150→80 收紧，否则同一条结果被反复重写）
                    let truncate_at = content_char_boundary(&text, tool_limit);
                    compressed_middle.push(ChatMessage {
                        content: MessageContent::text(format!(
                            "[工具结果已压缩] {}",
                            &text[..truncate_at]
                        )),
                        ..msg
                    });
                }
                _ => compressed_middle.push(msg),
            }
        }

        // 如果中间消息仍然太多，只保留摘要
        if compressed_middle.len() > max_messages / 2 {
            // 【前缀缓存】摘要头部刻意不写「N 条用户消息 / M 条工具结果」这类精确计数：
            // 该计数每轮随新增消息递增，而折叠摘要位于历史前部，一旦数字变化，
            // 其后所有消息的前缀缓存全部作废（openai 协议对前缀字节零容忍）。
            // 改用定性的「已折叠」表述：信息量不减，字节跨轮稳定。
            let mut summary =
                String::from("[历史消息摘要: 中段消息已折叠, 保留关键结论与最近进展]");
            // v1.0.495：子代理派发状态声明——折叠摘要里若混杂了「子代理超时/轮询/回填」
            // 之类的历史叙述，模型容易泛化成「子代理结果已拿到、别再派」，从而在后续
            // 需要派发时只口头复述旧结论而不实际调用 run_subagents_parallel（会话
            // 2026-10-04 实测缺陷）。这里在摘要头部做一次明确的「派发状态」声明。
            // 统计量 folded_subagent_calls 已在 `for msg in middle_msgs` 所有权转移
            // 循环之前计算好（避免 E0382 borrow of moved value），此处直接引用。
            match folded_subagent_calls {
                0 => summary.push_str(
                    "\n[子代理派发状态: 折叠范围内从未调用 run_subagents_parallel。若后续任务需要并行探索，须重新实际派发，不要假定子代理结果已拿到。]",
                ),
                n => {
                    summary.push_str(&format!(
                        "\n[子代理派发状态: 折叠范围内曾调用 run_subagents_parallel 共 {n} 次。已回填的结论可复用；若需新的并行探索，须重新实际派发，不要假定此前的结果仍有效。]",
                    ));
                    // 2026-10-17 会话修复：给出可用的取回入口。原摘要只声明
                    // 「派发过 N 次」，折叠后既没有 id 也没有查询方式，模型只能
                    // 凭记忆复述或盲猜参数（会话实证：read_tool_result 只传
                    // intent 直接失败）。
                    if folded_subagent_ids.is_empty() {
                        summary.push_str(
                            "\n[子代理结果取回: 用 read_tool_result(tool_call_id=\"run_subagents_parallel\") 可读取最近批次的聚合结果或进度；参数名必须是 tool_call_id（或别名 id），不可省略。]",
                        );
                    } else {
                        summary.push_str(&format!(
                            "\n[子代理结果取回: 用 read_tool_result(tool_call_id=\"<id>\") 读取对应批次的完整聚合结果；可用 id: {}。参数名必须是 tool_call_id（或别名 id），不可省略；若 id 已失效，改用字面量 \"run_subagents_parallel\" 查询最近批次。]",
                            folded_subagent_ids.join(", ")
                        ));
                    }
                }
            }
            // "失忆"修复：折叠时保留用户指令与助手方案/进展，防止后续轮次丢失任务上下文
            // 恰好一条（first==last）时不重复输出
            let mut pushed_cap = |label: &str, text: &str| {
                if text.trim().is_empty() {
                    return;
                }
                let capped = if text.chars().count() > COLLAPSE_KEEP_TEXT_CAP {
                    let cut: String = text.chars().take(COLLAPSE_KEEP_TEXT_CAP).collect();
                    format!("{}…", cut)
                } else {
                    text.to_string()
                };
                summary.push('\n');
                summary.push_str(label);
                summary.push_str(":\n");
                summary.push_str(&capped);
                summary.push('\n');
            };
            // 方案/规划（最早助手陈述）通常承载 P0/P1/P2 等任务拆分，必须保留
            if let Some(ref a) = first_assistant_text {
                pushed_cap("[规划/方案（助手最早陈述）]", a);
            }
            // 根任务指令
            if let Some(ref u) = first_user_text {
                pushed_cap("[根任务（最早用户指令）]", u);
            }
            // 最近的进展/总结 + 最近用户指令（避免与上面重复输出）
            if let Some(ref a) = last_assistant_text {
                if Some(a) != first_assistant_text.as_ref() {
                    pushed_cap("[最近进展（助手最近陈述）]", a);
                }
            }
            if let Some(ref u) = last_user_text {
                if Some(u) != first_user_text.as_ref() {
                    pushed_cap("[最近用户指令]", u);
                }
            }
            // 中间轮次的发现/结论清单：不保留会让模型重新推导同一结论（死循环诱因之一）
            if !middle_findings.is_empty() {
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut listing = String::new();
                for finding in &middle_findings {
                    if !seen.insert(finding.as_str()) {
                        continue;
                    }
                    if listing.chars().count() + finding.chars().count() > COLLAPSE_FINDINGS_CAP {
                        break;
                    }
                    listing.push_str("- ");
                    listing.push_str(finding);
                    listing.push('\n');
                }
                if !listing.is_empty() {
                    summary.push_str(
                        "\n[历史发现/结论清单（来自已被折叠的中间轮次，可直接复用，不要重新推导）]\n",
                    );
                    summary.push_str(&listing);
                }
            }
            // 在摘要中保留文件读取元信息，防止 LLM 重复读取文件
            if !file_read_metas.is_empty() {
                summary.push_str("\n[文件读取记录]:\n");
                for meta in &file_read_metas {
                    summary.push_str(meta);
                    summary.push('\n');
                }
                summary.push_str(
                    "注意: 上述文件【读取过】，但其正文可能已被上下文压缩省略（META 只代表读过，\
                     不代表内容还在上下文里）。确需原文请直接重新读取，但不要重复读取相同的\
                     文件/相同的行范围；已经得出的结论请直接复用上方[历史发现/结论清单]，\
                     不要重新推导一遍。\n",
                );
            }
            compressed_middle = vec![ChatMessage::user(&summary)];
        } else if !file_read_metas.is_empty() {
            // 即使中间消息不太多，也将 META 信息汇总添加为一条元信息消息
            // 这样 LLM 有一个集中的文件读取记录
            let mut meta_summary = String::from("[文件读取记录汇总]:\n");
            for meta in &file_read_metas {
                meta_summary.push_str(meta);
                meta_summary.push('\n');
            }
            meta_summary.push_str(
                "注意: 上述文件【读取过】，但其正文可能已被上下文压缩省略（META 只代表读过，\
                 不代表内容还在上下文里）。确需原文请直接重新读取，但不要重复读取相同的\
                 文件/相同的行范围，也不要重复推导已经得出的结论。\n",
            );
            // 插入到中间消息的最前面
            compressed_middle.insert(0, ChatMessage::user(&meta_summary));
        }

        // 重新组装
        *messages = system_msgs;
        messages.extend(compressed_middle);
        messages.extend(recent_msgs);

        // 后置清理：移除压缩后产生的孤立 tool_result
        // 压缩可能删除了 assistant(tool_calls) 但保留了对应的 tool_result，
        // 导致 API 400 "tool role without previous assistant tool call"
        // 使用严格顺序检查（活跃集合），而非全局累积集合：
        // 遇到 assistant(tool_calls) 时重置集合并填入新 ID，遇到非 tool 消息时清空集合，
        // tool 消息响应后从集合中移除 ID。这能正确处理"被其他消息隔断的 tool 消息"。
        let mut active_tc_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut remove_indices: Vec<usize> = Vec::new();
        for (i, msg) in messages.iter().enumerate() {
            match msg.role.as_str() {
                "assistant" => {
                    if let Some(ref tcs) = msg.tool_calls {
                        if !tcs.is_empty() {
                            active_tc_ids.clear();
                            for tc in tcs {
                                active_tc_ids.insert(tc.id.clone());
                            }
                        } else {
                            active_tc_ids.clear();
                        }
                    } else {
                        active_tc_ids.clear();
                    }
                }
                "tool" => {
                    let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                    if !active_tc_ids.contains(tc_id) {
                        remove_indices.push(i);
                    } else {
                        active_tc_ids.remove(tc_id);
                    }
                }
                _ => {
                    active_tc_ids.clear();
                }
            }
        }
        for &i in remove_indices.iter().rev() {
            messages.remove(i);
        }

        // 后置清理2：为有 tool_calls 但缺少 tool_result 的 assistant 消息补占位
        let mut insert_pairs: Vec<(usize, String)> = Vec::new();
        for (i, msg) in messages.iter().enumerate() {
            if msg.role == "assistant" {
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        let has_result = messages[i + 1..]
                            .iter()
                            .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(&tc.id));
                        if !has_result {
                            insert_pairs.push((i + 1, tc.id.clone()));
                        }
                    }
                }
            }
        }
        for (pos, tc_id) in insert_pairs.into_iter().rev() {
            let pos = pos.min(messages.len());
            messages.insert(pos, ChatMessage::tool_result(&tc_id, "[工具调用未完成]"));
        }

        true
    }

    /// 第 3 层压缩：微压缩冗长的工具输出
    ///
    /// 对标 Claude Code 的 microcompactMessages (query.ts:414)
    ///
    /// 与第 1 层的区别：
    /// - 第 1 层是硬截断，简单粗暴
    /// - 第 3 层是智能压缩，保留关键信息
    ///
    /// 策略：
    /// - 搜索结果：只保留文件名和匹配行，移除上下文行
    /// - 文件内容：只保留函数签名和关键注释
    /// - 命令输出：只保留最后 N 行（通常包含结果）
    #[allow(clippy::ptr_arg)]
    pub fn microcompact_messages(messages: &mut Vec<ChatMessage>) -> usize {
        let mut total_saved = 0;

        for msg in messages.iter_mut() {
            if msg.role != "tool" {
                continue;
            }

            let text = msg.content.as_text();
            let original_len = text.len();
            if original_len < 1000 {
                continue; // 短结果不需要微压缩（原 2000 偏低，1000 覆盖中等长度工具输出）
            }

            let compacted = microcompact_tool_output(&text);
            if compacted.len() < original_len {
                total_saved += original_len - compacted.len();
                msg.content = MessageContent::text(compacted);
            }
        }

        total_saved
    }

    /// 获取当前 Token 使用比率
    pub fn usage_ratio(&self) -> f64 {
        let budget = self.builder.budget();
        // 防止 total_capacity 为 0 时产生 NaN 污染下游决策
        if budget.total_capacity == 0 {
            return 0.0;
        }
        budget.used as f64 / budget.total_capacity as f64
    }

    /// 基于模型 API 实际返回的本次推理输入 Token（prompt_tokens）计算上下文使用率。
    ///
    /// 背景：`budget.used` 仅是 PromptBuilder 内部静态部分的累计估算，在 Agent 循环中
    /// 各轮对话/工具结果直接追加到 `self.messages`，并不经过 builder，因此 `usage_ratio()`
    /// 长期停留在初始静态值（如 Ctx 恒为 1%~2%），与实际上下文占用严重不符。
    ///
    /// 此方法以模型真实报告的输入 Token 为基准，能如实反映多轮对话后上下文窗口的占用。
    pub fn usage_ratio_for_prompt(&self, prompt_tokens: usize) -> f64 {
        let budget = self.builder.budget();
        // 防止 total_capacity 为 0 时产生 NaN 污染下游决策
        if budget.total_capacity == 0 {
            return 0.0;
        }
        // 以 API 返回的实际输入 Token 为准，比内部估算更真实；
        // 个别模型可能返回异常小值，用当前内部用量做下限保护（不为 0）
        let used = prompt_tokens.max(budget.used);
        (used as f64 / budget.total_capacity as f64).clamp(0.0, 1.0)
    }

    /// 计算当前已使用的固定 token 数（系统提示词 + 项目指令等固定部分）
    ///
    /// 固定部分包括：系统指令、沙箱配置、开发者指令、项目指令、目录指令、
    /// Skills 元数据、活跃规则。这些部分不随对话变化。
    pub fn fixed_tokens_used(&self) -> usize {
        let mut total = 0;
        for msg in &self.builder.messages {
            match msg.source {
                MessageSource::System
                | MessageSource::Sandbox
                | MessageSource::Developer
                | MessageSource::Project
                | MessageSource::Directory
                | MessageSource::Skills
                | MessageSource::Rules => {
                    total += TokenCounter::count_tokens(&msg.content);
                }
                _ => {}
            }
        }
        total
    }

    /// 获取动态可用预算（对话历史 + 工具结果可用的共享池）
    ///
    /// 总预算 - 预留缓冲 - 已使用的固定部分 = 动态可用
    pub fn dynamic_budget_available(&self) -> usize {
        let fixed_used = self.fixed_tokens_used();
        self.builder.budget.available_dynamic_with_used(fixed_used)
    }

    /// 估算当前总 token 使用量（固定部分 + 动态部分）
    pub fn total_tokens_used(&self) -> usize {
        let mut total = self.fixed_tokens_used();
        for msg in &self.builder.messages {
            match msg.source {
                MessageSource::Conversation
                | MessageSource::User
                | MessageSource::ToolResult
                | MessageSource::Assistant => {
                    total += TokenCounter::count_tokens(&msg.content);
                }
                _ => {}
            }
        }
        total
    }

    /// 获取自动压缩阈值
    pub fn auto_compact_threshold(&self) -> f64 {
        self.auto_compact_threshold
    }

    /// 设置自动压缩阈值
    pub fn set_auto_compact_threshold(&mut self, threshold: f64) {
        self.auto_compact_threshold = threshold.clamp(0.5, 0.99);
    }

    /// 获取当前 Token 数（估算）
    pub fn current_tokens(&self) -> usize {
        self.builder.token_usage()
    }

    /// 执行自动压缩
    ///
    /// 1. 保存重要信息到长期记忆
    /// 2. 压缩对话历史
    /// 3. 更新 builder 内部状态
    /// 4. 返回压缩后的消息列表和压缩结果
    pub fn auto_compact(
        &mut self,
        messages: &[ChatMessage],
    ) -> (Vec<ChatMessage>, CompactionResult) {
        let tokens_before = self.current_tokens();
        let messages_before = messages.len();

        // 提取需要保存到长期记忆的重要信息
        let mut saved_to_memory = Vec::new();
        for msg in messages {
            if msg.role == "assistant" {
                let extracted = extract_assistant_info(&msg.content.as_text());
                for decision in extracted.decisions {
                    saved_to_memory.push(decision);
                }
            }
        }

        // 执行压缩
        let compressed = self.compact(messages);

        // 更新 builder 状态：清空旧消息，添加压缩后的消息
        self.builder.messages.clear();
        self.builder.budget.used = 0;

        // 添加压缩后的摘要作为系统消息
        if let Some(ref summary) = self.compacted_summary {
            let summary_tokens = TokenCounter::count_tokens(summary);
            self.builder.budget.used += summary_tokens;
            self.builder.messages.push(PromptMessage {
                role: "system".to_string(),
                content: format!(
                    // v1.0.394：与 LLM 压缩路径统一信封标记
                    "[已压缩历史摘要]\n{}\n\n（以上为已压缩的历史对话精要。以下紧跟的为保留的最近原始对话，请结合两者继续当前任务，不要重复询问已交代过的需求。）",
                    summary
                ),
                source: MessageSource::System,
                priority: 1,
            });
        }

        // 保留最近的消息（条数对齐配置的 keep_recent_count，而非硬编码 4）
        // 修复：将 tool 消息降级为 user 消息（加 [工具结果] 前缀），
        // 因为 PromptMessage 不存储 tool_call_id，转换后会产生孤立 tool 消息
        let recent_count = compressed
            .len()
            .min(self.builder.budget().keep_recent_count);
        for msg in compressed.iter().rev().take(recent_count).rev() {
            let tokens = TokenCounter::count_tokens(&msg.content.as_text());
            self.builder.budget.used += tokens;
            let (role, content, source) = if msg.role == "tool" {
                (
                    "user".to_string(),
                    format!("[工具结果] {}", msg.content.as_text()),
                    MessageSource::User,
                )
            } else {
                let source = match msg.role.as_str() {
                    "system" => MessageSource::System,
                    "user" => MessageSource::User,
                    "assistant" => MessageSource::Assistant,
                    _ => MessageSource::Conversation,
                };
                (msg.role.clone(), msg.content.as_text(), source)
            };
            self.builder.messages.push(PromptMessage {
                role,
                content,
                source,
                priority: 8,
            });
        }

        let tokens_after = self.current_tokens();

        // 计算压缩的对话轮数（非系统消息）
        let rounds_compacted = messages_before
            .saturating_sub(compressed.iter().filter(|m| m.role != "system").count());

        let result = CompactionResult {
            tokens_before,
            tokens_after,
            tokens_saved: tokens_before.saturating_sub(tokens_after),
            saved_to_memory,
            rounds_compacted,
        };

        (compressed, result)
    }

    /// 获取压缩后的消息列表（从 builder 中获取）
    ///
    /// 注意：PromptMessage 不包含 tool_calls/tool_call_id 字段，因此转换后的
    /// ChatMessage 会丢失工具调用配对信息。为避免产生孤立的 tool 消息
    /// （导致 API 400 "Message has tool role, but there was no previous
    /// assistant message with a tool call"），将 role="tool" 的消息转换为
    /// role="user" 消息并加 "[工具结果]" 前缀，保留内容的同时避免配对错误。
    pub fn compacted_messages(&self) -> Vec<ChatMessage> {
        self.builder
            .messages
            .iter()
            .map(|pm| {
                if pm.role == "tool" {
                    ChatMessage {
                        role: "user".to_string(),
                        content: MessageContent::text(format!("[工具结果] {}", pm.content)),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        reasoning_content: None,
                        timestamp_secs: None,
                    }
                } else {
                    ChatMessage {
                        role: pm.role.clone(),
                        content: MessageContent::text(pm.content.clone()),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        reasoning_content: None,
                        timestamp_secs: None,
                    }
                }
            })
            .collect()
    }

    /// 重置上下文管理器
    pub fn reset(&mut self) {
        self.builder.reset();
        self.compacted_summary = None;
        self.compaction_count = 0;
        self.summary_hierarchy.clear();
        self.session_summary = None;
    }

    /// 清除遗留的压缩摘要状态（保留 builder 对话本身）。
    ///
    /// R28-FIX(会话/任务隔离)：`compacted_summary` / `session_summary` 是会跨压缩、
    /// 并可能经会话持久化（from_parts/to_parts）残留的字段。若一个 GUI 新任务复用了
    /// 一个恢复的会话，其 compacted_summary 里装的是数小时前旧任务的摘要（例如用户
    /// 报告的"用 CLI 修改 readme 的总结"）。此时若本次压缩的 LLM 调用失败降级、未产出
    /// 新摘要，上层强制续行提醒会回退读取这个残留的旧摘要，模型便把它误当当前任务的
    /// 完成总结输出——"压缩后立即结束任务并输出无关总结"的根源。故每个新任务入口
    /// 必须清除之。
    pub fn clear_compaction_state(&mut self) {
        self.compacted_summary = None;
        self.compaction_count = 0;
        self.summary_hierarchy.clear();
        self.session_summary = None;
    }

    /// 直接对一段对话消息执行 LLM 语义压缩（供手动 /compact 在 Agent 非运行态调用）。
    ///
    /// 复用 [`ContextManager::compact_with_llm`] 压缩引擎，与运行中 Agent 的
    /// `step_compact` 走同一压缩路径，保证自动与手动压缩语义一致。
    /// 系统消息完整保留在最前，对话消息被 LLM 摘要替换为压缩后消息。
    ///
    /// # 返回
    /// 压缩摘要（`compacted_summary`）。若无需压缩（无对话消息/未生效）返回 `None`。
    pub async fn compact_conversation_direct(
        messages: &mut Vec<ChatMessage>,
        provider: &dyn ModelProvider,
        directives: &str,
    ) -> CoreResult<Option<String>> {
        let system_msgs: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| m.role == "system")
            .cloned()
            .collect();
        let conv: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system")
            .cloned()
            .collect();
        if conv.is_empty() {
            return Ok(None);
        }

        let budget = TokenBudget::for_model(provider.context_window());
        // 阈值设为 usize::MAX：逐条 add 时不触发内部自动压缩，
        // 统一由下方显式调用 compact_with_llm 一次性完成语义摘要。
        let mut ctx = ContextManager::new(budget, usize::MAX);
        for m in system_msgs.iter() {
            let _ = ctx.builder_mut().add_system_prompt(m.content.as_text());
        }
        for m in conv.iter() {
            match m.role.as_str() {
                "user" => {
                    let _ = ctx.builder_mut().add_user_message(m.content.as_text());
                }
                "assistant" => {
                    let _ = ctx.builder_mut().add_assistant_message(m.content.as_text());
                }
                "tool" | "tool_result" => {
                    let _ = ctx.builder_mut().add_tool_result(m.content.as_text());
                }
                _ => {
                    let _ = ctx.builder_mut().add_conversation(m.content.as_text());
                }
            }
        }

        // R27-FIX: 传入真实对话消息（与此前 compact_with_llm 签名变更保持一致），
        // 确保 LLM 摘要基于实际对话而非 builder 中的系统提示词。
        let (_llm_ok, llm_usage) = ctx
            .compact_with_llm(
                messages,
                provider,
                provider.default_model(),
                directives,
                None,
            )
            .await?;
        // v1.0.392：压缩调用同样计费，记入全局用量账本（此路径无 AgentLoop 归属）
        if let Some(u) = llm_usage {
            crate::agent::record_aux_usage(
                "compaction-direct",
                provider.default_model(),
                provider.provider_type(),
                &u,
            );
        }
        let compacted: Vec<ChatMessage> = ctx
            .compacted_messages()
            .into_iter()
            .filter(|m| m.role != "system")
            .collect();
        if compacted.is_empty() || compacted.len() >= conv.len() {
            return Ok(None);
        }

        let mut out = Vec::with_capacity(system_msgs.len() + compacted.len());
        out.extend(system_msgs);
        out.extend(compacted);
        *messages = out;
        Ok(ctx.compacted_summary.clone())
    }

    /// 使用 LLM 生成压缩摘要
    ///
    /// 参考 Claude Code 的上下文压缩：使用 LLM 摘要替代关键词匹配，
    /// 保留更多语义信息。如果模型不可用则降级到关键词压缩。
    ///
    /// # 返回
    /// - `Ok(true)`: LLM 语义摘要成功生成并生效
    /// - `Ok(false)`: 未能使用 LLM（无对话/降级到规则关键词压缩），返回给调用方以便记录准确诊断
    /// - `Err(e)`: provider 调用层出错
    ///
    /// Pi 式迭代式结构化 LLM compaction（严格参照 earendil-works/pi 的 generateSummary + completeSummarization）
    ///
    /// 与此前被 DISABLED 的版本的关键区别：
    /// 1. **固定结构化格式**（Goal / Constraints / Progress(Done/InProgress/Blocked) / Key Decisions / Next Steps / Critical Context），
    ///    而非让 LLM 自由发挥，避免 "compaction makes model dumber"。
    /// 2. **迭代式更新**：已有 previous summary 时，用 UPDATE_SUMMARIZATION_INSTRUCTIONS 提示 LLM
    ///    PRESERVE 所有旧内容 + ADD 新进度 + UPDATE Progress 分区，而非每次从零生成。
    /// 3. **summary 是独立的 LLM 请求**：把对话历史序列化为纯文本（role + content + tool_calls），
    ///    用 `<conversation>` 标签包裹，LLM 不会把它当作待继续的对话。
    /// 4. **安全检查**：finish_reason 不能是 length（摘要不完整），LLM 不能尝试调用 tool（summary 任务是纯文本生成）。
    /// 5. **经济性 token 预算**：max_tokens = min(0.8 * reserve, provider.max_output_tokens())。
    /// 6. **cacheRetention 概念**：compaction 是一次性请求，当前 sinocode provider 层还没独立 cacheRetention 选项，
    ///    但已通过独立的系统提示 + 单独的 user 消息确保其不与正常 agent run 的 prompt 结构重合。
    pub async fn compact_with_llm(
        &mut self,
        messages: &[ChatMessage],
        provider: &dyn ModelProvider,
        model: &str,
        directives: &str,
        // 保留在签名中以稳定调用方接口（压缩请求不传工具，强制纯文本输出）
        _tools: Option<&[ToolDefinition]>,
    ) -> CoreResult<(bool, Option<Usage>)> {
        // ── 1. 准备工作：提取待压缩消息 + 读取已有摘要（迭代式） ──
        // 过滤掉 system / fewshot / 已有的 summary 信封（避免递归嵌套）。
        // v1.0.394：信封统一为「[已压缩历史摘要]」，同时兼容旧版本残留的
        // 「[会话摘要]」「[压缩的对话摘要]」前缀。
        let is_summary_envelope = |s: &str| -> bool {
            s.contains("已压缩历史摘要")
                || s.starts_with("[会话摘要]")
                || s.starts_with("[压缩的对话摘要]")
        };
        let to_summarize: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| {
                m.role != "system"
                    && m.name.as_deref() != Some("fewshot")
                    && !matches!(m.content, MessageContent::Text(ref s) if is_summary_envelope(s))
            })
            .collect();

        if to_summarize.is_empty() {
            debug!("compact_with_llm: 无待压缩消息，跳过");
            return Ok((false, None));
        }

        let previous_summary = self
            .compacted_summary
            .clone()
            .filter(|s| !s.trim().is_empty());
        let is_incremental = previous_summary.is_some();

        // v1.0.414 S4：文件清单（对标 Pi compaction file-operations）。
        // 从待压缩消息程序化提取本轮 read_file / write_file / edit_file 路径，
        // 与旧摘要内嵌清单合并，实现跨压缩累积；清单不交给模型生成。
        let mut file_manifest =
            crate::file_manifest::FileManifest::parse_embedded(previous_summary.as_deref().unwrap_or(""));
        file_manifest.merge(crate::file_manifest::extract_from_messages(&to_summarize));

        debug!(
            "compact_with_llm: LLM 摘要启动, messages={}, is_incremental={}",
            to_summarize.len(),
            is_incremental
        );

        // ── 2. 序列化对话历史为纯文本（Pi 的 serializeConversation 等效） ──
        let conversation_text = Self::serialize_conversation_to_text(&to_summarize);

        // ── 3. 构建 prompt ──
        // Pi 的做法：独立的 LLM 请求 —— 系统提示 + 一条 user 消息
        // user 消息 = <conversation>历史</conversation> + (若增量) <previous-summary>旧摘要</previous-summary> + 指令
        let prompt_text = Self::build_compaction_prompt(
            &conversation_text,
            previous_summary.as_deref(),
            directives,
        );

        // ── 4. 计算 token 预算（Pi 的 0.8 * reserveTokens 等效） ──
        let capacity = self.builder.budget().total_capacity;
        let reserve_tokens: u32 = (capacity as f64 * 0.20) as u32; // 20% 预留（Pi 默认 16384 ≈ 0.08 * 200K）
                                                                   // v1.0.394：摘要输出绝对上限 6000 token。旧公式在 200K 窗口放行 32K，
                                                                   // 实测摘要膨胀到 9K-15K 字符、压缩后水位不降反升（22 连压的推手之一）。
        let max_tokens = std::cmp::min(
            std::cmp::min(
                (reserve_tokens as f64 * 0.80) as u32,
                COMPACTION_SUMMARY_MAX_TOKENS,
            ),
            provider.max_output_tokens(),
        );

        // ── 5. 发起 LLM 摘要请求 ──
        let summary_messages = vec![
            ChatMessage::system("You are a conversation summarizer. Your task is to create a structured context checkpoint summary that another LLM will use to continue the work. Output ONLY the structured summary, nothing else. Do NOT try to continue the conversation or call any tools."),
            ChatMessage::user(&prompt_text),
        ];

        let request = ChatRequest {
            model: model.to_string(),
            messages: summary_messages,
            tools: None, // 摘要任务严禁工具
            tool_choice: None,
            max_tokens: Some(max_tokens.max(512)),
            temperature: Some(0.0), // 摘要要稳定
            stream: None,
            stop: None,
            extended_thinking: None,
            cancel_token: None,
        };

        let response = match provider.chat(request).await {
            Ok(r) => r,
            Err(e) => {
                warn!("compact_with_llm: LLM 调用失败，回退规则式压缩: {}", e);
                self.compacted_summary = None;
                return Ok((false, None));
            }
        };

        // ── 6. 安全检查（Pi 的 getSummarizationFailure 等效） ──
        let choice = match response.choices.first() {
            Some(c) => c,
            None => {
                warn!("compact_with_llm: 空响应，回退规则式压缩");
                self.compacted_summary = None;
                return Ok((false, None));
            }
        };

        // 拒绝 finish_reason=length（Pi 明确拒绝 length stop）
        if choice.finish_reason == "length" {
            warn!(
                "compact_with_llm: 摘要 hit token cap (length stop, max_tokens={}), 拒绝不完整摘要",
                max_tokens
            );
            self.compacted_summary = None;
            return Ok((false, None));
        }

        // 拒绝 LLM 调用工具（Pi 检查 toolCall）
        let assistant_msg = &choice.message;
        match assistant_msg.content {
            MessageContent::Text(ref text) if !text.trim().is_empty() => {
                // OK
            }
            _ => {
                warn!("compact_with_llm: 摘要响应无有效文本");
                self.compacted_summary = None;
                return Ok((false, None));
            }
        }

        // ── 7. 保存摘要 + 调用 finalize_llm_compaction 做收尾 ──
        // v1.0.414 S4：先剥离模型模仿输出的 <read-files>/<modified-files>
        // 段（权威清单由程序追加），再为清单预留字符预算后做硬上限截断。
        let raw_summary = assistant_msg.content.as_text().trim().to_string();
        let manifest_suffix = file_manifest.render();
        let body_budget = COMPACTION_SUMMARY_MAX_CHARS
            .saturating_sub(manifest_suffix.chars().count() + 2);
        let mut summary_text = Self::cap_summary_text(
            crate::file_manifest::FileManifest::strip_embedded(&raw_summary),
            body_budget,
        );
        summary_text.push_str(&manifest_suffix);
        debug!(
            "compact_with_llm: LLM 摘要成功, chars={}, is_incremental={}, manifest(read={}, modified={})",
            summary_text.chars().count(),
            is_incremental,
            file_manifest.read.len(),
            file_manifest.modified.len(),
        );

        // finalize 内部会做：摘要 + 用户消息摘录 + verbatim tail 裁剪 + 重建 builder
        self.finalize_llm_compaction(messages, summary_text, is_incremental, None);

        // v1.0.392：回传本次压缩调用的真实 usage，供调用方计入任务统计/用量账本
        Ok((true, Some(response.usage)))
    }

    /// 序列化对话为纯文本（Pi 的 serializeConversation 等效）
    ///
    /// 把 ChatMessage 列表序列化为 LLM 能理解的文本，避免模型
    /// 把对话当作待继续的会话（compaction 是纯总结任务）。
    /// 同时保留足够的信息：role + content + tool_calls + tool_result。
    ///
    /// v1.0.394：① 剥离模型自产的 `<summary-start>` 进度摘要块——它们是模型
    /// 每轮自写的总结，确定性进度摘要已覆盖任务状态，喂给摘要器只会被逐字复述
    /// （实测摘要随 22 连压滚到 15K 字符）；② 单条消息字符上限，防止一条巨型
    /// 工具输出（网页/子代理报告）主导整篇摘要、撑爆 compaction 请求。
    fn serialize_conversation_to_text(messages: &[&ChatMessage]) -> String {
        let mut buf = String::new();
        for m in messages {
            buf.push_str(&match m.role.as_str() {
                "user" => {
                    let raw = m.content.as_text();
                    let text = Self::cap_serialized_text(&raw, COMPACTION_SERIALIZE_MSG_CAP_CHARS);
                    if text.trim().is_empty() {
                        continue;
                    }
                    format!("[USER]\n{}\n\n", text)
                }
                "assistant" => {
                    // 先剥自产摘要块，再做单条上限
                    let stripped = Self::strip_self_summary_blocks(&m.content.as_text());
                    let text =
                        Self::cap_serialized_text(&stripped, COMPACTION_SERIALIZE_MSG_CAP_CHARS);
                    // tool_calls 也序列化进去
                    let tool_calls_text: String = if let Some(ref tcs) = m.tool_calls {
                        tcs.iter()
                            .map(|tc| {
                                format!(
                                    "  TOOL_CALL: {} args={}",
                                    tc.function.name, tc.function.arguments
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        String::new()
                    };
                    if text.trim().is_empty() && tool_calls_text.is_empty() {
                        continue;
                    }
                    format!(
                        "[ASSISTANT]\n{}{}{}\n\n",
                        text,
                        if !tool_calls_text.is_empty() {
                            "\n"
                        } else {
                            ""
                        },
                        tool_calls_text
                    )
                }
                "tool" => {
                    let text = Self::cap_serialized_text(
                        &m.content.as_text(),
                        COMPACTION_SERIALIZE_MSG_CAP_CHARS,
                    );
                    let tool_name = m.name.as_deref().unwrap_or("unknown");
                    let tool_call_id = m.tool_call_id.as_deref().unwrap_or("");
                    format!(
                        "[TOOL_RESULT] (tool={}, call_id={})\n{}\n\n",
                        tool_name, tool_call_id, text
                    )
                }
                "system" => continue, // system prompt 不进入 compaction summary
                other => {
                    let text = Self::cap_serialized_text(
                        &m.content.as_text(),
                        COMPACTION_SERIALIZE_MSG_CAP_CHARS,
                    );
                    format!("[{}]\n{}\n\n", other.to_uppercase(), text)
                }
            });
        }
        buf.trim_end().to_string()
    }

    /// 剥离模型在自主循环中自产的 `<summary-start>..<summary-end>` 进度摘要块。
    /// 无结束标签的残留块（截断/中断）同样从头移除到文末。
    fn strip_self_summary_blocks(text: &str) -> String {
        const START: &str = "<summary-start>";
        const END_TAG: &str = "<summary-end>";
        if !text.contains(START) {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find(START) {
            out.push_str(&rest[..start]);
            let after = &rest[start + START.len()..];
            match after.find(END_TAG) {
                Some(end) => rest = &after[end + END_TAG.len()..],
                // 无闭合标签：块后内容全部丢弃（都是摘要正文）
                None => {
                    rest = "";
                    break;
                }
            }
        }
        out.push_str(rest);
        out.trim().to_string()
    }

    /// 单条消息字符上限：保留头部 3/4 + 尾部 1/4，中间以省略标记连接。
    fn cap_serialized_text(text: &str, max_chars: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max_chars {
            return text.to_string();
        }
        let head: String = chars[..max_chars * 3 / 4].iter().collect();
        let tail: String = chars[chars.len() - max_chars / 4..].iter().collect();
        format!(
            "{}\n[...单条消息超长，中段 {} 字符已在压缩输入阶段截断...]\n{}",
            head,
            chars.len() - max_chars,
            tail
        )
    }

    /// 摘要字符硬上限：尽量在换行（其次句末标点）边界截断。
    fn cap_summary_text(text: String, max_chars: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max_chars {
            return text;
        }
        let mut cut = max_chars;
        // 在末 400 字符窗口内找最后一个换行边界（注意按「字符」计数，
        // 不能用字节偏移——CJK 字符 3 字节会把 cut 推出 max_chars）。
        let window_start = max_chars.saturating_sub(400);
        let window: String = chars[window_start..max_chars].iter().collect();
        if let Some((byte_pos, _)) = window
            .char_indices()
            .rev()
            .find(|&(_, c)| c == '\n' || c == '\r')
        {
            let rel_chars = window[..byte_pos].chars().count();
            cut = window_start + rel_chars;
        }
        let mut out: String = chars[..cut].iter().collect();
        out.push_str("\n\n[注：摘要达字符上限，更早的细节已截断；需要时可从文件路径重新获取。]");
        out
    }

    /// 构建 compaction prompt（Pi 的 SUMMARIZATION_PROMPT / UPDATE_SUMMARIZATION_PROMPT 等效）
    ///
    /// 有 previous_summary 时用迭代式 UPDATE 指令，而非从零生成。
    fn build_compaction_prompt(
        conversation_text: &str,
        previous_summary: Option<&str>,
        directives: &str,
    ) -> String {
        let initial_prompt = r#"Create a structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or "(none)" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or "(none)" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages.

OUTPUT BUDGET (hard requirement):
- Write terse bullets, at most ~4000 Chinese characters total.
- NEVER paste file contents, code blocks, logs, HTML, or verbatim tool output. Reference them by path/name and state the key fact in one short line.
- Merge repeated actions (e.g. multiple file reads) into one bullet instead of listing each.
- If the previous summary already contains a detail, do not repeat it verbatim; keep at most one short mention."#;

        let update_prompt = r#"Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, and context from the new messages
- UPDATE the Progress section: move items from "In Progress" to "Done" when completed
- UPDATE "Next Steps" based on what was accomplished
- PRESERVE exact file paths, function names, and error messages
- If something is no longer relevant, you may remove it

Use this EXACT format:

## Goal
[Preserve existing goals, add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]

## Progress
### Done
- [x] [Include previously done items AND newly completed items]

### In Progress
- [ ] [Current work - update based on progress]

### Blocked
- [Current blockers - remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, add new if needed]

Keep each section concise. Preserve exact file paths, function names, and error messages.

OUTPUT BUDGET (hard requirement):
- Write terse bullets, at most ~4000 Chinese characters total.
- NEVER paste file contents, code blocks, logs, HTML, or verbatim tool output. Reference them by path/name and state the key fact in one short line.
- Merge repeated actions (e.g. multiple file reads) into one bullet instead of listing each.
- If the previous summary already contains a detail, do not repeat it verbatim; keep at most one short mention."#;

        let mut prompt = String::new();
        prompt.push_str(&format!(
            "<conversation>\n{}\n</conversation>\n\n",
            conversation_text
        ));

        if let Some(prev) = previous_summary {
            prompt.push_str(&format!(
                "<previous-summary>\n{}\n</previous-summary>\n\n",
                prev
            ));
            prompt.push_str(update_prompt);
        } else {
            prompt.push_str(initial_prompt);
        }

        if !directives.trim().is_empty() {
            prompt.push_str(&format!("\n\nAdditional focus: {}", directives.trim()));
        }

        prompt
    }

    /// P0-2b：尝试用预生成轮次摘要拼装压缩摘要（零 LLM 调用）
    ///
    /// 条件（全部满足才返回 Some）：
    /// 1. 存在预生成摘要，且水位线签名与当前消息列表匹配（未被重建/截断）；
    /// 2. 预生成摘要覆盖的源 token ≥ MIN_FOLD_TOKENS（经济性）；
    /// 3. 水位线之后、verbatim tail 之前的未覆盖中段足够小
    ///    （< TURN_DIGEST_MIN_TOKENS，否则值得回退 LLM 增量摘要）。
    ///
    /// 拼装结果 = 旧 compacted_summary（若有）+ 各轮预生成摘要，受
    /// PREPARED_DIGESTS_MAX_CHARS 上限约束（超限从最旧截断）。
    ///
    /// 目前仅单元测试覆盖（生产压缩走 LLM 管线），gated 到 cfg(test) 以消除
    /// 正常构建的 dead_code 警告。
    #[cfg(test)]
    fn assemble_prepared_digest_summary(&self, messages: &[ChatMessage]) -> Option<String> {
        let non_system: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
            .collect();
        let mut store = self.prepared_digests.lock().ok()?;
        if store.digests.is_empty() {
            return None;
        }
        let (_, w) = self.validate_digest_watermark(&mut store, &non_system);
        if w == 0 {
            return None;
        }

        // 经济性：预生成摘要覆盖的源 token 总量
        let covered_tokens: usize = store.digests.iter().map(|d| d.source_tokens).sum();
        if covered_tokens < MIN_FOLD_TOKENS {
            return None;
        }

        // verbatim tail 预算（v1.0.394：与 finalize_llm_compaction 一致，锚定阈值）
        let capacity = self.builder.budget().total_capacity;
        let threshold = self.builder.compaction_threshold().min(capacity);
        let tail_budget_tokens = ((threshold as f64 * RECENT_TAIL_THRESHOLD_RATIO) as usize)
            .clamp(RECENT_TAIL_MIN_TOKENS, RECENT_TAIL_MAX_TOKENS);

        // 倒序累积确定 tail 起点（近似 finalize 的选择逻辑）
        let mut accumulated = 0usize;
        let mut tail_from = non_system.len();
        for (i, m) in non_system.iter().enumerate().rev() {
            accumulated += estimate_message_tokens_approx(m);
            tail_from = i;
            if accumulated >= tail_budget_tokens {
                break;
            }
        }

        // 未覆盖中段：水位线之后、tail 之前
        let middle_tokens: usize = if w < tail_from {
            non_system[w..tail_from]
                .iter()
                .map(|m| estimate_message_tokens_approx(m))
                .sum()
        } else {
            0
        };
        if middle_tokens >= TURN_DIGEST_MIN_TOKENS {
            debug!(
                "assemble_prepared_digest_summary: 未覆盖中段约 {} token 过大，回退 LLM 摘要",
                middle_tokens
            );
            return None;
        }

        // 拼装：旧摘要（若有）+ 各轮预生成摘要
        let mut parts: Vec<String> = Vec::new();
        if let Some(prev) = self
            .compacted_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            parts.push(prev.to_string());
        }
        parts.extend(store.digests.iter().map(|d| d.summary.clone()));
        let mut merged = parts.join("\n\n");
        if merged.chars().count() > PREPARED_DIGESTS_MAX_CHARS {
            let total = merged.chars().count();
            let keep: String = merged
                .chars()
                .skip(total - PREPARED_DIGESTS_MAX_CHARS)
                .collect();
            merged = format!("[更早的预生成摘要已因体积上限截断]\n{}", keep);
        }
        Some(merged)
    }

    /// 压缩收尾：系统消息 + token 预算制 verbatim tail + 重建 builder
    ///
    /// 从 compact_with_llm 提取，LLM 摘要路径与预生成摘要快路径共用。
    fn finalize_llm_compaction(
        &mut self,
        messages: &[ChatMessage],
        summary: String,
        incremental: bool,
        summary_msg_pos: Option<usize>,
    ) {
        // 用户消息硬保证段（确定性追加，不依赖 LLM 自觉）
        let mut summary = summary;
        {
            const RECENT_USER_KEEP: usize = 3;
            const RECENT_USER_CHARS: usize = 500;
            const OLD_USER_CHARS: usize = 200;
            const MAX_USER_MSGS: usize = 30;
            const MAX_SECTION_CHARS: usize = 6_000;

            let mut user_msgs: Vec<String> = messages
                .iter()
                .filter(|m| m.role == "user" && m.name.as_deref() != Some("fewshot"))
                .map(|m| m.content.as_text())
                .filter(|t| !t.trim().is_empty())
                .collect();

            if !user_msgs.is_empty() {
                if incremental {
                    if summary_msg_pos.is_some() {
                        let keep = MAX_USER_MSGS.min(10);
                        if user_msgs.len() > keep {
                            let skip = user_msgs.len() - keep;
                            user_msgs.drain(0..skip);
                        }
                    }
                } else if user_msgs.len() > MAX_USER_MSGS {
                    let skip = user_msgs.len() - MAX_USER_MSGS;
                    user_msgs.drain(0..skip);
                }

                let n = user_msgs.len();
                let mut section = String::from(
                    "\n\n<user-messages>\n以下为本会话中用户消息的原文摘录（确定性保留，防止摘要遗漏用户意图）：\n",
                );
                let mut budget_used = section.chars().count();
                let mut dropped_oldest = 0usize;
                for (idx, msg_text) in user_msgs.iter().enumerate() {
                    let max_chars = if n - idx <= RECENT_USER_KEEP {
                        RECENT_USER_CHARS
                    } else {
                        OLD_USER_CHARS
                    };
                    let snippet: String = msg_text.trim().chars().take(max_chars).collect();
                    let line_len = snippet.chars().count() + 24;
                    if budget_used + line_len > MAX_SECTION_CHARS {
                        dropped_oldest += 1;
                        continue;
                    }
                    budget_used += line_len;
                    section.push_str(&format!("<msg>「{}」</msg>\n", snippet));
                }
                if dropped_oldest > 0 {
                    section.push_str(&format!(
                        "<omitted>{} 条更早的用户消息因体积限制未摘录（要点已在上方摘要中）</omitted>\n",
                        dropped_oldest
                    ));
                }
                section.push_str("</user-messages>");
                summary.push_str(&section);
            }
        }

        // 保存系统消息（真实 ChatMessage，按 role 过滤）
        let system_messages: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| m.role == "system")
            .cloned()
            .collect();

        // =================================================================
        // 尾部保留按 token 预算（P1-1：窗口 16%，借鉴 Reasonix
        // recentTailBudgetRatio / pi keepRecentTokens / MiMo TAIL_BUDGET）
        //
        // 旧实现按固定条数（keep_recent_count=20）：重工具轮次会话中 20 条
        // 可能只有一轮（信息不足），轻聊天会话中 20 条又过长（浪费窗口）。
        // 新实现按 token 预算倒序累积，对齐工具调用配对边界，条数上限仍
        // 保留 keep_recent_count 作为护栏。
        // =================================================================
        let tail_budget_tokens = {
            // v1.0.394：预算锚定 compaction_threshold（旧锚定窗口容量 16%，
            // 100K 阈值下尾部就放 30K token，压缩后水位立刻再触 80% 再压缩线）。
            let capacity = self.builder.budget().total_capacity;
            let threshold = self.builder.compaction_threshold().min(capacity);
            ((threshold as f64 * RECENT_TAIL_THRESHOLD_RATIO) as usize)
                .clamp(RECENT_TAIL_MIN_TOKENS, RECENT_TAIL_MAX_TOKENS)
        };
        let recent_count_cap = self.builder.budget().keep_recent_count * 2;

        let non_system_msgs: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
            .collect();

        let mut accumulated = 0usize;
        let mut keep_from_idx = non_system_msgs.len();
        for (i, m) in non_system_msgs.iter().enumerate().rev() {
            accumulated += estimate_message_tokens_approx(m);
            if accumulated >= tail_budget_tokens {
                keep_from_idx = i;
                break;
            }
            keep_from_idx = i;
            if non_system_msgs.len() - i >= recent_count_cap {
                break; // 条数护栏
            }
        }

        // 对齐工具配对边界：若起点落在 tool 消息上，向前回退到对应
        // assistant(tool_calls)（避免孤立 tool result 导致 API 400）
        let mut aligned_idx = keep_from_idx;
        while aligned_idx > 0 && non_system_msgs[aligned_idx].role == "tool" {
            aligned_idx -= 1;
        }

        let mut recent: Vec<ChatMessage> = non_system_msgs
            [aligned_idx.min(non_system_msgs.len())..]
            .iter()
            .map(|m| (*m).clone())
            .collect();

        // 最近 3 个工具结果完整保留判定
        let tool_positions: Vec<usize> = recent
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "tool")
            .map(|(i, _)| i)
            .collect();
        let recent_full_tools: std::collections::HashSet<usize> =
            tool_positions.iter().rev().take(3).copied().collect();

        // 保留段旧工具结果收缩：更早的大型工具结果替换为省略占位
        // v1.0.394：8000→3000 字符；文案不再鼓励模型立即重新调用工具
        // （今晚会话 registry.rs 被反复重读 6 次，正是旧文案诱导的重读空转）。
        const TAIL_TOOL_RESULT_SHRINK_CHARS: usize = 3_000;
        for (idx, msg) in recent.iter_mut().enumerate() {
            if msg.role != "tool" {
                continue;
            }
            if recent_full_tools.contains(&idx) {
                continue;
            }
            let content = msg.content.as_text();
            if content.len() > TAIL_TOOL_RESULT_SHRINK_CHARS {
                let tool_name = msg.name.clone().unwrap_or_else(|| "工具".to_string());
                msg.content = MessageContent::text(format!(
                    "[早期工具结果已省略（{} 字符，工具 {}）：仅当后续确实缺少其中具体细节时才重新获取，请勿仅凭省略标记重复调用。]",
                    content.len(),
                    tool_name
                ));
            }
        }

        // 将 recent 中孤立的 ToolResult 降级为 user 消息（避免 API 400）
        for msg in recent.iter_mut() {
            if msg.role == "tool" {
                let content = msg.content.as_text();
                msg.role = "user".to_string();
                msg.content = MessageContent::text(format!("[工具结果] {}", content));
                msg.tool_call_id = None;
                msg.tool_calls = None;
            }
        }

        // 保留段有界化（R39-FIX：防连续压缩循环；v1.0.394：临界状态改为有界豁免）
        const MAX_RECENT_MSG_CHARS: usize = 2_000;
        const MAX_RECENT_TOOL_CHARS: usize = 3_000;
        for (idx, msg) in recent.iter_mut().enumerate() {
            let content = msg.content.as_text();
            let is_critical_state = content.contains("任务列表已更新")
                || (content.contains("[x]") && content.contains("[ ]") && content.contains("[~]"))
                || content.contains("[PLAN]")
                || content.contains("[TASK_TREE]");
            // v1.0.394：旧实现对临界状态完全豁免，子代理报告只要含 [x]/[ ]/[~]
            // 标记即可无限驻留（实测单条数十 K token，是压缩后水位不降的主因之一）。
            // 改为有界豁免：状态消息给 4 倍常规上限，既保结构又封顶。
            let limit = match (
                is_critical_state,
                content.starts_with("[工具结果]") && recent_full_tools.contains(&idx),
            ) {
                (true, _) => CRITICAL_STATE_MSG_CHARS,
                (false, true) => MAX_RECENT_TOOL_CHARS,
                (false, false) => MAX_RECENT_MSG_CHARS,
            };
            if content.chars().count() > limit {
                let head: String = content.chars().take(limit * 3 / 4).collect();
                let tail_start = content.chars().count().saturating_sub(limit / 4);
                let tail: String = content.chars().skip(tail_start).collect();
                msg.content = MessageContent::text(format!(
                    "{}\n\n[...中段已截断以控制上下文，完整内容见会话摘要...]\n\n{}",
                    head, tail
                ));
            }
        }

        // v1.0.394：重建前做最后一道确定性达标——压缩后总水位（系统 + 摘要 +
        // 保留段）必须 ≤ 阈值 60%。LLM 摘要不听话、单条工具结果含临界标记
        // 等情况都由这里兜底，从结构上消灭「压完仍超阈值→立刻再压」的死循环。
        let post_target = {
            let capacity = self.builder.budget().total_capacity;
            let threshold = self.builder.compaction_threshold().min(capacity);
            threshold * POST_COMPACTION_TARGET_RATIO / 100
        };
        let system_est: usize = system_messages
            .iter()
            .map(|m| TokenCounter::count_tokens(&m.content.as_text()))
            .sum();
        let summary_est = TokenCounter::count_tokens(&summary);
        let recent_ceiling = post_target
            .saturating_sub(system_est + summary_est)
            .max(2_000);
        let enforce_report = Self::enforce_context_ceiling(&mut recent, recent_ceiling);
        if enforce_report.dropped_messages > 0 || enforce_report.truncated_messages > 0 {
            warn!(
                "LLM 压缩收尾确定性达标：丢弃 {} 条、截断/降级 {} 条，保留段天花板 {} token",
                enforce_report.dropped_messages, enforce_report.truncated_messages, recent_ceiling
            );
        }

        let messages_len_before = messages.len();

        // 用摘要替换历史消息
        self.builder.messages.clear();
        self.builder.budget.used = 0;

        // 恢复系统消息
        for msg in &system_messages {
            let content = msg.content.as_text();
            let tokens = TokenCounter::count_tokens(&content);
            self.builder.budget.used += tokens;
            self.builder.messages.push(PromptMessage {
                role: msg.role.clone(),
                content,
                source: MessageSource::System,
                priority: 0,
            });
        }

        // 插入摘要（含「已压缩历史 / 最近原始对话」边界说明）
        let summary_tokens = TokenCounter::count_tokens(&summary);
        self.builder.budget.used += summary_tokens;
        self.builder.messages.push(PromptMessage {
            role: "system".to_string(),
            content: format!(
                // v1.0.394：与规则压缩路径统一使用「[已压缩历史摘要]」标记，
                // 下次压缩的 to_summarize 过滤依赖该标记识别旧摘要信封。
                "[已压缩历史摘要]\n{}\n\n（以上为已压缩的历史对话精要。以下紧跟的为保留的最近原始对话，请结合两者继续当前任务，不要因摘要在前面而认为上下文已丢失，也不要重复询问已交代过的需求。\n\n**重要指令**：上下文压缩已完成，你必须继续执行之前的任务，**禁止使用 ask_user 工具**来询问用户选择技能、确认方案等，除非遇到真正需要用户决策的阻塞性问题（如缺少必要的凭据或权限）。）",
                summary
            ),
            source: MessageSource::System,
            priority: 1,
        });

        // 追加最近消息
        for msg in &recent {
            let content = msg.content.as_text();
            let tokens = TokenCounter::count_tokens(&content);
            self.builder.budget.used += tokens;
            self.builder.messages.push(PromptMessage {
                role: msg.role.clone(),
                content,
                source: if msg.role == "user" {
                    MessageSource::User
                } else {
                    MessageSource::Assistant
                },
                priority: 8,
            });
        }

        self.compaction_count += 1;
        self.compacted_summary = Some(summary.clone());

        // 压缩后消息列表被重建，预生成摘要水位线失效，重置（已消费进新摘要）
        self.reset_prepared_digests();

        // 多层级压缩：LLM 摘要也加入分层树
        self.summary_hierarchy.push(summary);
        if self.summary_hierarchy.len() >= self.session_summary_threshold {
            self.promote_to_session_summary();
        }

        debug!(
            "LLM 压缩完成 (第 {} 次), 消息数: {} → {}",
            self.compaction_count,
            messages_len_before,
            self.builder.messages.len()
        );
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// P0-2：后台生成缓存对齐的轮次摘要（借鉴 Reasonix 惰性增量折叠）
///
/// 请求形态与主请求共享同一消息前缀（原样重放 + 追加摘要指令），
/// provider 的 KV 前缀缓存可复用，边际成本很低。
/// C3：同时携带与主请求一致的工具 schema（对齐 Reasonix `summaryRequest`
/// 的 `Tools: schemas`），使压缩/摘要请求与主请求共享「系统 + 工具 + 消息」
/// 完整缓存前缀；若 provider 将工具计入前缀缓存（Anthropic 多断点 /
/// 部分 OpenAI 系），摘要调用同样命中缓存。
async fn generate_turn_digest(
    prefix: &[ChatMessage],
    provider: Arc<dyn ModelProvider>,
    model: &str,
    capacity: usize,
    tools: Option<&[ToolDefinition]>,
) -> CoreResult<String> {
    // 溢出保护：前缀超出窗口时从头部丢弃旧消息（保留最近部分）
    let mut prefix_vec: Vec<ChatMessage> = prefix.to_vec();
    loop {
        let estimated = ContextManager::estimate_messages_tokens(&prefix_vec);
        if capacity == 0 || estimated + 2_048 < capacity {
            break;
        }
        if prefix_vec.len() <= 2 {
            break;
        }
        prefix_vec.remove(0);
    }

    let instruction = "\
你是上下文压缩组件。你本条消息之前的全部消息（含系统提示与历史对话）是需要提取核心内容的原始对话。\
请压缩为一份结构化简报，供后续上下文压缩时作为预生成摘要使用。\
必须极度致密（删除寒暄与过程性叙述），逐字保留文件路径、函数名、命令、错误信息与用户约束。\
按以下结构输出（无内容的节约省）：
## 任务目标
## 关键事实与约束（用户明确提出的偏好/路径/版本/禁止事项）
## 已完成工作（工具+文件+结果要点）
## 关键决策与理由
## 错误与修复
## 下一步
只输出 Markdown 简报，不要调用工具，不要输出推理过程。";

    let mut req_messages = prefix_vec;
    req_messages.push(ChatMessage::user(instruction.to_string()));
    let mut request = sinocode_models::types::ChatRequest::new(model.to_string(), req_messages);
    request.max_tokens = Some(SUMMARY_OUTPUT_MAX_TOKENS);
    // C3：携带与主请求一致的工具 schema，共享完整缓存前缀
    if let Some(tools) = tools {
        if !tools.is_empty() && provider.supports_tools() {
            request.tools = Some(tools.to_vec());
        }
    }
    let response = provider
        .chat(request)
        .await
        .map_err(|e| CoreError::ModelError(format!("{}", e)))?;
    // v1.0.392：后台 turn digest 也是计费调用，记入全局用量账本
    // （spawn 任务脱离 AgentLoop，无法回写会话统计；至少保证仪表盘不漏账）
    crate::agent::record_aux_usage(
        "turn-digest",
        model,
        provider.provider_type(),
        &response.usage,
    );
    Ok(response
        .choices
        .into_iter()
        .next()
        .map(|c| c.message.content.as_text())
        .unwrap_or_default())
}

/// 压缩输入的高保真序列化（借鉴 pi `serializeConversation`）
///
/// 相比旧实现（每条消息一律截断 800 字符、tool_calls 完全丢失），本函数按角色
/// 差异化保留，最大化摘要输入的信息密度：
/// - 用户消息：高保真保留（≤4000 字符）——用户意图是压缩中最不可丢的信息
///   （Codex 对用户消息逐字保留 64K 预算；Claude Code 摘要 prompt 强制列出全部用户消息）
/// - 助手正文：≤2000 字符
/// - 助手 tool_calls：序列化为 `工具名(k=v, ...)` 紧凑格式（参数值截断），
///   让摘要模型能看到"做了什么操作、对哪个文件"，而不是只看到空壳文本
/// - 工具结果：≤2000 字符（pi 的 TOOL_RESULT_MAX_CHARS 标准）
/// - 关键状态消息（todo/plan/task tree）：完整保留不截断
/// - reasoning_content：不序列化（内部思考对续行任务无信息价值，且体积巨大）
///
/// 目前仅单元测试使用（生产压缩管线不再直接调用），gated 到 cfg(test)。
#[cfg(test)]
fn serialize_conversation_for_compaction(messages: &[&ChatMessage]) -> String {
    const USER_MSG_MAX_CHARS: usize = 4_000;
    const ASSISTANT_TEXT_MAX_CHARS: usize = 2_000;
    const TOOL_RESULT_MAX_CHARS: usize = 2_000;
    const TOOL_ARG_MAX_CHARS: usize = 200;
    const TOOL_ARGS_PER_CALL_MAX: usize = 5;

    let is_critical_state = |content: &str| {
        content.contains("任务列表已更新")
            || (content.contains("[x]") && content.contains("[ ]") && content.contains("[~]"))
            || content.contains("[PLAN]")
            || content.contains("[TASK_TREE]")
    };

    let truncate_chars = |s: &str, max: usize| -> String {
        if s.chars().count() <= max {
            s.to_string()
        } else {
            let cut: String = s.chars().take(max).collect();
            format!("{}…[已截断]", cut)
        }
    };

    // 将单个工具调用序列化为 `name(k=v, k2=v2)` 紧凑格式
    let format_tool_call = |name: &str, arguments: &str| -> String {
        let args_str = match serde_json::from_str::<serde_json::Value>(arguments) {
            Ok(serde_json::Value::Object(map)) => {
                let pairs: Vec<String> = map
                    .iter()
                    .take(TOOL_ARGS_PER_CALL_MAX)
                    .map(|(k, v)| {
                        let val_str = match v {
                            serde_json::Value::String(s) => truncate_chars(s, TOOL_ARG_MAX_CHARS),
                            other => truncate_chars(&other.to_string(), TOOL_ARG_MAX_CHARS),
                        };
                        format!("{}={}", k, val_str)
                    })
                    .collect();
                pairs.join(", ")
            }
            _ => truncate_chars(arguments, TOOL_ARG_MAX_CHARS),
        };
        format!("{}({})", name, args_str)
    };

    let mut parts: Vec<String> = Vec::new();

    for msg in messages {
        // 跳过 few-shot 教学示例（不属于真实对话）
        if msg.name.as_deref() == Some("fewshot") {
            continue;
        }
        let text = msg.content.as_text();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            // 空正文但含 tool_calls 的 assistant 消息仍需处理（见下方 assistant 分支）
            if msg.role != "assistant" || msg.tool_calls.is_none() {
                continue;
            }
        }

        match msg.role.as_str() {
            "user" => {
                if is_critical_state(trimmed) {
                    parts.push(format!("[User]: {}", trimmed));
                } else {
                    parts.push(format!(
                        "[User]: {}",
                        truncate_chars(trimmed, USER_MSG_MAX_CHARS)
                    ));
                }
            }
            "assistant" => {
                if !trimmed.is_empty() {
                    if is_critical_state(trimmed) {
                        parts.push(format!("[Assistant]: {}", trimmed));
                    } else {
                        parts.push(format!(
                            "[Assistant]: {}",
                            truncate_chars(trimmed, ASSISTANT_TEXT_MAX_CHARS)
                        ));
                    }
                }
                // 序列化 tool_calls（旧实现完全丢失此信息）
                if let Some(ref tool_calls) = msg.tool_calls {
                    if !tool_calls.is_empty() {
                        let calls: Vec<String> = tool_calls
                            .iter()
                            .map(|tc| format_tool_call(&tc.function.name, &tc.function.arguments))
                            .collect();
                        parts.push(format!("[Assistant 工具调用]: {}", calls.join("; ")));
                    }
                }
            }
            "tool" => {
                let name = msg.name.as_deref().unwrap_or("未知工具");
                if is_critical_state(trimmed) {
                    parts.push(format!("[工具结果 {}]: {}", name, trimmed));
                } else {
                    parts.push(format!(
                        "[工具结果 {}]: {}",
                        name,
                        truncate_chars(trimmed, TOOL_RESULT_MAX_CHARS)
                    ));
                }
            }
            _ => {
                // system 等其他角色：压缩输入只关心对话流，跳过
                continue;
            }
        }
    }

    parts.join("\n\n")
}

/// 从 assistant 消息中提取的信息
struct AssistantExtract {
    /// 已完成操作（动词开头的句子）
    actions: Vec<String>,
    /// 关键决策（选择、决定类句子）
    decisions: Vec<String>,
    /// 未命中动作/决策动词、但对理解上下文有价值的中文叙述碎片
    /// （按分号/冒号/句号切分后的句子，避免整段被截断成 200 字符而丢失推理链）
    narratives: Vec<String>,
}

/// 从 assistant 消息内容中提取操作描述和关键决策
///
/// 识别中文和英文的操作动词，将句子分类为"操作"或"决策"
fn extract_assistant_info(content: &str) -> AssistantExtract {
    let mut actions = Vec::new();
    let mut decisions = Vec::new();
    let mut narratives = Vec::new();

    // 操作动词（中文）：表示已完成的动作
    let action_verbs = [
        "读取了",
        "修改了",
        "创建了",
        "删除了",
        "添加了",
        "更新了",
        "修复了",
        "实现了",
        "重构了",
        "移动了",
        "重命名了",
        "安装了",
        "卸载了",
        "运行了",
        "测试了",
        "编译了",
        "部署了",
        "配置了",
        "初始化了",
        "写入了",
        "查看了",
        "分析了",
        "检查了",
        "验证了",
        "搜索了",
        "替换了",
        "插入",
        "追加",
    ];

    // 决策动词（中文）：表示选择和决定
    let decision_verbs = [
        "选择", "决定", "采用", "使用", "优先", "推荐", "Choose", "Decided", "Selected", "Opted",
    ];

    // 英文操作动词
    let action_verbs_en = [
        "Read",
        "Modified",
        "Created",
        "Deleted",
        "Added",
        "Updated",
        "Fixed",
        "Implemented",
        "Refactored",
        "Moved",
        "Renamed",
        "Installed",
        "Ran",
        "Tested",
        "Built",
        "Deployed",
        "Configured",
        "Wrote",
        "Analyzed",
        "Checked",
        "Verified",
        "Searched",
        "Replaced",
    ];

    // 按中文/英文句读分句处理（替代原按行处理）
    // 中文大模型常用"先…再…因此…"连句而非"- "列表，按行+动词前缀匹配会漏判，
    // 导致整段被截断成 200 字符；按句读切分后逐句分类，未命中的叙述碎片进 narratives 保留推理链。
    for sentence in split_sentences(content) {
        // 剥离行首列表/编号前缀
        let cleaned = sentence
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("+ ")
            .trim_start_matches("0. ")
            .trim_start_matches("1. ")
            .trim_start_matches("2. ")
            .trim_start_matches("3. ")
            .trim_start_matches("4. ")
            .trim_start_matches("5. ")
            .trim_start_matches("6. ")
            .trim_start_matches("7. ")
            .trim_start_matches("8. ")
            .trim_start_matches("9. ")
            .to_string();
        if cleaned.is_empty() {
            continue;
        }

        // 检查是否为操作描述
        let is_action = action_verbs.iter().any(|v| cleaned.starts_with(v))
            || action_verbs_en.iter().any(|v| {
                cleaned.starts_with(v)
                    || cleaned.starts_with(&format!("- {}", v))
                    || cleaned.starts_with(&format!("* {}", v))
            });

        // 检查是否为决策描述
        let is_decision = decision_verbs.iter().any(|v| cleaned.starts_with(v))
            || decision_verbs.iter().any(|v| {
                cleaned.starts_with(&format!("- {}", v)) || cleaned.starts_with(&format!("* {}", v))
            });

        if is_action {
            actions.push(cleaned);
        } else if is_decision {
            decisions.push(cleaned);
        } else if cleaned.chars().count() >= 6 {
            // 有实质内容的中文叙述碎片保存到 narratives，随后并入摘要，避免信息丢失
            narratives.push(cleaned);
        }
    }

    // 如果没有提取到任何结构化信息，将内容截断作为操作记录
    if actions.is_empty() && decisions.is_empty() && !content.trim().is_empty() {
        actions.push(truncate_str(content.trim(), 200));
    }

    AssistantExtract {
        actions,
        decisions,
        narratives,
    }
}

/// 按中英文句读标点切分句子，保留推理链碎片（替代整段截断，避免关键结论丢失）
///
/// 切分符：`；;。！？：:` 与换行。逗号不进切分符，避免把中文长句过度切碎。
fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if matches!(ch, '；' | ';' | '。' | '！' | '？' | '：' | ':' | '\n') {
            let s = current.trim().to_string();
            if !s.is_empty() {
                sentences.push(s);
            }
            current = String::new();
        }
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        sentences.push(tail);
    }
    sentences
}

/// 将字符串截断到指定字符数
fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

/// 转义 XML 特殊字符（借鉴 pi-app 的 escape_xml_attr，确保结构化标签内容安全）
///
/// 在 XML 结构化输出中，文本内容可能包含 `&`、`<`、`>`、`"`、`'` 等字符，
/// 必须转义为对应的 XML 实体，否则破坏 <tag> 结构并导致 LLM 解析错误。
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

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
fn contains_independent_status_code(haystack: &str, code: &str) -> bool {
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
fn soft_trim_tool_output(content: &str) -> String {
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
fn hard_truncate_tool_output(content: &str, max_chars: usize) -> String {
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
fn microcompact_tool_output(content: &str) -> String {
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

// =============================================================================
// Checkpoint 记忆系统
// =============================================================================
// 对标 MiMo-Code 的 checkpoint 记忆系统：
// - checkpoint.md：会话级检查点，记录关键决策和已完成操作
// - MEMORY.md：项目级持久记忆，跨会话保留
// - 压缩时自动生成 checkpoint
// - 上下文重建时注入 checkpoint + 保留尾部消息

/// Checkpoint 记忆的最大字符数
const CHECKPOINT_MAX_CHARS: usize = 8_000;
/// MEMORY.md 的最大字符数
const MEMORY_MAX_CHARS: usize = 10_000;

/// Checkpoint 记忆管理器
///
/// 管理项目级 `.sinocode/` 目录下的 checkpoint 和 memory 文件。
/// 在上下文压缩时自动生成 checkpoint 摘要，在上下文重建时注入。
pub struct CheckpointManager {
    /// 项目根目录
    project_root: PathBuf,
    /// `.sinocode/` 目录路径
    sinocode_dir: PathBuf,
}

impl CheckpointManager {
    /// 创建 CheckpointManager
    pub fn new(project_root: &Path) -> Self {
        let sinocode_dir = project_root.join(".sinocode");
        Self {
            project_root: project_root.to_path_buf(),
            sinocode_dir,
        }
    }

    /// 返回 `.sinocode/` 目录路径（用于日志输出）
    pub fn sinocode_dir(&self) -> &Path {
        &self.sinocode_dir
    }

    /// 返回项目根目录路径
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 确保 `.sinocode/` 目录存在
    fn ensure_dir(&self) -> CoreResult<()> {
        if !self.sinocode_dir.exists() {
            std::fs::create_dir_all(&self.sinocode_dir)?;
        }
        Ok(())
    }

    /// checkpoint.md 文件路径
    fn checkpoint_path(&self) -> PathBuf {
        self.sinocode_dir.join("checkpoint.md")
    }

    /// MEMORY.md 文件路径
    fn memory_path(&self) -> PathBuf {
        self.sinocode_dir.join("MEMORY.md")
    }

    /// 保存 checkpoint 内容
    ///
    /// 在上下文压缩时调用，将 LLM 生成的摘要写入 checkpoint.md
    pub fn save_checkpoint(&self, content: &str) -> CoreResult<()> {
        self.ensure_dir()?;
        let truncated = if content.len() > CHECKPOINT_MAX_CHARS {
            let cut = content_char_boundary(content, CHECKPOINT_MAX_CHARS);
            &content[..cut]
        } else {
            content
        };
        // R15-DEEP-029: 改用原子写入，避免写入过程中崩溃导致 checkpoint 损坏，
        // 下次会话恢复时上下文断裂。
        sinocode_tools::atomic_write_file_sync(&self.checkpoint_path(), truncated.as_bytes())?;
        debug!("Checkpoint 已保存 ({} 字符)", truncated.chars().count()); // R13-F15: 显示字符数而非字节数
        Ok(())
    }

    /// 加载 checkpoint 内容
    ///
    /// 在上下文重建时调用，返回 checkpoint.md 的内容
    pub fn load_checkpoint(&self) -> Option<String> {
        let path = self.checkpoint_path();
        match std::fs::read_to_string(&path) {
            Ok(content) if !content.trim().is_empty() => {
                let truncated = if content.len() > CHECKPOINT_MAX_CHARS {
                    let cut = content_char_boundary(&content, CHECKPOINT_MAX_CHARS);
                    content[..cut].to_string()
                } else {
                    content
                };
                Some(truncated)
            }
            _ => None,
        }
    }

    /// 追加内容到 MEMORY.md
    ///
    /// 将重要信息（用户偏好、关键决策等）追加到项目级持久记忆
    pub fn append_memory(&self, entry: &str) -> CoreResult<()> {
        self.ensure_dir()?;
        // R15-DEEP-030: 修复 load_memory 失败导致用户记忆被清空的严重 bug。
        // 原实现 load_memory().unwrap_or_default() 在文件读取失败（权限/IO 错误）时
        // 静默返回空字符串，随后整体写回会覆盖原有记忆，一次磁盘故障即清空用户全部记忆。
        // 修复：直接读取并区分"文件不存在"（正常，返回空）和"读取失败"（错误，向上传递）。
        let existing = match std::fs::read_to_string(self.memory_path()) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                tracing::error!(
                    "读取 MEMORY.md 失败 ({}): {}，拒绝写入以保护已有记忆",
                    self.memory_path().display(),
                    e
                );
                return Err(CoreError::IoError(e));
            }
        };
        let mut content = existing;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(entry);
        // 超限时截断，保留最新的内容
        if content.len() > MEMORY_MAX_CHARS {
            // 修复：直接切片 content[start..] 会因 start 不在 UTF-8 字符边界上而 panic。
            // 先用 floor_char_boundary 向前找到最近的字符边界，再切片。
            let mut start = content.len() - MEMORY_MAX_CHARS;
            // 向前扫描到字符边界（content[start..] 需要合法 UTF-8）
            while start < content.len() && !content.is_char_boundary(start) {
                start += 1;
            }
            // 进一步跳过可能的前半个换行符或残缺字符
            while start < content.len() && content.as_bytes().get(start) == Some(&b'\n') {
                start += 1;
            }
            content = format!("...[早期记忆已截断]...\n{}", &content[start..]);
        }
        // R15-DEEP-030: 改用原子写入，避免写入过程中崩溃导致 MEMORY.md 损坏。
        sinocode_tools::atomic_write_file_sync(&self.memory_path(), content.as_bytes())?;
        debug!("MEMORY.md 已追加 ({} 字符)", content.chars().count()); // R13-F15: 显示字符数而非字节数
        Ok(())
    }

    /// 加载 MEMORY.md 内容
    pub fn load_memory(&self) -> Option<String> {
        match std::fs::read_to_string(self.memory_path()) {
            Ok(content) if !content.trim().is_empty() => Some(content),
            Ok(_) => None, // 文件存在但为空
            Err(e) => {
                // R15-DEEP-030: 区分 NotFound（正常）和其他 IO 错误（应告警）
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        "读取 MEMORY.md 失败 ({}): {}",
                        self.memory_path().display(),
                        e
                    );
                }
                None
            }
        }
    }

    /// 构建上下文重建时注入的 checkpoint 段落
    ///
    /// 将 checkpoint.md + MEMORY.md 合并为一个系统提示段落
    pub fn build_rebuild_context(&self) -> Option<String> {
        let checkpoint = self.load_checkpoint();
        let memory = self.load_memory();

        match (checkpoint, memory) {
            (Some(cp), Some(mem)) => Some(format!(
                "--- 检查点记忆 ---\n\
                ## 会话检查点\n{cp}\n\n\
                ## 项目记忆\n{mem}"
            )),
            (Some(cp), None) => Some(format!("--- 检查点记忆 ---\n## 会话检查点\n{cp}")),
            (None, Some(mem)) => Some(format!("--- 检查点记忆 ---\n## 项目记忆\n{mem}")),
            (None, None) => None,
        }
    }

    /// 生成 checkpoint 摘要的提示词
    ///
    /// 返回让 LLM 生成 checkpoint 摘要的系统指令
    pub fn build_checkpoint_prompt(messages: &[ChatMessage]) -> String {
        let mut conversation_summary = String::new();
        let max_msgs = 30.min(messages.len());
        let start = messages.len().saturating_sub(max_msgs);
        for (i, msg) in messages[start..].iter().enumerate() {
            let role = match msg.role.as_str() {
                "user" => "用户",
                "assistant" => "助手",
                "tool" => "工具结果",
                "system" => "系统",
                _ => "未知",
            };
            let content = msg.content.as_text();
            let preview = if content.len() > 500 {
                format!("{}...", &content[..content_char_boundary(&content, 500)])
            } else {
                content.clone()
            };
            conversation_summary.push_str(&format!("{}. [{}] {}\n", i + 1, role, preview));
        }

        format!(
            "请分析以下对话历史，生成一份简洁的检查点摘要，用于上下文压缩后恢复关键信息。\n\n\
            对话历史（最近 {} 条）：\n{conversation_summary}\n\n\
            请按以下格式输出：\n\
            ## 已完成的操作\n\
            - 列出已完成的文件修改、命令执行等\n\n\
            ## 关键决策\n\
            - 列出用户的要求和你的实现选择\n\n\
            ## 待办事项\n\
            - 列出尚未完成的任务\n\n\
            ## 用户偏好\n\
            - 列出用户表达的特殊要求或偏好\n\n\
            要求：\n\
            1. 只记录重要信息，忽略无关细节\n\
            2. 用简洁的要点，不用长段落\n\
            3. 保持事实性，不要推测\n\
            4. 总长度不超过 2000 字符",
            max_msgs
        )
    }

    /// 清除 checkpoint（会话开始时可选调用）
    pub fn clear_checkpoint(&self) -> CoreResult<()> {
        let path = self.checkpoint_path();
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::ChatMessage;

    // =====================================================================
    // v2 压缩机制升级的单元测试
    // =====================================================================

    /// 高保真序列化：用户消息 / tool_calls / 工具结果按差异化预算保留
    #[test]
    fn test_serialize_conversation_basic_roles() {
        let messages = [
            ChatMessage::user("请帮我修复登录 bug"),
            ChatMessage {
                role: "assistant".to_string(),
                content: sinocode_models::types::MessageContent::text("我先查看相关文件"),
                tool_calls: Some(vec![sinocode_models::types::ToolCall {
                    id: "tc_1".to_string(),
                    call_type: "function".to_string(),
                    function: sinocode_models::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"file_path":"src/auth.rs"}"#.to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                timestamp_secs: None,
            },
            ChatMessage {
                role: "tool".to_string(),
                content: sinocode_models::types::MessageContent::text("fn login() -> Result"),
                tool_calls: None,
                tool_call_id: Some("tc_1".to_string()),
                name: Some("read_file".to_string()),
                reasoning_content: None,
                timestamp_secs: None,
            },
        ];

        let refs: Vec<&ChatMessage> = messages.iter().collect();
        let text = serialize_conversation_for_compaction(&refs);

        // 用户消息保留
        assert!(
            text.contains("请帮我修复登录 bug"),
            "用户消息应保留: {}",
            text
        );
        // tool_calls 序列化为紧凑格式（v2 关键改进：旧实现完全丢失）
        assert!(
            text.contains("read_file(file_path=src/auth.rs)"),
            "tool_calls 应序列化: {}",
            text
        );
        // 工具结果保留
        assert!(text.contains("fn login() -> Result"));
        // 助手正文保留
        assert!(text.contains("我先查看相关文件"));
    }

    /// 高保真序列化：长用户消息截断到 4000 字符，超长工具结果截断到 2000 字符
    #[test]
    fn test_serialize_conversation_truncation_budgets() {
        let long_user: String = "用".repeat(5_000);
        let long_tool: String = "x".repeat(3_000);

        let messages = [
            ChatMessage::user(&long_user),
            ChatMessage {
                role: "tool".to_string(),
                content: sinocode_models::types::MessageContent::text(long_tool),
                tool_calls: None,
                tool_call_id: None,
                name: Some("run_command".to_string()),
                reasoning_content: None,
                timestamp_secs: None,
            },
        ];
        let refs: Vec<&ChatMessage> = messages.iter().collect();
        let text = serialize_conversation_for_compaction(&refs);

        // 用户消息 4000 截断标记
        assert!(text.contains("…[已截断]"), "超长用户消息应有截断标记");
        // 工具结果 2000 截断
        assert!(
            !text.contains(&"x".repeat(2_100)),
            "超长工具结果应截断到 2000"
        );
    }

    /// 序列化：关键状态消息（todo/plan）完整保留不截断
    #[test]
    fn test_serialize_conversation_critical_state_kept_full() {
        let todo_content = format!("任务列表已更新\n{}", "[ ] 待办项".repeat(150));

        let messages = [ChatMessage::user(&todo_content)];
        let refs: Vec<&ChatMessage> = messages.iter().collect();
        let text = serialize_conversation_for_compaction(&refs);

        // 关键状态不应带截断标记（完整保留）
        assert!(!text.contains("…[已截断]"), "关键状态消息应完整保留");
        assert!(text.contains("任务列表已更新"));
    }

    /// 序列化：few-shot 示例被跳过
    #[test]
    fn test_serialize_conversation_skips_fewshot() {
        let messages = [
            ChatMessage {
                role: "user".to_string(),
                content: sinocode_models::types::MessageContent::text("fewshot 示例内容"),
                tool_calls: None,
                tool_call_id: None,
                name: Some("fewshot".to_string()),
                reasoning_content: None,
                timestamp_secs: None,
            },
            ChatMessage::user("真实用户消息"),
        ];
        let refs: Vec<&ChatMessage> = messages.iter().collect();
        let text = serialize_conversation_for_compaction(&refs);

        assert!(!text.contains("fewshot 示例内容"), "few-shot 应被跳过");
        assert!(text.contains("真实用户消息"));
    }

    #[test]
    fn test_token_budget_default() {
        let budget = TokenBudget::default();
        assert_eq!(budget.total_capacity, DEFAULT_TOKEN_BUDGET);
        assert!(budget.fixed_overhead() > 0);
        assert!(budget.available_dynamic() > 0);
    }

    #[test]
    fn test_token_estimation() {
        let text = "Hello, 你好！这是一个测试。";
        let tokens = TokenCounter::count_tokens(text);
        // 粗略估算：字符数 / 4
        assert!(tokens > 0);
    }

    #[test]
    fn test_prompt_builder_add_system() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 150_000);

        builder
            .add_system_prompt("You are a helpful assistant.".to_string())
            .unwrap();
        assert_eq!(builder.message_count(), 1);
        assert!(builder.token_usage() > 0);
    }

    /// 系统提示词必须包含「规划/分析前先探索项目」规则，
    /// 防止模型未读取项目文件就输出方案对比/推荐技术栈（回归测试）
    #[test]
    fn test_system_prompt_requires_exploration_before_planning() {
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("规划前先探索"),
            "系统提示词应包含「规划前先探索」规则"
        );
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("list_directory"),
            "系统提示词应要求先 list_directory 探索项目"
        );
    }

    /// 系统提示词必须要求编号列表每项独占一行（回归测试）
    #[test]
    fn test_system_prompt_requires_list_newline() {
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("列表每项独占一行"),
            "系统提示词应要求列表每项独占一行"
        );
    }

    /// 系统提示词必须包含「调用工具前先备齐全部必填参数」硬约束（回归测试）
    #[test]
    fn test_system_prompt_requires_all_required_args_before_tool_call() {
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("调用任何工具之前，必须先准备好该工具的全部必要参数"),
            "系统提示词应包含调用工具前必须备齐全部必填参数的硬约束"
        );
        // v1.0.478：该条作为「调用工具的铁律」之一列入「工具使用」段
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("调用工具的铁律"),
            "系统提示词应把工具调用规则显式标注为「调用工具的铁律」清单"
        );
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains("铁律 1｜先备齐必备参数再调用"),
            "备齐必备参数应是「调用工具的铁律」第 1 条"
        );
    }

    #[test]
    fn test_prompt_builder_ordering() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 150_000);

        // 按任意顺序添加
        builder.add_user_message("用户消息".to_string()).unwrap();
        builder.add_system_prompt("系统指令".to_string()).unwrap();
        builder
            .add_project_instructions("项目指令".to_string())
            .unwrap();

        // build() 应该按优先级排序
        let messages = builder.build();
        assert_eq!(messages[0].source, MessageSource::System);
        assert_eq!(messages[1].source, MessageSource::Project);
        assert_eq!(messages[2].source, MessageSource::User);
    }

    #[test]
    fn test_needs_compaction() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 100);

        // 添加大量内容触发压缩
        let large_text = "a".repeat(1000);
        builder.add_user_message(large_text).unwrap();
        assert!(builder.needs_compaction());
    }

    /// 回归测试：needs_compaction_for_messages 必须基于实际消息估算，
    /// 即使 budget.used 未被更新（模拟 Agent 循环直接操作 self.messages 的场景）
    #[test]
    fn test_needs_compaction_for_messages_uses_actual_messages() {
        let budget = TokenBudget::for_model(200_000);
        let ctx = ContextManager::new(budget.clone(), 150_000);

        // 少量消息：不触发压缩
        let small_messages = vec![
            ChatMessage::user("你好".to_string()),
            ChatMessage::assistant("你好，有什么可以帮你？".to_string()),
        ];
        assert!(!ctx.needs_compaction_for_messages(&small_messages));

        // 大量消息（估算 token 超过 150_000 阈值）：触发压缩
        // 即使 budget.used 仍为 0（模拟循环中未同步用量的场景）
        assert_eq!(ctx.token_usage(), 0, "前置条件：budget.used 未被更新");
        let big_text = "x".repeat(800_000);
        let big_messages = vec![ChatMessage::user(big_text)];
        assert!(
            ctx.needs_compaction_for_messages(&big_messages),
            "基于实际消息估算应触发压缩，即使 budget.used 为 0"
        );
    }

    /// few-shot 示例必须语言中立：不包含 Rust 特定文件名/命令/语法，
    /// 避免模型探索新项目时默认按 Rust 项目处理（回归测试）
    #[test]
    fn test_few_shot_messages_are_language_neutral() {
        let budget = TokenBudget::default();
        let builder = PromptBuilder::new(budget, 150_000);
        let messages = builder.build_few_shot_messages();
        // 精简后：2 个示例（读取编辑 + 并行搜索），每个示例 4-5 条消息，共 9 条
        assert!(
            messages.len() >= 6 && messages.len() <= 12,
            "few-shot 应包含精简后的消息（6-12 条），实际: {}",
            messages.len()
        );

        let joined: String = messages
            .iter()
            .map(|m| m.content.as_text())
            .collect::<Vec<_>>()
            .join("\n");

        // Rust 特定内容不应出现在 few-shot 示例中
        for banned in [
            "main.rs",
            "lib.rs",
            "cargo",
            "println",
            "*.rs",
            "parse_config",
            "tokio",
        ] {
            assert!(
                !joined.to_lowercase().contains(banned),
                "few-shot 不应包含 Rust 特定内容 '{}'，否则会诱导模型默认按 Rust 项目处理",
                banned
            );
        }

        // 语言中立示例应存在（文档编辑 + 通用配置搜索）
        assert!(
            joined.contains("docs/guide.md"),
            "应包含语言中立的文档编辑示例"
        );
        assert!(joined.contains("config.ini"), "应包含通用配置文件搜索示例");
    }

    /// v1.0.389 回归（会话污染根治）：few-shot 块必须自带"虚构示例"框架，
    /// 且每条示例 user 消息都带内联标记。
    ///
    /// 事故：9-25 08:03 新会话问"你现在用的模型名是啥"，模型答完模型名后继续输出
    /// "config 相关文件：src/config.ini …；包含 TODO 的代码行：src/config.ini:12 →
    /// TODO: 补充超时处理"——与示例 2 的假 tool_result 逐字吻合。根因是示例以真实
    /// user/assistant/tool 形态注入，新会话（compaction_count=0）又没有任何
    /// "这是示例"的说明。
    #[test]
    fn test_few_shot_messages_carry_fiction_frame() {
        let budget = TokenBudget::default();
        let builder = PromptBuilder::new(budget, 150_000);
        let messages = builder.build_few_shot_messages();

        // 块首框架：虚构声明 + 明确禁止
        let first = messages.first().expect("few-shot 不应为空");
        assert_eq!(first.role, "user", "块首框架应为 user 消息（紧随系统前缀）");
        let first_text = first.content.as_text();
        assert!(
            first_text.contains("虚构演示"),
            "块首必须声明内容为虚构: {}",
            first_text
        );
        assert!(
            first_text.contains("禁止执行"),
            "块首必须明确禁止执行示例: {}",
            first_text
        );
        assert!(
            first_text.contains("session-context"),
            "块首必须说明示例边界（其后带 session-context 的才是真实对话）: {}",
            first_text
        );

        // 每条示例 user 消息都带内联标记（即使框架消息被剥离也不会误读为真实请求）
        for m in messages.iter().filter(|m| m.role == "user") {
            let t = m.content.as_text();
            let is_frame = t.contains("【以下为工具调用格式示例");
            assert!(
                is_frame || t.contains("【示例·虚构】"),
                "示例 user 消息必须带内联虚构标记，实际开头: {}",
                t.chars().take(40).collect::<String>()
            );
        }

        // 全部消息都带 fewshot 标记：压缩摘要/会话序列化会据此跳过
        assert!(
            messages
                .iter()
                .all(|m| m.name.as_deref() == Some("fewshot")),
            "few-shot 块内所有消息都应带 name=fewshot"
        );
    }

    #[test]
    fn test_build_system_message_split_three_tiers() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 150_000);

        // 静态度：系统提示词 + 开发者指令 + 项目指令
        builder
            .add_system_prompt("你是 AI 助手".to_string())
            .unwrap();
        builder
            .add_developer_instructions("开发者指令".to_string())
            .unwrap();
        builder
            .add_project_instructions("项目指令".to_string())
            .unwrap();
        // 静态度：Skills 元数据（已前移）
        builder
            .add_skills_metadata("skills 元数据列表".to_string())
            .unwrap();
        // 半动态段：目录指令
        builder
            .add_directory_instructions("目录指令内容".to_string(), 0)
            .unwrap();
        // 动态段：活跃规则
        builder.add_rules("活跃规则内容".to_string()).unwrap();

        let (static_part, semi_part, dynamic_part) = builder.build_system_message_split();

        // 静态前缀包含系统/开发者/项目/Skills
        assert!(static_part.contains("你是 AI 助手"));
        assert!(static_part.contains("开发者指令"));
        assert!(static_part.contains("项目指令"));
        assert!(static_part.contains("skills 元数据列表"));
        // Skills 元数据已从动态段前移，动态段不应再包含
        assert!(!dynamic_part.contains("skills 元数据列表"));

        // 半动态中段包含目录指令
        assert!(semi_part.contains("目录指令内容"));

        // 动态后缀包含活跃规则
        assert!(dynamic_part.contains("活跃规则内容"));
    }

    // =========================================================================
    // 上下文压缩测试
    // =========================================================================

    #[test]
    fn test_compact_preserves_system_messages() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！有什么可以帮助你的？"),
            ChatMessage::user("帮我写代码"),
            ChatMessage::assistant("好的，我来帮你"),
            ChatMessage::user("继续"),
        ];

        let result = ctx.compact(&messages);

        // 系统消息应该保留
        assert!(result
            .iter()
            .any(|m| m.role == "system" && m.content.as_text() == "系统指令"));
        assert_eq!(ctx.compaction_count, 1);
    }

    #[test]
    fn test_compact_preserves_recent_messages() {
        // 显式使用较小的 keep_recent_count，使下方 9 条消息能触发压缩
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("第一条"),
            ChatMessage::assistant("回复1"),
            ChatMessage::user("第二条"),
            ChatMessage::assistant("回复2"),
            ChatMessage::user("第三条"),
            ChatMessage::assistant("回复3"),
            ChatMessage::user("第四条"),
            ChatMessage::assistant("回复4"),
            ChatMessage::user("最近的用户消息"),
            ChatMessage::assistant("最近的助手回复"),
        ];

        let result = ctx.compact(&messages);

        // 最近 4 条消息应该原样保留
        assert!(result
            .iter()
            .any(|m| m.content.as_text() == "最近的用户消息"));
        assert!(result
            .iter()
            .any(|m| m.content.as_text() == "最近的助手回复"));

        // 应该有摘要消息（XML 格式）
        assert!(result
            .iter()
            .any(|m| m.content.as_text().contains("<compaction")));
    }

    #[test]
    fn test_compact_no_compress_when_few_messages() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];

        let result = ctx.compact(&messages);

        // 消息少，不应生成摘要
        assert!(!result
            .iter()
            .any(|m| m.content.as_text().contains("<compaction")));
        // 原始消息应全部保留
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_compact_extracts_actions() {
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant(
                "读取了 src/main.rs，发现入口函数\n修改了 src/lib.rs，添加了新模块",
            ),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读一个"),
            ChatMessage::assistant("读取了 config.toml"),
            ChatMessage::user("完成"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let result = ctx.compact(&messages);

        // 摘要中应包含操作信息（XML 格式）
        let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;
        assert!(summary.contains("<actions>"));
    }

    #[test]
    fn test_compact_extracts_tool_summaries() {
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let mut tool_msg = ChatMessage::tool_result("call_1", "这是工具返回的很长很长的结果内容");
        tool_msg.name = Some("read_file".to_string());

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("读文件"),
            ChatMessage::assistant("我来读取文件"),
            tool_msg,
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("继续2"),
            ChatMessage::assistant("好的"),
        ];

        let result = ctx.compact(&messages);

        // 摘要中应包含工具调用摘要（XML 格式）
        let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;
        assert!(summary.contains("<tool_calls>"));
        assert!(summary.contains("read_file"));
    }

    #[test]
    fn test_extract_assistant_info_chinese() {
        let info = extract_assistant_info("读取了 src/main.rs\n修改了 src/lib.rs\n选择使用 tokio");
        assert!(info.actions.iter().any(|a| a.contains("读取了")));
        assert!(info.actions.iter().any(|a| a.contains("修改了")));
        assert!(info.decisions.iter().any(|d| d.contains("选择")));
    }

    #[test]
    fn test_extract_assistant_info_english() {
        let info =
            extract_assistant_info("Read the file\n- Modified the config\nDecided to use async");
        assert!(info.actions.iter().any(|a| a.contains("Read")));
        assert!(info.actions.iter().any(|a| a.contains("Modified")));
        assert!(info.decisions.iter().any(|d| d.contains("Decided")));
    }

    #[test]
    fn test_extract_assistant_info_fallback() {
        // 没有匹配动词时，整段内容截断作为操作
        let info = extract_assistant_info("这是一段普通文本，没有操作动词");
        assert_eq!(info.actions.len(), 1);
        assert!(info.decisions.is_empty());
    }

    #[test]
    fn test_truncate_str() {
        assert_eq!(truncate_str("hello", 10), "hello");
        assert_eq!(truncate_str("hello world", 5), "hello...");
        // 中文字符
        let long_chinese = "你好世界这是一段很长的中文文本";
        let result = truncate_str(long_chinese, 5);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_content_char_boundary_ascii() {
        // ASCII：每个字符 1 字节，boundary 等于 max_bytes
        assert_eq!(content_char_boundary("hello world", 5), 5);
        assert_eq!(
            &"hello world"[..content_char_boundary("hello world", 5)],
            "hello"
        );
    }

    #[test]
    fn test_content_char_boundary_chinese() {
        // 中文：每个字符 3 字节，截断到 4 字节应回退到 3 字节边界（1 个字符）
        let s = "你好世界";
        assert_eq!(s.len(), 12); // 4 个中文字符 = 12 字节
                                 // 截断到 4 字节 -> 回退到 3 字节（第一个字符后）
        assert_eq!(content_char_boundary(s, 4), 3);
        assert_eq!(&s[..content_char_boundary(s, 4)], "你");
        // 截断到 6 字节 -> 正好在字符边界
        assert_eq!(content_char_boundary(s, 6), 6);
        assert_eq!(&s[..content_char_boundary(s, 6)], "你好");
    }

    #[test]
    fn test_content_char_boundary_emoji() {
        // Emoji：每个 emoji 4 字节
        let s = "😀😁😂";
        assert_eq!(s.len(), 12); // 3 个 emoji = 12 字节
                                 // 截断到 5 字节 -> 回退到 4 字节（第一个 emoji 后）
        assert_eq!(content_char_boundary(s, 5), 4);
        assert_eq!(&s[..content_char_boundary(s, 5)], "😀");
    }

    #[test]
    fn test_content_char_boundary_no_truncation_needed() {
        // max_bytes >= len：返回完整长度
        assert_eq!(content_char_boundary("hello", 10), 5);
        assert_eq!(content_char_boundary("你好", 100), 6);
    }

    #[test]
    fn test_truncate_str_boundary_function() {
        // ASCII
        assert_eq!(truncate_str_boundary("hello world", 5), "hello");
        // 中文：不切坏多字节字符
        assert_eq!(truncate_str_boundary("你好世界", 7), "你好"); // 7 -> 6
                                                                  // 完整保留
        assert_eq!(truncate_str_boundary("hi", 100), "hi");
    }

    #[test]
    fn test_compaction_threshold_tokens() {
        // 200K * 0.80 = 160K
        assert_eq!(compaction_threshold_tokens(200_000), 160_000);
        // 100K * 0.80 = 80K
        assert_eq!(compaction_threshold_tokens(100_000), 80_000);
    }

    #[test]
    fn test_critical_threshold_tokens() {
        // 200K * 0.95 = 190K
        assert_eq!(critical_threshold_tokens(200_000), 190_000);
        // 100K * 0.95 = 95K
        assert_eq!(critical_threshold_tokens(100_000), 95_000);
    }

    #[test]
    fn test_approx_tokens_from_chars() {
        // 4000 字符 / 4 = 1000 tokens
        assert_eq!(approx_tokens_from_chars(4000), 1000);
        // 0 字符 = 0 tokens
        assert_eq!(approx_tokens_from_chars(0), 0);
        // 3 字符 = 0 tokens（整数除法）
        assert_eq!(approx_tokens_from_chars(3), 0);
    }

    #[test]
    fn test_token_budget_threshold_methods() {
        let mut budget = TokenBudget {
            used: 100_000,
            ..Default::default()
        };
        // 300K 容量，80% = 240K，95% = 285K
        assert!(!budget.is_compaction_threshold_reached());
        assert!(!budget.is_critical_threshold_reached());
        assert!(budget.usage_ratio() < 0.80);

        budget.used = 250_000;
        assert!(budget.is_compaction_threshold_reached());
        assert!(!budget.is_critical_threshold_reached());
        assert!(budget.usage_ratio() >= 0.80 && budget.usage_ratio() < 0.95);

        budget.used = 290_000;
        assert!(budget.is_compaction_threshold_reached());
        assert!(budget.is_critical_threshold_reached());
        assert!(budget.usage_ratio() >= 0.95);
    }

    #[test]
    fn test_safe_compaction_cutoff_keeps_tool_use_with_tool_result() {
        // 借鉴 jcode safe_cutoff_keeps_tool_use_with_tool_result
        // 保留段含 tool_result 时，其配对的 tool_use 必须也保留
        let tool_use = ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "read".to_string(),
                    arguments: "{\"file\":\"src/lib.rs\"}".to_string(),
                },
            }],
        );
        let tool_result = ChatMessage::tool_result("call_1", "ok");
        let messages = vec![
            ChatMessage::user("old"),
            tool_use,
            tool_result,
            ChatMessage::user("new"),
        ];
        // initial_cutoff=2 会把 tool_use 放入丢弃段，safe_compaction_cutoff 应回退到 1
        assert_eq!(safe_compaction_cutoff(&messages, 2), 1);
    }

    #[test]
    fn test_safe_compaction_cutoff_no_tool_messages() {
        // 无 tool 消息时，cutoff 不变
        let messages = vec![
            ChatMessage::user("a"),
            ChatMessage::assistant("b"),
            ChatMessage::user("c"),
            ChatMessage::assistant("d"),
        ];
        assert_eq!(safe_compaction_cutoff(&messages, 2), 2);
    }

    #[test]
    fn test_safe_compaction_cutoff_already_paired() {
        // tool_use 和 tool_result 都在保留段，cutoff 不变
        let tool_use = ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "read".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        );
        let tool_result = ChatMessage::tool_result("call_1", "ok");
        let messages = vec![
            ChatMessage::user("old"),
            ChatMessage::assistant("old reply"),
            tool_use,
            tool_result,
        ];
        // cutoff=2 保留 [tool_use, tool_result]，已配对，不变
        assert_eq!(safe_compaction_cutoff(&messages, 2), 2);
    }

    #[test]
    fn test_safe_compaction_cutoff_multiple_interleaved() {
        // 多个交错 tool_use/tool_result 对，全部需配对
        let tc = |id: &str| ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read".to_string(),
                arguments: "{}".to_string(),
            },
        };
        let messages = vec![
            ChatMessage::user("old1"),
            ChatMessage::assistant_with_tools("", vec![tc("c1")]),
            ChatMessage::tool_result("c1", "r1"),
            ChatMessage::assistant_with_tools("", vec![tc("c2")]),
            ChatMessage::tool_result("c2", "r2"),
            ChatMessage::user("new"),
        ];
        // cutoff=4 保留 [tool_result(c2), user(new)]，c2 的 tool_use 在丢弃段
        // 应回退到包含 c2 的 tool_use（idx=3），即 cutoff=3
        assert_eq!(safe_compaction_cutoff(&messages, 4), 3);
    }

    // v1.0.414 S5：工具输出行级硬上限（对标 Pi truncate.ts）
    #[test]
    fn test_hard_cap_tool_output_passthrough_when_within_limits() {
        let small = "line1\nline2\n";
        assert_eq!(hard_cap_tool_output(small), small);

        let exactly_lines: String = (0..TOOL_OUTPUT_HARD_MAX_LINES)
            .map(|i| format!("L{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(hard_cap_tool_output(&exactly_lines), exactly_lines);
    }

    #[test]
    fn test_hard_cap_tool_output_line_limit_keeps_whole_lines() {
        let raw: String = (0..3000)
            .map(|i| format!("line-{i:04}"))
            .collect::<Vec<_>>()
            .join("\n");
        let result = hard_cap_tool_output(&raw);

        assert!(result.contains("OUTPUT HARD-LIMIT TRUNCATED"));
        assert!(result.contains("total 3000 lines"));
        // 正文部分（截断标记前）必须恰好 2000 行且全部完整
        let body = result.split("\n\n⚠️").next().unwrap();
        let body_lines: Vec<&str> = body.split('\n').collect();
        assert_eq!(body_lines.len(), TOOL_OUTPUT_HARD_MAX_LINES);
        assert_eq!(body_lines.first(), Some(&"line-0000"));
        assert_eq!(body_lines.last(), Some(&"line-1999"));
        // 不得出现半截行
        assert!(body_lines.iter().all(|l| l.len() == 9));
    }

    #[test]
    fn test_hard_cap_tool_output_byte_limit_hits_first() {
        // 每行 40 ASCII 字节（5 位序号 + 35 个 x）+ 换行；
        // 2000 行 ≈ 82KB > 50KB → 字节限先到
        let raw: String = (0..2000)
            .map(|i| format!("{i:05}{}", "x".repeat(35)))
            .collect::<Vec<_>>()
            .join("\n");
        let result = hard_cap_tool_output(&raw);
        assert!(result.contains("OUTPUT HARD-LIMIT TRUNCATED"));

        let body = result.split("\n\n⚠️").next().unwrap();
        let body_lines = body.split('\n').count();
        assert!(body_lines < TOOL_OUTPUT_HARD_MAX_LINES, "字节限应先于行限触发");
        // 整行边界：正文每行仍是完整的 40 字节
        assert!(body.lines().all(|l| l.len() == 40));
        // 正文（不含标记）不超过 50KB
        assert!(body.len() <= TOOL_OUTPUT_HARD_MAX_BYTES);
    }

    #[test]
    fn test_hard_cap_tool_output_first_giant_line_cjk_boundary() {
        // 首行 60KB（20000 个中文，每字 3 字节 = 60000 字节）
        let giant = "中".repeat(20_000);
        let result = hard_cap_tool_output(&giant);
        assert!(result.contains("character boundary"));

        let body = result.split("\n\n⚠️").next().unwrap();
        assert!(body.len() <= TOOL_OUTPUT_HARD_MAX_BYTES);
        // 切在 UTF-8 字符边界 → 内容必须仍全部是完整的「中」字
        assert!(body.chars().all(|c| c == '中'));
        assert!(body.is_char_boundary(body.len()));
        assert!(body.len().is_multiple_of(3));
    }

    #[test]
    fn test_guard_context_overflow_applies_hard_cap_even_without_pressure() {
        // 预算充裕（动态阈值绝不命中），但输出 3000 行 → 仍须硬截断
        let raw: String = (0..3000).map(|i| format!("row{i}")).collect::<Vec<_>>().join("\n");
        let result = guard_context_overflow("read_file", &raw, 0, 10_000_000);
        assert!(
            result.contains("OUTPUT HARD-LIMIT TRUNCATED"),
            "无上下文压力时行级硬上限也必须生效"
        );
        let body = result.split("\n\n⚠️").next().unwrap();
        assert_eq!(body.split('\n').count(), TOOL_OUTPUT_HARD_MAX_LINES);
    }

    #[test]
    fn test_emergency_truncate_tool_result_preserves_head_tail() {
        // R13-DEP-001：`&"x".repeat(200)` 改用 `as_str()`。
        // 引入 rhai 后其依赖的 smartstring 会参与 `Add` 的候选解析，
        // 使 `String + &String` 不再匹配（曾报 E0277）。
        // 显式取 `&str` 可同时匹配 std 的 `impl Add<&str> for String`。
        let content = "HEAD".to_string() + "x".repeat(200).as_str() + "TAIL";
        let result = emergency_truncate_tool_result(&content, 100);
        assert!(result.starts_with("HEAD"));
        assert!(result.ends_with("TAIL"));
        assert!(result.contains("truncated"));
    }

    #[test]
    fn test_emergency_truncate_tool_results_batch() {
        let mut messages = vec![
            ChatMessage::tool_result("c1", "a".repeat(50)),
            ChatMessage::tool_result("c2", "b".repeat(200)),
            ChatMessage::user("keep"),
        ];
        let count = emergency_truncate_tool_results(&mut messages, 100);
        assert_eq!(count, 1);
        // 短消息不变
        assert_eq!(messages[0].content.as_text().chars().count(), 50);
        // 长消息被截断
        assert!(messages[1].content.as_text().contains("truncated"));
    }

    #[test]
    fn test_is_request_payload_too_large_error() {
        assert!(is_request_payload_too_large_error("413 Payload Too Large"));
        assert!(is_request_payload_too_large_error(
            "request entity too large"
        ));
        assert!(is_request_payload_too_large_error("payload_too_large"));
        assert!(!is_request_payload_too_large_error("401 unauthorized"));
        assert!(!is_request_payload_too_large_error("rate limited"));
    }

    #[test]
    fn test_compact_summary_structure() {
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant("读取了 src/main.rs"),
            ChatMessage::user("选择 tokio"),
            ChatMessage::assistant("选择使用 tokio 异步运行时"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let result = ctx.compact(&messages);

        let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;

        // 摘要应包含压缩编号
        assert!(summary.contains("count=\"1\""));
        // 摘要应包含操作和决策分类（XML 格式）
        assert!(
            summary.contains("<actions>")
                || summary.contains("<decisions>")
                || summary.contains("<user_intents>")
        );
    }

    #[test]
    fn test_generate_summary_fallback_when_sections_empty() {
        // 防上下文丢失：当被压缩消息无法归入任一结构化分段（这里用一个无法识别角色
        // 但带实质内容的"未知"消息模拟"空转压缩"，恰好触发空摘要兜底）时，摘要必须始终
        // 携带可用的实质内容，而不是产物为只有开/闭标签的空壳（`<compaction count="N"></compaction>`）。
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);

        let messages = vec![ChatMessage {
            role: "unknown".to_string(),
            content: MessageContent::text("系统进入压缩空转，但这里有必须保留的关键上下文XYZ123"),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            timestamp_secs: None,
        }];

        let summary = ctx.generate_summary(&messages);

        // 空摘要兜底必须被触发：输出包含 compaction_fallback 段并保留实质内容
        assert!(
            summary.contains("<compaction_fallback>"),
            "空摘要兜底应触发，实际摘要: {:?}",
            summary
        );
        assert!(
            summary.contains("关键上下文XYZ123"),
            "摘要必须保留被压缩段的实质内容，实际摘要: {:?}",
            summary
        );
        // 摘要不应是产品裸壳（仅开/闭标签）
        assert!(summary.trim().len() > "<compaction count=\"0\"> \n</compaction>".len());
    }

    #[test]
    fn test_generate_branch_summary_wraps_and_preserves_content() {
        // 差距二：分支摘要应包裹父分支 id，并复用结构化摘要管线。
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);
        let messages = vec![
            ChatMessage::user("帮我实现用户模块"),
            ChatMessage::assistant("已创建 user.rs 并实现注册接口"),
            ChatMessage::user("继续"),
        ];
        let summary = ctx.generate_branch_summary("parent_sess_123", &messages);
        assert!(
            summary.contains("<branch__summary parent=\"parent_sess_123\">"),
            "应包含父分支来源标记: {}",
            summary
        );
        assert!(summary.contains("</branch__summary>"), "应包含闭合标签");
        assert!(summary.contains("<user_intents>"), "应复用结构化摘要管线");
        // 不修改压缩计数：多次调用保持 count=0
        assert!(
            summary.contains("count=\"0\""),
            "应是独立调用，计数为 0: {}",
            summary
        );
    }

    #[test]
    fn test_compact_respects_keep_recent_count() {
        // 验证压缩时保留最近条数取自配置的 keep_recent_count（而非硬编码 4）
        let budget = TokenBudget {
            keep_recent_count: 2,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("s"),
            ChatMessage::user("o1"),
            ChatMessage::assistant("a1"),
            ChatMessage::user("o2"),
            ChatMessage::assistant("a2"),
            ChatMessage::user("o3"),
            ChatMessage::assistant("a3"),
            ChatMessage::user("最近1"),
            ChatMessage::assistant("最近2"),
        ];

        let result = ctx.compact(&messages);

        // 仅保留最近 2 条原始消息，其余压缩为摘要
        assert!(result.iter().any(|m| m.content.as_text() == "最近1"));
        assert!(result.iter().any(|m| m.content.as_text() == "最近2"));
        assert!(result
            .iter()
            .any(|m| m.content.as_text().contains("<compaction")));
        // 更早的 o1 不应以原文形式出现（仅存在于摘要中）
        assert!(!result.iter().any(|m| m.content.as_text() == "o1"));
    }

    #[test]
    fn test_compact_boundary_hint_between_summary_and_recent() {
        // 修复2：摘要与最近原始对话之间应带「已压缩历史 / 最近对话」边界说明
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("第一条"),
            ChatMessage::assistant("读取了 a.rs"),
            ChatMessage::user("第二条"),
            ChatMessage::assistant("读取了 b.rs"),
            ChatMessage::user("第三条"),
            ChatMessage::assistant("读取了 c.rs"),
            ChatMessage::user("第四条"),
            ChatMessage::assistant("读取了 d.rs"),
            ChatMessage::user("最近用户"),
            ChatMessage::assistant("最近回复"),
        ];

        let result = ctx.compact(&messages);

        // 边界提示应存在于输出（标在压缩摘要系统消息上）
        assert!(result
            .iter()
            .any(|m| m.content.as_text().contains("已压缩历史")
                && m.content.as_text().contains("最近原始对话")));
    }

    #[test]
    fn test_extract_assistant_info_chinese_narrative_segmentation() {
        // 修复3：中文连句（非动词开头）应被切分进 narratives，保留推理链，而非整段只留 200 字符
        let info =
            extract_assistant_info("我先读取了 src/main.rs；然后修改了配置；因此决定使用 tokio");
        assert!(info.narratives.iter().any(|n| n.contains("src/main.rs")));
        assert!(info.narratives.iter().any(|n| n.contains("决定")));
        assert!(info.narratives.len() >= 2);
    }

    #[test]
    fn test_compact_emits_context_block_for_chinese_narrative() {
        // 修复3：中文叙述碎片应出现在摘要的 <context> 块中
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("分析结构"),
            ChatMessage::assistant("我先读取了 src/main.rs；然后梳理了依赖；因此决定采用分层架构"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("继续2"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let result = ctx.compact(&messages);

        let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;
        assert!(summary.contains("<context>"));
        assert!(summary.contains("src/main.rs"));
    }

    // =========================================================================
    // 自动压缩测试
    // =========================================================================

    #[test]
    fn test_should_auto_compact() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::with_auto_compact_threshold(budget, 150_000, 0.5);

        // 初始状态不应触发
        assert!(!ctx.should_auto_compact());

        // 添加大量内容触发（700K 字符 ≈ 175K tokens，超过 50% 的 300K）
        let large_text = "a".repeat(700_000);
        ctx.builder_mut().add_user_message(large_text).unwrap();
        assert!(ctx.should_auto_compact());
    }

    #[test]
    fn test_auto_compact_threshold_default() {
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);
        assert!((ctx.auto_compact_threshold() - 0.92).abs() < f64::EPSILON);
    }

    #[test]
    fn test_set_auto_compact_threshold() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);
        ctx.set_auto_compact_threshold(0.85);
        assert!((ctx.auto_compact_threshold() - 0.85).abs() < f64::EPSILON);

        // 阈值应在 0.5-0.99 范围内
        ctx.set_auto_compact_threshold(0.1);
        assert!((ctx.auto_compact_threshold() - 0.5).abs() < f64::EPSILON);

        ctx.set_auto_compact_threshold(1.5);
        assert!((ctx.auto_compact_threshold() - 0.99).abs() < f64::EPSILON);
    }

    #[test]
    fn test_auto_compact_result() {
        // 使用较小 keep_recent_count，使下方 9 条消息能真正触发压缩
        let budget = TokenBudget {
            keep_recent_count: 4,
            ..Default::default()
        };
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant("读取了 src/main.rs"),
            ChatMessage::user("选择 tokio"),
            ChatMessage::assistant("选择使用 tokio 异步运行时"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let (compressed, result) = ctx.auto_compact(&messages);

        // 压缩结果应有数据
        assert!(result.rounds_compacted > 0);
        // 应提取到决策信息
        assert!(!result.saved_to_memory.is_empty());
        // 压缩后的消息数应少于原始
        assert!(compressed.len() < messages.len());
    }

    #[test]
    fn test_usage_ratio() {
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);
        // 初始使用率应接近 0
        assert!(ctx.usage_ratio() < 0.01);
    }

    #[test]
    fn test_token_budget_for_model_200k() {
        let budget = TokenBudget::for_model(200_000);
        assert_eq!(budget.total_capacity, 200_000);
        assert!(budget.system_prompt > 0);
        assert!(budget.conversation_history > 0);
        assert!(budget.file_content > 0);
        assert!(budget.buffer > 0);
    }

    #[test]
    fn test_token_budget_for_model_1m() {
        let budget = TokenBudget::for_model(1_000_000);
        assert_eq!(budget.total_capacity, 1_000_000);
        // 1M 上下文窗口应该有更大的动态空间
        assert!(budget.conversation_history > 100_000);
        assert!(budget.file_content > 200_000);
        assert!(budget.buffer > 400_000);
    }

    // =========================================================================
    // 项目指令文件加载测试
    // =========================================================================

    #[test]
    fn test_load_project_instructions_not_found() {
        // 在临时目录中不应该找到 SINOCODE.md
        let tmp = std::env::temp_dir();
        let result = load_project_instructions(&tmp);
        assert!(result.is_none());
    }

    #[test]
    fn test_load_project_instructions_found() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_instructions");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建测试用的 SINOCODE.md
        let file_path = tmp.join("SINOCODE.md");
        let mut file = std::fs::File::create(&file_path).unwrap();
        writeln!(file, "# 项目指令\n\n这是一个测试项目。\n").unwrap();

        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "# 项目指令\n\n这是一个测试项目。");

        // 清理
        let _ = std::fs::remove_file(&file_path);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_project_instructions_priority() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_priority");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建 CLAUDE.md（低优先级）
        let lower_file = tmp.join("CLAUDE.md");
        let mut file = std::fs::File::create(&lower_file).unwrap();
        writeln!(file, "lower priority").unwrap();

        // 创建 SINOCODE.md（高优先级）
        let higher_file = tmp.join("SINOCODE.md");
        let mut file2 = std::fs::File::create(&higher_file).unwrap();
        writeln!(file2, "higher priority").unwrap();

        // 应该返回高优先级文件的内容
        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "higher priority");

        // 清理
        let _ = std::fs::remove_file(&lower_file);
        let _ = std::fs::remove_file(&higher_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_project_instructions_agents_md() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_agents_md");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建 AGENTS.md（Codex 兼容）
        let agents_file = tmp.join("AGENTS.md");
        let mut file = std::fs::File::create(&agents_file).unwrap();
        writeln!(file, "agents md content").unwrap();

        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "agents md content");

        // 清理
        let _ = std::fs::remove_file(&agents_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_project_instructions_override() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_override");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建 SINOCODE.md
        let base_file = tmp.join("SINOCODE.md");
        let mut file = std::fs::File::create(&base_file).unwrap();
        writeln!(file, "base content").unwrap();

        // 创建 AGENTS.override.md（最高优先级）
        let override_file = tmp.join("AGENTS.override.md");
        let mut file2 = std::fs::File::create(&override_file).unwrap();
        writeln!(file2, "override content").unwrap();

        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "override content");

        // 清理
        let _ = std::fs::remove_file(&base_file);
        let _ = std::fs::remove_file(&override_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_project_instructions_hierarchical() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_hierarchical");
        let subdir = tmp.join("src").join("module");
        let _ = std::fs::create_dir_all(&subdir);

        // 项目根指令
        let root_file = tmp.join("SINOCODE.md");
        let mut file = std::fs::File::create(&root_file).unwrap();
        writeln!(file, "root instruction").unwrap();

        // 子目录指令
        let sub_file = subdir.join("SINOCODE.md");
        let mut file2 = std::fs::File::create(&sub_file).unwrap();
        writeln!(file2, "subdir instruction").unwrap();

        // 从子目录加载，应该包含两个层级的内容
        let result = load_project_instructions_with_cwd(&tmp, &subdir);
        assert!(result.is_some());
        let content = result.unwrap();
        assert!(content.contains("root instruction"));
        assert!(content.contains("subdir instruction"));

        // 清理
        let _ = std::fs::remove_file(&root_file);
        let _ = std::fs::remove_file(&sub_file);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_load_project_instructions_imports() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("sinocode_test_imports");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建被引用的文件
        let imported_file = tmp.join("rules.md");
        let mut file = std::fs::File::create(&imported_file).unwrap();
        writeln!(file, "imported rules content").unwrap();

        // 创建主指令文件，使用 @import 语法
        let main_file = tmp.join("SINOCODE.md");
        let mut file2 = std::fs::File::create(&main_file).unwrap();
        writeln!(file2, "main content\n\n@rules.md\n\nend").unwrap();

        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        let content = result.unwrap();
        assert!(content.contains("main content"));
        assert!(content.contains("imported rules content"));
        assert!(content.contains("end"));

        // 清理
        let _ = std::fs::remove_file(&imported_file);
        let _ = std::fs::remove_file(&main_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    // =========================================================================
    // 4 层压缩管线测试
    // =========================================================================

    #[test]
    fn test_apply_tool_result_budget_truncates_long_output() {
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::tool_result("call_1", "a".repeat(100)),
        ];

        let truncated = ContextManager::apply_tool_result_budget(&mut messages, 50);

        // 应该截断了工具结果
        assert!(truncated > 0);
        // 工具消息内容应包含截断标记
        let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
        assert!(tool_msg.content.contains("[工具输出已截断"));
        // 系统消息不应被截断
        let sys_msg = messages.iter().find(|m| m.role == "system").unwrap();
        assert_eq!(sys_msg.content.as_text(), "系统指令");
    }

    #[test]
    fn test_apply_tool_result_budget_skips_short_output() {
        let mut messages = vec![ChatMessage::tool_result("call_1", "短内容")];

        let truncated = ContextManager::apply_tool_result_budget(&mut messages, 1000);

        // 短内容不应被截断
        assert_eq!(truncated, 0);
        assert_eq!(messages[0].content.as_text(), "短内容");
    }

    #[test]
    fn test_collect_findings_keeps_key_lines() {
        // 命中关键词的行被摘出（"发现"/"根因"），无关行丢弃
        let mut out = Vec::new();
        ContextManager::collect_findings(
            "检查完成。\n发现 examOver GET action=submit 缺少 CSRF 校验。\n这是一段无关说明。\n根因：路由未注册中间件。",
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].contains("CSRF"));
        assert!(out[1].contains("根因"));

        // 一行都没命中关键词 → 退回保留首个非空行，保证不空手
        let mut out2 = Vec::new();
        ContextManager::collect_findings("先看一下这个文件。\n然后继续。", &mut out2);
        assert_eq!(out2.len(), 1);
        assert!(out2[0].starts_with("先看一下"));

        // 单行超长时按字符边界截断（不 panic、不超长）
        let long = format!("问题：{}", "很长的描述".repeat(100));
        let mut out3 = Vec::new();
        ContextManager::collect_findings(&long, &mut out3);
        assert_eq!(out3.len(), 1);
        assert!(out3[0].chars().count() <= 161);
    }

    /// 记录第 2 层裁剪两个出口的实际可达性与前缀稳定性（v1.0.454）。
    ///
    /// 【背景】openai 协议的前缀缓存对前缀字节改动零容忍——历史中部任何一条消息的字节
    /// 变化，都会使其后所有消息的缓存作废。`snip_compact_if_needed` 有两个出口：
    ///   A. 逐条裁剪 —— 助手消息超 `assistant_limit` 时产出 `[摘要] …`，工具结果超
    ///      `tool_limit` 时产出 `[工具结果已压缩] …`；
    ///   B. 整段折叠 —— `compressed_middle.len() > max_messages / 2` 时，中段被替换成
    ///      单条 `[历史消息摘要: …]`。
    ///
    /// 【实测结论】在消息总数超过 `max_messages` 的典型长会话里，出口 A 几乎不可达：
    /// middle 区即使被逐条裁剪过，长度仍大于 `max_messages / 2`，于是必定触发折叠出口 B，
    /// A 的产物标记被整体吞掉。前缀稳定性的实际保证来自 B——这也是为什么只断言 B：
    /// 断言 A 会得到一个「恒成立但无意义」的假测试。
    ///
    /// 【修复】原实现中 B 的摘要头部写入「N 条用户消息, M 条工具结果已压缩」，计数每轮随
    /// 新增消息递增，而折叠摘要位于历史前部，一旦数字变化，其后所有消息的前缀缓存全部
    /// 作废。改为定性表述，信息量不减，字节跨轮稳定。
    #[test]
    fn test_layer2_collapse_summary_header_has_no_incrementing_counts() {
        let build = || -> Vec<ChatMessage> {
            let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
            for i in 0..12 {
                msgs.push(ChatMessage::assistant(format!("第{}轮结论：{}", i, "分析".repeat(42))));
                msgs.push(ChatMessage::tool_result(
                    format!("call_{}", i),
                    format!("输出{}：{}", i, "数据".repeat(30)),
                ));
            }
            msgs
        };

        let mut round1 = build();
        assert!(
            ContextManager::snip_compact_if_needed(&mut round1, 20, 4, 1),
            "长会话应触发第 2 层裁剪"
        );
        assert!(
            round1.iter().any(|m| m.content.as_text().contains(COLLAPSED_SUMMARY_MARKER)),
            "该用例应走整段折叠出口（实测长会话中这是主出口）"
        );

        // 折叠摘要的头部必须不含任何数字计数——它位于历史前部，
        // 每轮变化都会击穿其后全部前缀缓存。
        for m in round1.iter() {
            let text = m.content.as_text();
            if let Some(pos) = text.find(COLLAPSED_SUMMARY_MARKER) {
                let header: String = text[pos..].chars().take(40).collect();
                assert!(
                    !header.chars().any(|c| c.is_ascii_digit()),
                    "折叠摘要头部含逐轮递增的计数，会击穿前缀缓存：{:?}",
                    header
                );
            }
        }

        // 同一份历史再次裁剪（压力收紧），折叠摘要字节必须完全一致。
        let mut round2 = round1.clone();
        ContextManager::snip_compact_if_needed(&mut round2, 20, 4, 3);
        for (i, (a, b)) in round1.iter().zip(round2.iter()).enumerate() {
            let at = a.content.as_text();
            if at.contains(COLLAPSED_SUMMARY_MARKER) {
                assert_eq!(
                    at,
                    b.content.as_text(),
                    "第 {} 条折叠摘要在压力收紧后字节被改写，会击穿其后全部前缀缓存",
                    i
                );
            }
        }
    }

    // 2026-10-17 会话修复回归：折叠掉 run_subagents_parallel 的
    // assistant(tool_calls) 后，摘要必须保留可用的取回 id，否则模型只能盲猜
    // read_tool_result 参数。
    #[test]
    fn test_layer2_collapse_summary_keeps_subagent_retrieval_ids() {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
        msgs.push(ChatMessage::assistant_with_tools(
            "派发子代理",
            vec![ToolCall {
                id: "call_sub_abc".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "run_subagents_parallel".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ));
        msgs.push(ChatMessage::tool_result(
            "call_sub_abc",
            "批次已派发（后台运行）",
        ));
        for i in 0..12 {
            msgs.push(ChatMessage::assistant(format!(
                "第{}轮结论：{}",
                i,
                "分析".repeat(42)
            )));
            msgs.push(ChatMessage::tool_result(
                format!("call_{}", i),
                format!("输出{}：{}", i, "数据".repeat(30)),
            ));
        }

        assert!(
            ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1),
            "长会话应触发第 2 层裁剪"
        );
        let summary = msgs
            .iter()
            .find(|m| m.content.as_text().contains(COLLAPSED_SUMMARY_MARKER))
            .expect("应走整段折叠出口");
        let text = summary.content.as_text();
        assert!(
            text.contains("run_subagents_parallel"),
            "摘要应说明子代理派发状态，实际={}",
            text
        );
        assert!(
            text.contains("call_sub_abc"),
            "折叠后必须保留子代理批次的取回 id，否则 read_tool_result 只能盲猜，实际={}",
            text
        );
        assert!(
            text.contains("read_tool_result(tool_call_id="),
            "摘要应给出取回工具的调用形式（含参数名），实际={}",
            text
        );
    }

#[test]
    fn test_snip_compact_if_needed_preserves_recent() {
        let mut messages: Vec<ChatMessage> = (0..120)
            .map(|i| {
                if i % 3 == 0 {
                    ChatMessage::user(format!("用户消息 {}", i))
                } else if i % 3 == 1 {
                    ChatMessage::assistant(format!("助手回复 {}", i))
                } else {
                    ChatMessage::tool_result(format!("call_{}", i), format!("工具结果 {}", i))
                }
            })
            .collect();

        // 插入系统消息
        messages.insert(0, ChatMessage::system("系统指令"));

        let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20, 1);

        assert!(result);
        // 系统消息应保留
        assert!(messages
            .iter()
            .any(|m| m.role == "system" && m.content.as_text() == "系统指令"));
        // 消息数应减少
        assert!(messages.len() < 121);
    }

    #[test]
    fn test_snip_compact_if_needed_no_op_when_under_limit() {
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];

        let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20, 1);

        assert!(!result);
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn test_microcompact_messages_compresses_long_tool_output() {
        // 创建一个超过 12000 字符的工具输出（R35：统一字符上限截断兜底）
        let long_output: String = (0..3000)
            .map(|i| format!("第 {} 行输出内容 这是一段较长的输出来触发字符截断限", i))
            .collect::<Vec<_>>()
            .join("\n");

        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::tool_result("call_1", long_output.clone()),
        ];

        let saved = ContextManager::microcompact_messages(&mut messages);

        // 应该有压缩效果
        assert!(saved > 0);
        // 工具消息内容应被压缩
        let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
        assert!(tool_msg.content.len() < long_output.len());
    }

    #[test]
    fn test_microcompact_messages_skips_short_output() {
        let mut messages = vec![ChatMessage::tool_result("call_1", "短内容")];

        let saved = ContextManager::microcompact_messages(&mut messages);

        assert_eq!(saved, 0);
        assert_eq!(messages[0].content.as_text(), "短内容");
    }

    #[test]
    fn test_compact_pipeline_layer1_only() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        // 只有一条超长工具结果，其他正常
        // 默认预算 max_tool_result_chars = 500K，工具结果需超过该值才会触发第 1 层截断
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::tool_result("call_1", "a".repeat(600_000)),
        ];

        let result = ctx.compact_pipeline(&mut messages);

        // 第 1 层应该截断工具结果
        assert!(result.tool_result_truncated > 0);
        // 第 2 层不应触发（消息数少）
        assert!(!result.snip_compacted);
    }

    #[test]
    fn test_compact_pipeline_all_layers() {
        let budget = TokenBudget::for_model(10_000); // 小窗口，容易触发各层
        let mut ctx = ContextManager::new(budget, 8_000);

        // 创建大量消息和超长工具输出
        let mut messages = vec![ChatMessage::system("系统指令")];
        for i in 0..50 {
            messages.push(ChatMessage::user(format!("用户消息 {}", i)));
            messages.push(ChatMessage::assistant(format!("助手回复 {}", i)));
            messages.push(ChatMessage::tool_result(
                format!("call_{}", i),
                "x".repeat(1000),
            ));
        }

        let result = ctx.compact_pipeline(&mut messages);

        // 至少第 1 层或第 3 层应该有效果
        assert!(
            result.tool_result_truncated > 0
                || result.microcompact_saved > 0
                || result.snip_compacted
        );
    }

    #[test]
    fn test_microcompact_tool_output_search_meta_never_compressed() {
        // R35：search 结果带 [FILE_SEARCH_META: 标记，属于结构化输出，
        // 由 TOOL_OUTPUT_SKIP_MARKERS 保护，永不压缩（旧策略1曾按行压缩）。
        let content: String = (0..300)
            .map(|i| {
                if i % 5 == 0 {
                    format!("match: 文件 {}: 匹配内容", i)
                } else {
                    format!("上下文行 {}", i)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let content = format!(
            "{}\n[FILE_SEARCH_META: file='x', query='q', matches=60, total_lines=300]",
            content
        );

        let result = microcompact_tool_output(&content);

        assert_eq!(
            result, content,
            "带 FILE_SEARCH_META 的搜索结果必须原样保留"
        );
    }

    #[test]
    fn test_microcompact_tool_output_command_output_with_keywords_never_compressed() {
        // Phase 1 新版分级策略：普通命令输出按字符长度分级裁剪（软裁剪头尾各 1536），
        // 不再因"匹配/match/found"关键词启发式误判压缩——这是 R35 修复的延续。
        // 本测试验证：含关键词的普通输出仍然被统一的字符长度分级处理，
        // 不会因关键词被额外/过度压缩。
        let content: String = (0..200)
            .map(|i| {
                if i % 5 == 0 {
                    format!("✅ 学生{} 考场密码匹配", i)
                } else {
                    format!("普通输出行 {}", i)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let result = microcompact_tool_output(&content);

        // 200 行 × ~20 字符 ≈ 4000 字符，走软裁剪（2000-12000 区间）
        assert!(result.len() < content.len(), "4000 字符应被软裁剪");
        assert!(result.contains("中间"), "软裁剪应包含中间省略标记");
        assert!(result.contains("保留头尾"), "软裁剪应说明保留头尾");
        // 关键词"匹配"应仍出现在结果中（头部保留了前 1536 字符）
        assert!(result.contains("匹配"), "软裁剪后头部应保留包含关键词的行");
    }

    #[test]
    fn test_microcompact_tool_output_marked_read_file_after_optimize() {
        // R34：read_file 经 optimize 后 FILE_READ_META 被重写为 [META: xxx, PARTIAL]
        // 形式，必须同样被跳过标记保护，绝不能被压缩成几行，否则模型误判
        // "文件被压缩" 反复按行/按匹配重读。
        let content = format!(
            "[META: test_output_current.txt, PARTIAL]\n{}",
            (1..=600)
                .map(|i| format!("{:>6}\tline {}", i, i))
                .collect::<Vec<_>>()
                .join("\n")
        );

        let result = microcompact_tool_output(&content);

        assert_eq!(
            result, content,
            "optimize 后的 [META: read_file 输出必须原样保留"
        );
    }

    /// v1.0.428：分页续读信号必须活过 optimize（跨 crate 契约）
    ///
    /// `read_file` 现在会在结果末尾给出 `[PAGING next_offset=N ...]`，
    /// 告诉模型「文件还没读完，下一页从 N 开始」。这条信息一旦在
    /// 上下文优化环节被抹掉，模型就会把一页当成全文 —— 分页机制等于不存在，
    /// 而且是**静默**失效：所有工具都「成功」，只是模型不再往下读。
    ///
    /// 故显式钉死：`FILE_READ_META` 会被压缩成 `[META: ...]`（省 token），
    /// 但 PAGING 段必须原样保留。
    #[test]
    fn test_read_file_paging_signal_survives_optimize() {
        let body: String = (1..=300)
            .map(|i| format!("{:>6}\tcontent line {}", i, i))
            .collect::<Vec<_>>()
            .join("\n");
        let content = format!(
            "[FILE_READ_META: file='big.rs', total_lines=>5000, read_range=1-300, status=PARTIAL]\n{}\n\
             [PAGING next_offset=300 next_start_line=301 has_more=true] 文件未读完：已显示第 1-300 行。\n\
             继续读取请用 read_file(offset=300, limit=2000)。",
            body
        );

        // 直接调 optimize：microcompact 对 read_file 输出会整段跳过，
        // 走它测不到「元信息被压缩、PAGING 段保留」这个组合。
        let result = ContextManager::optimize_tool_result_content(&content);

        assert!(
            result.contains("next_offset=300"),
            "分页续读信号必须保留（否则模型以为读完了），实际输出尾部: {}",
            &result[result.len().saturating_sub(200)..]
        );
        assert!(
            result.contains("has_more=true"),
            "has_more 标记必须保留，实际输出尾部: {}",
            &result[result.len().saturating_sub(200)..]
        );
        // 元信息头仍按原规则压缩（这部分省 token 是既有行为）
        assert!(
            result.contains("[META: big.rs, PARTIAL]"),
            "FILE_READ_META 仍应被压缩为 [META: ...]，实际: {}",
            &result[..result.len().min(120)]
        );
    }

    #[test]
    fn test_microcompact_tool_output_long_command_char_limit() {
        // Phase 1 新版分级策略：>12000 字符走硬截断（max/2 头 + max/4 尾），
        // 标记改为 "紧急压缩被截断"，替代旧版简单的 "工具输出已截断"。
        let content: String = (0..5000)
            .map(|i| format!("输出行 {} 内容内容内容内容内容内容", i))
            .collect::<Vec<_>>()
            .join("\n");

        let result = microcompact_tool_output(&content);

        assert!(result.contains("紧急压缩被截断"), ">12000 字符应走硬截断");
        assert!(result.len() < content.len());
        // 硬截断后总长度 ≈ max/2(6000) + max/4(3000) + 标记 ≈ 9000+
        assert!(result.len() < content.len(), "截断后必然比原始短");
    }

    #[test]
    fn test_microcompact_tool_output_keeps_upto_200_lines() {
        // R33/R34：200 行内的命令输出不再被压缩，避免模型误判「输出被压缩」
        let content: String = (0..150)
            .map(|i| format!("输出行 {}", i))
            .collect::<Vec<_>>()
            .join("\n");
        let result = microcompact_tool_output(&content);
        assert_eq!(result, content, "150 行命令输出应原样保留");
    }

    /// 构造一条并行子代理聚合结果，模拟 v1.0.425 会话实证（2026-10-04 12:09）：
    /// 4 个 explore 子代理全部成功，拼出的 output 约 33K 字符。
    fn subagent_batch_result() -> String {
        let mut s = format!(
            "{}\n【并行子代理执行结果】共 4 个任务：✅ 4 成功，❌ 0 失败\n\n",
            SUBAGENT_BATCH_MARKER
        );
        for idx in 1..=4 {
            // 每个子代理产出约 8K 字符的结论清单
            let body: String = (0..220)
                .map(|i| {
                    format!(
                        "- src/module_{}/service.rs:{} | 问题描述 {} | 证据 {} | 严重度: 中等\n",
                        idx,
                        i + 1,
                        i,
                        i
                    )
                })
                .collect::<Vec<_>>()
                .join("");
            s.push_str(&format!(
                "--- 任务 #{}: explore-{} ---\n任务: 审查模块 {}\n状态: ✅ 成功\n{}",
                idx, idx, idx, body
            ));
        }
        s.push_str("\n【汇总】✅ 4 成功，❌ 0 失败；子代理合计 Token：输入 1844523 / 输出 37745 / 共 1882268\n");
        s
    }

    #[test]
    fn test_subagent_batch_output_survives_microcompact() {
        // v1.0.425 回归（会话实证 2026-10-04 12:09）：
        // 子代理聚合结果此前未被保护，会超 12KB 触发 hard_truncate，
        // 中间 29006 字符被丢 → explore-2/3/4 结论整段消失。
        let content = subagent_batch_result();
        assert!(
            content.len() > MICROCOMPACT_HARD_MAX,
            "样本必须超硬截断阈值，否则测不到问题（实际 {} 字节）",
            content.len()
        );

        let result = microcompact_tool_output(&content);

        assert_eq!(
            result, content,
            "子代理聚合结果必须原样保留，不得被紧急压缩"
        );
        assert!(
            !result.contains(HARD_TRIMMED_MARKER),
            "绝不能出现「紧急压缩被截断」标记"
        );
    }

    #[test]
    fn test_subagent_batch_keeps_all_task_sections() {
        // v1.0.425 回归：四个任务分段必须全部可见（事故中只剩 explore-1）
        let content = subagent_batch_result();
        let result = microcompact_tool_output(&content);
        for idx in 1..=4 {
            assert!(
                result.contains(&format!("--- 任务 #{}: explore-{} ---", idx, idx)),
                "任务 #{} 的结论段落丢失了",
                idx
            );
        }
    }

    #[test]
    fn test_subagent_batch_output_survives_tool_budget() {
        // v1.0.425 回归：apply_tool_result_budget 同样必须跳过子代理聚合结果，
        // 否则会在优化阶段被砍（事故现场用的是32K 级预算，此处用极小预算固化语义）
        let content = subagent_batch_result();
        let mut msg = ChatMessage::tool_result("call_sub", content.clone());
        msg.name = Some("run_subagents_parallel".to_string());
        let mut msgs = vec![msg];

        let truncated =
            ContextManager::apply_tool_result_budget(&mut msgs, 1000);

        assert_eq!(truncated, 0, "子代理聚合结果不应计入截断量");
        assert_eq!(
            msgs[0].content.as_text(),
            content,
            "子代理聚合结果必须原样保留"
        );
    }

    #[test]
    fn test_subagent_batch_marker_matches_generator_constant() {
        // v1.0.425：保护端与生成端共用同一常量，防止只改一处导致静默失效
        assert!(SUBAGENT_BATCH_MARKER.starts_with('['));
        assert!(SUBAGENT_BATCH_MARKER.contains("SUBAGENT_BATCH"));
        assert!(
            ContextManager::should_skip_tool_output_processing(
                &format!("{}xxx", SUBAGENT_BATCH_MARKER)
            ),
            "带标记的聚合结果必须命中保护名单"
        );
    }

    /// 构造一条 read_file 的完整结果：FILE_READ_META + 全部带行号内容
    fn read_file_result(total_lines: usize) -> String {
        let body: String = (1..=total_lines)
            .map(|i| format!("{:>6}\tline {}", i, i))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "[FILE_READ_META: file='test_full_exam.php', total_lines={}, read_range=1-{}, status=COMPLETE]\n{}",
            total_lines, total_lines, body
        )
    }

    #[test]
    fn test_read_file_full_output_survives_microcompact() {
        // R32 回归：read_file 完整结果（含 FILE_READ_META）绝不能被微压缩
        let content = read_file_result(526); // 526 行，反应用户场景中的 test_full_exam.php
        let result = microcompact_tool_output(&content);
        assert_eq!(result, content, "read_file 完整输出必须原样保留");
        assert!(result.contains("status=COMPLETE"));
    }

    #[test]
    fn test_read_file_full_output_survives_tool_budget() {
        // R32 回归：apply_tool_result_budget 对 read_file 输出必须跳过优化与截断
        let content = read_file_result(526);
        let mut msg = ChatMessage::tool_result("call_1", content.clone());
        msg.name = Some("read_file".to_string());
        let mut msgs = vec![msg];
        ContextManager::apply_tool_result_budget(&mut msgs, 1000); // 预算远小于内容，仍须跳过
        assert_eq!(
            msgs[0].content.as_text(),
            content,
            "read_file 输出不能被预算截断"
        );
        // 行号必须保留（行号是 LLM 定位编辑点的重要信息，不能被 optimize 移除）
        assert!(msgs[0].content.as_text().contains("\tline 526"));
    }

    #[test]
    fn test_microcompact_tool_output_generic() {
        // Phase 1 新版分级策略：通用内容超过 12000 字符走硬截断（max/2 头 + max/4 尾）
        let content = "a".repeat(15000);

        let result = microcompact_tool_output(&content);

        assert!(result.contains("紧急压缩被截断"), ">12000 字符应走硬截断");
        assert!(result.len() < content.len());
    }

    #[test]
    fn test_microcompact_tool_output_short() {
        // 短内容：不需要压缩
        let content = "短内容";

        let result = microcompact_tool_output(content);

        assert_eq!(result, content);
    }

    #[test]
    fn test_token_budget_new_fields_default() {
        let budget = TokenBudget::default();
        // v2：第 1 层预算收紧 500K→80K 字符（对齐 Claude Code 50K / MiMo 8K token 折中）
        assert_eq!(budget.max_tool_result_chars, 80_000);
        assert_eq!(budget.max_messages, 100);
        assert_eq!(budget.keep_recent_count, 20);
    }

    #[test]
    fn test_token_budget_for_model_new_fields() {
        let budget = TokenBudget::for_model(200_000);
        assert!(budget.max_tool_result_chars > 0);
        assert!(budget.max_messages >= 20);
        assert!(budget.keep_recent_count >= 4);
    }

    #[test]
    fn test_pipeline_compaction_result_default() {
        let result = PipelineCompactionResult::default();
        assert_eq!(result.tool_result_truncated, 0);
        assert!(!result.snip_compacted);
        assert_eq!(result.microcompact_saved, 0);
        assert!(!result.llm_compacted);
        assert!(result.summary.is_none());
    }

    #[test]
    fn test_rebuild_usage_from_messages_empty() {
        let budget = TokenBudget::for_model(200_000);
        let mut ctx = ContextManager::new(budget, 150_000);
        ctx.rebuild_usage_from_messages(&[]);
        assert_eq!(ctx.token_usage(), 0);
    }

    #[test]
    fn test_rebuild_usage_from_messages_nonempty() {
        let budget = TokenBudget::for_model(200_000);
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::user("Hello, this is a test message."),
            ChatMessage::assistant("Hi! I received your message."),
            ChatMessage::user("请帮我创建一个 Rust 项目"),
        ];

        ctx.rebuild_usage_from_messages(&messages);

        // 3 条消息，每条至少有 4 token 的角色开销 + 文本 token
        let usage = ctx.token_usage();
        assert!(usage > 0, "token 使用量应大于 0");
        // 至少 3 * 4 = 12 token 的角色开销
        assert!(usage >= 12, "角色开销至少 12 token，实际: {}", usage);

        // 中文消息应被正确估算（CJK 约 1.5 字符/token）
        let chinese_only = vec![ChatMessage::user("请帮我创建一个 Rust 项目")];
        ctx.rebuild_usage_from_messages(&chinese_only);
        let chinese_usage = ctx.token_usage();
        assert!(
            chinese_usage > 4,
            "中文消息 token 估算应大于 4，实际: {}",
            chinese_usage
        );
    }

    #[test]
    fn test_rebuild_usage_resets_previous() {
        let budget = TokenBudget::for_model(200_000);
        let mut ctx = ContextManager::new(budget, 150_000);

        // 先设置一些消息
        let long_messages = vec![ChatMessage::user(
            "这是一条很长的消息，包含很多内容，用于测试 token 估算的正确性。".repeat(3),
        )];
        ctx.rebuild_usage_from_messages(&long_messages);
        let long_usage = ctx.token_usage();
        assert!(long_usage > 0);

        // 再用空消息列表重建，应重置为 0
        ctx.rebuild_usage_from_messages(&[]);
        assert_eq!(ctx.token_usage(), 0, "重建后 token 使用量应重置为 0");
    }

    // =========================================================================
    // emergency_strip_large_images / count_images_by_type 测试（借鉴 jcode）
    // =========================================================================

    fn make_msg_with_base64_image(text: &str, data_len: usize) -> ChatMessage {
        let data = "x".repeat(data_len);
        ChatMessage::user_multimodal(text, vec![("image/png".to_string(), data)])
    }

    fn make_msg_with_url_image(text: &str, url: &str) -> ChatMessage {
        use sinocode_models::types::{ContentBlock, ImageSource, MessageContent};
        let mut msg = ChatMessage::user(text);
        msg.content = MessageContent::Blocks(vec![
            ContentBlock::Text {
                text: text.to_string(),
            },
            ContentBlock::Image {
                source: ImageSource::Url {
                    url: url.to_string(),
                },
            },
        ]);
        msg
    }

    #[test]
    fn test_count_images_by_type_empty() {
        let messages = vec![ChatMessage::user("hello")];
        let counts = count_images_by_type(&messages);
        assert_eq!(counts, ImageTypeCounts::default());
    }

    #[test]
    fn test_count_images_by_type_mixed() {
        let messages = vec![
            make_msg_with_base64_image("msg1", 1000),
            make_msg_with_url_image("msg2", "https://example.com/a.png"),
            make_msg_with_base64_image("msg3", 2000),
            make_msg_with_url_image("msg4", "https://example.com/b.png"),
        ];
        let counts = count_images_by_type(&messages);
        assert_eq!(counts.base64_count, 2);
        assert_eq!(counts.base64_bytes, 3000);
        assert_eq!(counts.url_count, 2);
    }

    #[test]
    fn test_emergency_strip_no_images() {
        let mut messages = vec![ChatMessage::user("plain text")];
        let stripped = emergency_strip_large_images(&mut messages, 1000);
        assert_eq!(stripped, 0);
    }

    #[test]
    fn test_emergency_strip_under_budget() {
        let mut messages = vec![make_msg_with_base64_image("msg", 500)];
        // 预算 1000，实际 500，无需剥离
        let stripped = emergency_strip_large_images(&mut messages, 1000);
        assert_eq!(stripped, 0);
    }

    #[test]
    fn test_emergency_strip_over_budget_strips_oldest_first() {
        // 三条 Base64 图片消息，分别 1000/2000/3000 字节，总 6000
        let mut messages = vec![
            make_msg_with_base64_image("oldest", 1000),
            make_msg_with_base64_image("middle", 2000),
            make_msg_with_base64_image("newest", 3000),
        ];
        // 预算 3500，需释放 2500 字节
        // 剥离 oldest(1000) + middle(2000) = 3000 >= 2500，停止
        let stripped = emergency_strip_large_images(&mut messages, 3500);
        assert_eq!(stripped, 2);

        // 验证：前两条被替换为文本标记，第三条保留
        let counts = count_images_by_type(&messages);
        assert_eq!(counts.base64_count, 1);
        assert_eq!(counts.base64_bytes, 3000);
    }

    #[test]
    fn test_emergency_strip_url_images_never_stripped() {
        // URL 图片不计入预算，永不剥离
        let mut messages = vec![
            make_msg_with_url_image("url1", "https://example.com/a.png"),
            make_msg_with_url_image("url2", "https://example.com/b.png"),
        ];
        // 预算 0（强制触发剥离逻辑），但 URL 图片字节为 0，total=0<=0，不剥离
        let stripped = emergency_strip_large_images(&mut messages, 0);
        assert_eq!(stripped, 0);

        let counts = count_images_by_type(&messages);
        assert_eq!(counts.url_count, 2);
        assert_eq!(counts.base64_count, 0);
    }

    #[test]
    fn test_emergency_strip_mixed_base64_and_url() {
        // 混合：1 个 URL + 2 个 Base64（各 2000 字节）
        let mut messages = vec![
            make_msg_with_url_image("url", "https://example.com/a.png"),
            make_msg_with_base64_image("b64-1", 2000),
            make_msg_with_base64_image("b64-2", 2000),
        ];
        // 预算 1000，需释放 3000 字节
        let stripped = emergency_strip_large_images(&mut messages, 1000);
        // 两个 Base64 都被剥离
        assert_eq!(stripped, 2);

        // URL 图片应保留
        let counts = count_images_by_type(&messages);
        assert_eq!(counts.url_count, 1);
        assert_eq!(counts.base64_count, 0);
    }

    #[test]
    fn test_emergency_strip_with_options_preserve_latest() {
        // 三条 Base64 图片，分别 1000/1000/5000 字节，总 7000
        let mut messages = vec![
            make_msg_with_base64_image("oldest", 1000),
            make_msg_with_base64_image("middle", 1000),
            make_msg_with_base64_image("latest", 5000),
        ];
        // 预算 1000，需释放 6000 字节
        // preserve_latest=true：先剥离 oldest+middle(2000)，仍不达标，再剥离 latest(5000)
        let stripped = emergency_strip_large_images_with_options(&mut messages, 1000, true);
        // 第一次剥离 oldest+middle=2000，不够；继续剥离 latest
        // 但 latest 是最后一条，第一遍跳过，第二遍才剥离
        // 剥离 oldest(1000) + middle(1000) = 2000 < 6000，第二遍剥离 latest(5000) → 总 7000 >= 6000
        assert_eq!(stripped, 3);
        let counts = count_images_by_type(&messages);
        assert_eq!(counts.base64_count, 0);
    }

    #[test]
    fn test_emergency_strip_with_options_preserve_latest_keeps_latest_when_enough_freed() {
        // 三条 Base64 图片：oldest=5000, middle=2000, latest=1000，总 8000
        let mut messages = vec![
            make_msg_with_base64_image("oldest", 5000),
            make_msg_with_base64_image("middle", 2000),
            make_msg_with_base64_image("latest", 1000),
        ];
        // 预算 1500，需释放 6500 字节
        // preserve_latest=true：剥离 oldest(5000) + middle(2000) = 7000 >= 6500，无需剥离 latest
        let stripped = emergency_strip_large_images_with_options(&mut messages, 1500, true);
        assert_eq!(stripped, 2);

        // latest 应保留
        let counts = count_images_by_type(&messages);
        assert_eq!(counts.base64_count, 1);
        assert_eq!(counts.base64_bytes, 1000);
    }

    #[test]
    fn test_emergency_strip_with_options_no_preserve_strips_in_order() {
        // preserve_latest=false：行为应与 emergency_strip_large_images 一致
        let mut messages1 = vec![
            make_msg_with_base64_image("oldest", 1000),
            make_msg_with_base64_image("middle", 2000),
            make_msg_with_base64_image("newest", 3000),
        ];
        let mut messages2 = messages1.clone();

        let s1 = emergency_strip_large_images(&mut messages1, 3500);
        let s2 = emergency_strip_large_images_with_options(&mut messages2, 3500, false);
        assert_eq!(s1, s2);
        assert_eq!(
            count_images_by_type(&messages1),
            count_images_by_type(&messages2)
        );
    }

    #[test]
    fn test_emergency_strip_with_options_no_images() {
        let mut messages = vec![ChatMessage::user("plain text")];
        let stripped = emergency_strip_large_images_with_options(&mut messages, 1000, true);
        assert_eq!(stripped, 0);
    }

    #[test]
    fn test_emergency_strip_with_options_only_url_images() {
        let mut messages = vec![
            make_msg_with_url_image("url1", "https://example.com/a.png"),
            make_msg_with_url_image("url2", "https://example.com/b.png"),
        ];
        // URL 图片不计入预算，base64_bytes=0 <= 0，无需剥离
        let stripped = emergency_strip_large_images_with_options(&mut messages, 0, true);
        assert_eq!(stripped, 0);
    }

    #[test]
    fn test_emergency_strip_replaces_with_text_marker() {
        let mut messages = vec![make_msg_with_base64_image("msg", 1000)];
        let stripped = emergency_strip_large_images(&mut messages, 0);
        assert_eq!(stripped, 1);

        // 验证图片被替换为文本标记
        use sinocode_models::types::{ContentBlock, MessageContent};
        let content = &messages[0].content;
        match content {
            MessageContent::Blocks(blocks) => {
                let has_text_marker = blocks.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("Image omitted"),
                    _ => false,
                });
                assert!(has_text_marker, "应包含图片剥离文本标记");
            }
            _ => panic!("应为 Blocks 变体"),
        }
    }

    // =====================================================================
    // P0/P1 缓存对齐压缩 + 预生成轮次摘要 单元测试
    // =====================================================================

    /// 测试用 Noop Provider（调用即失败，用于门控测试）
    struct NoopProvider {
        config: sinocode_models::provider::ProviderConfig,
    }

    #[async_trait::async_trait]
    impl sinocode_models::provider::ModelProvider for NoopProvider {
        async fn chat(
            &self,
            _request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            Err(sinocode_models::error::ModelError::ApiError(
                "noop provider".to_string(),
            ))
        }

        fn provider_type(&self) -> sinocode_models::provider::ProviderType {
            sinocode_models::provider::ProviderType::OpenAI
        }

        fn config(&self) -> &sinocode_models::provider::ProviderConfig {
            &self.config
        }
    }

    fn noop_provider() -> std::sync::Arc<dyn sinocode_models::provider::ModelProvider> {
        std::sync::Arc::new(NoopProvider {
            config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
        })
    }

    /// P0-2 阈值门控：短对话轮不触发后台摘要生成
    #[tokio::test]
    async fn test_turn_digest_small_segment_skipped() {
        let ctx = ContextManager::new(TokenBudget::default(), 150_000);
        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];
        ctx.spawn_turn_digest_if_worthwhile(&messages, noop_provider(), "test-model".into(), None);
        let store = ctx.prepared_digests_store();
        let store = store.lock().unwrap();
        assert!(!store.generating, "短对话轮不应触发后台摘要生成");
        assert!(store.digests.is_empty());
    }

    /// P0-2 阈值门控：新增区段足够大时生成任务被调度（水位线推进前 generating=true）
    #[tokio::test]
    async fn test_turn_digest_large_segment_spawns() {
        let ctx = ContextManager::new(TokenBudget::default(), 150_000);
        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("任务：执行一个大型任务"),
            ChatMessage::assistant("x".repeat(40_000)), // ≈10K token，超过阈值
        ];
        ctx.spawn_turn_digest_if_worthwhile(&messages, noop_provider(), "test-model".into(), None);
        let store = ctx.prepared_digests_store();
        {
            let store = store.lock().unwrap();
            // current_thread runtime 下，spawn 的任务尚未执行
            assert!(store.generating, "大区段应触发后台生成任务");
        }
        // 让后台任务执行完（noop provider 报错 → generating 复位、无摘要）
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let store = store.lock().unwrap();
        assert!(!store.generating, "失败后 generating 应复位");
        assert!(store.digests.is_empty(), "失败的生成不应产出摘要");
    }

    /// P0-2b：预生成摘要成功拼装（含旧 compacted_summary）
    #[test]
    fn test_assemble_prepared_digest_summary_success() {
        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        let mut messages = vec![ChatMessage::system("系统指令")];
        for i in 0..8 {
            messages.push(ChatMessage::user(format!("消息{}", i)));
            messages.push(ChatMessage::assistant(format!("回复{}", i)));
        }
        ctx.compacted_summary = Some("旧摘要内容".to_string());

        let non_system: Vec<&ChatMessage> =
            messages.iter().filter(|m| m.role != "system").collect();
        let w = 10;
        {
            let digest_store = ctx.prepared_digests_store();
            let mut store = digest_store.lock().unwrap();
            store.digests.push(TurnDigest {
                summary: "第一轮任务摘要：完成了 A 功能".to_string(),
                covered_upto: w,
                source_tokens: 5_000,
                created_at_ms: 0,
            });
            store.digested_upto = w;
            store.watermark_signature = message_signature(non_system[w - 1]);
        }

        let assembled = ctx.assemble_prepared_digest_summary(&messages);
        assert!(assembled.is_some(), "条件满足时应成功拼装");
        let summary = assembled.unwrap();
        assert!(summary.contains("旧摘要内容"));
        assert!(summary.contains("第一轮任务摘要"));
    }

    /// P0-2b：水位线签名不匹配（消息列表被重建）→ 拒绝拼装并重置
    #[test]
    fn test_assemble_prepared_digest_watermark_mismatch() {
        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        let mut messages = vec![ChatMessage::system("系统指令")];
        for i in 0..8 {
            messages.push(ChatMessage::user(format!("消息{}", i)));
            messages.push(ChatMessage::assistant(format!("回复{}", i)));
        }

        {
            let digest_store = ctx.prepared_digests_store();
            let mut store = digest_store.lock().unwrap();
            store.digests.push(TurnDigest {
                summary: "摘要".to_string(),
                covered_upto: 10,
                source_tokens: 5_000,
                created_at_ms: 0,
            });
            store.digested_upto = 10;
            store.watermark_signature = 12345; // 与实际消息不匹配
        }

        let assembled = ctx.assemble_prepared_digest_summary(&messages);
        assert!(assembled.is_none(), "签名不匹配应拒绝拼装");
        let digest_store = ctx.prepared_digests_store();
        let store = digest_store.lock().unwrap();
        assert!(store.digests.is_empty(), "签名不匹配后应重置存储");
        assert_eq!(store.digested_upto, 0);
        // 消除 unused 警告（compacted_summary 在拼装时使用）
        ctx.compacted_summary = None;
    }

    /// P0-2b：未覆盖中段过大 → 回退 LLM 摘要（返回 None）
    #[test]
    fn test_assemble_prepared_digest_middle_too_large() {
        let budget = TokenBudget {
            total_capacity: 30_000,
            ..Default::default()
        };
        let ctx = ContextManager::new(budget, 24_000);
        let mut messages = vec![ChatMessage::system("系统指令")];
        messages.push(ChatMessage::user("任务开始"));
        messages.push(ChatMessage::assistant("开始执行"));
        // 中段：大量未被摘要覆盖的内容（≈ 30K token，远超 TURN_DIGEST_MIN_TOKENS）
        for i in 0..6 {
            messages.push(ChatMessage::assistant(format!(
                "中段内容{}：{}",
                i,
                "y".repeat(20_000)
            )));
        }
        messages.push(ChatMessage::user("最近的消息"));

        let non_system: Vec<&ChatMessage> =
            messages.iter().filter(|m| m.role != "system").collect();
        let w = 2;
        {
            let digest_store = ctx.prepared_digests_store();
            let mut store = digest_store.lock().unwrap();
            store.digests.push(TurnDigest {
                summary: "早期摘要".to_string(),
                covered_upto: w,
                source_tokens: 5_000,
                created_at_ms: 0,
            });
            store.digested_upto = w;
            store.watermark_signature = message_signature(non_system[w - 1]);
        }

        let assembled = ctx.assemble_prepared_digest_summary(&messages);
        assert!(assembled.is_none(), "未覆盖中段过大时应回退 LLM 摘要");
    }

    /// P0-1：缓存对齐压缩请求形态——前缀原样重放 + 追加唯一指令消息
    #[tokio::test]
    async fn test_compact_with_llm_cache_aligned_request_form() {
        use sinocode_models::types::{Choice, Usage};
        use std::sync::Mutex as StdMutex;

        struct CapturingProvider {
            config: sinocode_models::provider::ProviderConfig,
            captured: StdMutex<Vec<sinocode_models::types::ChatRequest>>,
        }

        #[async_trait::async_trait]
        impl sinocode_models::provider::ModelProvider for CapturingProvider {
            async fn chat(
                &self,
                request: sinocode_models::types::ChatRequest,
            ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse>
            {
                self.captured.lock().unwrap().push(request);
                Ok(sinocode_models::types::ChatResponse {
                    id: "mock".to_string(),
                    model: "test-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant("## 任务目标\n测试摘要"),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        total_tokens: 15,
                        ..Default::default()
                    },
                    thinking: None,
                })
            }

            fn provider_type(&self) -> sinocode_models::provider::ProviderType {
                sinocode_models::provider::ProviderType::OpenAI
            }

            fn config(&self) -> &sinocode_models::provider::ProviderConfig {
                &self.config
            }
        }

        let provider = std::sync::Arc::new(CapturingProvider {
            config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
            captured: StdMutex::new(Vec::new()),
        });

        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        ctx.set_task_goal("完成测试任务");
        let mut messages = vec![ChatMessage::system("系统指令")];
        messages.push(ChatMessage::user("任务：执行测试"));
        messages.push(ChatMessage::assistant("z".repeat(4_000))); // ≈1K token

        let (ok, _usage) = ctx
            .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
            .await
            .unwrap();
        assert!(ok, "应成功生成 LLM 摘要");

        let captured = provider.captured.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let req = &captured[0];

        // Pi 式摘要：独立请求形态 = 2 条消息
        //   [0] system: "You are a conversation summarizer..."
        //   [1] user: "<conversation>...</conversation>" + 结构化摘要提示
        assert_eq!(
            req.messages.len(),
            2,
            "Pi 式摘要 = 2 条独立消息（system summarizer + user with <conversation>）"
        );

        let sys_msg = &req.messages[0];
        assert_eq!(sys_msg.role, "system");
        assert!(
            sys_msg
                .content
                .as_text()
                .contains("conversation summarizer"),
            "系统提示应明确是总结任务"
        );

        let user_msg = &req.messages[1];
        assert_eq!(user_msg.role, "user");
        let user_text = user_msg.content.as_text();
        assert!(user_text.contains("<conversation>"), "应包含对话历史标签");
        assert!(user_text.contains("## Goal"), "Pi 式结构化格式应包含 Goal");
        assert!(
            user_text.contains("## Progress"),
            "Pi 式结构化格式应包含 Progress"
        );
        assert!(
            user_text.contains("## Key Decisions"),
            "Pi 式结构化格式应包含 Key Decisions"
        );

        // 模型选择与输出预算
        assert_eq!(req.model, "test-model", "应使用传入的模型");
        assert!(
            req.max_tokens.unwrap() >= 512,
            "应设置合理的输出预算（≥ 512）"
        );

        // 摘要任务严禁工具（Pi 做法）
        assert!(
            req.tools.is_none(),
            "Pi 式摘要请求不应携带工具 schema（summary 是纯文本生成任务）"
        );

        // 温度设为 0（摘要要稳定可复现）
        assert_eq!(req.temperature, Some(0.0));

        // 摘要生效
        assert!(ctx.compacted_summary().is_some());
    }

    /// C3：压缩请求不携带工具 schema（Pi 做法：summary 是纯文本生成任务）
    ///
    /// Pi 的 completeSummarization 始终不携带 tools：
    ///   const options: SimpleStreamOptions = { ...options, cacheRetention: "none" };
    /// summary 任务目标是输出结构化 Markdown 摘要，不是继续对话或调用工具。
    /// 即使传入了 tools 参数也应忽略，防止 LLM 尝试在 summary 中 tool_call。
    #[tokio::test]
    async fn test_compact_with_llm_carries_tools() {
        use sinocode_models::types::{Choice, FunctionDefinition, ToolDefinition, Usage};
        use std::sync::Mutex as StdMutex;

        fn tool_def(name: &str) -> ToolDefinition {
            ToolDefinition {
                tool_type: "function".to_string(),
                function: FunctionDefinition {
                    name: name.to_string(),
                    description: "工具描述".to_string(),
                    parameters: serde_json::json!({"type": "object"}),
                },
                cache_control: None,
            }
        }

        struct CapturingProvider {
            config: sinocode_models::provider::ProviderConfig,
            captured: StdMutex<Vec<sinocode_models::types::ChatRequest>>,
        }

        #[async_trait::async_trait]
        impl sinocode_models::provider::ModelProvider for CapturingProvider {
            async fn chat(
                &self,
                request: sinocode_models::types::ChatRequest,
            ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse>
            {
                self.captured.lock().unwrap().push(request.clone());
                Ok(sinocode_models::types::ChatResponse {
                    id: "mock".to_string(),
                    model: "mock".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant("压缩摘要"),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage::default(),
                    thinking: None,
                })
            }
            fn context_window(&self) -> usize {
                128_000
            }
            fn supports_tools(&self) -> bool {
                true
            }
            fn provider_type(&self) -> sinocode_models::provider::ProviderType {
                sinocode_models::provider::ProviderType::OpenAI
            }
            fn config(&self) -> &sinocode_models::provider::ProviderConfig {
                &self.config
            }
        }

        let provider = std::sync::Arc::new(CapturingProvider {
            config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
            captured: StdMutex::new(Vec::new()),
        });

        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        ctx.set_task_goal("完成测试任务");
        let mut messages = vec![ChatMessage::system("系统指令")];
        messages.push(ChatMessage::user("任务：执行测试"));
        messages.push(ChatMessage::assistant("z".repeat(4_000)));

        let tools = vec![tool_def("read_file"), tool_def("write_file")];
        let (ok, _usage) = ctx
            .compact_with_llm(&messages, provider.as_ref(), "test-model", "", Some(&tools))
            .await
            .unwrap();
        assert!(ok, "应成功生成 LLM 摘要");

        let captured = provider.captured.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let req = &captured[0];
        // Pi 做法：摘要请求严禁工具 schema（即使传入了 tools 参数也忽略）
        assert!(
            req.tools.is_none(),
            "Pi 式摘要请求不应携带工具 schema（即使传入了 tools 参数也忽略）"
        );
    }

    /// v1.0.414 S4：文件清单程序化追加 + 跨压缩累积（对标 Pi file-operations）
    #[tokio::test]
    async fn test_compact_with_llm_file_manifest_accumulates() {
        use sinocode_models::types::{Choice, FunctionCall, ToolCall, Usage};

        struct StubProvider;

        #[async_trait::async_trait]
        impl sinocode_models::provider::ModelProvider for StubProvider {
            async fn chat(
                &self,
                _request: sinocode_models::types::ChatRequest,
            ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse>
            {
                // 模型故意模仿输出清单标签（幻觉文件），宿主必须剥离并替换为权威清单
                Ok(sinocode_models::types::ChatResponse {
                    id: "mock".to_string(),
                    model: "mock".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(
                            "## Goal\n测试\n\n<modified-files>\n幻觉文件.txt\n</modified-files>",
                        ),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage::default(),
                    thinking: None,
                })
            }
            fn provider_type(&self) -> sinocode_models::provider::ProviderType {
                sinocode_models::provider::ProviderType::OpenAI
            }
            fn config(&self) -> &sinocode_models::provider::ProviderConfig {
                static CONFIG: std::sync::OnceLock<sinocode_models::provider::ProviderConfig> =
                    std::sync::OnceLock::new();
                CONFIG.get_or_init(|| sinocode_models::provider::ProviderConfig::openai("k"))
            }
        }

        fn call(id: &str, name: &str, args: &str) -> ToolCall {
            ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: args.to_string(),
                },
            }
        }

        let provider = std::sync::Arc::new(StubProvider);
        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        ctx.set_task_goal("文件清单任务");

        // ── 第一次压缩：读过 a.rs ──
        let messages1 = vec![
            ChatMessage::user("任务：读取 a.rs"),
            ChatMessage::assistant_with_tools(
                "",
                vec![call("c1", "read_file", r#"{"path":"src/a.rs"}"#)],
            ),
            ChatMessage::tool_result("c1", "文件内容"),
            ChatMessage::assistant("z".repeat(4_000)),
        ];
        let (ok, _) = ctx
            .compact_with_llm(&messages1, provider.as_ref(), "test-model", "", None)
            .await
            .unwrap();
        assert!(ok, "第一次压缩应成功");

        let summary1 = ctx.compacted_summary().expect("摘要应落库").to_string();
        assert!(
            summary1.contains("<read-files>\nsrc/a.rs\n</read-files>"),
            "应程序化追加真实读取清单，实际：{summary1}"
        );
        assert!(
            !summary1.contains("幻觉文件"),
            "模型模仿输出的标签段必须被剥离，实际：{summary1}"
        );

        // ── 第二次压缩（增量）：编辑 b.rs；旧摘要的 a.rs 必须累积保留 ──
        let messages2 = vec![
            ChatMessage::user("继续：编辑 b.rs"),
            ChatMessage::assistant_with_tools(
                "",
                vec![call("c2", "edit_file", r#"{"file_path":"src/b.rs"}"#)],
            ),
            ChatMessage::tool_result("c2", "已修改"),
            ChatMessage::assistant("z".repeat(4_000)),
        ];
        let (ok2, _) = ctx
            .compact_with_llm(&messages2, provider.as_ref(), "test-model", "", None)
            .await
            .unwrap();
        assert!(ok2, "第二次压缩应成功");

        let summary2 = ctx.compacted_summary().expect("摘要应落库");
        assert!(
            summary2.contains("<read-files>\nsrc/a.rs\n</read-files>"),
            "跨压缩后旧清单 a.rs 必须保留，实际：{summary2}"
        );
        assert!(
            summary2.contains("<modified-files>\nsrc/b.rs\n</modified-files>"),
            "本轮修改的 b.rs 必须进修改清单，实际：{summary2}"
        );
    }

    /// P2 经济性门槛：对话总量过小（< MIN_FOLD_TOKENS）直接跳过 LLM 摘要
    #[tokio::test]
    async fn test_compact_with_llm_economics_gate() {
        let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];
        let (ok, _usage) = ctx
            .compact_with_llm(&messages, noop_provider().as_ref(), "test-model", "", None)
            .await
            .unwrap();
        assert!(!ok, "对话总量过小应跳过 LLM 摘要调用");
    }

    // =========================================================================
    // v1.0.394：压缩死循环治理回归测试
    // =========================================================================

    /// 确定性天花板：任何巨型消息组合都必须被压到天花板以下
    #[test]
    fn test_enforce_context_ceiling_reaches_target() {
        let ctx = ContextManager::new(TokenBudget::default(), 200_000);
        let big = "重".repeat(20_000);
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("完成修复登录 bug 的任务"),
            ChatMessage::assistant(big.clone()),
            ChatMessage::tool_result("call_1", big.clone()),
            ChatMessage::tool_result("call_2", big.clone()),
            ChatMessage::user("最后再确认一下"),
        ];
        assert!(ctx.estimate_tokens_for(&messages) > 3_000);

        let report = ContextManager::enforce_context_ceiling(&mut messages, 3_000);

        assert!(
            report.dropped_messages + report.truncated_messages > 0,
            "应当发生裁剪，report={:?}",
            report
        );
        assert!(
            ctx.estimate_tokens_for(&messages) <= 3_000,
            "裁剪后必须 ≤ 天花板，实际 {}",
            ctx.estimate_tokens_for(&messages)
        );
        // 任务目标与最后一条受保护消息保留
        assert!(messages
            .iter()
            .any(|m| m.content.as_text().contains("完成修复登录 bug")));
        assert!(messages
            .iter()
            .any(|m| m.content.as_text().contains("最后再确认一下")));
    }

    /// 确定性天花板：丢弃配对 assistant 后，孤立 tool 消息必须被降级
    /// （不能留下会触发 API 400 的悬空 tool 消息）
    #[test]
    fn test_enforce_context_ceiling_orphan_tool_downgraded() {
        let _ctx = ContextManager::new(TokenBudget::default(), 200_000);
        let big = "据".repeat(20_000);
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("任务目标"),
            // 裁剪起点：一个无配对 assistant 的孤立 tool（模拟历史被剪后的现场）
            ChatMessage::tool_result("orphan_1", big.clone()),
            ChatMessage::assistant(big.clone()),
            ChatMessage::tool_result("call_9", big.clone()),
            ChatMessage::user("最后的问题"),
            ChatMessage::assistant("最后的回答"),
        ];

        let _report = ContextManager::enforce_context_ceiling(&mut messages, 2_000);

        // 全序列不允许任何 role=="tool" 残留在无配对 assistant 的位置
        // （本用例所有 assistant 均无 tool_calls，故不应有任何 tool 残留，
        // 否则会触发 API 400 "Message has tool role..."）。
        assert!(
            messages.iter().all(|m| m.role != "tool"),
            "仍存在未降级的孤立 tool 消息: {:?}",
            messages.iter().map(|m| &m.role).collect::<Vec<_>>()
        );
    }

    /// 摘要字符硬上限：超长摘要在换行边界截断并附加说明
    #[test]
    fn test_cap_summary_text_hard_limit() {
        let input = (0..400)
            .map(|i| format!("第 {:04} 行进展：{}\n", i, "细节描述内容".repeat(2)))
            .collect::<String>();
        assert!(input.chars().count() > COMPACTION_SUMMARY_MAX_CHARS);

        let out = ContextManager::cap_summary_text(input, COMPACTION_SUMMARY_MAX_CHARS);
        // 截断说明约 40 字符，允许略超 max_chars
        assert!(
            out.chars().count() <= COMPACTION_SUMMARY_MAX_CHARS + 60,
            "摘要超长: {} 字符",
            out.chars().count()
        );
        assert!(out.contains("摘要达字符上限"), "应附截断说明");
        // 短摘要原样返回
        let short = ContextManager::cap_summary_text("短摘要".to_string(), 6_000);
        assert_eq!(short, "短摘要");
    }

    /// 模型自产 summary 块剥离：闭合与未闭合两种形态
    #[test]
    fn test_strip_self_summary_blocks() {
        let closed = "正文先写点<summary-start>\n滚动总结正文\n<summary-end>结尾正文";
        let out = ContextManager::strip_self_summary_blocks(closed);
        assert!(!out.contains("滚动总结正文"), "块内容应剥离: {out}");
        assert!(out.contains("正文先写点"));
        assert!(out.contains("结尾正文"));

        let unclosed = "前文<summary-start>\n没有结束标签的滚动总结……";
        let out2 = ContextManager::strip_self_summary_blocks(unclosed);
        assert!(
            !out2.contains("滚动总结"),
            "无闭合标签时块后内容应全部丢弃: {out2}"
        );
        assert!(out2.contains("前文"));

        let none = "普通正文，没有摘要块";
        assert_eq!(ContextManager::strip_self_summary_blocks(none), none);
    }

    /// 常量护栏：达标线必须低于第 4 层再压缩触发线（阈值 80%），
    /// 冷却增量必须为正且小于目标余量（60%-20% 间隔），否则结构上还会连压。
    /// 编译期断言，任何常量回归在构建时即失败。
    const _: () = {
        assert!(
            POST_COMPACTION_TARGET_RATIO < 80,
            "达标线必须低于 80% 再压缩线"
        );
        assert!(COMPACTION_INEFFECTIVE_RATIO >= POST_COMPACTION_TARGET_RATIO);
        assert!(COMPACTION_COOLDOWN_DELTA_RATIO > 0);
        assert!(
            POST_COMPACTION_TARGET_RATIO + COMPACTION_COOLDOWN_DELTA_RATIO < 100,
            "达标 60% + 冷却增量 20% 必须留出继续新增内容的空间"
        );
        assert!(COMPACTION_SUMMARY_MAX_CHARS >= 2_000);
        assert!(COMPACTION_SUMMARY_MAX_TOKENS >= 2_000);
    };

    // =====================================================================
    // v1.0.402：工具结果压缩的幂等不动点（前缀缓存字节稳定性）回归测试
    //
    // 背景：compact_pipeline 每次构建 prompt 都会对【全部】历史 tool 消息重放
    // 第 1/3 层压缩。任何非幂等变换都会让历史中部消息字节逐轮变化，击穿其后
    // 全部历史的 provider 自动前缀缓存（实测日志每轮"微压缩 2 字符"）。
    // =====================================================================

    /// 构造一条不含结构化 skip marker 的长工具输出（避免触发 R32 跳过保护）。
    fn plain_tool_msg(byte_len: usize) -> ChatMessage {
        let line = "plain command output line with stable wording abcdefghijklmnopqrstuvwxyz\n";
        let mut text = String::new();
        while text.len() < byte_len {
            text.push_str(line);
        }
        text.truncate(content_char_boundary(&text, byte_len));
        ChatMessage::tool_result("tc_test", &text)
    }

    /// 第 1 层预算截断：结果必须不超过预算，且重复执行字节冻结。
    #[test]
    fn budget_truncation_is_idempotent_fixed_point() {
        let budget = 80_000usize;
        let mut msg = plain_tool_msg(200_000);
        let first_saved = ContextManager::apply_tool_result_budget(
            std::slice::from_mut(&mut msg),
            budget,
        );
        assert!(first_saved > 0, "首次应发生截断");
        assert!(
            msg.content.as_text().len() <= budget,
            "截断后总长度（含标记）不得超过预算，实际 {}",
            msg.content.as_text().len()
        );
        assert!(msg.content.as_text().contains("[工具输出已截断:"));
        let frozen = msg.content.as_text().to_string();
        for round in 0..5 {
            let saved = ContextManager::apply_tool_result_budget(
                std::slice::from_mut(&mut msg),
                budget,
            );
            assert_eq!(saved, 0, "第 {round} 轮重复截断，压缩非幂等");
            assert_eq!(
                msg.content.as_text(),
                frozen,
                "第 {round} 轮历史消息字节发生变化，会击穿前缀缓存"
            );
        }
    }

    /// 旧版本（v1.0.401 及以前）产生的超预算截断消息也必须被识别并冻结。
    #[test]
    fn legacy_budget_marker_is_frozen() {
        // 旧格式：切点顶到预算 + 标记导致总长度 > 预算
        let old = format!(
            "{} tool output body\n\n[工具输出已截断: 原始 90000 字节, 显示 80000 字节]",
            "x".repeat(80_500)
        );
        assert!(old.len() > 80_000);
        let mut msg = ChatMessage::tool_result("tc_legacy", &old);
        let saved = ContextManager::apply_tool_result_budget(
            std::slice::from_mut(&mut msg),
            80_000,
        );
        assert_eq!(saved, 0, "旧截断消息必须原样冻结，不得二次重截");
        assert_eq!(msg.content.as_text(), old);
    }

    /// 第 3 层软裁剪（2KB-12KB）：重复执行字节冻结（旧实现标记数字每轮变）。
    #[test]
    fn soft_microcompaction_is_idempotent_fixed_point() {
        let mut msgs = vec![plain_tool_msg(6_000)];
        let first_saved = ContextManager::microcompact_messages(&mut msgs);
        assert!(first_saved > 0);
        let text = msgs[0].content.as_text();
        assert!(text.contains(SOFT_TRIMMED_MARKER));
        assert!(text.len() < 6_000);
        let frozen = text.to_string();
        for round in 0..5 {
            let saved = ContextManager::microcompact_messages(&mut msgs);
            assert_eq!(saved, 0, "第 {round} 轮软裁剪重复改写，压缩非幂等");
            assert_eq!(
                msgs[0].content.as_text(),
                frozen,
                "第 {round} 轮软裁剪消息字节变化"
            );
        }
    }

    /// 第 3 层硬截断（>12KB）：输出下一轮不得落入 soft 区间被二次裁剪，
    /// 且重复执行字节冻结（旧实现 ~9KB 会被再压成 ~3KB，信息持续流失）。
    #[test]
    fn hard_microcompaction_not_soft_recompressed_and_frozen() {
        let mut msgs = vec![plain_tool_msg(30_000)];
        let first_saved = ContextManager::microcompact_messages(&mut msgs);
        assert!(first_saved > 0);
        let text = msgs[0].content.as_text();
        assert!(text.contains(HARD_TRIMMED_MARKER), "应保留硬截断标记");
        assert!(!text.contains(SOFT_TRIMMED_MARKER), "不得被二次软裁剪");
        // 硬截断保留 6000 头 + 3000 尾，输出应明显大于 soft 的 ~3.1KB
        assert!(text.len() > 8_000, "硬截断结果不应被 soft 二次压缩");
        let frozen = text.to_string();
        for round in 0..5 {
            let saved = ContextManager::microcompact_messages(&mut msgs);
            assert_eq!(saved, 0, "第 {round} 轮硬截断结果被重复改写");
            assert_eq!(msgs[0].content.as_text(), frozen);
        }
    }

    /// 模拟 compact_pipeline 的真实顺序（预算层 → 微压缩层）连续 5 轮构建：
    /// 大输出首轮收敛，之后整条历史字节完全冻结。
    #[test]
    fn pipeline_layers_reach_stable_fixed_point_across_builds() {
        let budget = 80_000usize;
        let mut msgs = vec![plain_tool_msg(200_000)];
        // 第 1 轮构建
        ContextManager::apply_tool_result_budget(&mut msgs, budget);
        ContextManager::microcompact_messages(&mut msgs);
        let frozen = msgs[0].content.as_text().to_string();
        assert!(frozen.contains(HARD_TRIMMED_MARKER));
        for round in 0..5 {
            let b = ContextManager::apply_tool_result_budget(&mut msgs, budget);
            let m = ContextManager::microcompact_messages(&mut msgs);
            assert_eq!((b, m), (0, 0), "第 {round} 轮仍发生压缩改写");
            assert_eq!(msgs[0].content.as_text(), frozen);
        }
    }
}
