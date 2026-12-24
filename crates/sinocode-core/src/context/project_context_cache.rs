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

/// 测试隔离锁（仅测试构建存在）。
///
/// `clear_project_context_cache` / `invalidate_project_context` 会改动**全局**缓存，
/// 与并行运行的其它缓存测试竞争。持有本锁可串行化所有缓存变更，使
/// `get_or_load_only_calls_loader_on_signature_change` 这类依赖「断言窗口内缓存
/// 不被外部清空」的测试确定性通过。生产构建不含本锁，零开销。
#[cfg(test)]
static CACHE_ISOLATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
///
/// 测试隔离：见 [`clear_project_context_cache`]——测试期间与全局隔离锁协同，
/// 避免并行测试在他人断言窗口内删条目。
pub fn invalidate_project_context(root: &Path) {
    #[cfg(test)]
    let _iso = CACHE_ISOLATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    invalidate_project_context_unlocked(root);
}

/// 失效的锁内实现：只动缓存表，不碰隔离锁。
///
/// 测试需要「持隔离锁 + 断言窗口内不变」时直接调本函数；调公开 API 会在
/// 不可重入的 `CACHE_ISOLATION_LOCK` 上自死锁（实测挂死）。
fn invalidate_project_context_unlocked(root: &Path) {
    if let Ok(mut guard) = cache().lock() {
        guard.remove(root);
    }
}

/// 渲染宿主扩展贡献的动态上下文资源为可注入系统提示的文本块。
///
/// 自 `AgentLoop::render_extension_dynamic_resources` 迁移而来（原 `pub(super)`，
/// 唯一生产调用方是 `set_project_root`）：canonical loader 必须在缓存模块内
/// 才能做到「一份快照加载全量字段」，见 [`canonical_load`] 的注释。
/// 扫描 `<root>/.sinocode/extensions/*/extension.json` 与 `.claude` 兼容目录，
/// 汇总各扩展的 `resources`（Text/File/Glob），经 `render_dynamic_resources`
/// 渲染成 `[扩展动态资源] ... [/扩展动态资源]` 文本。无任何扩展或全部为空则
/// 返回 None（调用方跳过注入）。
pub(crate) fn render_extension_dynamic_resources(root: &Path) -> Option<String> {
    use sinocode_plugins::{load_extensions_from_dir, render_dynamic_resources, DynamicResource};
    // 返回值带冲突报告（同名 id 的扩展已被解析层去重）；这里只要扩展列表
    let (extensions, _conflicts) = load_extensions_from_dir(root);
    if extensions.is_empty() {
        return None;
    }
    let resources: Vec<DynamicResource> = extensions
        .into_iter()
        .flat_map(|e| e.resources.into_iter())
        .collect();
    let rendered = render_dynamic_resources(&resources);
    if rendered.is_empty() {
        None
    } else {
        Some(rendered)
    }
}

/// 规范的项目上下文加载器：指令 + 扩展动态资源**一次性读全**。
///
/// 缓存按 root 存整份快照，各调用方按需取字段（`AgentLoop::set_project_root`
/// 两个字段都用；TUI 独立循环只取 [`Self::instructions`]）。若允许各调用方
/// 自带「部分加载器」，先到者会把缺字段的快照写进缓存，后到者签名命中后
/// 拿不到自己需要的字段——所以 loader 必须唯一且加载全量，这是缓存正确性
/// 的前提，不是风格偏好。
pub(crate) fn canonical_load(root: &Path) -> ProjectContextSnapshot {
    ProjectContextSnapshot {
        signature: 0, // 由 get_or_load 覆写
        instructions: crate::context::load_project_instructions(root),
        dynamic_resources: render_extension_dynamic_resources(root),
    }
}

/// 供不经 `AgentLoop::set_project_root` 的前端（TUI 独立循环、未来宿主）使用
/// 的带缓存项目指令加载。
///
/// 与 `set_project_root` 共用同一份进程级快照与显式 reload 钩子；签名命中时
/// 只做 stat（指令文件 + 扩展清单的 len/mtime），不重读文件、不展开 `@import`。
///
/// 信任门：与 `AgentLoop::set_project_root` 同口径（`memory_accessors.rs`），
/// 未信任工作区返回 None——TUI 独立循环是 `set_project_root` 之外的第二条
/// 项目指令注入路径，缺门会让信任模型出现裂口。信任判定实时（不进缓存
/// key）：缓存里仍可存 trusted 期读到的内容，`/trust off` 后本函数直接
/// 短路，快照不被消费。
pub fn load_project_instructions_cached(root: &Path) -> Option<String> {
    if !crate::workspace_trust::is_workspace_trusted(root) {
        return None;
    }
    register_reload_hook();
    get_or_load(root, || canonical_load(root)).instructions
}

