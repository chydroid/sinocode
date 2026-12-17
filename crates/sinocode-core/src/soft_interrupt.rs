// =============================================================================
// SinoCode Core - 软中断队列系统 (Soft Interrupt System)
// =============================================================================
// + `soft_interrupt_store.rs`：
// - 允许用户在 agent 执行期间发送消息，不打断当前工具执行
// - 消息排队到下一个安全点（工具执行后、流式无工具调用时）注入
// - 支持 urgent 级别：紧急中断跳过剩余待执行工具，立即注入
// - 持久化到磁盘，崩溃恢复后不丢失
//
// 解决的问题：
//   用户在 agent 执行长任务时想补充信息或纠正方向，当前只能等到下一轮迭代。
//   软中断让用户消息排队，在安全点注入，提升交互体验。
//
// 与 sinocode 现有 E4 Queued Prompts 的区别：
//   - Queued Prompts：在 run 开始前排队，run 结束后处理
//   - Soft Interrupt：在 run 执行中排队，在安全点注入到当前 turn
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// 软中断来源
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SoftInterruptSource {
    /// 用户在 agent 执行期间发送的新消息
    UserMessage,
    /// 系统通知（如配置变更、文件外部修改等）
    SystemNotification,
    /// 工具建议（如 post_edit 扫描发现的问题）
    ToolSuggestion,
    /// 手动上下文压缩（/compact 命令）——content 存放可选的压缩指令（user directives）
    ManualCompact,
}

/// 软中断条目
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SoftInterrupt {
    /// 消息内容
    pub content: String,
    /// 是否紧急（紧急中断跳过剩余待执行工具）
    pub urgent: bool,
    /// 来源
    pub source: SoftInterruptSource,
    /// 入队时间
    pub enqueued_at: DateTime<Utc>,
}

/// 已注入的软中断记录
#[derive(Debug, Clone)]
pub struct InjectedSoftInterrupt {
    /// 原始软中断
    pub interrupt: SoftInterrupt,
    /// 注入时间
    pub injected_at: DateTime<Utc>,
}

/// 进程级全局队列：session_id -> Vec<SoftInterrupt>
static QUEUE: OnceLock<Mutex<HashMap<String, Vec<SoftInterrupt>>>> = OnceLock::new();

/// 本进程内已从磁盘恢复过的会话集合（防重复恢复导致的插话重复注入）。
/// `AgentLoop::set_session_id` 每次装配/重建/每轮 run 前都会调用，
/// 而 restore 是向内存队列 extend 追加，不设幂等会在重建时把同一条插话
/// 反复追加。`clear_session` 时移除，允许清零后重新恢复。
static RESTORED: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

fn restored() -> &'static Mutex<std::collections::HashSet<String>> {
    RESTORED.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// 已从内存队列取出、尚未确认注入的软中断（in-flight）。
///
/// `take_*` 只把条目从队列移到 in-flight，持久化快照是「队列 ∪ in-flight」，
/// 因此「取走后、注入前」崩溃不会丢插话；注入完成后由 `settle_taken` 清除。
static IN_FLIGHT: OnceLock<Mutex<HashMap<String, Vec<SoftInterrupt>>>> = OnceLock::new();

fn in_flight() -> &'static Mutex<HashMap<String, Vec<SoftInterrupt>>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 获取全局队列
fn queue() -> &'static Mutex<HashMap<String, Vec<SoftInterrupt>>> {
    QUEUE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 持久化目录（sinocode home 下的 soft-interrupts/）
