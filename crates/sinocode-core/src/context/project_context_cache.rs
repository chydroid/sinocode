// =============================================================================
// SinoCode Core - 项目上下文快照缓存（Pi ResourceLoader 口径）
// =============================================================================
//
// 背景：`AgentLoop::set_project_root` 在 GUI 里位于 `send_message` 内，而 GUI
// **每条用户消息都新建 AgentLoop**（gui/src-tauri/src/commands/chat.rs:341），
// 因此把缓存放进 AgentLoop 状态必然每条消息都冷启动。Pi 的做法是把
// AGENTS.md / skills / prompts / SYSTEM.md 一次性读进 `ResourceLoader` 的
// 内存快照，之后 `getAgentsFiles()` 只返回引用；变更靠**显式 `/reload`**
// （`agent-session.ts:3782-3828`）而非文件监听，`diffSystemPromptSections`
// （`system-prompt.ts:216-228`）保证 system prompt 内容没变时不再往 transcript
// 追加系统消息。
//
// 本模块按同一口径落地：
// - 进程级 `OnceLock<Mutex<HashMap<PathBuf, Snapshot>>>`，跨 AgentLoop 复用；
// - 签名覆盖**可直接发现的**指令文件与扩展清单的 (len, mtime)，用 stat 代替
//   每次 full read + 递归 import 展开 + glob 遍历；
// - **不监听文件**：变更由显式 `invalidate_project_context` 触发（已挂到
//   `config_reload_listeners`），与 Pi 的 `/reload` 对齐；
// - `TaskTree` 刻意不缓存：它是跨消息持久化进度的可变状态，且 `from_markdown`
//   会注入 `Utc::now()`，缓存会复活陈旧树并覆盖本轮进度。
//
// 已知边界（刻意记录，不做侥幸假设）：
// - `instructions.rs::process_imports` 的 `@path` 可以是项目根之外的绝对路径，
//   签名只覆盖可发现文件；这类外部导入的变更需显式 invalidate。
// - `.sinocode/extensions/*/extension.json` 的 `Glob` 资源可能匹配项目内任意
//   文件，签名只覆盖清单本身；资源文件内容变更同样依赖显式 invalidate。
// 这两点与 Pi 的「不 watch、显式 reload」完全一致，不是遗漏。

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

/// 一次加载的项目上下文快照
#[derive(Debug, Clone)]
pub(crate) struct ProjectContextSnapshot {
    /// 生成该快照时的文件签名
    pub signature: u64,
    /// 合并后的项目指令（AGENTS.md / SINOCODE.md / CLAUDE.md + 导入展开）
    pub instructions: Option<String>,
    /// 宿主扩展动态资源渲染结果
    pub dynamic_resources: Option<String>,
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, ProjectContextSnapshot>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<PathBuf, ProjectContextSnapshot>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 指令文件候选名（与 `instructions.rs::find_instruction_file` 同序）
const INSTRUCTION_NAMES: &[&str] = &[
    "AGENTS.override.md",
    "SINOCODE.override.md",
    "AGENTS.md",
    "SINOCODE.md",
    "CLAUDE.md",
];
/// 本地覆盖候选名（与 `instructions.rs` 第 4 步同序）
const LOCAL_NAMES: &[&str] = &["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
/// 全局指令目录构造（相对 home / config dir）
const GLOBAL_DIRS: &[&str] = &[".sinocode", ".config/sinocode", ".claude"];
const GLOBAL_NAMES: &[&str] = &["SINOCODE.md", "AGENTS.md", "CLAUDE.md"];

/// 把一个文件的 (路径, 长度, mtime) 混入 FNV 风格签名。
fn hash_file(hasher: &mut impl Hasher, path: &Path) {
    path.hash(hasher);
    match std::fs::metadata(path) {
        Ok(meta) => {
            meta.len().hash(hasher);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            mtime.hash(hasher);
        }
        Err(_) => {
            // 文件不存在也参与签名：新建/删除指令文件时签名必须改变
            0u8.hash(hasher);
        }
    }
}

/// 计算项目上下文的保守签名。
///
/// 只做 `stat`（不读内容），覆盖全部可直接发现的候选路径；覆盖不到的外部
/// `@import` 与 Glob 资源由显式 invalidate 处理（见模块头）。
pub(crate) fn signature(root: &Path) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hasher);

    // 全局指令候选
    for dir in GLOBAL_DIRS {
        if let Some(home) = dirs::home_dir() {
            let base = if *dir == ".config/sinocode" {
                dirs::config_dir()
                    .map(|c| c.join("sinocode"))
                    .unwrap_or_else(|| home.join(dir))
            } else {
                home.join(dir)
            };
            for name in GLOBAL_NAMES {
                hash_file(&mut hasher, &base.join(name));
            }
        }
    }

    // 项目根 + 祖先层级 + 本地覆盖候选
    // 只向上走到文件系统根，与 instructions.rs 的层级发现同范围
    let mut current = Some(root);
    while let Some(dir) = current {
        for name in INSTRUCTION_NAMES {
            hash_file(&mut hasher, &dir.join(name));
        }
        for name in LOCAL_NAMES {
            hash_file(&mut hasher, &dir.join(name));
        }
        current = dir.parent();
    }