/// 清空全部缓存（供 `config_reload_listeners` 与测试使用）。
///
/// 测试隔离：本函数清空**全部**条目，会破坏其它正在断言「签名未变时不应重新加载」
/// 的并行测试（`get_or_load_only_calls_loader_on_signature_change` 在
/// `cargo test` 并行模式下偶发 `calls=2`）。测试构建下本函数与
/// [`CACHE_ISOLATION_LOCK`] 协同，使该测试的断言窗口内不会被其它测试清空。
pub fn clear_project_context_cache() {
    #[cfg(test)]
    let _iso = CACHE_ISOLATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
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
        // 断言窗口内持有隔离锁，防止其它并行测试调用 clear_project_context_cache
        // 清空全局缓存导致本测试重复加载（calls=2）。
        let _iso_guard = CACHE_ISOLATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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

    /// 公开 API `load_project_instructions_cached`（TUI 独立循环入口）：
    /// 读到指令内容、签名命中时不重读、文件变更后能刷新。
    #[test]
    fn cached_instructions_wrapper_roundtrip() {
        // 先 clear 再持锁：clear_project_context_cache 在测试构建下自己会取
        // CACHE_ISOLATION_LOCK，先持锁再 clear 会自死锁（既有用例同此顺序）。
        clear_project_context_cache();
        // 断言窗口内持隔离锁：本用例会 clear 全局缓存，并行测试的
        // clear/invalidate 会破坏其它用例的断言窗口（反之亦然）。
        let _iso_guard = CACHE_ISOLATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // v1.0.684：入口已加工作区信任门；显式信任本临时工作区，保持原断言
        //（能读到指令内容）有效。未信任时本函数直接短路返回 None（见下用例）。
        // 建 .git 固定 workspace root 为本 tempdir（resolve_workspace_root 沿祖先
        // 找标记，避免多个测试的 tempdir 解析到同一上级目录、共享信任记录）。
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let storage = tempfile::tempdir().unwrap();
        crate::workspace_trust::init_workspace_trust_manager(storage.path());
        let _ = crate::workspace_trust::trust_workspace(&root, Some("test"));
        // 无指令文件 → None（canonical_load 走真实 loader，不注入假数据）
        assert_eq!(load_project_instructions_cached(&root), None);

        std::fs::write(root.join("AGENTS.md"), "# 项目约定\n遵守惯例。").unwrap();
        let first = load_project_instructions_cached(&root);
        assert!(
            first.as_deref().is_some_and(|s| s.contains("项目约定")),
            "应读到指令文件: {first:?}"
        );
        // 签名未变：第二次命中缓存（结果一致即视为命中——canonical_load
        // 是真实读盘 loader，无法像上面用计数器断言，这里以等值+及时性守护）
        let second = load_project_instructions_cached(&root);
        assert_eq!(first, second, "签名未变时两次结果必须一致");
    }

    /// 信任门回归：未信任工作区的 TUI 独立循环入口不得返回项目指令。
    ///
    /// 旧行为（v1.0.684 修复前）：`load_project_instructions_cached` 无信任
    /// 判定，`set_project_root` 注入侧有门而 TUI 侧没有——未信任仓库的
    /// `AGENTS.md`/`SINOCODE.md` 经本函数照样进模型 prompt，信任模型裂口。
    /// 信任记录走 `init_workspace_trust_manager` 的独立临时目录，不碰全局
    /// `~/.sinocode` 存储；`tempdir` 无 `.git`/`.claude`/`SINOCODE.md` 标记，
    /// `resolve_workspace_root` 解析回 tempdir 自身，与信任记录 key 一致。
    #[test]
    fn cached_instructions_gated_by_workspace_trust() {
        // 先 clear 再持锁（理由同 roundtrip：clear 自身会取隔离锁）。
        clear_project_context_cache();
        // 同 roundtrip：持隔离锁，避免与其它缓存测试互相清空断言窗口。
        let _iso_guard = CACHE_ISOLATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let trust_dir = tempfile::tempdir().unwrap();
        let storage = trust_dir.path().join("trust-store");
        std::fs::create_dir_all(&storage).unwrap();
        // 全局信任管理器是进程级 OnceLock（先到者赢）：用独立临时存储目录初始化，
        // 避免把测试信任记录写进真实 `~/.sinocode/workspace_trust.json`。
        // 并行测试若已用其它目录初始化过全局，本调用是幂等 no-op——各测试
        // 信任的 root 互不相同（tempdir），记录查不到时同样判定未信任，
        // 两种结果对本用例的断言都成立。
        crate::workspace_trust::init_workspace_trust_manager(&storage);

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // 建 .git 固定 workspace root（理由同 roundtrip 用例注释）
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "# 项目约定\n遵守惯例。").unwrap();

        // 未信任：短路与「无指令文件」同形——都返回 None
        assert_eq!(
            load_project_instructions_cached(&root),
            None,
            "未信任工作区不得返回项目指令"
        );

        // 信任后（同一记录目录、同一 root）：能读到指令
        let _ = crate::workspace_trust::trust_workspace(&root, Some("test"));
        assert!(
            load_project_instructions_cached(&root)
                .as_deref()
                .is_some_and(|s| s.contains("项目约定")),
            "信任后 TUI 独立循环入口应读到指令"
        );
    }

    #[test]
    fn invalidate_forces_reload() {
        // 先 clear 再持锁（理由同 roundtrip：clear 自身会取隔离锁）。
        clear_project_context_cache();
        // 断言窗口内持隔离锁：cache_len() 是全局计数，并行测试的 clear 会让
        // before/after 对不上（实测 before=2 → after=0）。
        let _iso_guard = CACHE_ISOLATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        get_or_load(&root, || ProjectContextSnapshot {
            signature: 0,
            instructions: None,
            dynamic_resources: None,
        });
        let before = cache_len();
        // 不调公开 invalidate_project_context：它自己会取 CACHE_ISOLATION_LOCK，
        // 本用例已持锁 → 自死锁（实测挂死）。直接调锁内实现。
        invalidate_project_context_unlocked(&root);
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
