// =============================================================================
// SinoCode Core - 会话持久化存储
// =============================================================================
// 负责会话的持久化存储和恢复，包括：
// 1. 会话数据的序列化与反序列化
// 2. 会话文件的读写（每个会话一个 JSON 文件）
// 3. 会话元数据的列表查询（不加载完整对话历史）
// 4. 会话的导出（Markdown / JSON）
// =============================================================================

use crate::agent::AgentLoopState;
use crate::agent::AgentStreamEvent;
use crate::context::ContextSnapshot;
use crate::error::{CoreError, CoreResult};
use crate::message_rewind::MessageRewindSnapshot;
use crate::session::{Session, SessionConfig, SessionSnapshot, SessionStatus};
use crate::session_store_sqlite::SqliteIndex;
use chrono::{DateTime, Local, Utc};
use jsonl_mirror::MirrorState;
use serde::{Deserialize, Serialize};
use sinocode_models::types::{ChatMessage, ContentBlock, MessageContent};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// 按 session_id 串行化写入的锁条目：(代次，互斥锁)。
/// 代次在 delete 成功后递增，使在途旧代次保存失效。
type WriteLockEntry = (u64, Arc<Mutex<()>>);

/// 会话 v2 阶段 A：append-only JSONL 镜像（与 JSON 权威存储双写）
mod jsonl_mirror;

pub use jsonl_mirror::MirrorAudit;

/// 原子写入临时文件的进程内自增计数器。
/// 配合进程 id 生成唯一的临时文件名，防止多进程并发保存同一会话时踩踏同一个 tmp。
static TMP_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 会话归档标记文件名（`storage_dir/archived_sessions.json`）。
///
/// 为什么不写进会话 JSON / SQLite 索引：归档是 GUI 的展示层状态，和会话正文、
/// 项目归属、条目树等权威数据没有关系。用独立 sidecar 记录 id 集合，
/// 不触发会话文件格式与索引表迁移，也不会因归档标记改动而触碰压缩/镜像等
/// 事故阈值区；读取失败（文件缺失/损坏）一律按「无归档」降级。
const ARCHIVE_INDEX_FILE: &str = "archived_sessions.json";

/// 归档标记 sidecar 的落盘结构。
#[derive(Debug, Default, Serialize, Deserialize)]
struct ArchivedIndex {
    /// 已归档的会话 id（BTreeSet 保证文件内容稳定、便于 diff）
    #[serde(default)]
    archived: std::collections::BTreeSet<String>,
}

/// 剥离用户消息正文里注入的 `<retrieved_context>…</retrieved_context>` 块。
///
/// 这些块是当轮记忆检索的临时上下文（由宿主或 `fold_retrieved_context`
/// 拼进用户消息），**不是用户指令**。若随会话持久化，`/resume` 恢复后会
/// 被当成用户说过的话回显，后续轮次里还会被模型误读成指令。因此读、写
/// 两侧统一清理。
pub fn strip_retrieved_context_blocks(text: &str) -> String {
    const OPEN: &str = "<retrieved_context>";
    const CLOSE: &str = "</retrieved_context>";
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        match after.find(CLOSE) {
            Some(end) => rest = &after[end + CLOSE.len()..],
            // 未闭合：按「从这里到结尾都是注入块」处理，宁可少显示也不外泄
            None => rest = "",
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// 会话标题是否只是「继续」类续跑片段（不是任务起点）。
///
/// 续跑片段是上一个任务的中途续接（首条用户消息就是「继续」，或宿主注入的
/// 「用户回复【继续】…」提示），不是独立任务。会话列表只展示任务起点，避免
/// 用户打开后从半截开始。
pub fn is_continuation_session_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() {
        return false;
    }
    let core = t
        .trim_start_matches(['【', '[', '（', '('])
        .trim_end_matches(['】', ']', '）', ')', '。', '.', '！', '!'])
        .trim();
    if matches!(core, "继续" | "continue" | "Continue" | "go on") {
        return true;
    }
    // 宿主注入的续跑提示（标题截断后仍保留该片段）
    t.contains("用户回复【继续】") || t.contains("用户回复[继续]")
}

/// 用户消息是否只是一句「继续」类续跑提示（含宿主包装）。
///
/// 「继续」的语义是**接着上一会话往下做**，不是新任务。宿主/用户在新会话里
/// 只发一句「继续」时，应当把上一会话接进来，而不是从空白历史重新开始。
pub fn is_continuation_prompt(text: &str) -> bool {
    let cleaned = strip_retrieved_context_blocks(text);
    let t = cleaned.trim();
    if t.is_empty() {
        return false;
    }
    let core = t
        .trim_start_matches(['【', '[', '（', '('])
        .trim_end_matches(['】', ']', '）', ')', '。', '.', '！', '!'])
        .trim();
    if matches!(core, "继续" | "continue" | "Continue" | "go on") {
        return true;
    }
    t.contains("用户回复【继续】") || t.contains("用户回复[继续]")
}

/// 从首条真实用户消息派生会话标题。
///
/// 随机会话名（「热情-海豚-82f868」）在 `/resume` 列表里认不出是哪个任务，
/// 会话一旦有正文就应当用用户自己的第一句话当标题。跳过三类不算「用户请求」
/// 的消息：只承载注入上下文的空消息、一句「继续」的续跑提示、以及本地执行的
/// 斜杠命令（`/resume`、`/save` 这类命令文本不是任务描述；提示词类命令如
/// `/review xxx` 仍算请求，保留）。引擎注入消息（agent-injected 标记或旧存量
/// 文本前缀，如导入投影的 `[分支摘要]`）同样不是用户请求，不得成为标题。
pub fn title_from_messages(messages: &[ChatMessage]) -> Option<String> {
    for message in messages
        .iter()
        .filter(|m| m.role == "user" && !crate::agent::is_agent_injected_user_message(m))
    {
        let text = strip_retrieved_context_blocks(&message.content.as_text());
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if one_line.is_empty() || is_continuation_prompt(&one_line) || is_local_slash(&one_line) {
            continue;
        }
        // 27 个汉字 / 52 个英文字母封顶，超限补 `…`（三端同一口径）。
        return Some(crate::session_title_ai::truncate_title_with_ellipsis(
            &one_line,
        ));
    }
    None
}

/// 是否为「端上本地执行/只给指引」的斜杠命令（这类命令文本不构成任务描述）
fn is_local_slash(text: &str) -> bool {
    use crate::slash_catalog::{canonical, CommandKind};
    let Some(rest) = text.strip_prefix('/') else {
        return false;
    };
    let name = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        canonical(&name).map(|spec| spec.kind),
        Some(CommandKind::Local) | Some(CommandKind::Guidance)
    )
}

/// 消息指纹：判断续跑片段是否已经并入会话（避免重复拼接）。
fn message_fingerprint(message: &ChatMessage) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    message.role.hash(&mut hasher);
    message.tool_call_id.hash(&mut hasher);
    message.content.as_text().hash(&mut hasher);
    hasher.finish()
}

// =============================================================================
// 消息稳定 id：会话文件迁移
// =============================================================================
// `ChatMessage::Serialize` 有意不输出 `id`（provider 请求体 / RPC / 导出
// JSONL 的字节保持不变），所以只有会话持久化这一层显式注入：
// - 写：`serialize_messages_with_ids` 在每条消息 JSON 上补 `id`；
// - 读：`deserialize_messages_with_ids` 把 `id` 读回消息对象；
// - 旧文件没有 `id`：`ensure_message_ids` 按「会话 id + 位置 + 内容」派生
//   确定性 id，同一会话每次加载都得到相同的键，分支摘要 / `context_edit`
//   才能稳定指向一条消息。读（load / mirror）与写（save / save_data）两侧
//   都调用，旧文件在第一次加载时即完成迁移。

/// 单条消息的持久化 JSON（协议 JSON + 显式 id）。
pub fn persisted_message_value(msg: &ChatMessage) -> Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(msg)?;
    if let (Some(id), Some(map)) = (msg.id.as_ref(), value.as_object_mut()) {
        map.insert("id".to_string(), serde_json::Value::String(id.clone()));
    }
    Ok(value)
}

/// 从持久化 JSON 数组还原消息（把 `id` 读回消息对象）。
pub fn messages_from_persisted_values(
    values: Vec<serde_json::Value>,
) -> Result<Vec<ChatMessage>, serde_json::Error> {
    values
        .into_iter()
        .map(|value| {
            let id = value
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            let mut msg: ChatMessage = serde_json::from_value(value)?;
            msg.id = id;
            Ok(msg)
        })
        .collect()
}

/// `SessionData.messages` / `SessionSnapshot.messages` 的序列化钩子。
pub fn serialize_messages_with_ids<S>(
    messages: &[ChatMessage],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeSeq;
    let mut seq = serializer.serialize_seq(Some(messages.len()))?;
    for msg in messages {
        let value = persisted_message_value(msg).map_err(serde::ser::Error::custom)?;
        seq.serialize_element(&value)?;
    }
    seq.end()
}

/// `SessionData.messages` / `SessionSnapshot.messages` 的反序列化钩子。
pub fn deserialize_messages_with_ids<'de, D>(deserializer: D) -> Result<Vec<ChatMessage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    messages_from_persisted_values(values).map_err(serde::de::Error::custom)
}

/// 旧会话的确定性 id：FNV-1a 64 over `session_id|index|role|tool_call_id|content`。
fn derived_message_id(session_id: &str, index: usize, msg: &ChatMessage) -> String {
    let material = format!(
        "{}|{}|{}|{}|{}",
        session_id,
        index,
        msg.role,
        msg.tool_call_id.as_deref().unwrap_or(""),
        msg.content.as_text()
    );
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in material.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("m-{hash:016x}")
}

/// 保证每条消息都有唯一、稳定的 id：已有且未重复的保留，其余确定性回填。
pub fn ensure_message_ids(session_id: &str, messages: &mut [ChatMessage]) {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, msg) in messages.iter_mut().enumerate() {
        let keep = msg
            .id
            .as_ref()
            .is_some_and(|id| !id.is_empty() && !seen.contains(id));
        if !keep {
            let mut id = derived_message_id(session_id, index, msg);
            while seen.contains(&id) {
                id = format!("{id}-{index}");
            }
            msg.id = Some(id);
        }
        if let Some(id) = msg.id.as_ref() {
            seen.insert(id.clone());
        }
    }
}

/// 整段重写（上下文压缩 / 规则降级压缩）时的 id 继承。
///
/// 压缩只替换历史头部、尾部消息通常原样保留；但 `compacted_messages()` 与
/// `auto_compact()` 都从 `PromptMessage` 重建（`id: None`），直接赋值会让所有
/// 消息丢掉 id，落盘时再由 [`ensure_message_ids`] 按内容派生 —— 同一条消息在
/// 压缩前后拿到不同 id，导出条目与 `context_edit.target_id` 立刻失效。
///
/// 因此先**从尾部对齐**找出未改动的消息、把原 id 带回来，再给剩余的新消息
/// （摘要、提示语等）即时发 uuid。best-effort：尾部一旦被改写就停止对齐，
/// 宁可让这些消息拿新 id，也不做内容模糊匹配（那会把 id 挂到别的消息上）。
pub fn carry_over_message_ids(old: &[ChatMessage], new: &mut [ChatMessage]) {
    let mut old_idx = old.len();
    let mut new_idx = new.len();
    while old_idx > 0 && new_idx > 0 {
        let (prev, next) = (&old[old_idx - 1], &new[new_idx - 1]);
        // 完整性判定必须覆盖 tool_calls 与多模态图片块：
        // - as_text() 只拼文本块、忽略 Image 块；仅比较它会让「图片内容变了、
        //   文本没变」的消息被误认未改动而继承旧 id。
        // - tool_calls 完全没比较：role/tool_call_id/as_text 相同的两条 assistant
        //   消息，即使 tool_calls 不同也会被认作同一条。
        // 用序列化值比对完整 content（文本 + 所有 blocks），并显式比对 tool_calls。
        let content_equal =
            serde_json::to_value(&prev.content).ok() == serde_json::to_value(&next.content).ok();
        // ToolCall 未实现 PartialEq，同样用序列化值比对（覆盖 id/call_type/function）
        let tool_calls_equal = serde_json::to_value(&prev.tool_calls).ok()
            == serde_json::to_value(&next.tool_calls).ok();
        let unchanged = prev.role == next.role
            && prev.tool_call_id == next.tool_call_id
            && content_equal
            && tool_calls_equal;
        if !unchanged {
            break;
        }
        if new[new_idx - 1].id.is_none() {
            new[new_idx - 1].id = prev.id.clone();
        }
        old_idx -= 1;
        new_idx -= 1;
    }
    for msg in new.iter_mut() {
        msg.ensure_stable_id();
    }
}

/// 会话读/写两侧的正文清洗：剥离注入的检索上下文块；清洗后为空的
/// 用户消息整条丢弃（它只是上下文载体，不含用户说的话）。
pub fn sanitize_messages(messages: &mut Vec<ChatMessage>) {
    messages.retain_mut(|m| {
        if m.role != "user" {
            return true;
        }
        match &mut m.content {
            MessageContent::Text(text) => {
                let cleaned = strip_retrieved_context_blocks(text);
                if cleaned.is_empty() {
                    return false;
                }
                if cleaned != *text {
                    *text = cleaned;
                }
                true
            }
            MessageContent::Blocks(blocks) => {
                for block in blocks.iter_mut() {
                    if let ContentBlock::Text { text } = block {
                        *text = strip_retrieved_context_blocks(text);
                    }
                }
                blocks.iter().any(|b| match b {
                    ContentBlock::Text { text } => !text.trim().is_empty(),
                    _ => true,
                })
            }
        }
    });
}

// =============================================================================
// 会话 ID 生成
// =============================================================================