///
/// 测试可通过环境变量 `SINOCODE_SOFT_INTERRUPT_DIR` 覆盖，
/// 避免写入真实用户目录（沙箱限制/测试隔离）。
fn store_dir() -> std::path::PathBuf {
    if let Ok(custom) = std::env::var("SINOCODE_SOFT_INTERRUPT_DIR") {
        if !custom.is_empty() {
            return std::path::PathBuf::from(custom);
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".sinocode").join("soft-interrupts")
}

/// 持久化文件路径
fn store_path(session_id: &str) -> std::path::PathBuf {
    // 替换路径分隔符，避免 session_id 包含 / 导致目录穿越
    let safe_id = session_id.replace(['/', '\\', ':'], "_");
    store_dir().join(format!("{}.json", safe_id))
}

/// 递增序号，为每次持久化生成唯一临时文件名（R13-SI-001）
static PERSIST_TMP_SEQ: OnceLock<std::sync::atomic::AtomicU64> = OnceLock::new();
fn next_persist_tmp_seq() -> u64 {
    PERSIST_TMP_SEQ
        .get_or_init(|| std::sync::atomic::AtomicU64::new(0))
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 将软中断入队
///
/// # 参数
/// - `session_id`: 会话 ID
/// - `content`: 消息内容
/// - `urgent`: 是否紧急（紧急中断跳过剩余待执行工具）
/// - `source`: 来源
pub fn queue_soft_interrupt(
    session_id: &str,
    content: String,
    urgent: bool,
    source: SoftInterruptSource,
) {
    let interrupt = SoftInterrupt {
        content,
        urgent,
        source,
        enqueued_at: Utc::now(),
    };

    let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
    q.entry(session_id.to_string()).or_default().push(interrupt);

    debug!(
        "SoftInterrupt 入队: session={}, urgent={}",
        session_id, urgent
    );

    // 持久化（best-effort）
    drop(q);
    let _ = persist_soft_interrupts(session_id);
}

/// 入队一次手动上下文压缩请求（/compact 命令）
///
/// 以 `urgent=true` 的 `ManualCompact` 软中断入队，运行中的 Agent 会在下一个
/// 安全点（工具执行后 / 迭代边界）取出并调用 `step_compact`。
/// `directives` 为可选的压缩指令（可为空字符串），供用户自定义压缩要求。
pub fn queue_manual_compact(session_id: &str, directives: &str) {
    queue_soft_interrupt(
        session_id,
        directives.to_string(),
        true,
        SoftInterruptSource::ManualCompact,
    );
}

/// 仅取出指定来源的软中断（供手动压缩等需特殊处理的来源使用）
///
/// 与 `take_post_tool_soft_interrupt` 类似，但只取 `source` 匹配的中断，
/// 其余来源的软中断保留在队列中等待后续注入。
pub fn take_source_soft_interrupt(
    session_id: &str,
    source: SoftInterruptSource,
) -> Vec<SoftInterrupt> {
    let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
    let Some(interrupts) = q.get_mut(session_id) else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    let mut remaining: Vec<SoftInterrupt> = Vec::new();
    for i in interrupts.drain(..) {
        if i.source == source {
            taken.push(i);
        } else {
            remaining.push(i);
        }
    }
    if taken.is_empty() {
        if remaining.is_empty() {
            q.remove(session_id);
        } else {
            *interrupts = remaining;
        }
        drop(q);
        let _ = persist_soft_interrupts(session_id);
        return Vec::new();
    }
    if remaining.is_empty() {
        q.remove(session_id);
    } else {
        *interrupts = remaining;
    }
    // 取走的条目转入 in-flight：注入确认前仍随持久化快照保留（锁序 queue → in_flight）
    {
        let mut f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        f.entry(session_id.to_string())
            .or_default()
            .extend(taken.iter().cloned());
    }
    drop(q);

    debug!(
        "SoftInterrupt 取出 {} 条 (source={:?}, session={})",
        taken.len(),
        source,
        session_id
    );

    let _ = persist_soft_interrupts(session_id);
    taken
}

/// 在工具执行后取出待注入的软中断
///
/// 如果有紧急中断，返回所有待注入的软中断（紧急中断会导致跳过剩余工具）。
/// 如果只有非紧急中断，也返回它们（在工具执行后的安全点注入）。
///
/// # 返回
/// 待注入的软中断列表（按入队顺序），如果没有则返回空 Vec
pub fn take_post_tool_soft_interrupt(session_id: &str) -> Vec<SoftInterrupt> {
    let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
    let interrupts = match q.get_mut(session_id) {
        Some(v) if !v.is_empty() => std::mem::take(v),
        _ => return Vec::new(),
    };
    // 取走的条目转入 in-flight：注入确认前仍随持久化快照保留（锁序 queue → in_flight）
    {
        let mut f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        f.entry(session_id.to_string())
            .or_default()
            .extend(interrupts.iter().cloned());
    }
    drop(q);

    debug!(
        "SoftInterrupt 取出 {} 条待注入 (session={})",
        interrupts.len(),
        session_id
    );

    // 持久化（队列已清空，条目转入 in-flight，仍会写入快照）
    let _ = persist_soft_interrupts(session_id);

    interrupts
}

/// 结算一批已取出的软中断（in-flight）。
///
/// - `acked`：已完成注入，从 in-flight 移除（此后崩溃不再恢复，避免重复注入）。
/// - `requeue`：本次不注入，放回队列尾部等待下一个安全点。
///
/// 两步在同一把锁内完成且只持久化一次，杜绝「既在 in-flight 又在队列」的重复窗口。
pub fn settle_taken(session_id: &str, acked: &[SoftInterrupt], requeue: &[SoftInterrupt]) {
    {
        let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
        let mut f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = f.get_mut(session_id) {
            for a in acked.iter().chain(requeue.iter()) {
                if let Some(pos) = list.iter().position(|i| i == a) {
                    list.remove(pos);
                }
            }
            if list.is_empty() {
                f.remove(session_id);
            }
        }
        if !requeue.is_empty() {
            q.entry(session_id.to_string())
                .or_default()
                .extend(requeue.iter().cloned());
        }
    }
    let _ = persist_soft_interrupts(session_id);
}

/// 检查是否有紧急中断待处理
///
/// 用于 agent 主循环在执行工具前检查：如果有紧急中断，
/// 跳过剩余工具执行，立即进入注入流程。
pub fn has_urgent_interrupt(session_id: &str) -> bool {
    let q = queue().lock().unwrap_or_else(|e| e.into_inner());
    q.get(session_id)
        .map(|v| v.iter().any(|i| i.urgent))
        .unwrap_or(false)
}

/// 获取待注入的软中断数量（不取出）
pub fn pending_count(session_id: &str) -> usize {
    let q = queue().lock().unwrap_or_else(|e| e.into_inner());
    q.get(session_id).map(|v| v.len()).unwrap_or(0)
}

/// 清除指定 session 的所有软中断
pub fn clear_session(session_id: &str) {
    {
        let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
        q.remove(session_id);
        let mut f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        f.remove(session_id);
    }
    {
        let mut r = restored().lock().unwrap_or_else(|e| e.into_inner());
        r.remove(session_id);
    }

    // 删除持久化文件
    let path = store_path(session_id);
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
}

/// 持久化软中断到磁盘
///
/// 将当前队列快照写入 `~/.sinocode/soft-interrupts/{session_id}.json`。
/// 崩溃恢复后可通过 `restore_persisted_soft_interrupts` 还原。
fn persist_soft_interrupts(session_id: &str) -> std::io::Result<()> {
    // 快照 = 队列 ∪ in-flight：取走后未确认注入的条目也必须落盘（锁序 queue → in_flight）
    let interrupts = {
        let q = queue().lock().unwrap_or_else(|e| e.into_inner());
        let mut queued = q.get(session_id).cloned().unwrap_or_default();
        let f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(taken) = f.get(session_id) {
            queued.extend(taken.iter().cloned());
        }
        queued
    };

    let dir = store_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
    }

    let path = store_path(session_id);
    let json = serde_json::to_string_pretty(&interrupts)?;
    // R7-BUG-007 修复：原实现 std::fs::write 非原子，崩溃时可能留下半截文件，
    // 导致 restore_persisted_soft_interrupts 解析失败丢失待注入中断。
    // 改用 tmp + sync_all + rename 原子写入，与 checkpoint.rs 保持一致。
    // R13-SI-001 修复：R7-BUG-007 只用固定 `json.tmp`，但 persist 是在释放
    // queue 锁之后执行的，同一 session 的并发 queue_soft_interrupt/take_* 会
    // 对同一 tmp 路径并发 File::create(截断)/write/rename，可能把半截或相互
    // 覆盖的缓冲 rename 到目标文件，导致持久化损坏（崩溃恢复解析失败）。
    // 改用递增序号生成唯一 tmp 名，每次写独占、完整落盘后再原子替换。
    let tmp_path = path.with_extension(format!("json.tmp{}", next_persist_tmp_seq()));
    let write_result: std::io::Result<()> = (|| {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, &path)?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    debug!(
        "SoftInterrupt 持久化: session={}, count={}",
        session_id,
        interrupts.len()
    );

    Ok(())
}

/// 从磁盘恢复持久化的软中断
///
/// 会话恢复时调用，将磁盘上的软中断加载回内存队列。
///
/// # 返回
/// 恢复的软中断数量
pub fn restore_persisted_soft_interrupts(session_id: &str) -> usize {
    // 幂等：同一进程内同一会话只恢复一次（set_session_id 会反复调用）
    {
        let mut r = restored().lock().unwrap_or_else(|e| e.into_inner());
        if !r.insert(session_id.to_string()) {
            return 0;
        }
    }

    let path = store_path(session_id);
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return 0,
    };

    let interrupts: Vec<SoftInterrupt> = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            debug!(
                "SoftInterrupt 恢复失败（JSON 解析错误）: session={}, error={}",
                session_id, e
            );
            return 0;
        }
    };

    let count = interrupts.len();
    if count == 0 {
        return 0;
    }

    // BUG-004 修复：使用 entry().or_default().extend() 追加而非覆盖，
    // 避免恢复时丢失已通过 queue_soft_interrupt 入队的新中断
    let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
    q.entry(session_id.to_string())
        .or_default()
        .extend(interrupts);
    drop(q);

    debug!(
        "SoftInterrupt 恢复: session={}, count={}",
        session_id, count
    );

    count
}