    // 扩展清单（.sinocode / .claude 兼容目录）
    for base_name in [".sinocode", ".claude"] {
        let base = root.join(base_name).join("extensions");
        if let Ok(entries) = std::fs::read_dir(&base) {
            let mut manifests: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("extension.json"))
                .collect();
            manifests.sort();
            for manifest in manifests {
                hash_file(&mut hasher, &manifest);
            }
        } else {
            // 目录不存在/不可读也参与签名（新建扩展目录能被发现）
            base.hash(&mut hasher);
            0u8.hash(&mut hasher);
        }
    }

    hasher.finish()
}

/// 读取（或按签名刷新）项目上下文快照。
///
/// `load` 只在签名变化时被调用：它内部才执行真正的 full read + imports +
/// extension 渲染。命中时只返回 `Clone`（两份 String，远小于重新读盘）。
pub(crate) fn get_or_load<F>(root: &Path, load: F) -> ProjectContextSnapshot
where
    F: FnOnce() -> ProjectContextSnapshot,
{
    let sig = signature(root);
    if let Ok(guard) = cache().lock() {
        if let Some(cached) = guard.get(root) {
            if cached.signature == sig {
                return cached.clone();
            }
        }
    }
    let mut fresh = load();
    fresh.signature = sig;
    if let Ok(mut guard) = cache().lock() {
        guard.insert(root.to_path_buf(), fresh.clone());
    }
    fresh
}

/// 使某个项目根的缓存失效（显式 reload 口径）。
pub fn invalidate_project_context(root: &Path) {
    if let Ok(mut guard) = cache().lock() {
        guard.remove(root);
    }
}

/// 清空全部缓存（供 `config_reload_listeners` 与测试使用）。
pub fn clear_project_context_cache() {
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

/// 把缓存失效挂到既有的配置重载回调链（Pi 的显式 `/reload`  analogue）。
///
/// 用 `OnceLock` 保证只注册一次，避免每次 `AgentLoop::new` 都往全局
/// listener 列表里追加回调。
pub fn register_reload_hook() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        crate::config_reload_listeners::on_config_reloaded(|| {
            clear_project_context_cache();
            tracing::debug!("项目上下文缓存已随配置重载清空");
        });
    });
}

/// 当前缓存条目数（测试/诊断用）
#[cfg(test)]
pub(crate) fn cache_len() -> usize {
    cache().lock().unwrap_or_else(|e| e.into_inner()).len()
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_changes_when_instruction_file_appears() {
        let dir = tempfile::tempdir().unwrap();
        let before = signature(dir.path());
        std::fs::write(dir.path().join("AGENTS.md"), "hello").unwrap();
        let after = signature(dir.path());
        assert_ne!(before, after, "新建指令文件必须改变签名");
    }

    #[test]
    fn signature_changes_when_instruction_file_is_edited() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SINOCODE.md");
        std::fs::write(&path, "v1").unwrap();
        let before = signature(dir.path());
        // 长度或 mtime 至少一个变化
        std::fs::write(&path, "a much longer version two").unwrap();
        let after = signature(dir.path());
        assert_ne!(before, after, "编辑指令文件必须改变签名");
    }

    #[test]
    fn get_or_load_only_calls_loader_on_signature_change() {
        clear_project_context_cache();
        let dir = tempfile::tempdir().unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let root = dir.path().to_path_buf();

        for _ in 0..5 {
            let snap = get_or_load(&root, || {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ProjectContextSnapshot {
                    signature: 0,
                    instructions: Some("x".to_string()),
                    dynamic_resources: None,
                }
            });
            assert_eq!(snap.instructions.as_deref(), Some("x"));
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "签名未变时不应重新加载"
        );

        // 新建指令文件 → 签名变化 → 重新加载
        std::fs::write(root.join("AGENTS.md"), "new").unwrap();
        get_or_load(&root, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ProjectContextSnapshot {
                signature: 0,
                instructions: Some("y".to_string()),
                dynamic_resources: None,
            }
        });
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "文件变更后必须重新加载"
        );
    }

    #[test]
    fn invalidate_forces_reload() {
        clear_project_context_cache();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        get_or_load(&root, || ProjectContextSnapshot {
            signature: 0,
            instructions: None,
            dynamic_resources: None,
        });
        let before = cache_len();
        invalidate_project_context(&root);
        assert_eq!(
            cache_len(),
            before.saturating_sub(1),
            "目标 root 的条目应被移除"
        );
        // 失效后同样的签名也必须重新调用 loader
        let calls = std::sync::atomic::AtomicUsize::new(0);
        get_or_load(&root, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ProjectContextSnapshot {
                signature: 0,
                instructions: Some("reloaded".to_string()),
                dynamic_resources: None,
            }
        });
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "invalidate 后必须重新加载"
        );
    }
}