/// 会话 ID 内的进程内单调递增序号：保证同一毫秒内多次生成也唯一，
/// 避免并发创建会话时（同一毫秒）ID 冲突覆盖彼此的文件。
static SESSION_ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// 生成人类可读的会话 ID：`{项目文件夹名}_{YYYYMMDDHHMMSS}{毫秒}{序号}`
///
/// - 项目文件夹名来自 `root_path` 的最后一段（根目录退化为 `"session"`）
/// - 时间为本地时间，精确到毫秒
/// - 追加进程内单调递增序号，保证同一毫秒内并发生成也唯一
/// - 项目名中的 Windows 非法文件名字符会被替换为 `_`，空字符串退化为 `"session"`
pub fn generate_session_id(root_path: Option<&Path>) -> String {
    let folder = root_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| {
            s.chars()
                .map(|c| match c {
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                    _ => c,
                })
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "session".to_string());

    let now = Local::now().format("%Y%m%d%H%M%S%3f");
    let seq = SESSION_ID_SEQ.fetch_add(1, Ordering::Relaxed) % 10000;
    format!("{}_{}{:04}", folder, now, seq)
}

// =============================================================================
// 会话元数据
// =============================================================================

/// v1.0.438：规范化项目根目录，供会话按项目隔离比对。
///
/// 为什么要专门规范化：项目路径在会话写入与查询两侧可能写法不同
/// （`E:\proj` vs `e:/proj/` vs 相对路径），若直接字符串比较，同一项目的
/// 会话会「查不到自己」。这里统一为「绝对路径 + 正斜杠 + 无尾分隔符 +
/// Windows 下转小写」，使比较稳定。
///
/// 磁盘上较 Windows 大小写不敏感，故小写归一可避免 `E:\Proj` 与
/// `e:\proj` 被当成两个项目。
pub fn normalize_project_root(path: &str) -> String {
    let p = path.trim();
    if p.is_empty() {
        return String::new();
    }
    let abs = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut s = abs.to_string_lossy().replace('\\', "/");
    // 去掉尾部多余分隔符（根目录 "/" 与盘符 "C:/" 除外）
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

/// 从会话 JSON 中解析项目标识，兼容 v1.0.438 之前的老会话。
///
/// # 为什么需要回填（v1.0.442）
///
/// v1.0.438 引入「按项目隔离对话历史」时，只让**新产生**的会话写 `project_root` 字段，
/// 却没有给存量会话补数据。实测用户的会话库里 139 条会话只有 4 条带该字段 ——
/// 剩下 99 条老会话全是 `None`，于是全部从任何项目的历史列表里消失：
/// 数据没丢，只是「无法确认归属 → 不展示」，用户看到的却是「之前的对话不见了」。
///
/// # 回填依据
///
/// 老会话的 `config.root_path` 里一直记着当时的**项目根绝对路径**
/// （实测分布：csip-php 25 条、novel_reader 21 条、xuebabaohe 10 条…），
/// 这正是当时 Agent 的工作根，与现在的 `project_root` 语义一致，可直接作为归属依据。
///
/// # 优先级
///
/// 1. 顶层 `project_root`（v1.0.438+ 的权威字段，非空即采用）
/// 2. `config.root_path`（老会话回填来源）
/// 3. `config.working_dir`（更老的会话可能只记了工作目录，作为兜底）
/// 4. 全都拿不到 → `None`，不归属任何项目（保持 v1.0.438 的既定语义：
///    无法确认归属就不展示，而不是猜一个项目误挂）
fn resolve_project_root(value: &serde_json::Value) -> Option<String> {
    // ① 权威字段：存在且非空串即采用
    if let Some(s) = value["project_root"].as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // ②③ 回填来源：老会话的工作根
    for key in ["root_path", "working_dir"] {
        if let Some(s) = value["config"][key].as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 会话元数据（用于列表显示，不包含完整对话历史）
///
/// 在列出所有会话时使用，避免加载每个会话的完整对话记录，
/// 从而提升列表查询性能。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 当前状态
    pub status: SessionStatus,
    /// 消息数量
    pub message_count: usize,
    /// 使用的模型名称
    pub model: String,
    /// 父会话 ID（如果是分支会话）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// v1.0.438：会话所属项目根目录（规范化后的绝对路径）。
    ///
    /// 为什么需要：GUI 的「对话历史」下拉此前列出**全部**项目��会话 ——
    /// 在 A 项目工作却能看到 B 项目的对话，违反直觉且可能误开。
    /// 隔离判据必须是「本会话在哪个项目下产生」，而非「当前打开了什么」。
    ///
    /// 兼容：`None` 表示旧会话（无项目标识）。`list_by_project` 对 `None` 的
    /// 处理是**不返回**（见该函数注释），避免旧会话在任意项目下泄露。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
}

/// 会话历史的项目分组视图：组内保留输入顺序（调用方一般已按时间排序），
/// 组间按「出现顺序」排列，未知项目集中到「未知项目」组，便于历史列表
/// 按会话所在项目折叠辨认。
#[derive(Debug, Clone)]
pub struct ProjectSessionGroup {
    /// 分组标题（项目根路径；无法归属时为「未知项目」）
    pub label: String,
    /// 该组内的会话元数据
    pub sessions: Vec<SessionMetadata>,
}

/// 把会话元数据按所属项目根分组。
///
/// 分组键用 `normalize_project_root`，避免 `E:\proj` 与 `e:/proj/` 被拆成
/// 两份；标题保留原始路径首段写法。无 `project_root` 的旧会话集中到
/// 「未知项目」，不出现在任何项目组里。
pub fn group_sessions_by_project(sessions: &[SessionMetadata]) -> Vec<ProjectSessionGroup> {
    let mut groups: Vec<ProjectSessionGroup> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    const UNKNOWN: &str = "未知项目";

    for session in sessions {
        let raw_root = session.project_root.as_deref().unwrap_or(UNKNOWN);
        let key = if raw_root == UNKNOWN {
            UNKNOWN.to_string()
        } else {
            normalize_project_root(raw_root)
        };
        let position = match index.get(&key) {
            Some(pos) => *pos,
            None => {
                groups.push(ProjectSessionGroup {
                    label: raw_root.to_string(),
                    sessions: Vec::new(),
                });
                index.insert(key.clone(), groups.len() - 1);
                groups.len() - 1
            }
        };
        groups[position].sessions.push(session.clone());
    }

    groups
}

/// 跨会话费用与 Token 用量聚合结果
///
/// 由 `SessionStore::aggregate_costs()` 返回，用于 `/cost --all` 命令
/// 展示历史所有会话的累计费用和 Token 用量。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostAggregate {
    /// 累计费用（美元）
    pub total_cost_usd: f64,
    /// 累计输入 Token
    pub total_input_tokens: u64,
    /// 累计输出 Token
    pub total_output_tokens: u64,
    /// 聚合的会话数量
    pub session_count: u32,
}

// =============================================================================
// 可序列化的会话数据
// =============================================================================

/// 会话持久化的显式目标状态。
///
/// `SessionData.goal_state = None` 表示旧会话或尚未记录（恢复时回退到工具
/// 历史折叠）；`Active` 保存宿主设置/模型目标的完整快照；`Cleared` 是显式
/// 清除标记，防止重启或重建引擎后从旧 `create_goal` 历史复活目标。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SessionGoalState {
    /// 当前存在目标，保存完整条件（含 id/revision/续轮计数）。
    ///
    /// 直接内嵌 `GoalCondition` 与 `GoalUpdated` 事件/运行时保持同形；Box 化会
    /// 改动全部跨 crate 读写点，而该状态只在会话加载/保存路径移动，不在热循环。
    Active {
        condition: crate::goal_evaluator::GoalCondition,
    },
    /// 用户或宿主显式清除了目标；旧历史不得再恢复它。
    Cleared,
}

impl SessionGoalState {
    /// 从运行时状态构造可持久化快照；无目标且未显式清除时返回 None
    /// （表示未知/旧会话，恢复时允许历史折叠兜底）。
    pub fn from_runtime(
        condition: Option<&crate::goal_evaluator::GoalCondition>,
        restore_suppressed: bool,
    ) -> Option<Self> {
        if let Some(condition) = condition {
            Some(Self::Active {
                condition: condition.clone(),
            })
        } else if restore_suppressed {
            Some(Self::Cleared)
        } else {
            None
        }
    }

    /// 当前活动目标（`Cleared` 返回 None）。
    pub fn condition(&self) -> Option<&crate::goal_evaluator::GoalCondition> {
        match self {
            Self::Active { condition } => Some(condition),
            Self::Cleared => None,
        }
    }

    /// 是否为显式清除标记。
    pub fn is_cleared(&self) -> bool {
        matches!(self, Self::Cleared)
    }

    /// 从持久化事件流恢复目标状态（兼容尚未写入 `goal_state` 的旧会话）。
    ///
    /// 逆序取最后一条 `GoalUpdated`：有 condition → Active；None → Cleared；
    /// 没有任何目标事件 → None（允许历史折叠兜底）。
    pub fn from_events(events: Option<&[crate::agent::AgentStreamEvent]>) -> Option<Self> {
        events?.iter().rev().find_map(|event| match event {
            crate::agent::AgentStreamEvent::GoalUpdated { condition, .. } => {
                Some(match condition {
                    Some(condition) => Self::Active {
                        condition: condition.clone(),
                    },
                    None => Self::Cleared,
                })
            }
            _ => None,
        })
    }

    /// 会话数据的权威目标状态：显式字段优先，旧会话回退到事件流。
    pub fn from_session(data: &SessionData) -> Option<Self> {
        data.goal_state
            .clone()
            .or_else(|| Self::from_events(data.events.as_deref()))
    }
}

/// 可序列化的会话数据
///
/// 包含会话的完整信息，用于持久化存储和恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionData {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 当前状态
    pub status: SessionStatus,
    /// 会话配置
    pub config: SessionConfig,
    /// 对话消息列表（持久化时注入稳定 id，旧文件缺 id 时按 default 读成 None）
    #[serde(
        default,
        serialize_with = "serialize_messages_with_ids",
        deserialize_with = "deserialize_messages_with_ids"
    )]
    pub messages: Vec<ChatMessage>,
    /// 快照历史（用于 undo/redo）
    #[serde(default)]
    pub snapshots: Vec<SessionSnapshot>,
    /// 当前快照索引
    #[serde(default)]
    pub snapshot_index: usize,
    /// 保存的流式事件（用于完整恢复 UI 状态）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<AgentStreamEvent>>,
    /// 父会话 ID（如果是分支会话，记录源会话 ID）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// v1.0.438：会话所属项目根目录（规范化的绝对路径）。
    ///
    /// GUI「对话历史」下拉据此按项目隔离 —— 只列出**在当前项目下产生**的会话。
    /// 旧会话为 `None`，不归属任何项目（见 `SessionStore::list_by_project`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Agent Loop 运行时状态（用于会话恢复后保持连续超时计数等状态）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_loop_state: Option<AgentLoopState>,
    /// 显式目标状态（`None` = 旧会话/未记录；`Cleared` = 显式清除墓碑）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_state: Option<SessionGoalState>,
    /// 最近一次推理使用的模型名称
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 最近一次任务被中断的原因（如"用户手工中断"），用于重开应用后恢复中断提示
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_reason: Option<String>,
    /// 上下文快照（保存 ContextManager 的关键状态，用于会话恢复）
    ///
    /// 当软件关闭时保存当前会话的上下文快照，当软件重新打开时读取并恢复上下文状态，
    /// 确保上下文压缩信息不会丢失，包括：压缩摘要、分层摘要树、压缩次数等。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_snapshot: Option<ContextSnapshot>,
    /// R21-FIX-004: Agent 运行时迭代计数（用于会话恢复后状态栏 Iter 显示）
    #[serde(default)]
    pub iteration_count: usize,
    /// R21-FIX-001: 工具调用决策状态持久化（call_id → "accepted"/"rejected"）
    /// 用于关闭 App 后重新打开时恢复 write_file 等工具调用的接受/拒绝状态
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tool_call_decisions: HashMap<String, String>,
    /// P1-2：最近一次消息级 rewind 的 undo 快照（回放契约）
    ///
    /// 持久化后重开应用仍可 `undo_rewind()` 恢复回滚前消息；仅保留最近一次。
    /// 旧会话文件无此字段时默认 None（向后兼容硬约束）；恢复时经
    /// `MessageRewindSnapshot::is_consistent()` 校验，异常快照被丢弃。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewind_undo_snapshot: Option<MessageRewindSnapshot>,
    /// Task Graph 任务事件流（唯一真相源，见 `crate::task`）。
    ///
    /// 老会话无此字段 → 默认空流，任务图为空，零迁移成本。
    /// 内存中的图只能由 `crate::task::TaskGraph::replay` 回放得到，不得独立维护。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_events: Vec<crate::task::TaskEventLine>,
    /// P4：运行时条目树（非活动分支 + 追加式 context_edit）。
    ///
    /// 活动路径即 `messages` 的线性顺序，本字段只保存非活动分支与编辑；
    /// 空树（纯线性会话）序列化时省略，旧会话文件无此字段 → 默认空树，
    /// 零迁移成本。恢复时分支消息 id 若与活动路径冲突按确定性命名空间
    /// 重派生（`{session_id}/branch/{n}/{j}`），保证跨进程稳定可定位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_tree: Option<crate::session_tree::RuntimeEntryTree>,
    /// #11 消息级反馈：每条消息只保留最新一条（按 `message_id` 覆盖写）。
    ///
    /// 会话侧只存当前结论（历史结论在轨迹审计流里）；空时整字段省略，
    /// 无反馈的旧会话文件字节不变。反馈**绝不**进入 `messages` / provider 请求体。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_feedback: Vec<crate::message_feedback::MessageFeedback>,
}

impl SessionData {
    /// 由 `task_events` 回放出任务图投影（纯函数，不修改 self）。
    ///
    /// 这是「事件流 → 磁盘 → 回放 → 图」链路的读取端：
    /// 图**只能**由事件流回放得到，任何独立维护的内存图都是违规的
    /// （规划 §4.1 核心不变式）。
    ///
    /// 老会话（无 `task_events` 字段）得到空流 → 空图，且不报错。
    pub fn task_graph(&self) -> crate::task::ReplayOutcome {
        crate::task::TaskGraph::replay(self.task_events.iter())
    }