/// 将软中断转换为系统消息文本
///
/// 将多条软中断合并为一条系统消息，注入到对话历史中。
/// 格式：
/// ```text
/// [用户补充信息]
/// 1. (紧急) <content1>
/// 2. <content2>
/// ```
pub fn format_injected_message(interrupts: &[SoftInterrupt]) -> Option<String> {
    if interrupts.is_empty() {
        return None;
    }

    let mut output = String::new();
    output.push_str("[用户补充信息]\n");

    for (idx, interrupt) in interrupts.iter().enumerate() {
        let prefix = if interrupt.urgent { "(紧急) " } else { "" };
        output.push_str(&format!("{}. {}{}\n", idx + 1, prefix, interrupt.content));
    }

    // 兜底：提示模型在回应补充信息后，继续完成插话前尚未结束的原有任务，
    // 避免模型把插话当作新的主指令而提前结束本轮任务。
    output
        .push_str("请在处理以上补充信息后，继续完成你尚未结束的原有任务，不要提前结束本轮任务。\n");

    Some(output)
}

/// 插话注入消息的头部标记（与 [`format_injected_message`] 的产物一致）
pub const INJECTED_HEADER: &str = "[用户补充信息]";

/// 注入消息尾部追加的「强提醒指令」前缀（见 `AgentLoop::inject_soft_interrupts`）
const INJECTED_INSTRUCTION_PREFIX: &str = "[指令] 你刚收到上述用户插话";

