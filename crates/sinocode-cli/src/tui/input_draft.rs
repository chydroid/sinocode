// =============================================================================
// SinoCode TUI - 未发送输入草稿持久化
// =============================================================================
//
// 场景（用户反馈）：任务还没执行（只是打在输入框里没发出去）时，因为更新重启
// 或其它原因关闭再打开，输入内容消失了。
//
// TUI 此前只有**输入历史**（`tui_history.json`，只记已发送过的消息）——
// 未发送的输入只活在 `App.input` 里，进程一退就没了。GUI 侧另有实现（浏览器
// localStorage），两端各按自己能用的存储做，语义一致：
//
//   - 每个项目根目录一份草稿（TUI 在项目间切换很常见，不该把 A 项目的半句话
//     带到 B 项目）；
//   - 写入走「脏标记 + 周期落盘 + 退出前 flush」，不是每次按键都写盘（中文输入
//     法逐字提交时每秒几十次同步写会拖慢输入）；
//   - 折叠粘贴必须存**展开后的原文**：缓冲里的占位标记带会话随机口令，重启后
//     `PasteStore` 是空的，标记还原不成原文，会在输入框里留下私用区乱码。
//
// 落盘失败一律静默（草稿不是关键数据，不能因为写盘失败打断输入）。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 草稿文件格式版本（字段增删时递增，旧文件按缺省字段兼容读取）
const DRAFT_VERSION: u32 = 1;

/// 落盘间隔：输入变化后最多等这么久再写，合并连续按键
pub(super) const DRAFT_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(800);

/// 磁盘上的草稿快照
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct InputDraft {
    /// 格式版本
    #[serde(default)]
    pub version: u32,
    /// 归属的项目根目录（规范化后的绝对路径；换项目不串草稿）
    #[serde(default)]
    pub project_root: String,
    /// 草稿正文（已展开的多行原文）
    #[serde(default)]
    pub text: String,
    /// 最后更新时间（RFC3339，便于排查；读取时不做时效判断）
    #[serde(default)]
    pub updated_at: String,
}

impl InputDraft {
    pub(super) fn new(project_root: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            version: DRAFT_VERSION,
            project_root: project_root.into(),
            text: text.into(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// 默认草稿文件路径：`~/.sinocode/tui_input_draft.json`
///
/// `SINOCODE_HOME` 环境变量优先（与 restart-snapshot 同口径），便于测试隔离。
pub(super) fn input_draft_path() -> Option<PathBuf> {
    if let Ok(custom_home) = std::env::var("SINOCODE_HOME") {
        if !custom_home.is_empty() {
            return Some(PathBuf::from(custom_home).join("tui_input_draft.json"));
        }
    }
    dirs::home_dir().map(|home| home.join(".sinocode").join("tui_input_draft.json"))
}

/// 从指定路径读草稿；文件缺失/损坏/版本不认识时返回 None（绝不报错）
pub(super) fn load_draft_from(path: &std::path::Path) -> Option<InputDraft> {
    let text = std::fs::read_to_string(path).ok()?;
    let draft: InputDraft = serde_json::from_str(&text).ok()?;
    if draft.text.trim().is_empty() {
        return None;
    }
    Some(draft)
}

/// 写草稿到指定路径（先建父目录；失败静默）
pub(super) fn save_draft_to(path: &std::path::Path, draft: &InputDraft) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(draft) {
        Ok(text) => match std::fs::write(path, text) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!("TUI 输入草稿写入失败（可忽略）: {e}");
                false
            }
        },
        Err(e) => {
            tracing::debug!("TUI 输入草稿序列化失败（可忽略）: {e}");
            false
        }
    }
}

/// 清除指定路径的草稿（发送成功后不再残留，否则重启会恢复一条已发出去的指令）
pub(super) fn clear_draft_at(path: &std::path::Path) {
    if path.exists() {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::debug!("TUI 输入草稿清理失败（可忽略）: {e}");
        }
    }
}

/// 判定「这份草稿是否属于当前项目」
///
/// 空 `project_root`（旧格式）视为任意项目可用；否则必须完全相等——TUI 的
/// `project_dir` 已规范化，草稿写入时存的也是同一口径，不做前缀/大小写猜测。
pub(super) fn draft_belongs_to(draft: &InputDraft, project_root: &str) -> bool {
    draft.project_root.is_empty() || draft.project_root == project_root
}

#[cfg(test)]
#[path = "input_draft_tests.rs"]
mod tests;