    /// 构造空会话骨架（无消息、无标题、无任务事件）。
    ///
    /// 用于会话文件尚不存在时由 `TaskEventHost::open` 与
    /// `SessionStore::append_task_event` 懒创建：TUI/CLI 启动期不再预落盘
    /// 空文件，避免 0 条消息的「怪名字」空壳污染 `/resume` 列表。首个任务事件
    /// 或显式 `/save` 落盘时才会真正写盘。
    pub fn empty(id: impl Into<String>) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: id.into(),
            title: None,
            created_at: now,
            updated_at: now,
            status: crate::session::SessionStatus::Completed,
            config: crate::session::SessionConfig::default(),
            messages: Vec::new(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
            project_root: None,
            message_feedback: Vec::new(),
        }
    }
}

// =============================================================================
// 会话存储管理器
// =============================================================================

/// 会话存储管理器
///
/// 负责会话的持久化存储和恢复。每个会话保存为一个独立的 JSON 文件，
/// 存储目录默认为 `~/.sinocode/sessions/`。
///
/// # 存储结构
///
/// ```text
/// ~/.sinocode/sessions/
///   ├── {session_id_1}.json
///   ├── {session_id_2}.json
///   ├── ...
///   └── sessions.db          # SQLite 元数据索引（加速 list 查询）
/// ```
///
/// # 索引策略
///
/// JSON 文件是会话完整数据的"权威源"（保证可移植性与向后兼容）。
/// SQLite 索引仅缓存元数据，用于加速 `list()` 查询。
/// 若索引缺失或损坏，会自动回退到扫描 JSON 文件并重建索引。
pub struct SessionStore {
    /// 会话存储目录
    storage_dir: PathBuf,
    /// SQLite 元数据索引（可选，失败时回退到 JSON 扫描）
    sqlite_index: Option<SqliteIndex>,
    /// 按 session_id 串行化写入的锁表
    ///
    /// 外层 `std::sync::Mutex` 仅在查找/插入 HashMap 时短暂持有（不跨 .await）；
    /// 内层 `tokio::sync::Mutex` 用于跨 .await 串行化同一 session 的写操作，
    /// 防止并发保存同一 session 时出现 last-writer-wins 数据丢失。
    ///
    /// `get_write_lock` 每次读取当前 `(generation, Arc<Mutex<()>>)`；
    /// `delete` 成功后递增代次并把条目保留为墓碑，使在途旧代次保存失效。
    write_locks: StdMutex<HashMap<String, WriteLockEntry>>,
    /// v1.0.442：老会话 project_root 回填是否已在本进程执行过。
    ///
    /// 回填要全量扫描 JSON（百来个大文件，最大数 MB），属一次性动作。
    /// 用原子标记保证同一进程内只做一次，避免每次打开下拉都重扫。
    project_backfill_done: std::sync::atomic::AtomicBool,
    /// 会话 v2 阶段 A：各会话 JSONL 镜像的进程内进度（惰性扫描磁盘初始化）
    mirror_states: StdMutex<HashMap<String, MirrorState>>,
    /// 是否启用 JSONL 镜像双写（`SINOCODE_SESSION_MIRROR=0` 可关闭）
    mirror_enabled: bool,
    /// 归档标记 sidecar 的写锁：串行化「读-改-写」，避免并发归档互相覆盖。
    archive_lock: Mutex<()>,
}

impl SessionStore {
    /// 创建新的 SessionStore
    ///
    /// # 参数
    /// - `storage_dir`: 会话存储目录路径，通常为 `~/.sinocode/sessions/`
    pub fn new(storage_dir: PathBuf) -> Self {
        // 尝试初始化 SQLite 索引，失败时降级为纯 JSON 模式
        let sqlite_index = match SqliteIndex::open(&storage_dir) {
            Ok(idx) => Some(idx),
            Err(e) => {
                warn!("初始化 SQLite 会话索引失败，降级为纯 JSON 模式: {}", e);
                None
            }
        };
        Self {
            storage_dir,
            sqlite_index,
            write_locks: StdMutex::new(HashMap::new()),
            project_backfill_done: std::sync::atomic::AtomicBool::new(false),
            mirror_states: StdMutex::new(HashMap::new()),
            mirror_enabled: jsonl_mirror::mirror_enabled_from_env(),
            archive_lock: Mutex::new(()),
        }
    }

    /// 获取（或创建）指定 session_id 的写入锁
    ///
    /// 使用 `Arc<Mutex<()>>` 实现 per-session 串行化：
    /// - 不同 session_id 的写入可并行
    /// - 同一 session_id 的写入严格串行化，避免并发覆盖
    ///
    /// 外层 `std::sync::Mutex` 仅用于保护 HashMap 查找/插入，不跨 .await 持有。
    /// 内层 `tokio::sync::Mutex` 的 Guard 由调用方在 .await 上下文中持有。
    fn get_write_lock(&self, session_id: &str) -> WriteLockEntry {
        // R3b-4: 使用 unwrap_or_else(into_inner) 从 mutex poisoning 恢复，
        // 避免某个线程 panic 后所有后续操作级联 panic
        let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((epoch, arc)) = locks.get(session_id) {
            (*epoch, arc.clone())
        } else {
            let arc = Arc::new(Mutex::new(()));
            locks.insert(session_id.to_string(), (0, arc.clone()));
            (0, arc)
        }
    }

    /// 删除成功后递增代次，令在途旧代次保存失效（锁表条目保留为墓碑）。
    fn bump_write_lock_generation(&self, session_id: &str) {
        let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        let entry = locks
            .entry(session_id.to_string())
            .or_insert_with(|| (0, Arc::new(Mutex::new(()))));
        entry.0 += 1;
    }

    /// 当前会话的写锁代次。
    fn write_lock_generation(&self, session_id: &str) -> Option<u64> {
        self.write_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .map(|(epoch, _)| *epoch)
    }

    /// 落盘前校验：自己的写锁代次与当前代次一致（未因 delete 失效）。
    ///
    /// 持 tokio 写锁调用；外层 HashMap 锁仅短暂持有，不跨 .await，不会死锁。
    fn is_current_generation(&self, session_id: &str, generation: u64) -> bool {
        self.write_lock_generation(session_id) == Some(generation)
    }