/// 注入消息尾部追加的「兜底指令」行首
const INJECTED_FALLBACK_PREFIX: &str = "请在处理以上补充信息后，";

/// 把 [`format_injected_message`] 生成的包装文本还原成用户原话（逐条）。
///
/// 包装文本是**模型可见**的协议：正文 + `[指令] …` 强提醒 + 兜底段落，
/// 目的是让弱模型把插话当新指令回应。它不属于用户说过的话——展示层若原样
/// 渲染，用户会看到自己从未输入过的指令段落，且同一句插话会出现两次
/// （一次乐观气泡、一次包装消息）。
///
/// 返回 `None` 表示「这不是插话注入消息」，调用方按普通 user 消息处理。
/// 正常消息一进函数就在头部判断失败返回，开销只有一次 `strip_prefix`。
///
/// 注：`content` 本身允许含换行，故按「序号行」切分、非序号行并回上一条；
/// 尾部两段协议文本先按已知前缀截断，避免被误当成插话正文。
pub fn parse_injected_message(text: &str) -> Option<Vec<String>> {
    let rest = text.trim_start().strip_prefix(INJECTED_HEADER)?;
    // 头部之后必须以换行收尾（`[用户补充信息]\n1. …`）
    let rest = rest.strip_prefix('\n')?;

    // 先截掉协议尾部：`[指令]` 段（含其后的任何内容）与兜底段
    let body = match rest.find(INJECTED_INSTRUCTION_PREFIX) {
        Some(pos) => {
            // 回退到该行行首，别把上一条的正文尾巴一起切掉
            let line_start = rest[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
            &rest[..line_start]
        }
        None => rest,
    };
    let body = match body.find(INJECTED_FALLBACK_PREFIX) {
        Some(pos) => {
            let line_start = body[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
            &body[..line_start]
        }
        None => body,
    };

    // 逐条收集：`N. (紧急) 正文`；正文含换行时并入上一条
    let mut items: Vec<String> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        let is_new_item = trimmed
            .split_once(". ")
            .map(|(num, _)| num.chars().all(|c| c.is_ascii_digit()) && !num.is_empty())
            .unwrap_or(false);
        if is_new_item {
            let mut content = trimmed.split_once(". ").map(|(_, c)| c).unwrap_or("");
            if let Some(c) = content.strip_prefix("(紧急) ") {
                content = c;
            }
            items.push(content.to_string());
        } else {
            // 头部之后不是序号行：不是本格式的产物，放弃解析
            let last = items.last_mut()?;
            last.push('\n');
            last.push_str(trimmed);
        }
    }

    if items.is_empty() {
        return None;
    }
    Some(items)
}

// =============================================================================
// 单元测试
// =============================================================================

/// 测试专用的临时存储目录（仅 test 构建可见）。
///
/// 在第一次调用时设置环境变量 `SINOCODE_SOFT_INTERRUPT_DIR` 指向临时目录，
/// 避免写入真实用户目录；所有测试共用一个目录（tempdir 泄漏到进程退出，
/// 由系统清理），其他模块的测试也调它，保证进程内只有一个目录源。
#[cfg(test)]
pub(crate) fn setup_test_dir() {
    static TEST_DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    TEST_DIR.get_or_init(|| {
        let dir = tempfile::tempdir().ok().map(|t| t.keep());
        if let Some(ref p) = dir {
            std::env::set_var("SINOCODE_SOFT_INTERRUPT_DIR", p);
        }
        dir
    });
}

/// 测试辅助：只清空内存态（队列 / in-flight / 已恢复标记），**保留磁盘快照**，
/// 用来模拟「取走后、注入前进程崩溃」后的重启。
#[cfg(test)]
pub(crate) fn reset_memory_for_test(session_id: &str) {
    {
        let mut q = queue().lock().unwrap_or_else(|e| e.into_inner());
        q.remove(session_id);
    }
    {
        let mut f = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        f.remove(session_id);
    }
    {
        let mut r = restored().lock().unwrap_or_else(|e| e.into_inner());
        r.remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_queue_and_take() {
        setup_test_dir();
        clear_session("test_queue_and_take");

        queue_soft_interrupt(
            "test_queue_and_take",
            "请改用 TypeScript".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        queue_soft_interrupt(
            "test_queue_and_take",
            "记得加注释".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );

        assert_eq!(pending_count("test_queue_and_take"), 2);

        let taken = take_post_tool_soft_interrupt("test_queue_and_take");
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].content, "请改用 TypeScript");
        assert_eq!(taken[1].content, "记得加注释");

        // 取出后队列应清空
        assert_eq!(pending_count("test_queue_and_take"), 0);
    }

    #[test]
    fn test_urgent_interrupt() {
        clear_session("test_urgent");

        queue_soft_interrupt(
            "test_urgent",
            "停一下，方向不对".to_string(),
            true,
            SoftInterruptSource::UserMessage,
        );

        assert!(has_urgent_interrupt("test_urgent"));
    }

    #[test]
    fn test_no_urgent_interrupt() {
        setup_test_dir();
        clear_session("test_no_urgent");

        queue_soft_interrupt(
            "test_no_urgent",
            "补充一下".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );

        assert!(!has_urgent_interrupt("test_no_urgent"));
    }

    #[test]
    fn test_mixed_urgent_and_normal() {
        clear_session("test_mixed");

        queue_soft_interrupt(
            "test_mixed",
            "normal message".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        queue_soft_interrupt(
            "test_mixed",
            "URGENT: stop".to_string(),
            true,
            SoftInterruptSource::SystemNotification,
        );

        assert!(has_urgent_interrupt("test_mixed"));
        assert_eq!(pending_count("test_mixed"), 2);
    }

    #[test]
    fn test_clear_session() {
        queue_soft_interrupt(
            "test_clear",
            "msg".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        assert_eq!(pending_count("test_clear"), 1);

        clear_session("test_clear");
        assert_eq!(pending_count("test_clear"), 0);
    }

    #[test]
    fn test_take_empty_returns_empty() {
        clear_session("test_take_empty");
        let taken = take_post_tool_soft_interrupt("test_take_empty");
        assert!(taken.is_empty());
    }

    #[test]
    fn test_format_injected_message_empty() {
        let result = format_injected_message(&[]);
        assert!(result.is_none());
    }

    #[test]
    fn test_format_injected_message_normal() {
        let interrupts = vec![
            SoftInterrupt {
                content: "改用 Python".to_string(),
                urgent: false,
                source: SoftInterruptSource::UserMessage,
                enqueued_at: Utc::now(),
            },
            SoftInterrupt {
                content: "加错误处理".to_string(),
                urgent: false,
                source: SoftInterruptSource::UserMessage,
                enqueued_at: Utc::now(),
            },
        ];

        let result = format_injected_message(&interrupts).unwrap();
        assert!(result.contains("[用户补充信息]"));
        assert!(result.contains("1. 改用 Python"));
        assert!(result.contains("2. 加错误处理"));
        // 兜底：必须包含"继续完成原有任务"指令
        assert!(result.contains("继续完成你尚未结束的原有任务"));
    }

    #[test]
    fn test_format_injected_message_urgent() {
        let interrupts = vec![SoftInterrupt {
            content: "立即停止".to_string(),
            urgent: true,
            source: SoftInterruptSource::UserMessage,
            enqueued_at: Utc::now(),
        }];

        let result = format_injected_message(&interrupts).unwrap();
        assert!(result.contains("(紧急)"));
        assert!(result.contains("立即停止"));
        assert!(result.contains("继续完成你尚未结束的原有任务"));
    }

    #[test]
    fn test_persist_and_restore() {
        setup_test_dir();
        clear_session("test_persist_restore");

        queue_soft_interrupt(
            "test_persist_restore",
            "persistent message".to_string(),
            true,
            SoftInterruptSource::UserMessage,
        );

        // 持久化（queue_soft_interrupt 内部已调用）
        let _ = persist_soft_interrupts("test_persist_restore");

        // 清除内存队列
        {
            let mut q = queue().lock().unwrap();
            q.remove("test_persist_restore");
        }

        assert_eq!(pending_count("test_persist_restore"), 0);

        // 从磁盘恢复
        let restored = restore_persisted_soft_interrupts("test_persist_restore");
        assert_eq!(restored, 1);
        assert_eq!(pending_count("test_persist_restore"), 1);

        // 验证恢复的内容
        let taken = take_post_tool_soft_interrupt("test_persist_restore");
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].content, "persistent message");
        assert!(taken[0].urgent);

        // 清理
        clear_session("test_persist_restore");
    }

    #[test]
    fn test_restore_nonexistent() {
        let restored = restore_persisted_soft_interrupts("nonexistent_session_99999");
        assert_eq!(restored, 0);
    }

    /// 往返：format → （AgentLoop 追加指令尾部）→ parse 必须还原原始正文。
    ///
    /// 展示层靠这条对称性不把模型可见的协议文本渲染成用户输入。
    #[test]
    fn test_parse_injected_message_roundtrip() {
        let interrupts = vec![
            SoftInterrupt {
                content: "改用 Python".to_string(),
                urgent: false,
                source: SoftInterruptSource::UserMessage,
                enqueued_at: Utc::now(),
            },
            SoftInterrupt {
                content: "加错误处理".to_string(),
                urgent: false,
                source: SoftInterruptSource::UserMessage,
                enqueued_at: Utc::now(),
            },
        ];
        let text = format_injected_message(&interrupts).unwrap()
            + "\n[指令] 你刚收到上述用户插话。请优先处理并明确回应；"
            + "若需调整行为立即调整。回应后继续完成原有未结束任务，"
            + "不要因插话丢失进度，也不要直接结束本轮任务。";
        let parsed = parse_injected_message(&text).expect("应识别为插话注入消息");
        assert_eq!(parsed, vec!["改用 Python", "加错误处理"]);
        // 协议文本不得泄漏进正文
        assert!(!parsed.iter().any(|s| s.contains("[指令]")));
        assert!(!parsed.iter().any(|s| s.contains("原有任务")));
    }

    #[test]
    fn test_parse_injected_message_keeps_urgent_marker_out_of_content() {
        let interrupts = vec![SoftInterrupt {
            content: "立即停止".to_string(),
            urgent: true,
            source: SoftInterruptSource::UserMessage,
            enqueued_at: Utc::now(),
        }];
        let text = format_injected_message(&interrupts).unwrap();
        let parsed = parse_injected_message(&text).unwrap();
        assert_eq!(parsed, vec!["立即停止"], "(紧急) 是协议前缀，不是正文");
    }

    /// 插话正文本身可以含换行：后续非序号行必须并回上一条，不能丢。
    #[test]
    fn test_parse_injected_message_preserves_multiline_content() {
        let interrupts = vec![SoftInterrupt {
            content: "第一行\n第二行".to_string(),
            urgent: false,
            source: SoftInterruptSource::UserMessage,
            enqueued_at: Utc::now(),
        }];
        let text = format_injected_message(&interrupts).unwrap();
        let parsed = parse_injected_message(&text).unwrap();
        assert_eq!(parsed, vec!["第一行\n第二行"]);
    }

    /// 普通用户消息（含以 `[` 开头的正文）不能被误判成插话注入。
    #[test]
    fn test_parse_injected_message_rejects_plain_messages() {
        assert!(parse_injected_message("帮我改一下这个函数").is_none());
        assert!(parse_injected_message("[用户补充信息] 但格式不对").is_none());
        assert!(parse_injected_message("[用户补充信息]\n没有序号行").is_none());
        assert!(parse_injected_message("").is_none());
    }

    #[test]
    fn test_multiple_sessions_isolated() {
        setup_test_dir();
        clear_session("test_multi_a");
        clear_session("test_multi_b");

        queue_soft_interrupt(
            "test_multi_a",
            "msg A".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        queue_soft_interrupt(
            "test_multi_b",
            "msg B".to_string(),
            true,
            SoftInterruptSource::UserMessage,
        );

        assert!(!has_urgent_interrupt("test_multi_a"));
        assert!(has_urgent_interrupt("test_multi_b"));

        // 取出 A 不影响 B
        let taken_a = take_post_tool_soft_interrupt("test_multi_a");
        assert_eq!(taken_a.len(), 1);
        assert_eq!(pending_count("test_multi_b"), 1);

        clear_session("test_multi_a");
        clear_session("test_multi_b");
    }

    /// 取走后、注入前崩溃：条目已离开待注入队列，但仍在 in-flight，
    /// 持久化快照必须保留它，重启后恢复并重注入（否则插话静默丢失）。
    #[test]
    fn test_taken_interrupt_survives_crash_until_settled() {
        setup_test_dir();
        let sid = "test_taken_survives_crash";
        clear_session(sid);
        queue_soft_interrupt(
            sid,
            "别动 Cargo.toml".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );

        let taken = take_post_tool_soft_interrupt(sid);
        assert_eq!(taken.len(), 1);
        assert_eq!(pending_count(sid), 0, "已取出的条目不在待注入队列里");

        // 模拟进程崩溃重启：内存清空，磁盘快照保留（含 in-flight）
        reset_memory_for_test(sid);
        assert_eq!(restore_persisted_soft_interrupts(sid), 1);
        assert_eq!(pending_count(sid), 1);
        let recovered = take_post_tool_soft_interrupt(sid);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].content, "别动 Cargo.toml");

        // 注入确认后 ack：再次崩溃也不再重放
        settle_taken(sid, &recovered, &[]);
        reset_memory_for_test(sid);
        assert_eq!(restore_persisted_soft_interrupts(sid), 0);
        assert_eq!(pending_count(sid), 0);

        clear_session(sid);
    }

    /// set_session_id 每轮/重建都会调 restore，进程内必须只恢复一次，
    /// 否则同一条插话会被反复追加进队列。
    #[test]
    fn test_restore_is_idempotent_within_process() {
        setup_test_dir();
        let sid = "test_restore_idempotent";
        clear_session(sid);
        queue_soft_interrupt(
            sid,
            "只恢复一次".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        reset_memory_for_test(sid);

        assert_eq!(restore_persisted_soft_interrupts(sid), 1);
        assert_eq!(restore_persisted_soft_interrupts(sid), 0);
        assert_eq!(pending_count(sid), 1);

        clear_session(sid);
    }

    /// 非用户来源放回队列时，in-flight 必须同步移除该条目：
    /// 否则持久化快照会同时含队列与 in-flight 两份，重启后重复注入。
    #[test]
    fn test_settle_taken_requeue_keeps_single_copy() {
        setup_test_dir();
        let sid = "test_settle_requeue";
        clear_session(sid);
        queue_soft_interrupt(
            sid,
            "用户 follow-up".to_string(),
            false,
            SoftInterruptSource::UserMessage,
        );
        queue_soft_interrupt(
            sid,
            "系统通知".to_string(),
            false,
            SoftInterruptSource::SystemNotification,
        );

        // 模拟 drain_follow_up_soft_interrupts：只消费 UserMessage，其余放回队列
        let taken = take_post_tool_soft_interrupt(sid);
        assert_eq!(taken.len(), 2);
        let user: Vec<SoftInterrupt> = taken
            .iter()
            .filter(|i| i.source == SoftInterruptSource::UserMessage)
            .cloned()
            .collect();
        let others: Vec<SoftInterrupt> = taken
            .iter()
            .filter(|i| i.source != SoftInterruptSource::UserMessage)
            .cloned()
            .collect();
        settle_taken(sid, &[], &others);
        settle_taken(sid, &user, &[]);
        assert_eq!(pending_count(sid), 1);

        reset_memory_for_test(sid);
        assert_eq!(
            restore_persisted_soft_interrupts(sid),
            1,
            "重启后应只恢复放回队列的那一条，不得重复"
        );
        let recovered = take_post_tool_soft_interrupt(sid);
        assert_eq!(recovered[0].content, "系统通知");

        clear_session(sid);
    }
}