    /// 使用默认路径创建 SessionStore
    ///
    /// 默认路径为 `~/.sinocode/sessions/`。
    pub fn default_path() -> CoreResult<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| CoreError::SessionError("无法确定用户主目录".to_string()))?;
        let storage_dir = home.join(".sinocode").join("sessions");
        Ok(Self::new(storage_dir))
    }

    /// 会话存储目录（供 `/runbook` 等与一次会话同目录落盘的产物复用）。
    pub fn storage_dir(&self) -> &std::path::Path {
        &self.storage_dir
    }

    /// 确保存储目录存在
    async fn ensure_dir(&self) -> CoreResult<()> {
        if !self.storage_dir.exists() {
            tokio::fs::create_dir_all(&self.storage_dir).await?;
            info!("创建会话存储目录: {:?}", self.storage_dir);
        }
        Ok(())
    }

    /// 归档标记 sidecar 的路径
    fn archive_index_path(&self) -> PathBuf {
        self.storage_dir.join(ARCHIVE_INDEX_FILE)
    }

    /// 读取已归档的会话 id 集合。
    ///
    /// 文件缺失（从未归档过）或内容损坏时一律返回空集合：归档只是展示层标记，
    /// 不能因为它读不出来就让会话列表整体失败。损坏时记 warn 便于排查。
    pub async fn archived_ids(&self) -> CoreResult<std::collections::BTreeSet<String>> {
        let path = self.archive_index_path();
        let text = match tokio::fs::read_to_string(&path).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "读取归档标记 {:?} 失败: {}",
                    path, e
                )));
            }
        };
        match serde_json::from_str::<ArchivedIndex>(&text) {
            Ok(index) => Ok(index.archived),
            Err(e) => {
                warn!("归档标记文件解析失败，按无归档处理: {:?} - {}", path, e);
                Ok(Default::default())
            }
        }
    }

    /// 设置会话的归档标记（幂等）。
    ///
    /// 归档不删除会话：JSON 主存储、JSONL 镜像、SQLite 索引都不动，
    /// 只是把 id 记进/移出 `archived_sessions.json`，所以归档后的会话依然能
    /// 出现在对话历史里并随时重新加载。
    pub async fn set_session_archived(&self, id: &str, archived: bool) -> CoreResult<()> {
        // 复用 session_file_path 的 id 合法性校验（拒绝空 id / 路径穿越 / 非法字符）。
        let path = self.session_file_path(id)?;
        // 归档要求会话真实存在；取消归档允许文件已删除（delete 的清理路径依赖这一点）。
        if archived && !path.exists() {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        let _guard = self.archive_lock.lock().await;
        let mut ids = self.archived_ids().await?;
        let changed = if archived {
            ids.insert(id.to_string())
        } else {
            ids.remove(id)
        };
        if !changed {
            return Ok(());
        }

        self.ensure_dir().await?;
        let json = serde_json::to_string_pretty(&ArchivedIndex { archived: ids })
            .map_err(|e| CoreError::Internal(format!("序列化归档标记失败: {}", e)))?;
        self.atomic_write(&self.archive_index_path(), json.as_bytes())
            .await?;
        info!("会话归档标记已更新: {} archived={}", id, archived);
        Ok(())
    }

    /// 获取会话文件路径
    ///
    /// 每个会话保存为 `{storage_dir}/{session_id}.json`
    /// 校验 session_id 为合法文件名字符，防止路径遍历攻击。
    /// 支持旧 UUID 格式（历史会话）和新格式 `{项目文件夹名}_{YYYYMMDDHHMMSS}`。
    fn session_file_path(&self, id: &str) -> CoreResult<PathBuf> {
        // 不能为空
        if id.is_empty() {
            return Err(CoreError::SessionError("会话 ID 不能为空".to_string()));
        }
        // 不能是 "." 或 ".."（防止路径遍历）
        if id == "." || id == ".." {
            return Err(CoreError::SessionError(format!("无效的会话 ID: {}", id)));
        }
        // 不能包含路径分隔符或 Windows 非法文件名字符
        let invalid_chars = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
        if let Some(c) = id.chars().find(|c| invalid_chars.contains(c)) {
            return Err(CoreError::SessionError(format!(
                "会话 ID 包含非法字符 '{}': {}",
                c, id
            )));
        }
        // 长度上限（防止极端长文件名）
        if id.len() > 200 {
            return Err(CoreError::SessionError(format!(
                "会话 ID 过长 ({}): {}",
                id.len(),
                id
            )));
        }
        Ok(self.storage_dir.join(format!("{}.json", id)))
    }

    /// 保存会话
    ///
    /// 将会话数据和消息列表序列化为 JSON 并写入文件。
    /// 如果存储目录不存在，会自动创建。
    ///
    /// # 参数
    /// - `session`: 会话实例
    /// - `messages`: 对话消息列表
    pub async fn save(&self, session: &Session, messages: &[ChatMessage]) -> CoreResult<()> {
        info!("保存会话: {}", session.id());
        self.ensure_dir().await?;

        let mut data = session.to_data();
        // 使用传入的 messages 覆盖（可能比 session 内部的更新）
        data.messages = messages.to_vec();
        // 与 save_data 一致：注入的检索上下文不属于用户指令，落盘前剥离
        sanitize_messages(&mut data.messages);
        ensure_message_ids(&data.id, &mut data.messages);

        // #11：消息级反馈的唯一写入源是轨迹审计流；会话侧只存「每条消息最新结论」
        // （按 message_id 覆盖）。保存时从轨迹派生，保证 CLI / RPC / GUI 任一入口
        // 提交的反馈都能随会话文件持久化；无反馈时保持空表，旧文件字节不变。
        if data.message_feedback.is_empty() {
            if let Ok(latest) = crate::message_feedback::latest_per_message(&data.id) {
                data.message_feedback = latest;
            }
        }

        // P4（条目树）：空会话没有可锚定的活动路径——分支点与 context_edit
        // 锚点全部指向不存在的消息，保留只会让 `/tree` 列出不可达分支
        // （TUI 的 `/clear` 后退出保存即触发：TUI 无引擎树，只能透传旧值）。
        // 非空会话**不做任何修剪**：孤立分支由 `/tree` 标注提示，绝不静默
        // 删除用户数据（用户可能随时 rewind 回到锚点）。
        if data.messages.is_empty() {
            data.entry_tree = None;
        }

        let json = serde_json::to_string(&data)
            .map_err(|e| CoreError::Internal(format!("序列化会话 {} 失败: {}", session.id(), e)))?;
        let session_id = session.id().to_string();
        let path = self.session_file_path(&session_id)?;

        // M9: 按 session_id 加锁，串行化同一会话的并发写入
        let (generation, lock) = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;
        // 代次校验必须在 atomic_write 之前：delete 前取到旧 Arc 的在途保存
        // 不得重写已删除会话文件，也不得更新索引/镜像。
        if !self.is_current_generation(&session_id, generation) {
            warn!("会话 {} 已被删除，丢弃在途旧代次保存", session_id);
            return Ok(());
        }

        self.atomic_write(&path, json.as_bytes()).await?;
        debug!("会话已保存: {:?}", path);

        // 同步更新 SQLite 索引（失败仅记录日志，不影响主流程）
        self.upsert_index_from_data(&data);

        // 会话 v2 阶段 A：JSONL 镜像双写（best-effort，失败不影响 JSON 主存储）
        self.mirror_sync(&data).await;

        // R6-BUG-001 修复：原实现 `Arc::strong_count(&lock) == 1` 是死代码——
        // 本地变量 `lock` 仍持有 Arc 引用，strong_count 至少为 2（HashMap + 本地），
        // 条件永远为 false，导致 write_locks HashMap 无限增长（内存泄漏）。
        //
        // 正确做法：先 drop _guard 释放 tokio Mutex，再在持有 HashMap 锁的情况下
        // 检查 strong_count。此时 strong_count = HashMap(1) + 本地lock(1) = 2
        // 表示无其他并发保存任务在等待此锁，可安全移除条目。
        // 必须在持有 HashMap 锁时检查，防止与并发的 get_write_lock 竞态。
        drop(_guard);
        {
            let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::strong_count(&lock) == 2
                && locks
                    .get(&session_id)
                    .is_some_and(|(epoch, _)| *epoch == generation)
            {
                locks.remove(&session_id);
            }
        }

        Ok(())
    }

    /// 直接保存会话数据
    ///
    /// 当无法通过 `Session` 对象保存时（例如从 GUI 层没有完整的 Session 实例），
    /// 可以直接传入 `SessionData` 进行保存。会话数据中的 `id` 字段用于确定文件名。
    ///
    /// # 参数
    /// - `data`: 会话数据
    pub async fn save_data(&self, data: &SessionData) -> CoreResult<()> {
        let session_id = data.id.clone();

        // M9: 按 session_id 加锁，串行化同一会话的并发写入
        let (generation, lock) = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;

        let result = if self.is_current_generation(&session_id, generation) {
            self.save_data_locked(data, generation).await
        } else {
            warn!("会话 {} 已被删除，丢弃在途旧代次保存", session_id);
            Ok(())
        };

        // R6-BUG-001 修复：同 save()，在持有 HashMap 锁时检查 strong_count == 2
        drop(_guard);
        {
            let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::strong_count(&lock) == 2
                && locks
                    .get(&session_id)
                    .is_some_and(|(epoch, _)| *epoch == generation)
            {
                locks.remove(&session_id);
            }
        }

        result
    }

    /// `save_data` 的实际落盘实现：**假定调用方已持有该会话的写锁且传入其代次**。
    ///
    /// 之所以拆分：`append_task_event` 需要「读-改-写」原子性，已经在锁内，
    /// 若再调 `save_data` 会二次获取同一把 tokio Mutex（不可重入）而死锁。
    /// `generation` 显式传入并在落盘前复核，保证 delete 后旧代次在途写入无法复活会话。
    async fn save_data_locked(&self, data: &SessionData, generation: u64) -> CoreResult<()> {
        if !self.is_current_generation(&data.id, generation) {
            warn!(
                "会话 {} 已被删除，丢弃在途旧代次保存（save_data_locked）",
                data.id
            );
            return Ok(());
        }
        self.ensure_dir().await?;

        let mut data = data.clone();
        // 注入的检索上下文不属于用户指令：落盘前统一剥离，避免恢复后被
        // 当成用户说过的话回显、被后续轮次误读为指令。
        sanitize_messages(&mut data.messages);
        ensure_message_ids(&data.id, &mut data.messages);

        // #11：消息级反馈的唯一写入源是轨迹审计流；会话侧只存「每条消息最新结论」
        // （按 message_id 覆盖）。保存时从轨迹派生，保证 CLI / RPC / GUI 任一入口
        // 提交的反馈都能随会话文件持久化；无反馈时保持空表，旧文件字节不变。
        if data.message_feedback.is_empty() {
            if let Ok(latest) = crate::message_feedback::latest_per_message(&data.id) {
                data.message_feedback = latest;
            }
        }

        // P4（条目树）：空会话没有可锚定的活动路径——分支点与 context_edit
        // 锚点全部指向不存在的消息，保留只会让 `/tree` 列出不可达分支
        // （TUI 的 `/clear` 后退出保存即触发：TUI 无引擎树，只能透传旧值）。
        // 非空会话**不做任何修剪**：孤立分支由 `/tree` 标注提示，绝不静默
        // 删除用户数据（用户可能随时 rewind 回到锚点）。
        if data.messages.is_empty() {
            data.entry_tree = None;
        }

        // 标题：用户命名（/name、/save <标题>）一律保留。仍是自动生成的随机名
        // （或根本没有标题）时，一旦会话有真实正文就改用首条用户请求的摘要——
        // 「热情-海豚-82f868」在 /resume 列表里认不出是哪个任务。
        let auto_titled = data
            .title
            .as_deref()
            .is_none_or(crate::memorable_name::is_memorable_name);
        if auto_titled {
            if let Some(title) = title_from_messages(&data.messages) {
                data.title = Some(title);
            } else if data.title.is_none() {
                data.title = Some(crate::memorable_name::memorable_name_from_session_id(
                    &data.id,
                ));
            }
        }

        let json = serde_json::to_string(&data)
            .map_err(|e| CoreError::Internal(format!("序列化会话 {} 失败: {}", data.id, e)))?;
        let path = self.session_file_path(&data.id)?;

        self.atomic_write(&path, json.as_bytes()).await?;
        debug!("会话数据已保存: {:?}", path);

        // 同步更新 SQLite 索引（失败仅记录日志，不影响主流程）
        self.upsert_index_from_data(&data);

        // 会话 v2 阶段 A：JSONL 镜像双写（best-effort，失败不影响 JSON 主存储）
        self.mirror_sync(&data).await;

        // 跨会话检索索引：只嵌入新增尾部，让长驻进程（GUI）也能检索到本轮新内容
        crate::session_search::index_session_incremental(&data.id, &data.messages);

        Ok(())
    }

    /// 追加一条任务事件并原子落盘（规划 §4.1 / M1 缺口补齐 / M3 前置）。
    ///
    /// 这是任务状态变更的**唯一**写入入口：
    /// 1. 读取当前会话数据；
    /// 2. 若 `seq` 小于等于已接受的最大 seq，拒绝（防止重复追加）；
    /// 3. 先在内存副本上回放校验（归属/迁移非法则整体拒绝，不落盘）；
    /// 4. 通过 `atomic_write`（临时文件 + fsync + rename）写回。
    ///
    /// 返回写入后的回放结果，调用方可直接用于视图推进。
    pub async fn append_task_event(
        &self,
        session_id: &str,
        line: crate::task::TaskEventLine,
    ) -> CoreResult<crate::task::ReplayOutcome> {
        let (generation, lock) = self.get_write_lock(session_id);
        let _guard = lock.lock().await;
        if !self.is_current_generation(session_id, generation) {
            return Err(CoreError::SessionError(format!(
                "会话已删除，拒绝追加任务事件: {}",
                session_id
            )));
        }

        // 会话文件可能尚不存在（启动期不再预落盘空文件）：缺失时以空骨架
        // 创建，首个任务事件即可落盘，无需先落一份 0 消息的空壳。文件存在但
        // 损坏仍按既有逻辑报错，避免覆盖原数据。
        let mut data = match self.load_existing(session_id).await {
            Ok(Some(d)) => d,
            Ok(None) => SessionData::empty(session_id),
            Err(e) => return Err(e),
        };

        let last_seq = data.task_graph().last_seq;
        if let Some(prev) = last_seq {
            if line.seq <= prev {
                return Err(CoreError::SessionError(format!(
                    "任务事件 seq 非单调：已接受 {}，收到 {}",
                    prev, line.seq
                )));
            }
        }

        // 先校验再落盘：非法事件不得留下痕迹
        let mut probe = data.task_graph().graph;
        probe.apply_line(&line).map_err(|e| {
            CoreError::SessionError(format!(
                "任务事件被回放拒绝，未写入会话 {}: {}",
                session_id, e
            ))
        })?;

        data.task_events.push(line);
        let outcome = data.task_graph();
        // 已在写锁内：走无锁内部实现，避免二次加锁自死锁（历史 bug）
        self.save_data_locked(&data, generation).await?;
        Ok(outcome)
    }

    /// 压缩超大历史会话文件：剔除对 UI 重建无价值的账本事件并重写。
    ///
    /// 历史版本会无上限持久化 `StateChanged`/`Token` 等高频事件（一个长会话可累积数十万到
    /// 数百万条），导致单个会话 JSON 膨胀到数百 MB，使启动 `get_session`/`get_dashboard_stats`
    /// 全量反序列化耗时数分钟、UI 假死。该方法对超过 `threshold`（字节）的文件加载后按
    /// `AgentStreamEvent::should_persist()` 剔除 StateChanged/Token/CommandOutput/RuleTriggered/
    /// StreamKeepalive 后重写（正文由 InferenceComplete 完整承载，可读性不受影响），
    /// 将存量超大文件压缩回合理体积。返回已压缩的会话 id 列表。
    pub async fn compact_oversized(&self, threshold: u64) -> CoreResult<Vec<String>> {
        let mut ids = Vec::new();
        let mut entries = match tokio::fs::read_dir(&self.storage_dir).await {
            Ok(e) => e,
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "读取会话目录 {:?} 失败: {}",
                    self.storage_dir, e
                )))
            }
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let name = match path.file_stem().and_then(|s| s.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            // 所有 .json 会话文件都检查大小（支持旧 UUID 格式和新可读格式）
            if let Ok(meta) = tokio::fs::metadata(&path).await {
                if meta.len() > threshold {
                    ids.push(name);
                }
            }
        }

        let mut result = Vec::new();
        for id in ids {
            let mut data = match self.load(&id).await {
                Ok(d) => d,
                Err(e) => {
                    warn!("压缩会话 {} 加载失败: {}", id, e);
                    continue;
                }
            };
            let orig_len = data.events.as_ref().map(|e| e.len()).unwrap_or(0);
            let cleaned = data
                .events
                .take()
                .map(|evs| {
                    evs.into_iter()
                        .filter(|ev| ev.should_persist())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            // 仅当确实剔除了事件（存在应剔除的账本事件）时才重写，避免无谓写入
            if cleaned.len() < orig_len {
                let cleaned_len = cleaned.len();
                data.events = if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                };
                if let Err(e) = self.save_data(&data).await {
                    warn!("压缩会话 {} 写入失败: {}", id, e);
                } else {
                    info!(
                        "已压缩超大历史会话 {}: 事件 {} -> {}",
                        id, orig_len, cleaned_len
                    );
                    result.push(id);
                }
            }
        }
        Ok(result)
    }

    /// 把存量会话里仍是随机名的标题回填为首条用户请求的摘要，返回改名条数。
    ///
    /// 改名钩子在落盘入口（`save_data_locked`），只对「之后被保存」的会话生效；
    /// 历史会话可能再也不被打开，`/resume` 列表里会一直挂着「热情-海豚-82f868」。
    /// 启动时后台扫一遍补齐。只挑标题仍是随机名且有正文的会话，用户命名过的不碰。
    pub async fn backfill_auto_titles(&self) -> CoreResult<usize> {
        let candidates: Vec<String> = self
            .list()
            .await?
            .into_iter()
            .filter(|m| {
                m.message_count > 0
                    && m.title
                        .as_deref()
                        .is_some_and(crate::memorable_name::is_memorable_name)
            })
            .map(|m| m.id)
            .collect();

        let mut renamed = 0;
        for id in candidates {
            let Ok(Some(mut data)) = self.load_existing(&id).await else {
                continue;
            };
            let Some(title) = title_from_messages(&data.messages) else {
                continue;
            };
            data.title = Some(title);
            match self.save_data(&data).await {
                Ok(()) => renamed += 1,
                Err(e) => warn!("回填会话 {} 标题失败: {}", id, e),
            }
        }
        Ok(renamed)
    }

    /// 原子写入文件：先写入同目录临时文件，再 rename 替换目标文件
    ///
    /// 防止进程在写入过程中崩溃导致文件损坏。rename 在同一文件系统上是原子的。
    ///
    /// 覆盖前将旧文件备份为 `.bak`
    /// 使崩溃或新数据损坏时仍可从备份恢复。
    async fn atomic_write(&self, path: &std::path::Path, content: &[u8]) -> CoreResult<()> {
        // R13-SS-001 修复：临时文件使用唯一后缀（进程 id + 自增序号），
        // 避免两个独立进程（如 GUI 与 CLI）同时保存同一会话时抢用同一个 `{id}.tmp`：
        // 进程 A 写完 tmp 后 rename，进程 B 可能在 A rename 前覆盖/删除 tmp，
        // 造成目标文件内容错乱或缺失。唯一名使每次写入各自独立，互不干扰。
        let unique = TMP_WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), unique));

        // 若目标文件已存在，先备份为 .bak（best-effort，失败不影响主流程）
        // 保留上一版以便回滚。
        // 备份也必须原子：直接 copy(主文件 → .bak) 是字节级非原子操作，跨进程/
        // 跨实例并发保存（见 R13-SS-001：GUI 与 CLI 同时保存同一会话）时，两份
        // 拷贝可能读到不同版本的主文件、又各自按自己的偏移写同一个 .bak，备份
        // 成为两个版本的字节混合而无法解析——主文件一旦损坏，load 的 .bak 兜底
        // 也失败，两份全丢（Linux 实测 10 轮并发 6 轮混血）。改为「拷贝到唯一
        // 临时文件 + 原子 rename」：任何时刻 .bak 都是某个完整版本。
        if path.exists() {
            let bak_path = path.with_extension("bak");
            let bak_tmp = path.with_extension(format!("bak.tmp.{}.{}", std::process::id(), unique));
            match tokio::fs::copy(path, &bak_tmp).await {
                Ok(_) => {
                    if let Err(e) = tokio::fs::rename(&bak_tmp, &bak_path).await {
                        debug!("创建 .bak 备份失败（不影响保存）: {}", e);
                        let _ = tokio::fs::remove_file(&bak_tmp).await;
                    }
                }
                Err(e) => {
                    debug!("创建 .bak 备份失败（不影响保存）: {}", e);
                    // copy 中途失败会留下半截 bak.tmp.*；其扩展名不是 .bak/.json，
                    // prune_old_backups 与 list_from_json 都不会清理，必须在此删除。
                    let _ = tokio::fs::remove_file(&bak_tmp).await;
                }
            }
        }

        // PERSIST-BUG-003 修复：用 File + sync_all 替代 tokio::fs::write，
        // 确保数据落盘后再 rename，与 checkpoint.rs::atomic_write_json 保持一致。
        // 否则 OS 崩溃/断电时 rename 可能先于数据落盘，导致目标文件存在但内容为空。
        {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|e| {
                CoreError::Internal(format!("创建临时文件 {:?} 失败: {}", tmp_path, e))
            })?;
            file.write_all(content).await.map_err(|e| {
                CoreError::Internal(format!("写入临时文件 {:?} 失败: {}", tmp_path, e))
            })?;
            file.sync_all().await.map_err(|e| {
                CoreError::Internal(format!("sync 临时文件 {:?} 失败: {}", tmp_path, e))
            })?; // 关键：fsync 确保数据落盘
        }

        // rename 失败时清理临时文件，避免残留
        if let Err(e) = tokio::fs::rename(&tmp_path, path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CoreError::Internal(format!(
                "原子写入 {:?} → {:?} 失败: {}",
                tmp_path, path, e
            )));
        }
        Ok(())
    }

    /// 清理过期的 .bak 备份文件
    ///
    /// 扫描会话目录，删除超过 `max_age_days` 天的 .bak 文件
    /// 防止备份文件无限增长占用磁盘。
    ///
    /// 此方法为 best-effort：任何单个文件删除失败仅记录日志，不中断整体清理。
    /// 应在 SessionStore 初始化时以后台任务方式调用（非阻塞主流程）。
    ///
    /// # 参数
    /// - `max_age_days`: 备份最大保留天数，默认 30 天
    pub async fn prune_old_backups(&self, max_age_days: u64) -> CoreResult<usize> {
        if !self.storage_dir.exists() {
            return Ok(0);
        }

        let mut read_dir = tokio::fs::read_dir(&self.storage_dir).await?;
        let now = std::time::SystemTime::now();
        let max_age = std::time::Duration::from_secs(max_age_days * 24 * 60 * 60);
        let mut pruned = 0usize;

        while let Some(entry) = read_dir.next_entry().await? {
            let path = entry.path();

            // 处理 .bak 与崩溃残留的 .tmp.* 文件（atomic_write 的未完成临时文件）
            let is_bak = path.extension().and_then(|s| s.to_str()) == Some("bak");
            let is_tmp = path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.contains(".tmp."));
            if !is_bak && !is_tmp {
                continue;
            }

            // 读取文件修改时间，判断是否过期
            let metadata = match tokio::fs::metadata(&path).await {
                Ok(m) => m,
                Err(_) => continue, // 无法读取元数据，跳过
            };

            let modified = match metadata.modified() {
                Ok(t) => t,
                Err(_) => continue,
            };

            let age = match now.duration_since(modified) {
                Ok(d) => d,
                Err(_) => continue, // 修改时间在未来（时钟漂移），跳过
            };

            if age > max_age {
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        pruned += 1;
                        debug!("清理过期 .bak 备份: {:?}", path);
                    }
                    Err(e) => {
                        warn!("清理 .bak 备份失败: {:?} - {}", path, e);
                    }
                }
            }
        }

        if pruned > 0 {
            info!(
                "已清理 {} 个过期 .bak 备份文件（>{} 天）",
                pruned, max_age_days
            );
        }

        Ok(pruned)
    }

    /// 后台启动 .bak 备份清理（非阻塞）
    ///
    /// 在 SessionStore 初始化时调用，spawn 一个后台任务执行清理。
    /// 使用 `tokio::spawn` 确保不阻塞主流程，失败仅记录日志。
    pub fn spawn_backup_prune_task(self: &Arc<Self>, max_age_days: u64) {
        let store = self.clone();
        tokio::spawn(async move {
            // 延迟 5 秒启动，避免与启动期其他初始化竞争 IO
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;

            tracing::info!("开始后台清理过期 .bak 备份（保留 {} 天）", max_age_days);
            if let Err(e) = store.prune_old_backups(max_age_days).await {
                tracing::warn!("后台清理 .bak 备份失败: {}", e);
            }
        });
    }

    /// 从 SessionData 提取元数据并写入 SQLite 索引
    ///
    /// 索引写入失败时仅记录警告日志，不影响会话保存主流程。
    /// 这样即使 SQLite 损坏，会话数据仍可通过 JSON 文件恢复。
    fn upsert_index_from_data(&self, data: &SessionData) {
        if let Some(ref idx) = self.sqlite_index {
            let metadata = SessionMetadata {
                id: data.id.clone(),
                title: data.title.clone(),
                created_at: data.created_at,
                updated_at: data.updated_at,
                status: data.status.clone(),
                model: data.model.clone().unwrap_or_else(|| "unknown".to_string()),
                message_count: data.messages.len(),
                parent_session_id: data.parent_session_id.clone(),
                // v1.0.438：项目隔离判据。
                // 必须与 `list_by_project` 的查询口径一致：查询侧先
                // `normalize_project_root` 再比较，若这里存原始字符串，
                // 非 Windows 平台上（大小写敏感、相对路径会拼 cwd）两者永不相等，
                // 用户看到的就是「本项目历史会话全部消失」。
                project_root: data.project_root.as_deref().map(normalize_project_root),
            };
            if let Err(e) = idx.upsert(&metadata) {
                warn!("更新 SQLite 会话索引失败（不影响保存）: {}", e);
            }
        }
    }

    /// 加载会话数据
    ///
    /// 从文件中读取并反序列化会话数据。
    ///
    /// # 参数
    /// - `id`: 会话 ID 字符串
    pub async fn load(&self, id: &str) -> CoreResult<SessionData> {
        info!("加载会话: {}", id);
        let path = self.session_file_path(id)?;

        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        let content = tokio::fs::read_to_string(&path).await.map_err(|e| {
            CoreError::Internal(format!("读取会话文件 {:?} (id={}) 失败: {}", path, id, e))
        })?;

        // 尝试解析主文件
        match serde_json::from_str::<SessionData>(&content) {
            Ok(mut data) => {
                debug!("会话已加载: {:?}", path);
                sanitize_messages(&mut data.messages);
                ensure_message_ids(&data.id, &mut data.messages);
                Ok(data)
            }
            Err(parse_err) => {
                // 主文件解析失败，尝试从 .bak 备份恢复
                // 损坏时自动回退到上一版本
                warn!(
                    "会话文件解析失败，尝试从 .bak 恢复: {:?} (错误: {})",
                    path, parse_err
                );
                let bak_path = path.with_extension("bak");
                if bak_path.exists() {
                    match tokio::fs::read_to_string(&bak_path).await {
                        Ok(bak_content) => {
                            match serde_json::from_str::<SessionData>(&bak_content) {
                                Ok(mut bak_data) => {
                                    warn!("从 .bak 备份恢复会话成功: {:?}", bak_path);
                                    sanitize_messages(&mut bak_data.messages);
                                    ensure_message_ids(&bak_data.id, &mut bak_data.messages);
                                    // best-effort：用备份覆盖损坏的主文件
                                    // R11-DEEP-006: 不再静默丢弃 copy 错误。覆盖失败时
                                    // 主文件仍为损坏状态，下次加载还会触发 .bak 恢复流程，
                                    // 记录 warn 日志便于运维发现并手动介入。
                                    if let Err(copy_err) = tokio::fs::copy(&bak_path, &path).await {
                                        warn!(
                                            "从 .bak 恢复会话时覆盖主文件失败 {:?}: {}（主文件仍损坏，已返回备份数据）",
                                            path, copy_err
                                        );
                                    }
                                    return Ok(bak_data);
                                }
                                Err(bak_parse_err) => {
                                    warn!(
                                        ".bak 备份也解析失败: {:?} (错误: {})",
                                        bak_path, bak_parse_err
                                    );
                                }
                            }
                        }
                        Err(read_err) => {
                            warn!("读取 .bak 备份失败: {:?} (错误: {})", bak_path, read_err);
                        }
                    }
                } else {
                    warn!("无 .bak 备份可用: {:?}", bak_path);
                }
                // 主文件和备份都失败，返回原始解析错误
                Err(CoreError::SessionError(format!(
                    "会话文件解析失败且无可用备份: {} (错误: {})",
                    id, parse_err
                )))
            }
        }
    }

    /// 载入会话，并把紧随其后的「继续」类续跑片段接在后面。
    ///
    /// 旧版 TUI/CLI 每次重启都新开一个会话，宿主随后送来的「继续」就落在
    /// 新会话里 —— 磁盘上于是出现一串只含半截任务的片段。列表里它们已被
    /// 过滤（见 `is_continuation_session_title`），但只隐藏片段会让恢复出的
    /// 内容停在半截。这里按创建时间把「任务起点 + 后续片段」串起来，恢复后
    /// 就是完整任务过程。
    ///
    /// 幂等：合并结果落盘后再载入时，片段消息已是 `messages` 的一段连续
    /// 子序列，会被识别并跳过，不会重复拼接。
    pub async fn load_with_continuations(&self, id: &str) -> CoreResult<SessionData> {
        let mut data = self.load(id).await?;
        let project_root = data.project_root.clone();
        // 与索引写入、`list_by_project` 查询保持同一口径：两边都归一化后再比较。
        // 索引里存的是归一化值，而 JSON 回退路径返回原始值；直接比较字符串在
        // 非 Windows 平台上（相对路径会被拼上 cwd）会把所有片段都筛掉。
        let project_key = project_root.as_deref().map(normalize_project_root);
        let mut list = match project_root.as_deref() {
            Some(root) => self.list_by_project(root).await?,
            None => self.list().await?,
        };
        // 只接同归属的会话：老会话（None）不跨项目拼接别人的片段
        list.retain(|m| {
            m.message_count > 0
                && m.project_root.as_deref().map(normalize_project_root) == project_key
        });
        list.sort_by_key(|m| m.created_at);
        let Some(pos) = list.iter().position(|m| m.id == id) else {
            return Ok(data);
        };

        let mut seen: Vec<u64> = data.messages.iter().map(message_fingerprint).collect();
        // 主会话初始是否已有事件流：旧版只合并过消息（未合并片段事件）且主会话
        // 自身无事件时，仍需把片段事件补齐；已有事件时不再追加，避免把旧片段
        // 事件塞到后续新事件之后打乱 UI 回放顺序。
        let root_has_events = data
            .events
            .as_ref()
            .is_some_and(|events| !events.is_empty());
        for meta in list.iter().skip(pos + 1) {
            // 片段只会紧跟在它的任务起点之后：遇到下一条真实任务就停
            if !is_continuation_session_title(meta.title.as_deref().unwrap_or("")) {
                break;
            }
            let Ok(mut frag) = self.load(&meta.id).await else {
                continue;
            };
            // 续跑片段的显式目标状态（或旧片段事件流推出的状态）与事件流
            // 一并并入主会话，否则恢复出的完整对话会丢失片段里的目标/工具过程。
            let frag_goal_state = SessionGoalState::from_session(&frag);
            let frag_events = frag.events.take();
            // 片段开头的「继续」提示是续接指令本身，不是新增的用户发言。
            // 若首条用户消息并不是续接提示，说明它只是标题碰巧像「继续」的
            // 独立会话（老会话无项目归属时尤其容易误判），不拼接。
            let mut skipped_prompt = false;
            let tail: Vec<ChatMessage> = frag
                .messages
                .into_iter()
                .skip_while(|m| {
                    let is_prompt =
                        m.role == "user" && is_continuation_prompt(&m.content.as_text());
                    skipped_prompt |= is_prompt;
                    is_prompt
                })
                .collect();
            if !skipped_prompt || tail.is_empty() {
                continue;
            }
            let keys: Vec<u64> = tail.iter().map(message_fingerprint).collect();
            let already_merged = keys.len() <= seen.len()
                && seen
                    .windows(keys.len())
                    .any(|window| window == keys.as_slice());
            if !already_merged {
                // 首次合并：片段时序更晚，其显式目标状态/墓碑覆盖主会话旧状态。
                if let Some(goal_state) = frag_goal_state {
                    data.goal_state = Some(goal_state);
                }
            } else if data.goal_state.is_none() {
                // 旧版只并消息后重载：补回此前丢失的显式状态/墓碑；主会话若已有
                // 新版持久化的显式状态（含后续 clear/更新），它必然比旧片段更新，
                // 绝不能被覆盖（否则已清除目标会复活）。
                if let Some(goal_state) = frag_goal_state {
                    data.goal_state = Some(goal_state);
                }
            }
            if !already_merged || !root_has_events {
                if let Some(mut events) = frag_events {
                    data.events.get_or_insert_with(Vec::new).append(&mut events);
                }
            }
            if already_merged {
                continue;
            }
            seen.extend(keys);
            data.messages.extend(tail);
        }
        Ok(data)
    }

    /// 读取「既有会话」用于覆盖写入前的合并
    ///
    /// 与 `load` 的区别：**仅**在文件不存在时返回 `Ok(None)`；文件存在但读取/
    /// 解析失败时保留 `Err`，由调用方中止写入。`load(..).ok()` 会把这两种情况
    /// 都折成 `None`，随后整份覆盖写回 —— 一个损坏或暂时读不动的会话文件，
    /// 其 `snapshots` / `task_events` / `created_at` / `config` 会被静默清空。
    pub async fn load_existing(&self, id: &str) -> CoreResult<Option<SessionData>> {
        let path = self.session_file_path(id)?;
        if !path.exists() {
            return Ok(None);
        }
        self.load(id).await.map(Some)
    }

    /// v1.0.438：按项目根目录列出会话（GUI 对话历史下拉专用）。
    ///
    /// 隔离语义严格对应用户诉求：
    /// - 打开 A 项目 → 只返回**在 A 项目下产生**的会话；
    /// - 新窗口 / 未打开项目 / 该项目下从未产生过对话 → 返回空列表；
    /// - 旧会话（无项目标识）不返回 —— 无法确认归属，在任意项目下展示都是噪声。
    ///
    /// `project_root` 为空（未打开项目）时直接返回空，不查库。
    pub async fn list_by_project(&self, project_root: &str) -> CoreResult<Vec<SessionMetadata>> {
        let normalized = normalize_project_root(project_root);
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_dir().await?;

        if let Some(ref idx) = self.sqlite_index {
            match idx.list_by_project(&normalized) {
                Ok(list) => {
                    // v1.0.442：**惰性回填**。存量库里大量老会话在 SQLite 中
                    // project_root 为 NULL（v1.0.438 只给新会话写该字段，事后未补），
                    // 于是索引查询永远漏掉它们 —— 用户表现为「本项目之前的对话历史
                    // 全都不见了」，而 JSON 文件里数据完好。
                    //
                    // 这里不加区分地直接返回，会让回填永远等不到触发条件
                    //（list() 只在索引为空时才 rebuild，而索引并不为空）。
                    // 故：仅当**当前项目查询为空**且本进程尚未做过回填时才扫描。
                    // 有结果时直接返回：启动期候选列表、GUI 下拉等高频路径不能
                    // 因库里存在个别老残留记录而每次进程都全量解析会话 JSON。
                    // 此处**不置 done 标记**：将来某次空查询仍有机会回填救老会话。
                    if list.is_empty() && !self.project_backfill_done.load(Ordering::Relaxed) {
                        self.backfill_project_roots_from_json().await;
                    }
                    if list.is_empty() {
                        self.project_backfill_done.store(true, Ordering::Relaxed);
                    }
                    if !list.is_empty() {
                        debug!(
                            "项目 {} 下有 {} 条会话（SQLite 索引）",
                            normalized,
                            list.len()
                        );
                        return Ok(list);
                    }
                    // 索引里该项目为空，但全库存在未归属会话 —— 回填后重查一次，
                    // 命中即为回填救回来的老会话。
                    match idx.list_by_project(&normalized) {
                        Ok(list) if !list.is_empty() => {
                            debug!(
                                "项目 {} 下有 {} 条会话（v1.0.442 回填老会话索引后）",
                                normalized,
                                list.len()
                            );
                            return Ok(list);
                        }
                        _ => return Ok(Vec::new()),
                    }
                }
                Err(e) => {
                    warn!("按项目查询 SQLite 索引失败，回退到 JSON 扫描: {}", e);
                }
            }
        }

        // 回退：扫描 JSON 文件并按 project_root 过滤。
        // 性能不如索引，但保证索引缺失/损坏时功能仍可用。
        let all = self.list_from_json().await?;
        Ok(all
            .into_iter()
            .filter(|m| {
                m.project_root
                    .as_deref()
                    .map(|p| normalize_project_root(p) == normalized)
                    .unwrap_or(false)
            })
            .collect())
    }

    /// v1.0.442：把「可从 config.root_path 推断出项目」的存量会话补进索引。
    ///
    /// # 背景
    ///
    /// v1.0.438 给会话加了 `project_root` 实现按项目隔离，但只对**新产生**的会话
    /// 写该字段。存量会话在 SQLite 索引里 `project_root IS NULL`，
    /// 于是 `list_by_project` 永远查不到它们 —— 用户看到的是「本项目之前的对话
    /// 历史全没了」，而 JSON 文件完好无损。
    ///
    /// # 做法
    ///
    /// 扫描 JSON（`extract_metadata` 内已用 `resolve_project_root` 做回填推导），
    /// 只 upsert **原本未归属、现在能推断出**的记录。有明确 `project_root` 的
    /// 不动 —— 避免用推导值覆盖权威值。仅更新索引，**不改写用户的 JSON 文件**
    /// （回填是读取期的兼容补偿，不应污染用户数据）。
    ///
    /// # 失败处理
    ///
    /// 纯补偿逻辑，任何失败只记日志，绝不影响会话列表主流程。
    async fn backfill_project_roots_from_json(&self) {
        let Some(ref idx) = self.sqlite_index else {
            return;
        };
        // 判据：索引里有未归属记录 **或** 索引整体为空，都需要扫描 JSON。
        // 后者同样重要 —— 空库时未归属计数也是 0，若只判前者，
        // 索引将永远得不到建立（实测踩过：测试用空目录时回填被误跳过）。
        match idx.assignment_stats() {
            Ok((0, _)) => debug!("会话索引为空，执行一次全量扫描以建立索引与项目归属"),
            Ok((_, 0)) => return, // 全部已归属，无需任何工作（绝大多数正常情况）
            Ok((total, n)) => debug!(
                "索引 {} 条中有 {} 条未归属，尝试从 config.root_path 回填",
                total, n
            ),
            Err(e) => {
                warn!("统计会话归属情况失败，跳过 project_root 回填: {}", e);
                return;
            }
        }

        let mut all = match self.list_from_json().await {
            Ok(v) => v,
            Err(e) => {
                warn!("回填 project_root 时扫描 JSON 失败: {}", e);
                return;
            }
        };
        if all.is_empty() {
            return;
        }

        // 【关键】写入索引前必须归一化，否则回填形同虚设。
        //
        // 查询侧 `list_by_project` 用的是 `normalize_project_root(...)`
        // （转正斜杠 + Windows 转小写），而回填来源 `config.root_path` 是
        // **原始写法** `E:\develop\beta`。实测这正是第一次回填实现失败的原因：
        // 索引里写进 `E:\develop\beta`，查询按 `e:/develop/beta` 找，永远对不上。
        // （权威字段本身已是归一化形式，再归一化是幂等的，故可统一处理。）
        for meta in all.iter_mut() {
            if let Some(pr) = meta.project_root.as_deref() {
                meta.project_root = Some(normalize_project_root(pr));
            }
        }

        // 全量重建而非逐条 UPDATE：JSON 文件里的 project_root（含 resolve_project_root
        // 的回填推导）才是权威来源，重建天然保证「有权威值的用权威值、
        // 只有 root_path 的用推导值」，比在 SQL 里写一堆条件分支更难写错。
        // 代价是重建 139 条索引，实测毫秒级，且同进程内只做一次。
        let backfilled = all.iter().filter(|m| m.project_root.is_some()).count();
        self.rebuild_index(&all);
        if backfilled > 0 {
            info!(
                "v1.0.442：已重建会话索引，{} 条会话具备项目归属（含从 config.root_path 回填的老会话）",
                backfilled
            );
        }
    }

    /// 列出所有会话元数据
    ///
    /// v1.0.438：**跨项目**。GUI 的对话历史列表不应使用本方法 ——
    /// 那会把其它项目的会话也列出来。用 [`list_by_project`](Self::list_by_project)。
    pub async fn list(&self) -> CoreResult<Vec<SessionMetadata>> {
        self.ensure_dir().await?;

        // 优先尝试 SQLite 索引
        if let Some(ref idx) = self.sqlite_index {
            match idx.list_all() {
                Ok(list) if !list.is_empty() => {
                    debug!("从 SQLite 索引加载 {} 条会话元数据", list.len());
                    return Ok(list);
                }
                Ok(_) => {
                    // 索引为空，可能首次启动或索引丢失，触发重建
                    debug!("SQLite 索引为空，尝试从 JSON 文件重建");
                }
                Err(e) => {
                    warn!("查询 SQLite 索引失败，回退到 JSON 扫描: {}", e);
                }
            }
        }

        // 回退路径：扫描 JSON 文件
        let metadata_list = self.list_from_json().await?;

        // 异步重建索引（不阻塞返回）
        if !metadata_list.is_empty() {
            self.rebuild_index(&metadata_list);
        }

        Ok(metadata_list)
    }

    /// 按关键词搜索会话（匹配标题、ID、模型名）
    ///
    /// 大小写不敏感，返回匹配的会话元数据列表（按更新时间降序）。
    pub async fn search(&self, query: &str) -> CoreResult<Vec<SessionMetadata>> {
        let all = self.list().await?;
        let query_lower = query.to_lowercase();
        Ok(all
            .into_iter()
            .filter(|m| {
                m.title
                    .as_deref()
                    .map(|t| t.to_lowercase().contains(&query_lower))
                    .unwrap_or(false)
                    || m.id.to_lowercase().contains(&query_lower)
                    || m.model.to_lowercase().contains(&query_lower)
            })
            .collect())
    }

    /// B 档（会话树）：列出某会话的直接子会话（分支），按更新时间降序
    ///
    /// 用于 `session tree` 渲染分支树。SQLite 索引不可用时回退到全量
    /// [`list`](Self::list) 内存过滤，保证功能一致。
    pub async fn children_of(&self, parent_id: &str) -> CoreResult<Vec<SessionMetadata>> {
        if let Some(ref idx) = self.sqlite_index {
            if let Ok(children) = idx.children_of(parent_id) {
                return Ok(children);
            }
            // 索引查询失败（文件锁/损坏）→ 回退到全量过滤
        }
        let all = self.list().await?;
        Ok(all
            .into_iter()
            .filter(|m| m.parent_session_id.as_deref() == Some(parent_id))
            .collect())
    }

    /// 扫描 JSON 文件列出会话元数据（内部方法，作为 SQLite 索引的回退）
    async fn list_from_json(&self) -> CoreResult<Vec<SessionMetadata>> {
        let mut metadata_list = Vec::new();

        let mut entries = tokio::fs::read_dir(&self.storage_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();

            // 只处理 .json 文件（跳过 sessions.db 等）
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            // 读取文件内容并提取元数据
            match tokio::fs::read_to_string(&path).await {
                Ok(content) => {
                    // 尝试只解析元数据部分，避免反序列化完整的 messages
                    match Self::extract_metadata(&content) {
                        Ok(metadata) => metadata_list.push(metadata),
                        Err(e) => {
                            warn!("解析会话元数据失败 {:?}: {}", path, e);
                        }
                    }
                }
                Err(e) => {
                    warn!("读取会话文件失败 {:?}: {}", path, e);
                }
            }
        }

        // 按更新时间降序排列（最近更新的排在前面）
        metadata_list.sort_by_key(|b| std::cmp::Reverse(b.updated_at));

        Ok(metadata_list)
    }

    /// 跨会话聚合费用与 Token 用量
    ///
    /// 扫描所有会话文件，从 `agent_loop_state` 中提取累计费用和 Token 用量，
    /// 返回汇总结果。用于 `/cost --all` 命令展示历史总用量。
    ///
    /// 仅读取必要字段，避免反序列化完整 messages 列表。
    pub async fn aggregate_costs(&self) -> CoreResult<CostAggregate> {
        self.ensure_dir().await?;

        let mut total_cost_usd = 0.0;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        let mut session_count = 0u32;

        let mut entries = tokio::fs::read_dir(&self.storage_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            match tokio::fs::read_to_string(&path).await {
                Ok(content) => {
                    // 使用 serde_json::Value 部分解析，避免反序列化完整 SessionData
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                        if let Some(state) = value.get("agent_loop_state") {
                            // R13-F19: 兼容字符串形式的数值（历史会话格式变更）
                            let cost = state
                                .get("total_cost_usd")
                                .and_then(|v| v.as_f64())
                                .or_else(|| {
                                    state
                                        .get("total_cost_usd")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<f64>().ok())
                                })
                                .unwrap_or(0.0);
                            let input = state
                                .get("total_input_tokens")
                                .and_then(|v| v.as_u64())
                                .or_else(|| {
                                    state
                                        .get("total_input_tokens")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<u64>().ok())
                                })
                                .unwrap_or(0);
                            let output = state
                                .get("total_output_tokens")
                                .and_then(|v| v.as_u64())
                                .or_else(|| {
                                    state
                                        .get("total_output_tokens")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<u64>().ok())
                                })
                                .unwrap_or(0);

                            total_cost_usd += cost;
                            total_input_tokens += input;
                            total_output_tokens += output;
                            session_count += 1;
                        }
                    }
                }
                Err(e) => {
                    warn!("读取会话文件失败（聚合费用时跳过） {:?}: {}", path, e);
                }
            }
        }

        Ok(CostAggregate {
            total_cost_usd,
            total_input_tokens,
            total_output_tokens,
            session_count,
        })
    }

    /// 从给定的元数据列表重建 SQLite 索引
    ///
    /// 先清空再批量写入，保证索引与 JSON 文件一致。
    fn rebuild_index(&self, metadata_list: &[SessionMetadata]) {
        if let Some(ref idx) = self.sqlite_index {
            if let Err(e) = idx.clear() {
                warn!("清空 SQLite 索引失败（重建中止）: {}", e);
                return;
            }
            let total = metadata_list.len();
            for meta in metadata_list {
                if let Err(e) = idx.upsert(meta) {
                    warn!("重建索引时写入元数据失败 {}: {}", meta.id, e);
                }
            }
            info!("SQLite 会话索引重建完成: {} 条记录", total);
        }
    }

    /// 从 JSON 内容中提取元数据（不反序列化完整 messages）
    ///
    /// 通过先解析为 serde_json::Value，再提取元数据字段，
    /// 避免反序列化大量对话消息。
    fn extract_metadata(content: &str) -> CoreResult<SessionMetadata> {
        let value: serde_json::Value = serde_json::from_str(content)?;

        let id = value["id"]
            .as_str()
            .ok_or_else(|| CoreError::SessionError("会话数据缺少 id 字段".to_string()))?
            .to_string();

        let title = value["title"].as_str().map(|s| s.to_string());

        let created_at: DateTime<Utc> = serde_json::from_value(value["created_at"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 created_at 失败: {}", e)))?;

        let updated_at: DateTime<Utc> = serde_json::from_value(value["updated_at"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 updated_at 失败: {}", e)))?;

        let status: SessionStatus = serde_json::from_value(value["status"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 status 失败: {}", e)))?;

        let message_count = value["messages"]
            .as_array()
            .map(|arr| arr.len())
            .unwrap_or(0);

        // 优先从 model 字段提取，回退到 config.agent_config.model
        let model = value["model"]
            .as_str()
            .or_else(|| value["config"]["agent_config"]["model"].as_str())
            .unwrap_or("unknown")
            .to_string();

        Ok(SessionMetadata {
            id,
            title,
            created_at,
            updated_at,
            status,
            message_count,
            model,
            parent_session_id: value["parent_session_id"].as_str().map(|s| s.to_string()),
            // v1.0.438：从 JSON 回读项目标识（旧会话无此字段 → None）
            project_root: resolve_project_root(&value),
        })
    }

    /// 删除会话
    ///
    /// 删除指定 ID 的会话文件，并同步移除 SQLite 索引记录。
    ///
    /// # 参数
    /// - `id`: 会话 ID 字符串
    pub async fn delete(&self, id: &str) -> CoreResult<()> {
        let session_id = id.to_string();
        let path = self.session_file_path(id)?;

        // R13-SS-001 修复：delete 与 save 共用同一把 per-session 写锁，串行化两者。
        // 原实现 delete 既不持锁、又在删除后强制 remove_write_lock(id)；若此刻有在途
        // save 已取得旧锁 Arc，它会在删完文件后把文件重新写回——已删除会话"复活"；
        // 同时删除后重建的同 id 会话拿到的是新 Arc，与原在途 Arc 不同，二者可并发写
        // 同一文件，失去串行化。此处先取同一把锁，in-flight save 先跑完（文件已重写），
        // delete 再删，杜绝旧保存的复活。删除后的新 save 是合法重建，不受影响。
        // 成功后递增代次：在 delete 前拿到旧 Arc、但在删除后才轮到执行的保存
        // 会因代次落后被丢弃，且锁表条目保留为墓碑代次以防旧代次重新放行。
        let (generation, lock) = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;

        if !self.is_current_generation(&session_id, generation) {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        tokio::fs::remove_file(&path).await?;
        info!("会话已删除: {:?}", path);
        // 同步清理 .bak 备份：备份是被删会话的完整历史，不删则仍留在盘上
        // 直到 prune_old_backups 过期（默认保留多日）。best-effort。
        let bak_path = path.with_extension("bak");
        if bak_path.exists() {
            if let Err(e) = tokio::fs::remove_file(&bak_path).await {
                warn!("删除会话备份失败（不影响删除）: {:?} - {}", bak_path, e);
            }
        }
        // 删除文件后立刻递增代次（在慢 IO 之前），阻断所有旧代次在途保存；
        // 锁表条目保留为墓碑代次，避免清空后旧 Arc 再次以同一代次抢锁复活。
        self.bump_write_lock_generation(&session_id);

        // 同步删除 JSONL 镜像与镜像进度（best-effort）
        if let Ok(mirror_path) = self.mirror_path_for(id) {
            if mirror_path.exists() {
                if let Err(e) = tokio::fs::remove_file(&mirror_path).await {
                    warn!("删除会话镜像失败（不影响删除）: {:?} - {}", mirror_path, e);
                }
            }
            self.mirror_states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }

        // 同步删除 SQLite 索引记录（失败仅记录日志）
        if let Some(ref idx) = self.sqlite_index {
            if let Err(e) = idx.delete(id) {
                warn!("删除 SQLite 索引记录失败（不影响删除）: {}", e);
            }
        }

        // 同步清理归档标记（best-effort）：会话已不存在，残留 id 只会让
        // sidecar 无限增长，并在同 id 会话重建时被误判为已归档。
        if let Err(e) = self.set_session_archived(id, false).await {
            warn!("清理会话归档标记失败（不影响删除）: {} - {}", id, e);
        }

        // 先释放锁；锁表条目保留为墓碑代次（防止旧 Arc 在途保存复活），
        // 同 id 新会话的保存会复用该锁 Arc、以递增代次放行。
        drop(_guard);

        // BUG-056 修复：清理全局注册表中该会话的残留数据，防止内存泄漏。
        // 长期运行的 GUI 进程在多次创建/关闭会话后，这些 HashMap 会无限增长。
        // 所有清理都是 best-effort，失败不影响主流程。
        crate::session_metrics::forget(id);
        crate::session_effort::remove_session(id);
        crate::session_search::clear_session_index(id);
        crate::file_activity::remove_session(id);
        crate::decision_journal::forget(id);
        crate::ambient::remove_session(id);
        sinocode_models::attempt_tracker::remove_session(id);

        Ok(())
    }

    /// 返回 SQLite 索引中的记录数（用于诊断）
    ///
    /// 若索引不可用，返回 None。
    pub fn index_count(&self) -> Option<usize> {
        self.sqlite_index.as_ref().and_then(|idx| idx.count().ok())
    }

    /// 导出会话为 Markdown
    ///
    /// 将会话数据格式化为 Markdown 文本，每条消息标注角色。
    ///
    /// # 格式示例
    ///
    /// ```markdown
    /// # 会话标题
    ///
    /// > 创建时间: 2024-01-01 12:00:00 UTC
    /// > 状态: Completed
    ///
    /// ## 👤 User
    ///
    /// 请帮我创建一个 Rust 项目
    ///
    /// ## 🤖 Assistant
    ///
    /// 好的，我来帮你创建...
    /// ```
    pub fn export_markdown(data: &SessionData) -> String {
        let mut md = String::new();

        // 标题
        let title = data.title.as_deref().unwrap_or("未命名会话");
        md.push_str(&format!("# {}\n\n", title));

        // 元数据
        md.push_str(&format!(
            "> 创建时间: {}\n",
            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        md.push_str(&format!(
            "> 更新时间: {}\n",
            data.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        md.push_str(&format!("> 状态: {:?}\n", data.status));
        md.push_str(&format!("> 消息数: {}\n\n", data.messages.len()));

        // 消息列表
        for msg in &data.messages {
            // 自动压缩提示是引擎留痕，不是用户发言：导出时按系统提示展示
            let (icon, label) = if msg.is_compaction_notice() {
                ("⚙️", "System")
            } else {
                match msg.role.as_str() {
                    "system" => ("⚙️", "System"),
                    "user" => ("👤", "User"),
                    "assistant" => ("🤖", "Assistant"),
                    "tool" => ("🔧", "Tool"),
                    _ => ("❓", msg.role.as_str()),
                }
            };

            md.push_str(&format!("## {} {}\n\n", icon, label));
            md.push_str(&format!("{}\n\n", msg.content.as_text()));

            // 如果有工具调用，也输出
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    md.push_str(&format!("**调用工具:** `{}`\n", tc.function.name));
                    md.push_str(&format!("```json\n{}\n```\n\n", tc.function.arguments));
                }
            }
        }

        md
    }

    /// 导出会话为独立 HTML 文档（内嵌 CSS，可直接用浏览器打开）
    ///
    /// 对标 Pi `core/export-html` 的基本形态：标题 + 元数据 + 按角色着色的消息流；
    /// 正文经 HTML 转义并保留换行（`white-space: pre-wrap`），思考内容与工具调用
    /// 折进 `<details>`。不引用任何外部字体/脚本/样式。
    pub fn export_html(data: &SessionData) -> String {
        fn esc(s: &str) -> String {
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    '\'' => out.push_str("&#39;"),
                    _ => out.push(ch),
                }
            }
            out
        }
        let title = data.title.as_deref().unwrap_or("未命名会话");
        let title_esc = esc(title);
        let mut s = String::new();
        s.push_str("<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n");
        s.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
        s.push_str(&format!("<title>{title_esc}</title>\n"));
        s.push_str(
            "<style>\
:root{color-scheme:dark light}\
body{margin:0;background:#0f1115;color:#e6e6e6;font:15px/1.65 -apple-system,BlinkMacSystemFont,'Segoe UI','Noto Sans SC',sans-serif}\
main.session{max-width:900px;margin:0 auto;padding:32px 20px 64px}\
h1{font-size:22px;margin:0 0 12px}\
dl.meta{display:grid;grid-template-columns:max-content 1fr;gap:4px 14px;margin:0 0 28px;color:#9aa4b2;font-size:13px}\
dl.meta dt{color:#7c8796}\
dl.meta dd{margin:0}\
article.msg{border:1px solid #262b36;border-radius:10px;padding:12px 16px;margin:0 0 14px;background:#141821}\
article.msg.user{border-color:#1f3b5c;background:#101a26}\
article.msg.assistant{border-color:#243a2e;background:#111a15}\
article.msg.tool{border-color:#3a3420;background:#1a1710}\
article.msg.system{border-color:#333;background:#161616}\
header.role{font-size:12px;font-weight:700;letter-spacing:.04em;text-transform:uppercase;margin-bottom:6px;color:#8fb3ff}\
article.user header.role{color:#7cc4ff}\
article.assistant header.role{color:#9ee6b8}\
article.tool header.role{color:#e6cf8a}\
.content{white-space:pre-wrap;word-break:break-word}\
details{margin:8px 0 0;border-top:1px dashed #2c3342;padding-top:6px}\
details summary{cursor:pointer;color:#9aa4b2;font-size:13px}\
details pre{margin:6px 0 0;white-space:pre-wrap;word-break:break-word;font:13px/1.5 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;color:#c8d2e0}\
@media (prefers-color-scheme:light){body{background:#fafbfc;color:#1f2328}article.msg{background:#fff;border-color:#d8dee4}article.msg.user{background:#f2f8ff;border-color:#c5ddf5}article.msg.assistant{background:#f4fbf6;border-color:#c4e3cf}article.msg.tool{background:#fffaf0;border-color:#eadcb8}article.msg.system{background:#f6f6f6}dl.meta{color:#57606a}details pre{color:#24292f}}\
</style>\n</head>\n<body>\n<main class=\"session\">\n",
        );
        s.push_str(&format!("<h1>{title_esc}</h1>\n<dl class=\"meta\">\n"));
        s.push_str(&format!(
            "<dt>创建时间</dt><dd>{}</dd>\n",
            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        s.push_str(&format!(
            "<dt>更新时间</dt><dd>{}</dd>\n",
            data.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        s.push_str(&format!("<dt>状态</dt><dd>{:?}</dd>\n", data.status));
        s.push_str(&format!(
            "<dt>消息数</dt><dd>{}</dd>\n",
            data.messages.len()
        ));
        if let Some(model) = data.model.as_deref().filter(|m| !m.is_empty()) {
            s.push_str(&format!("<dt>模型</dt><dd>{}</dd>\n", esc(model)));
        }
        if let Some(root) = data.project_root.as_deref().filter(|p| !p.is_empty()) {
            s.push_str(&format!("<dt>项目</dt><dd>{}</dd>\n", esc(root)));
        }
        s.push_str("</dl>\n");

        for msg in &data.messages {
            let (cls, label) = if msg.is_compaction_notice() {
                ("system", "System")
            } else {
                match msg.role.as_str() {
                    "system" => ("system", "System"),
                    "user" => ("user", "User"),
                    "assistant" => ("assistant", "Assistant"),
                    "tool" => ("tool", "Tool"),
                    other => ("other", other),
                }
            };
            // `cls` 会进 class 属性：未知角色（可来自导入的 JSONL）若原样拼接，
            // 一个形如 `x" onload="...` 的 role 就能注入属性/脚本。只保留安全字符。
            let cls_safe: String = cls
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            s.push_str(&format!(
                "<article class=\"msg {cls_safe}\">\n<header class=\"role\">{}</header>\n",
                esc(label)
            ));
            if let Some(reasoning) = msg
                .reasoning_content
                .as_deref()
                .filter(|r| !r.trim().is_empty())
            {
                s.push_str(&format!(
                    "<details class=\"thinking\"><summary>🧠 思考</summary><pre>{}</pre></details>\n",
                    esc(reasoning)
                ));
            }
            let content = msg.content.as_text();
            if !content.is_empty() {
                s.push_str(&format!("<div class=\"content\">{}</div>\n", esc(&content)));
            }
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    s.push_str(&format!(
                        "<details class=\"tool-call\"><summary>调用工具 <code>{}</code></summary><pre>{}</pre></details>\n",
                        esc(&tc.function.name),
                        esc(&tc.function.arguments)
                    ));
                }
            }
            s.push_str("</article>\n");
        }
        s.push_str("</main>\n</body>\n</html>\n");
        s
    }

    /// 导出会话为 JSON
    ///
    /// 将会话数据序列化为格式化的 JSON 字符串。
    pub fn export_json(data: &SessionData) -> CoreResult<String> {
        serde_json::to_string_pretty(data).map_err(CoreError::SerializationError)
    }

    /// 开放 JSONL 会话格式（sinocode-session-jsonl v3）导出
    // 设计参考 earendil-works/pi 的会话树格式（id/parentId JSONL），
    // 目标是让 SinoCode 会话可被外部工具/脚本消费，并可导入回本工具链。
    // 内部存储仍是 JSON/SQLite（权威源），JSONL 是开放交换格式。
    /// 导出会话为开放 JSONL 文本
    ///
    /// 布局：
    /// 1. 第 1 行会话头 `{"typ":"session","version":3, ...}`
    /// 2. 条目行（`id` + `parent_id` 串成树）：消息 `{"typ":"message", ...}`；
    ///    存在压缩记录时插入 `{"typ":"compaction","first_kept_entry_id":...}` 一等条目
    /// 3. 末行 `{"typ":"meta","data":{... 除 messages 外的 SessionData 全量 ...}}`
    ///
    /// 导出→导入→再导出是幂等的（条目 ID 按顺序确定性生成 `m{index}` / `c{n}`）。
    pub fn export_jsonl(data: &SessionData) -> CoreResult<String> {
        let log = crate::session_entry_log::SessionEntryLog::from_session_data(data);
        let mut out = log.to_jsonl()?;

        // meta 行：SessionData 去掉 messages（避免与逐行重复），其余全量保留
        let mut data_value = serde_json::to_value(data).map_err(CoreError::SerializationError)?;
        if let Some(obj) = data_value.as_object_mut() {
            obj.remove("messages");
        }
        let meta = SessionJsonlMeta {
            typ: "meta".into(),
            data: data_value,
        };
        out.push_str(&serde_json::to_string(&meta).map_err(CoreError::SerializationError)?);
        out.push('\n');
        Ok(out)
    }

    /// 导入开放 JSONL 文本为 SessionData
    ///
    /// 兼容规则：
    /// - 首条目必须是会话头（`typ`/`type` 为 `"session"`）
    /// - 版本 ≥ 2 或条目使用 Pi 的 `type` 键 → 走条目日志 v2 解析
    ///   （支持 Pi v1/v2/v3 会话文件、压缩投影、上下文编辑、标签）
    /// - 版本 1（`typ` 键）→ 走 v1 线性消息解析（历史兼容）
    /// - `meta` 行提供除 messages 外的全量字段（以 meta.data 为准）
    pub fn import_jsonl(text: &str) -> CoreResult<SessionData> {
        let values: Result<Vec<serde_json::Value>, _> = serde_json::Deserializer::from_str(text)
            .into_iter::<serde_json::Value>()
            .collect();
        let values = match values {
            Ok(v) => v,
            Err(e) => return Err(CoreError::SessionError(format!("JSONL 解析失败: {}", e))),
        };
        if values.is_empty() {
            return Err(CoreError::SessionError(
                "JSONL 缺少会话头（第 1 行 typ:\"session\"）".into(),
            ));
        }

        // v2 判定：版本 ≥ 2，或任一条目使用 Pi 的 `type` 键
        let version = values
            .first()
            .and_then(|v| v.get("version"))
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        let uses_pi_keys = values.iter().any(|v| v.get("type").is_some());
        if version >= 2 || uses_pi_keys {
            let (log, meta) = crate::session_entry_log::SessionEntryLog::parse_values(values)?;
            return log.to_session_data(meta);
        }

        let mut header: Option<SessionJsonlHeader> = None;
        let mut messages: Vec<ChatMessage> = Vec::new();
        let mut meta_data: Option<serde_json::Value> = None;

        for (i, value) in values.iter().enumerate() {
            let typ = value.get("typ").and_then(|v| v.as_str()).unwrap_or("");
            match typ {
                "session" => {
                    let h: SessionJsonlHeader = serde_json::from_value(value.clone())
                        .map_err(|e| CoreError::SessionError(format!("会话头解析失败: {}", e)))?;
                    // v1 线性格式历史兼容：接受 ≤ 当前版本号的旧文件
                    if h.version > SESSION_JSONL_VERSION {
                        return Err(CoreError::SessionError(format!(
                            "不支持的 JSONL 会话版本: {}（当前支持 ≤ {}）",
                            h.version, SESSION_JSONL_VERSION
                        )));
                    }
                    if header.is_some() {
                        return Err(CoreError::SessionError("JSONL 中出现多个会话头".into()));
                    }
                    header = Some(h);
                }
                "message" => {
                    let m: SessionJsonlMessage = serde_json::from_value(value.clone())
                        .map_err(|e| CoreError::SessionError(format!("消息行解析失败: {}", e)))?;
                    let msg: ChatMessage = match serde_json::from_value(m.message.clone()) {
                        Ok(msg) => msg,
                        Err(_) => {
                            // 兜底：外部工具（如 pi）写出的消息 JSON 可能缺 role 等必填字段，
                            // 按 content/tool_calls 推断后重建
                            let mut val = m.message.clone();
                            if !val.get("role").is_some() {
                                let role = if val.get("tool_calls").is_some() {
                                    "assistant"
                                } else if val.get("tool_call_id").is_some() {
                                    "tool"
                                } else {
                                    "user"
                                };
                                if let Some(obj) = val.as_object_mut() {
                                    obj.insert(
                                        "role".to_string(),
                                        serde_json::Value::String(role.to_string()),
                                    );
                                }
                            }
                            serde_json::from_value(val).map_err(|e| {
                                CoreError::SessionError(format!("消息内容解析失败: {}", e))
                            })?
                        }
                    };
                    messages.push(msg);
                }
                "meta" => {
                    let m: SessionJsonlMeta = serde_json::from_value(value.clone())
                        .map_err(|e| CoreError::SessionError(format!("meta 行解析失败: {}", e)))?;
                    meta_data = Some(m.data);
                }
                other => {
                    return Err(CoreError::SessionError(format!(
                        "JSONL 第 {} 个条目未知类型: {}",
                        i + 1,
                        other
                    )));
                }
            }
        }

        let header = header.ok_or_else(|| {
            CoreError::SessionError("JSONL 缺少会话头（首条目 typ:\"session\"）".into())
        })?;

        // 以 meta.data 为基底恢复除 messages 外的字段；无 meta 时用头 + 默认值重建
        let mut data: SessionData = if let Some(meta_data) = meta_data {
            serde_json::from_value(meta_data)
                .map_err(|e| CoreError::SessionError(format!("meta.data 反序列化失败: {}", e)))?
        } else {
            // 最小重建：默认配置 + 头信息；时间戳取当前时刻
            let now = Utc::now();
            SessionData {
                id: header.id.clone(),
                title: header.title.clone(),
                created_at: now,
                updated_at: now,
                status: SessionStatus::New,
                config: SessionConfig::default(),
                messages: Vec::new(),
                snapshots: Vec::new(),
                snapshot_index: 0,
                events: None,
                parent_session_id: header.parent_session_id.clone(),
                project_root: None,
                agent_loop_state: None,
                goal_state: None,
                model: None,
                interrupt_reason: None,
                context_snapshot: None,
                iteration_count: 0,
                tool_call_decisions: std::collections::HashMap::new(),
                rewind_undo_snapshot: None,
                task_events: Vec::new(),
                entry_tree: None,

                message_feedback: Vec::new(),
            }
        };
        // 头字段覆盖（id/title/parent_session 以头为准，保证一致性）
        data.id = header.id.clone();
        data.title = header.title.clone();
        data.parent_session_id = header.parent_session_id.clone();
        data.messages = messages;
        Ok(data)
    }
}

// =============================================================================
// 开放 JSONL 会话格式（sinocode-session-jsonl v1）线类型
// =============================================================================
// 设计参考 earendil-works/pi 的会话树格式（id/parentId JSONL），
// 目标是让 SinoCode 会话可被外部工具/脚本消费，并可导入回本工具链。
// 内部存储仍是 JSON/SQLite（权威源），JSONL 是开放交换格式。

/// 开放 JSONL 格式的版本号
///
/// v1：线性消息数组（`typ:"message"` + `meta`）+ 索引级镜像；
/// v2：Pi 风格条目日志（`id`/`parent_id` 树 + 压缩/上下文编辑/标签等一等条目），
///     见 [`crate::session_entry_log`]。v1 文件仍可导入；
/// v3：会话快照携带 `agent_config.auto_switch_model`（模型自动切换开关，
///     2026-12-30 新增，默认 true），持久化字段形状变更，指纹清单已刷新。
pub const SESSION_JSONL_VERSION: u32 = 3;

/// JSONL 首行：会话头
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionJsonlHeader {
    pub typ: String, // 固定 "session"
    pub version: u32,
    pub id: String,
    pub timestamp: String, // ISO8601
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

/// JSONL 消息条目（一条对话消息 = 一行）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionJsonlMessage {
    pub typ: String, // 固定 "message"
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String, // ChatMessage 无时间戳字段，固定为空串，导入时忽略
    /// 完整 ChatMessage JSON（嵌套在 "message" 键下，避免字段名与条目元字段冲突）
    pub message: serde_json::Value,
}

/// JSONL 末行：会话元数据（配置/快照/运行时状态）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionJsonlMeta {
    pub typ: String, // 固定 "meta"
    /// 除 messages 外的 SessionData 全量（messages 已逐行展开，避免重复）
    pub data: serde_json::Value,
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod history_search_tests;
#[cfg(test)]
mod jsonl_mirror_tests;
#[cfg(test)]
mod project_backfill_tests;
#[cfg(test)]
mod tests;

// =============================================================================
// 会话历史检索实现 SessionStoreSearcher
// =============================================================================
// 支撑 sinocode-tools 的 list_sessions / read_session_history 工具，
// 让模型在上下文压缩后仍能从持久化会话 JSON 中主动读取早期被裁剪的消息。

/// 会话历史检索器，包装 Arc<SessionStore>，实现 SessionHistorySearcher trait。
///
/// 放在 sinocode-core 的 session_store/ 里实现，
/// 避免 sinocode-tools 反向依赖 sinocode-core 造成循环依赖。
pub struct SessionStoreSearcher {
    store: Arc<SessionStore>,
}

impl SessionStoreSearcher {
    pub fn new(store: Arc<SessionStore>) -> Self {
        Self { store }
    }
}

#[async_trait::async_trait]
impl sinocode_tools::types::SessionHistorySearcher for SessionStoreSearcher {
    async fn read_history(
        &self,
        session_id: Option<&str>,
        scope: Option<&str>,
        from_offset: usize,
        count: usize,
        role_filter: Option<&str>,
        max_fallback_sessions: usize,
    ) -> String {
        let scope = scope.unwrap_or("all").to_lowercase();
        let count = count.clamp(1, 100);

        // ── 1) 构造要尝试的 session ID 列表 ──
        let attempt_ids: Vec<String> = if let Some(id) = session_id {
            vec![id.to_string()]
        } else {
            match self.store.list().await {
                Ok(s) if !s.is_empty() => s
                    .into_iter()
                    .take(1 + max_fallback_sessions.clamp(0, 10))
                    .map(|m| m.id)
                    .collect(),
                Ok(_) => return "没有可用的会话记录。".to_string(),
                Err(e) => return format!("获取会话列表失败: {}", e),
            }
        };

        let role_filter_owned = role_filter.map(|s| s.to_string());
        let mut empty_count: usize = 0;
        let attempt_count = attempt_ids.len();

        // ── 2) 逐个尝试，找到有内容的立即返回 ──
        for tid in attempt_ids {
            let data = match self.store.load(&tid).await {
                Ok(d) => d,
                Err(_) => {
                    empty_count += 1;
                    continue;
                }
            };

            // 收集可展示的 (index, role, text) 条目
            let mut entries: Vec<(usize, String, String)> = Vec::new();

            if scope == "messages" {
                for (idx, msg) in data.messages.iter().enumerate() {
                    let text = msg.content.as_text();
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(ref rf) = role_filter_owned {
                        if msg.role != rf.as_str() {
                            continue;
                        }
                    }
                    entries.push((idx, msg.role.clone(), text.to_string()));
                }
            } else {
                let mut source_events = false;
                if let Some(events) = &data.events {
                    source_events = true;
                    for (ev_idx, ev) in events.iter().enumerate() {
                        match ev {
                            AgentStreamEvent::User { content, .. } => {
                                let trimmed = content.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "user" {
                                        continue;
                                    }
                                }
                                entries.push((ev_idx, "user".to_string(), content.clone()));
                            }
                            AgentStreamEvent::InferenceComplete { content, .. } => {
                                let trimmed = content.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "assistant" {
                                        continue;
                                    }
                                }
                                entries.push((ev_idx, "assistant".to_string(), content.clone()));
                            }
                            AgentStreamEvent::ToolExecuted {
                                tool_name, result, ..
                            } => {
                                let trimmed = result.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "tool" {
                                        continue;
                                    }
                                }
                                let truncated = if result.chars().count() > 500 {
                                    let mut s: String = result.chars().take(500).collect();
                                    s.push_str("...(已截断)");
                                    s
                                } else {
                                    result.clone()
                                };
                                entries.push((ev_idx, format!("tool[{}]", tool_name), truncated));
                            }
                            AgentStreamEvent::CompactionPerformed {
                                summary: Some(s), ..
                            } if !s.trim().is_empty() => {
                                entries.push((ev_idx, "system[压缩摘要]".to_string(), s.clone()));
                            }
                            _ => {}
                        }
                    }
                }
                if !source_events || entries.is_empty() {
                    entries.clear();
                    for (idx, msg) in data.messages.iter().enumerate() {
                        let text = msg.content.as_text();
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Some(ref rf) = role_filter_owned {
                            if msg.role != rf.as_str() {
                                continue;
                            }
                        }
                        entries.push((idx, msg.role.clone(), text.to_string()));
                    }
                }
            }

            // 这个 session 有内容 → 立即返回
            if !entries.is_empty() {
                let total = entries.len();
                let start = from_offset.min(total.saturating_sub(1));
                let end = (start + count).min(total);

                let mut output = format!(
                    "【会话历史: {}】共 {} 条消息，读取区间 [{}..{}]\n",
                    tid, total, start, end
                );
                if let Some(title) = &data.title {
                    output.push_str(&format!("标题: {}\n", title));
                }
                output.push_str(&format!(
                    "时间: {} ~ {}\n\n",
                    data.created_at.format("%Y-%m-%d %H:%M"),
                    data.updated_at.format("%Y-%m-%d %H:%M")
                ));

                for (i, (idx, role, text)) in entries[start..end].iter().enumerate() {
                    output.push_str(&format!(
                        "--- [{}/{} role={}] (原始序号#{}) ---\n",
                        start + i,
                        total,
                        role,
                        idx
                    ));
                    let display: String = if text.chars().count() > 3000 {
                        let mut s: String = text.chars().take(3000).collect();
                        s.push_str("\n...(已截断，如需完整内容请缩小 count)");
                        s
                    } else {
                        text.clone()
                    };
                    output.push_str(&display);
                    output.push('\n');
                }

                if end < total {
                    output.push_str(&format!(
                        "\n--- 还有 {} 条未读，用 from_offset={} 继续读取 ---\n",
                        total - end,
                        end
                    ));
                }

                if empty_count > 0 {
                    return format!(
                        "（自动跳过了 {} 个空会话后找到目标会话）\n\n{}",
                        empty_count, output
                    );
                }
                return output;
            }

            // 这个 session 没内容，继续 fallback
            empty_count += 1;
        }

        // ── 3) 所有尝试都空 ──
        if let Some(id) = session_id {
            // 明确指定的 session_id → 直接返回错误
            return format!(
                "会话 {} 没有可展示的消息{}。",
                id,
                role_filter_owned
                    .as_deref()
                    .map(|r| format!("（role={}）", r))
                    .unwrap_or_default()
            );
        }
        let filter_note = role_filter_owned
            .as_deref()
            .map(|r| format!("（role_filter={} 过滤后全空）", r))
            .unwrap_or_default();
        format!(
            "最近 {} 个会话都没有可展示的消息{}。\n提示：可以去掉 role_filter 或者指定具体 session_id。",
            attempt_count,
            filter_note
        )
    }

    async fn list_sessions(&self, limit: usize) -> String {
        let limit = limit.clamp(1, 30);
        let sessions = match self.store.list().await {
            Ok(s) => s,
            Err(e) => return format!("获取会话列表失败: {}", e),
        };

        if sessions.is_empty() {
            return "没有可用的会话记录。".to_string();
        }

        let mut output = format!(
            "【最近活跃会话】共 {} 个，列出前 {} 个\n\n",
            sessions.len(),
            limit
        );

        for (i, meta) in sessions.iter().take(limit).enumerate() {
            let title = meta.title.as_deref().unwrap_or("（无标题）");
            // 标题截断
            let title_display: String = if title.chars().count() > 40 {
                let mut s: String = title.chars().take(40).collect();
                s.push('…');
                s
            } else {
                title.to_string()
            };

            // 加载消息数（轻量：只看元数据）
            let msg_count = {
                if let Ok(d) = self.store.load(&meta.id).await {
                    d.messages.len()
                } else {
                    0
                }
            };

            output.push_str(&format!(
                "{i}. id={id}\n   标题: {title}\n   更新: {updated} | 消息数: {msgs}\n\n",
                i = i + 1,
                id = meta.id,
                title = title_display,
                updated = meta.updated_at.format("%m-%d %H:%M"),
                msgs = msg_count,
            ));
        }

        output
    }
}
