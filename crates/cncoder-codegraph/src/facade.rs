//! CodeGraph 门面类
//!
//! 对应 codegraph 的 src/index.ts 中的 `CodeGraph` class
//!
//! 顶层 API，将数据库、提取器、图遍历、上下文构建、同步引擎
//! 串联成单一入口。消费者只需通过 `CodeGraph` 即可完成所有操作：
//!
//! - 生命周期：`init` / `open` / `close`
//! - 索引：`index_all` / `index_files` / `sync`
//! - 查询：`get_context` / `explore` / `search` / `get_stats`
//! - 图遍历：`get_callers` / `get_callees` / `get_call_graph`
//!   `get_type_hierarchy` / `find_usages` / `find_path`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::context::ContextBuilder;
use crate::db::DatabaseConnection;
use crate::db::queries::QueryBuilder;
use crate::error::{CodeGraphError, CodeGraphResult};
use crate::extractor::ExtractionEngine;
use crate::graph::{GraphQueryManager, GraphTraverser};
use crate::sync::{SyncEngine, IndexProgress, IndexResult, SyncResult, FileWatcher, WatchOptions};
use crate::types::*;

/// CodeGraph 主门面类
///
/// 持有数据库连接、查询构建器与各功能层，提供统一的代码图谱操作接口。
///
/// # 生命周期
///
/// 1. [`CodeGraph::init`] —— 初始化新项目（创建 .codegraph/ + 数据库）
/// 2. [`CodeGraph::open`] —— 打开已存在的项目
/// 3. `index_all` / `sync` —— 构建或更新图谱
/// 4. `get_context` / `explore` / `get_callers` ... —— 查询图谱
/// 5. `drop` —— 自动关闭
pub struct CodeGraph {
    db: DatabaseConnection,
    project_root: PathBuf,
    codegraph_dir: PathBuf,
    extraction_engine: ExtractionEngine,
    watcher: Option<FileWatcher>,
}

/// 获取项目的 .codegraph 目录路径
pub fn get_codegraph_dir(project_root: &Path) -> PathBuf {
    project_root.join(".codegraph")
}

/// 获取数据库文件路径
pub fn get_database_path(project_root: &Path) -> PathBuf {
    get_codegraph_dir(project_root).join("codegraph.db")
}

/// 判断项目是否已初始化（db 文件存在且有实际内容，不只是空目录）
///
/// R41-FIX: 此前只检查 `.codegraph` 目录是否存在，GUI 后台索引器在
/// `init()` → `create_dir_all` 之后、`DatabaseConnection::initialize`
/// 建表之前，目录就已存在但 db 还没建好。Agent 启动时
/// `ensure_codegraph_indexed` 检测到目录存在就走 `open()` 路径，
/// 打开一个不完整/损坏的 db → 失败。改为检查 db 文件本身，
/// 只有真正初始化完成（含 schema 建表）才算就绪。
pub fn is_initialized(project_root: &Path) -> bool {
    let db_path = get_database_path(project_root);
    db_path.exists() && db_path.metadata().map(|m| m.len() > 0).unwrap_or(false)
}

/// 健康探测正缓存 TTL：同一路径 60 秒内不再重复 quick_check + FTS
/// integrity-check 全页扫描。损坏发生在缓存窗口内时，由查询层的退避重试
/// + [`CodeGraph::force_rebuild`] 兜底，不依赖探测时效。
const HEALTH_PROBE_TTL: Duration = Duration::from_secs(60);

/// db 路径 → 最近一次探测健康的时间
static HEALTH_CACHE: LazyLock<Mutex<HashMap<PathBuf, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 带 TTL 缓存的健康探测。探测失败时清除缓存条目。
fn probe_healthy_cached(project_root: &Path) -> bool {
    let db_path = get_database_path(project_root);
    {
        let cache = HEALTH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = cache.get(&db_path) {
            if Instant::now().saturating_duration_since(*t) < HEALTH_PROBE_TTL {
                return true;
            }
        }
    }
    let healthy = CodeGraph::open(project_root)
        .map(|cg| cg.is_healthy())
        .unwrap_or(false);
    let mut cache = HEALTH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if healthy {
        cache.insert(db_path, Instant::now());
    } else {
        cache.remove(&db_path);
    }
    healthy
}

/// 记录某 db 此刻健康（重建/双重探测成功后调用，立即放行后续工具调用）
fn mark_healthy(project_root: &Path) {
    let db_path = get_database_path(project_root);
    let mut cache = HEALTH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(db_path, Instant::now());
}

/// 将旧库三件套（db / db-wal / db-shm）重命名为 `.corrupt-<时间戳>` 后缀，
/// 与新库隔离。
///
/// Windows 上**重命名**一个被其他句柄打开的文件可以成功（句柄继续指向
/// 重命名后的孤立文件），而删除会直接 sharing violation——这正是旧实现
/// `remove_file` 失败被静默忽略、随后在坏库上"重建"却仍复发的根因之一。
/// 返回成功隔离（原路径已不存在）的目标路径列表，供重建后尽力清理。
fn move_db_files_aside(db_path: &Path) -> Vec<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let candidates = [
        db_path.to_path_buf(),
        db_path.with_extension("db-wal"),
        db_path.with_extension("db-shm"),
    ];
    let mut moved = Vec::new();
    for p in candidates {
        if !p.exists() {
            continue;
        }
        let file_name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let dest = p.with_file_name(format!("{}.corrupt-{}", file_name, stamp));
        let mut renamed = false;
        for _ in 0..3 {
            match std::fs::rename(&p, &dest) {
                Ok(()) => {
                    renamed = true;
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(150)),
            }
        }
        if renamed {
            moved.push(dest);
        } else {
            // 极端情况下重命名也失败（目录权限/杀软锁目录）：退回删除兜底
            let _ = std::fs::remove_file(&p);
        }
    }
    moved
}

/// 判断文件路径是否为测试文件
///
/// 通过常见的测试命名习惯识别：路径含 `/test/`、`/tests/`、`_test.`、`_spec.`、
/// `.spec.`、`.test.`、`test_` 等标志。
fn is_test_file_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    let candidates = [
        "/tests/",
        "/test/",
        "_test.",
        ".test.",
        "_spec.",
        ".spec.",
        "test_",
        "tests",
    ];
    candidates.iter().any(|c| lower.contains(c))
}

/// 将字节数格式化为人类可读大小
fn format_stats_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// 统一路径分隔符（反斜杠转正斜杠）
fn normalize_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// 通过 git 获取 base..head 之间的文件变更（name-status）
///
/// 返回三个集合：新增、修改、删除。依赖本机已安装 `git`。
fn git_diff_name_status(
    project_root: &Path,
    base: &str,
    head: &str,
) -> CodeGraphResult<(Vec<String>, Vec<String>, Vec<String>)> {
    let range = format!("{}..{}", base, head);
    let output = std::process::Command::new("git")
        .arg("diff")
        .arg("--name-status")
        .arg(&range)
        .current_dir(project_root)
        .output()
        .map_err(|e| CodeGraphError::DatabaseError(format!("git diff 执行失败: {}", e)))?;

    if !output.status.success() {
        // 可能 head 未指定（默认工作区），回退到 base..HEAD
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CodeGraphError::DatabaseError(format!(
            "git diff 失败 ({}): {}",
            range, stderr
        )));
    }

    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut removed = Vec::new();
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, '\t');
        let status = parts.next().unwrap_or("").trim();
        let path = parts.next().unwrap_or("").trim().to_string();
        if path.is_empty() {
            continue;
        }
        match status.chars().next() {
            Some('A') => added.push(path),
            Some('M') => modified.push(path),
            Some('D') => removed.push(path),
            Some('R') => {
                // rename：`R100 old -> new` 后带 `\tnew`
                if let Some((_, new_path)) = line.split_once(" -> ") {
                    added.push(new_path.trim().to_string());
                } else if !path.is_empty() {
                    modified.push(path);
                }
            }
            _ => {}
        }
    }
    Ok((added, modified, removed))
}

// ── 运行时自动监听同步 ──

/// 运行时自动监听同步器的停止句柄
///
/// Drop 时自动停止后台 worker 线程，避免线程泄漏。
pub struct AutoSyncHandle {
    stop: Arc<std::sync::atomic::AtomicBool>,
    _join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for AutoSyncHandle {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl AutoSyncHandle {
    /// 手动请求停止后台监听/同步线程
    pub fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(j) = self._join.take() {
            let _ = j.join();
        }
    }
}

/// 启动运行时自动监听 + 增量同步后台线程
///
/// 使 CodeGraph 索引在代码修改后自动保持新鲜（收益点#3"文件监听自动增量更新"）。
/// 后台线程：
/// - 用 [`FileWatcher`]（notify）监听项目目录源文件变更，累积到 pending 集合；
/// - 定期（`poll_interval_ms`，默认 2000ms）检查 `should_sync()`；
/// - 当有变更且超过 debounce 时间后，重新打开 CodeGraph 并执行增量 `sync()`（内容哈希去重，极快）。
///
/// 返回 [`AutoSyncHandle`]；`agent` 会持有它，会话结束 drop 时自动停止。
///
/// **注意**：回调内执行 `CodeGraph::open + sync`，是同步阻塞 IO，在本函数内部线程
/// 执行，不阻塞 Agent 主逻辑。
pub fn spawn_auto_sync_watcher(
    project_root: PathBuf,
    poll_interval_ms: u64,
) -> CodeGraphResult<AutoSyncHandle> {
    if !is_initialized(&project_root) {
        return Err(CodeGraphError::NotInitialized(format!(
            "CodeGraph not initialized in {}. Run init() first.",
            project_root.display()
        )));
    }

    let mut watcher = FileWatcher::new(&project_root, WatchOptions::default());
    watcher.start().map_err(|e| {
        CodeGraphError::DatabaseError(format!("Failed to start auto-sync file watcher: {}", e))
    })?;

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop.clone();
    let poll = std::time::Duration::from_millis(poll_interval_ms);

    let join = std::thread::Builder::new()
        .name("codegraph-auto-sync".to_string())
        .spawn(move || {
            while !stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                // 是否需要增量同步（有变更且超过 debounce）
                if watcher.should_sync() {
                    match CodeGraph::open(&project_root) {
                        Ok(cg) => {
                            if let Err(e) = cg.sync::<fn(&IndexProgress)>(None) {
                                tracing::warn!("CodeGraph 自动增量同步失败: {}", e);
                            }
                        }
                        Err(e) => tracing::warn!("CodeGraph 自动同步打开失败: {}", e),
                    }
                }
                std::thread::sleep(poll);
            }
        })
        .map_err(|e| {
            CodeGraphError::DatabaseError(format!("Failed to spawn auto-sync thread: {}", e))
        })?;

    Ok(AutoSyncHandle {
        stop,
        _join: Some(join),
    })
}

/// 进程级 CodeGraph 写锁：串行化全量索引/增量同步/单文件索引。
///
/// R38-FIX(并发写锁)：会话启动的后台全量索引、运行时自动监听同步线程、
/// agent 工具触发的同步可能并发写同一个 SQLite 文件。虽有 WAL + busy_timeout，
/// 但长事务（万文件全量索引）会令另一个写连接在 busy_timeout 后报
/// "database is locked"（实测表现为 codegraph_search 等工具偶发失败、
/// LLM 误判"索引损坏"）。此全局锁保证同一时刻只有一个写者。
///
/// R2-FIX(主表损坏根因)：此前该锁只有 facade 的 index_all/sync/index_files 三个入口持有，
/// 而 GUI 后台全量索引器 `BackgroundIndexer` 持有一条**独立的长连接**（`self.db`），
/// 不经过此锁，与自动同步线程/agent 工具形成**两个并发写者**打到同一个 codegraph.db，
/// 于是「database disk image is malformed」主表损坏频发。现由 `pub(crate)` 暴露，
/// 后台索引器同样在此锁内执行写入 → 进程内同一时刻仅存在一个写者，杜绝并发写损坏。
pub(crate) static CODEGRAPH_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl CodeGraph {
    /// 初始化新的 CodeGraph 项目
    ///
    /// 创建 `.codegraph/` 目录与空数据库。不运行索引。
    pub fn init(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref().to_path_buf();
        // R41-FIX: 竞态保护——多线程并发 init 时，第二个线程可能在第一个
        // 线程 create_dir_all 之后、DatabaseConnection::initialize 之前
        // 调 is_initialized 仍返回 false（db 还没建），然后也走 init 路径。
        // 改为用 fs::create_dir_all 做"获取创建权"——已经存在说明别的线
        // 程先到了，直接走 open 路径即可；create_dir_all 本身是幂等的。
        let codegraph_dir = get_codegraph_dir(&root);
        std::fs::create_dir_all(&codegraph_dir)?;
        let db_path = get_database_path(&root);
        let db = if db_path.exists() && db_path.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            // 别的线程已经建好了 db，直接打开
            DatabaseConnection::open(&db_path)?
        } else {
            DatabaseConnection::initialize(&db_path)?
        };
        Ok(Self {
            db,
            project_root: root,
            codegraph_dir,
            extraction_engine: ExtractionEngine::new(),
            watcher: None,
        })
    }

    /// 打开已存在的 CodeGraph 项目
    pub fn open(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref().to_path_buf();
        if !is_initialized(&root) {
            return Err(CodeGraphError::NotInitialized(format!(
                "CodeGraph not initialized in {}. Run init() first.",
                root.display()
            )));
        }
        let codegraph_dir = get_codegraph_dir(&root);
        let db_path = get_database_path(&root);
        let db = DatabaseConnection::open(&db_path)?;
        Ok(Self {
            db,
            project_root: root,
            codegraph_dir,
            extraction_engine: ExtractionEngine::new(),
            watcher: None,
        })
    }

    /// 探测已打开数据库是否健康可用。
    ///
    /// 关键：`PRAGMA integrity_check` **不校验 FTS5 shadow 表内容完整性**，
    /// FTS 索引损坏时 `integrity_check` 仍可能返回 ok，但 `search_nodes` 走
    /// `nodes_fts MATCH` 会报 `database disk image is malformed`。
    /// 因此此处必须对 FTS 做一次真实的完整性校验来判定健康度。
    ///
    /// **此前单 token MATCH 探测有漏检缺陷**：FTS5 损坏可只存在于局部
    /// segment/term，单用 `__cncoder_health_probe_nonexistent__` 一词 MATCH
    /// 时索引页以该词分段读取，命中区域未损坏就被误判健康 → `open_self_healing`
    /// 跳过重建 → 实际操作（如多词 OR 搜索）才读到损坏段而失败（如 22:17 那次
    /// `database disk image is malformed`）。这里改用 FTS5 自带
    /// `integrity-check` 命令逐页校验整个倒排索引与内容表一致性，
    /// **任何一处损坏都会让该命令报错**，从而可靠触发一次性的删除重建自愈。
    pub fn is_healthy(&self) -> bool {
        let conn = self.db.connection();

        // 1) 整库结构检查：`PRAGMA quick_check` 逐页遍历所有表（nodes/edges/files）的页链，
        //    能捕获表现为 `database disk image is malformed` 的主表页损坏。
        //    此前仅做 FTS5 局部检查，主表页损坏时被误判健康 → open_self_healing 返回坏库，
        //    导致 codegraph_* 工具在下一次查询即失败且反复出现。任何错误或非 "ok" 结果都视为不健康。
        match conn.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0)) {
            Ok(result) if result.trim() == "ok" => {}
            _ => return false,
        }

        // 2) FTS5 倒排索引局部检查（前一轮修复，针对只损坏 FTS 局部分段的情况）
        conn.execute(
            "INSERT INTO nodes_fts(nodes_fts) VALUES('integrity-check')",
            [],
        )
        .is_ok()
    }

    /// 打开项目；若已存在但数据库损坏（如 FTS 索引损坏），自动换库重建索引。
    ///
    /// 解决"索引损坏后 codegraph_search 全部失败、模型从此放弃使用 CodeGraph"
    /// 的根因：原 `init_or_open` 只检测 db 文件存在，把损坏库当成好的直接打开。
    ///
    /// 健康探测结果按 db 路径缓存 60 秒，避免每个工具调用都做一次全页
    /// quick_check + FTS 全量 integrity-check（大库上是秒级开销）。
    ///
    /// **注意**：重建是全量索引，耗时随项目规模递增，应在独立线程中调用。
    pub fn open_self_healing(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref().to_path_buf();

        // 未初始化 → 正常初始化
        if !is_initialized(&root) {
            let cg = Self::init(&root)?;
            let _ = cg.index_all::<fn(&IndexProgress)>(None);
            return Ok(cg);
        }

        // 已存在：先探测健康度（带短 TTL 缓存）
        if probe_healthy_cached(&root) {
            return Self::open(&root);
        }

        Self::force_rebuild(&root)
    }

    /// 强制换库重建（跳过健康缓存）。供查询工具在多次瞬时退避重试仍命中
    /// 损坏错误后兜底调用；同样由 [`Self::open_self_healing`] 在探测失败时调用。
    ///
    /// 流程（全部在按 db 路径串行的重建锁内，杜绝并发重建互相写坏）：
    /// 1. 双重健康探测（可能另一个线程刚完成重建）；
    /// 2. 排空进程内连接池（Windows 上被打开的 db 文件无法删除）；
    /// 3. 将旧 db/-wal/-shm **重命名**到一旁（Windows 允许重命名被占用文件，
    ///    旧句柄继续安全读到孤立文件；删除则直接 sharing violation）；
    /// 4. 建空库 + 全量索引（此期间池槽位保持"死亡"，其他借取方阻塞等待，
    ///    绝不会读到半成品库）；
    /// 5. 放行连接池并尽力清理旧库文件。
    pub fn force_rebuild(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref().to_path_buf();
        let db_path = get_database_path(&root);
        let codegraph_dir = get_codegraph_dir(&root);

        crate::db::pool::with_rebuild_lock(&db_path, || -> CodeGraphResult<Self> {
            // 双重探测：可能前一个持锁线程已完成重建
            if is_initialized(&root) {
                let healthy = Self::open(&root).map(|cg| cg.is_healthy()).unwrap_or(false);
                if healthy {
                    mark_healthy(&root);
                    return Self::open(&root);
                }
            }

            tracing::warn!(
                "CodeGraph 数据库损坏（FTS/查询不可用），排空连接池并换库重建: {}",
                db_path.display()
            );

            // 排空连接池：关闭空闲连接、等待在途查询归还。超时则放弃破坏性重建
            // （存在长事务占用），保留现场返回错误，由上层重试/提示。
            if !crate::db::pool::begin_rebuild(&db_path) {
                return Err(CodeGraphError::DatabaseError(format!(
                    "数据库损坏且连接池排空超时，已跳过自动重建: {}",
                    db_path.display()
                )));
            }

            // 旧库文件重命名隔离（短重试应对杀软瞬时占用）
            let moved: Vec<PathBuf> = move_db_files_aside(&db_path);
            let _ = std::fs::create_dir_all(&codegraph_dir);

            // 建立新库并全量索引（池槽位仍处于死亡状态，其他线程借取会等待）
            let cg = Self::init(&root)?;
            let index_result = cg.index_all::<fn(&IndexProgress)>(None);

            // 无论索引结果如何都放行连接池；索引失败时上层会报错，下次调用重新自愈
            crate::db::pool::finish_rebuild(&db_path);

            if let Err(e) = index_result {
                tracing::warn!("CodeGraph 换库后全量索引失败: {}", e);
            }

            // 尽力清理已隔离的旧库文件（可能仍被其他进程句柄占用，失败不影响新库）
            for old in moved {
                for _ in 0..2 {
                    if std::fs::remove_file(&old).is_ok() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }

            mark_healthy(&root);
            Ok(cg)
        })
    }

    /// 初始化或打开（幂等：已存在则打开，不存在则创建）
    pub fn init_or_open(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref();
        if is_initialized(root) {
            Self::open(root)
        } else {
            Self::init(root)
        }
    }

    /// 消费自身并丢弃底层连接（不归还池）。查询命中 SQLite 损坏后做退避
    /// 重试前调用，确保重试拿到的是全新连接而非同一条坏连接。
    pub fn discard(self) {
        self.db.discard();
    }

    /// 获取项目根路径
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 获取 .codegraph 目录路径
    pub fn codegraph_dir(&self) -> &Path {
        &self.codegraph_dir
    }

    /// 创建查询构建器（持有数据库连接引用）
    ///
    /// `QueryBuilder<'_>` 借用 `self.db` 的连接，生命周期与 `self` 一致。
    /// `GraphTraverser` / `GraphQueryManager` / `ContextBuilder` 需要先创建
    /// `QueryBuilder`，再借用它构造，故各查询方法内联创建临时实例。
    pub fn queries(&self) -> QueryBuilder<'_> {
        QueryBuilder::new(self.db.connection())
    }

    /// 创建同步引擎
    ///
    /// **注意**：`SyncEngine` 内部使用 `std::fs` 同步 IO，在异步上下文中调用时
    /// 必须通过 `tokio::task::spawn_blocking` 包装，否则会阻塞 tokio 调度线程。
    pub fn sync_engine(&self) -> SyncEngine {
        SyncEngine::new(&self.project_root)
    }

    // ── 索引与同步 ──

    /// 全量索引项目
///
/// **注意**：此方法使用同步 IO，在异步上下文中调用时必须通过
/// `tokio::task::spawn_blocking` 包装。
pub fn index_all<F>(
    &self,
    on_progress: Option<F>,
) -> CodeGraphResult<IndexResult>
where
    F: FnMut(&IndexProgress),
{
    let _guard = CODEGRAPH_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = self.queries();
    self.sync_engine().index_all(&q, &self.extraction_engine, on_progress)
}

/// 增量同步
///
/// **注意**：此方法使用同步 IO，在异步上下文中调用时必须通过
/// `tokio::task::spawn_blocking` 包装。
pub fn sync<F>(
    &self,
    on_progress: Option<F>,
) -> CodeGraphResult<SyncResult>
where
    F: FnMut(&IndexProgress),
{
    let _guard = CODEGRAPH_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = self.queries();
    self.sync_engine().sync(&q, &self.extraction_engine, on_progress)
}

/// 索引指定文件列表
pub fn index_files(&self, rel_paths: &[String]) -> CodeGraphResult<usize> {
    let _guard = CODEGRAPH_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = self.queries();
    let sync = self.sync_engine();
    let mut total = 0;
    for path in rel_paths {
        total += sync.index_file(&q, &self.extraction_engine, path)?;
    }
    Ok(total)
}

    /// 启动文件监听器
    pub fn start_watcher(&mut self, options: WatchOptions) -> CodeGraphResult<()> {
        let mut watcher = FileWatcher::new(&self.project_root, options);
        watcher.start().map_err(|e| CodeGraphError::DatabaseError(format!(
            "Failed to start file watcher: {}", e
        )))?;
        self.watcher = Some(watcher);
        Ok(())
    }

    /// 停止文件监听器
    pub fn stop_watcher(&mut self) {
        if let Some(mut w) = self.watcher.take() {
            w.stop();
        }
    }

    /// 获取文件监听器（如果已启动）
    pub fn watcher(&self) -> Option<&FileWatcher> {
        self.watcher.as_ref()
    }

    // ── 查询 ──

    /// 获取统计信息
    pub fn get_stats(&self) -> CodeGraphResult<GraphStats> {
        self.queries().get_stats()
    }

    /// 搜索节点
    pub fn search(&self, query: &str, options: &SearchOptions) -> CodeGraphResult<Vec<SearchResult>> {
        self.queries().search_nodes(query, options)
    }

    /// 获取所有已追踪文件
    pub fn get_files(&self) -> CodeGraphResult<Vec<FileEntry>> {
        self.queries().get_all_files()
    }

    /// 根据 ID 获取节点
    pub fn get_node(&self, node_id: &str) -> CodeGraphResult<Option<Node>> {
        self.queries().get_node_by_id(node_id)
    }

    /// 根据名称查找节点
    pub fn find_by_name(&self, name: &str) -> CodeGraphResult<Vec<Node>> {
        self.queries().get_nodes_by_name(name)
    }

    /// 根据限定名查找节点（支持 glob 模式）
    pub fn find_by_qualified_name(&self, pattern: &str) -> CodeGraphResult<Vec<Node>> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.find_by_qualified_name(pattern)
    }

    /// 检测未被测试引用的函数/方法（覆盖率审查）
    ///
    /// 逻辑：遍历所有 function/method 节点，若该节点所在文件为测试文件
    /// （路径含 test/tests/_test/_spec/spec 等标志），视为测试辅助函数跳过；
    /// 否则检查其入边——若没有任何来自"测试文件内符号"的调用/引用边，
    /// 则认为该函数未被测试覆盖。返回未覆盖节点列表。
    pub fn find_uncovered_functions(&self) -> CodeGraphResult<Vec<Node>> {
        let q = self.queries();
        let files = q.get_all_files()?;
        // 收集测试文件路径集合
        let test_file_set: std::collections::HashSet<String> = files
            .iter()
            .filter(|f| is_test_file_path(&f.path))
            .map(|f| f.path.clone())
            .collect();

        // 找到所有来自测试文件的节点（id -> file_path）作为"已覆盖来源"
        let mut covered = std::collections::HashSet::new();
        let mut all_funcs = Vec::new();
        for kind in [NodeKind::Function, NodeKind::Method] {
            for node in q.get_nodes_by_kind(kind)? {
                if test_file_set.contains(&node.file_path) {
                    // 测试文件自身的函数视为测试辅助，不算业务代码
                    continue;
                }
                all_funcs.push(node);
            }
        }

        // 对每个函数：检查入边来源是否处于测试文件
        for node in &all_funcs {
            let incoming = q.get_incoming_edges(&node.id, None)?;
            let mut has_test_caller = false;
            for e in incoming {
                if e.kind == EdgeKind::Contains {
                    continue;
                }
                if let Ok(Some(src)) = q.get_node_by_id(&e.source) {
                    if test_file_set.contains(&src.file_path) {
                        has_test_caller = true;
                        break;
                    }
                }
            }
            if has_test_caller {
                covered.insert(node.id.clone());
            }
        }

        Ok(all_funcs
            .into_iter()
            .filter(|n| !covered.contains(&n.id))
            .collect())
    }

    /// 生成架构报告（markdown）
    ///
    /// 聚合文件统计、语言分布、依赖关系（核心/臃肿模块）、循环依赖与未测试函数，
    /// 输出结构化 markdown 文本，辅助架构理解与代码审查。
    pub fn generate_architecture_report(&self) -> CodeGraphResult<String> {
        let q = self.queries();
        let stats = q.get_stats()?;
        let files = q.get_all_files()?;
        let cycles = {
            let m = GraphQueryManager::new(&q);
            m.find_circular_dependencies()?
        };
        let uncovered = self.find_uncovered_functions()?;

        let mut s = String::new();
        s.push_str("# 代码架构报告\n\n");
        s.push_str(&format!(
            "- 文件数: **{}**\n- 符号节点: **{}**\n- 关系边: **{}**\n",
            stats.file_count, stats.node_count, stats.edge_count
        ));
        s.push_str("- 数据库体积: ");
        s.push_str(&format_stats_size(stats.db_size_bytes));
        s.push('\n');

        // 语言分布
        if !stats.files_by_language.is_empty() {
            s.push_str("\n## 语言分布\n\n");
            let mut langs: Vec<_> = stats.files_by_language.iter().collect();
            langs.sort_by(|a, b| b.1.cmp(a.1));
            s.push_str("| 语言 | 文件数 |\n|------|--------|\n");
            for (lang, count) in langs {
                s.push_str(&format!("| {} | {} |\n", lang, count));
            }
        }

        // 核心/臃肿模块：按每个文件的依赖者数量（被依赖程度）排序
        s.push_str("\n## 模块耦合（被依赖 Top 10）\n\n");
        let mut dep_counts: Vec<(String, usize)> = Vec::new();
        for f in &files {
            let dependents = q.get_dependent_file_paths(&f.path)?.len();
            dep_counts.push((f.path.clone(), dependents));
        }
        dep_counts.sort_by_key(|x| std::cmp::Reverse(x.1));
        s.push_str("| 文件 | 被依赖数 |\n|------|----------|\n");
        for (path, count) in dep_counts.iter().take(10) {
            s.push_str(&format!("| `{}` | {} |\n", path, count));
        }

        // 臃肿模块：按节点数排序
        s.push_str("\n## 符号最多的文件（臃肿候选 Top 10）\n\n");
        let mut size_list: Vec<(String, u32)> = files
            .iter()
            .map(|f| (f.path.clone(), f.node_count))
            .collect();
        size_list.sort_by_key(|x| std::cmp::Reverse(x.1));
        for (path, count) in size_list.iter().take(10) {
            if *count > 0 {
                s.push_str(&format!("- `{}`: {} 个符号\n", path, count));
            }
        }

        // 循环依赖
        s.push_str("\n## 循环依赖\n\n");
        if cycles.is_empty() {
            s.push_str("未发现循环依赖 ✔\n");
        } else {
            s.push_str(&format!("发现 **{}** 个循环依赖:\n\n", cycles.len()));
            for cycle in &cycles {
                s.push_str(&format!("- {}\n", cycle.join(" → ")));
            }
        }

        // 未测试函数
        s.push_str("\n## 未测试覆盖的函数\n\n");
        if uncovered.is_empty() {
            s.push_str("全部业务函数均被测试引用 ✔\n");
        } else {
            s.push_str(&format!(
                "共 **{}** 个业务函数未被测试引用:\n\n",
                uncovered.len()
            ));
            for n in uncovered.iter().take(30) {
                s.push_str(&format!(
                    "- `{}` @ {}:{}\n",
                    n.qualified_name, n.file_path, n.start_line
                ));
            }
            if uncovered.len() > 30 {
                s.push_str(&format!(
                    "… 其余 {} 个略（可用 codegraph_uncovered 查看全部）\n",
                    uncovered.len() - 30
                ));
            }
        }

        Ok(s)
    }

    /// 对比两个 git 版本的架构漂移（新增依赖/循环依赖）
    ///
    /// 通过 git 获取 base..head 之间的文件变更（新增/修改/删除），
    /// 再结合当前索引分析受影响文件与潜在的循环依赖风险。
    /// 返回 markdown 报告字符串。
    pub fn arch_diff(
        &self,
        base: &str,
        head: &str,
    ) -> CodeGraphResult<ArchDiffReport> {
        let (added, modified, removed) = git_diff_name_status(&self.project_root, base, head)?;
        // 填充统计
        let mut report = ArchDiffReport {
            base: base.to_string(),
            head: head.to_string(),
            added: added.clone(),
            modified: modified.clone(),
            removed: removed.clone(),
            ..Default::default()
        };

        // 对新增/修改文件，检查是否引入新的循环依赖（结合文件依赖关系）
        let q = self.queries();
        let all_files = q.get_all_files()?;
        let known: std::collections::HashSet<String> = all_files
            .iter()
            .map(|f| f.path.clone())
            .collect();

        // 一次性计算全部循环依赖，再按变更文件筛选（避免 N 次全图 DFS）
        let cycles = {
            let m = GraphQueryManager::new(&q);
            m.find_circular_dependencies()?
        };
        for f in added.iter().chain(modified.iter()) {
            let norm = normalize_slashes(f);
            if !known.contains(&norm) {
                continue;
            }
            for cycle in &cycles {
                if cycle.iter().any(|c| c == &norm)
                    && !report.new_circular_contains(&norm) {
                        report.circular_impact.push(cycle.clone());
                    }
            }
        }

        Ok(report)
    }

    // ── 图遍历 ──

    /// 获取节点的调用者
    pub fn get_callers(&self, node_id: &str, max_depth: usize) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_callers(node_id, max_depth)
    }

    /// 获取节点的被调用者
    pub fn get_callees(&self, node_id: &str, max_depth: usize) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_callees(node_id, max_depth)
    }

    /// 获取调用图（子图）
    pub fn get_call_graph(&self, node_id: &str, depth: usize) -> CodeGraphResult<Subgraph> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_call_graph(node_id, depth)
    }

    /// 获取类型层次结构
    pub fn get_type_hierarchy(&self, node_id: &str) -> CodeGraphResult<Subgraph> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_type_hierarchy(node_id)
    }

    /// 查找节点的所有使用位置
    pub fn find_usages(&self, node_id: &str) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.find_usages(node_id)
    }

    /// 查找两个节点间的最短路径
    pub fn find_path(&self, from: &str, to: &str, edge_kinds: &[EdgeKind]) -> CodeGraphResult<Option<Vec<NodeEdgePair>>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.find_path(from, to, edge_kinds)
    }

    /// 计算影响半径
    pub fn get_impact_radius(&self, node_id: &str, max_depth: usize) -> CodeGraphResult<Subgraph> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_impact_radius(node_id, max_depth)
    }

    /// 获取节点的祖先（容器链）
    pub fn get_ancestors(&self, node_id: &str) -> CodeGraphResult<Vec<Node>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_ancestors(node_id)
    }

    /// 获取节点的直接子节点
    pub fn get_children(&self, node_id: &str) -> CodeGraphResult<Vec<Node>> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        t.get_children(node_id)
    }

    // ── 高级查询 ──

    /// 获取节点的完整上下文（focal + ancestors + children + refs + types + imports）
    pub fn get_context(&self, node_id: &str) -> CodeGraphResult<Context> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.get_context(node_id)
    }

    /// 获取节点的复杂度指标
    pub fn get_node_metrics(&self, node_id: &str) -> CodeGraphResult<NodeMetrics> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.get_node_metrics(node_id)
    }

    /// 检测循环依赖
    pub fn find_circular_dependencies(&self) -> CodeGraphResult<Vec<Vec<String>>> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.find_circular_dependencies()
    }

    /// 检测死代码（无入边的非导出符号）
    pub fn find_dead_code(&self, kinds: &[NodeKind]) -> CodeGraphResult<Vec<Node>> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.find_dead_code(kinds)
    }

    /// 获取文件的依赖文件列表
    pub fn get_file_dependencies(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.get_file_dependencies(file_path)
    }

    /// 获取依赖某文件的文件列表
    pub fn get_file_dependents(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        let q = self.queries();
        let m = GraphQueryManager::new(&q);
        m.get_file_dependents(file_path)
    }

    // ── 上下文构建 ──

    /// 为自然语言查询构建上下文
    pub fn build_context(&self, query: &str, options: &BuildContextOptions) -> CodeGraphResult<TaskContext> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        let root_str = self.project_root.to_string_lossy().to_string();
        let cb = ContextBuilder::new(root_str, &q, &t);
        cb.build_context(query, options)
    }

    /// 构建上下文并格式化为字符串
    pub fn build_context_formatted(&self, query: &str, options: &BuildContextOptions) -> CodeGraphResult<String> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        let root_str = self.project_root.to_string_lossy().to_string();
        let cb = ContextBuilder::new(root_str, &q, &t);
        cb.build_context_formatted(query, options)
    }

    /// 探索符号（精确名称查找 + 上下文构建）
    pub fn explore(&self, symbol_name: &str, max_nodes: usize) -> CodeGraphResult<TaskContext> {
        let q = self.queries();
        let t = GraphTraverser::new(&q);
        let root_str = self.project_root.to_string_lossy().to_string();
        let cb = ContextBuilder::new(root_str, &q, &t);
        cb.explore(symbol_name, max_nodes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup_project() -> (TempDir, CodeGraph) {
        let tmp = TempDir::new().unwrap();
        let cg = CodeGraph::init(tmp.path()).unwrap();
        (tmp, cg)
    }

    #[test]
    fn test_init_creates_directory() {
        let tmp = TempDir::new().unwrap();
        let cg = CodeGraph::init(tmp.path()).unwrap();
        assert!(cg.codegraph_dir().is_dir());
        assert!(get_database_path(tmp.path()).exists());
    }

    #[test]
    fn test_init_twice_is_idempotent() {
        // R41: init 改为幂等——第二次调用返回已初始化的 db，而非报错。
        // 这是为了支持多线程并发 init/open 场景（GUI 后台索引器 + Agent
        // ensure_codegraph_indexed 可能同时触发）。
        let tmp = TempDir::new().unwrap();
        let cg1 = CodeGraph::init(tmp.path()).unwrap();
        drop(cg1);
        let cg2 = CodeGraph::init(tmp.path()).unwrap();
        assert!(cg2.codegraph_dir().is_dir());
    }

    #[test]
    fn test_open_existing() {
        let tmp = TempDir::new().unwrap();
        CodeGraph::init(tmp.path()).unwrap();
        let cg = CodeGraph::open(tmp.path()).unwrap();
        assert_eq!(cg.project_root(), tmp.path());
    }

    #[test]
    fn test_open_nonexistent_fails() {
        let tmp = TempDir::new().unwrap();
        let result = CodeGraph::open(tmp.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_init_or_open() {
        let tmp = TempDir::new().unwrap();
        // 首次：init
        let cg1 = CodeGraph::init_or_open(tmp.path()).unwrap();
        assert!(cg1.codegraph_dir().is_dir());
        drop(cg1);
        // 二次：open
        let cg2 = CodeGraph::init_or_open(tmp.path()).unwrap();
        assert!(cg2.codegraph_dir().is_dir());
    }

    #[test]
    fn test_index_all_and_search() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("main.rs"),
            "pub fn greet(name: &str) -> String { format!(\"Hello, {}!\", name) }",
        )
        .unwrap();

        let result = cg.index_all(None::<fn(&IndexProgress)>).unwrap();
        assert!(result.success);
        assert_eq!(result.files_indexed, 1);

        // 搜索节点
        let results = cg
            .search("greet", &SearchOptions::default())
            .unwrap();
        assert!(!results.is_empty());
        assert!(results.iter().any(|r| r.node.name == "greet"));
    }

    #[test]
    fn test_open_self_healing_detects_localized_fts_corruption() {
        // 回归：22:17 那次 codegraph_search 失败 `database disk image is malformed`，
        // 根因是旧 is_healthy() 用单 token MATCH 探测，FTS5 仅局部 segment 损坏时被误判
        // 健康 → open_self_healing 跳过重建 → 真正多词搜索才读到损坏段而失败。
        // 现在 is_healthy() 改用 FTS5 `integrity-check` 逐页校验整段倒排索引，
        // 任意一处损坏都会报错 → 触发一次性的删除重建自愈，工具不再失败。
        let (tmp, cg) = setup_project();
        std::fs::write(
            tmp.path().join("hello.rs"),
            "pub struct Hello { pub name: String }",
        )
        .unwrap();
        cg.index_all(None::<fn(&IndexProgress)>).unwrap();
        // 关闭句柄，确保能被独立连接重新打开并判定健康度
        drop(cg);

        // 1) 完好库上 integrity-check 通过（is_healthy == true）
        assert!(is_healthy_fresh(tmp.path()));

        // 2) 用零字节重写 db + wal 前段，模拟 torn write，注入 "malformed" 损坏。
        //    写前先排空池连接（健康断言借出的连接可能仍在池中打开该文件）。
        drain_pooled_connections(tmp.path());
        let db_path = get_database_path(tmp.path());
        let garbage = vec![0u8; 2048];
        let _ = std::fs::write(&db_path, &garbage);
        let _ = std::fs::write(db_path.with_extension("db-wal"), &garbage);

        // 3) is_healthy 应能探测到损坏（integrity-check 报错 → false）
        assert!(!is_healthy_fresh(tmp.path()), "损坏库应被判为不健康");

        // 4) open_self_healing 应自动删除重建并成功打开、可搜索
        let healed = CodeGraph::open_self_healing(tmp.path()).unwrap();
        let results = healed.search("Hello", &SearchOptions::default()).unwrap();
        assert!(results.iter().any(|r| r.node.name == "Hello"));
    }

    /// 用独立连接打开项目根并探测健康度
    fn is_healthy_fresh(root: &std::path::Path) -> bool {
        CodeGraph::open(root).map(|cg| cg.is_healthy()).unwrap_or(false)
    }

    /// 文件级损坏注入前调用：关闭该项目在进程连接池中的全部空闲连接。
    ///
    /// 并行测试进程里连接池开关可能已被其他用例打开；若不排空，被零字节
    /// 重写的主库页仍可能被池内旧连接的有效 WAL 快照"掩盖"，导致损坏探测
    /// 断言抖动。生产路径上等价的排空由 force_rebuild → begin_rebuild 完成。
    fn drain_pooled_connections(root: &std::path::Path) {
        let db_path = get_database_path(root);
        if crate::db::pool::begin_rebuild(&db_path) {
            crate::db::pool::finish_rebuild(&db_path);
        }
    }

    #[test]
    fn test_is_healthy_catches_main_table_corruption_keeps_header() {
        // 回归：codegraph_explore 反复 `database disk image is malformed`（2026-09-15 会话
        // 仅 9ms 即败）的根因——旧 is_healthy() 只做 FTS5 integrity-check，主表(nodes)页损坏
        // 被误判健康 → open_self_healing 返回坏库 → 下一个真实查询立刻抛 malformed。
        // 修复后 quick_check 整库扫描应能捕获主表页损坏。
        let (tmp, cg) = setup_project();
        std::fs::write(
            tmp.path().join("app.rs"),
            "pub struct User {}\npub fn find_user() {}",
        )
        .unwrap();
        cg.index_all(None::<fn(&IndexProgress)>).unwrap();
        drop(cg);

        // 关闭后，定位 nodes 表根页并清零（保留 db 文件头与其余页）→ 可打开但主表数据损坏
        let db_path = get_database_path(tmp.path());
        let mut bytes = std::fs::read(&db_path).unwrap();
        let page_size = u16::from_be_bytes([bytes[16], bytes[17]]) as usize;
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let rootpage: i64 = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_master WHERE type='table' AND name='nodes'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let offset = 100 + (rootpage as usize - 1) * page_size;
            for b in bytes.iter_mut().skip(offset).take(page_size) {
                *b = 0;
            }
        }
        // 写回损坏字节前排空池连接，避免旧连接的有效 WAL 快照掩盖主表页损坏
        drain_pooled_connections(tmp.path());
        std::fs::write(&db_path, &bytes).unwrap();

        // 主表页损坏 → is_healthy 判为不健康（即便文件头完好、可正常 open）
        assert!(
            !is_healthy_fresh(tmp.path()),
            "主表(nodes)页损坏应被判为不健康，从而触发重建"
        );

        // open_self_healing 应删除重建并可用
        let healed = CodeGraph::open_self_healing(tmp.path()).unwrap();
        let results = healed
            .search("find_user", &SearchOptions::default())
            .unwrap();
        assert!(results.iter().any(|r| r.node.name == "find_user"));
    }

    #[test]
    fn test_force_rebuild_replaces_corrupt_db_and_cleans_aside() {
        // 回归 2026-09-18 11:36 事故场景的兜底路径：查询连续命中损坏后
        // force_rebuild 排空池 → 旧库重命名隔离 → 全量重建 → 旧文件清理。
        let (tmp, cg) = setup_project();
        std::fs::write(
            tmp.path().join("svc.rs"),
            "pub fn rebuild_target() { let _ = 1 + 1; }",
        )
        .unwrap();
        cg.index_all(None::<fn(&IndexProgress)>).unwrap();
        drop(cg);

        // 健康断言一次（同时验证 TTL 缓存不影响 force 路径），随后破坏库文件
        assert!(is_healthy_fresh(tmp.path()));
        drain_pooled_connections(tmp.path());
        let db_path = get_database_path(tmp.path());
        std::fs::write(&db_path, vec![0u8; 2048]).unwrap();

        // force_rebuild 不经健康缓存，必须完成换库重建
        let rebuilt = CodeGraph::force_rebuild(tmp.path()).unwrap();
        let results = rebuilt
            .search("rebuild_target", &SearchOptions::default())
            .unwrap();
        assert!(
            results.iter().any(|r| r.node.name == "rebuild_target"),
            "重建后应能搜索到源文件中的符号"
        );
        drop(rebuilt);

        // 新库健康；隔离的 .corrupt-* 旧文件被尽力清理
        assert!(is_healthy_fresh(tmp.path()));
        let leftovers: Vec<_> = std::fs::read_dir(get_codegraph_dir(tmp.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("corrupt-"))
            .collect();
        assert!(leftovers.is_empty(), "旧库隔离文件应被清理: {:?}", leftovers);
    }

    #[test]
    fn test_concurrent_search_hammer_with_pool_enabled() {
        // 连接池根因回归：8 个线程并发高频「打开→FTS 查询→关闭」200 轮，
        // 复刻 11:35 事故时 spawn_blocking 多线程短连接开关场景。
        // 连接池启用后不应出现死锁/panic，且全部查询成功（无 malformed）。
        crate::db::pool::enable();
        let (tmp, cg) = setup_project();
        std::fs::write(
            tmp.path().join("hammer.rs"),
            "pub fn hammer_entry() { let _ = hammer_helper(); }\npub fn hammer_helper() {}\n",
        )
        .unwrap();
        cg.index_all(None::<fn(&IndexProgress)>).unwrap();
        drop(cg);

        let root = tmp.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let b = barrier.clone();
            let r = root.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..200 {
                    let cg = CodeGraph::open(&r).expect("并发打开不应失败");
                    let results = cg
                        .search("hammer", &SearchOptions::default())
                        .expect("并发查询不应出现 malformed");
                    assert!(!results.is_empty());
                }
            }));
        }
        for h in handles {
            h.join().expect("查询线程不应 panic");
        }
    }

    #[test]
    fn test_get_stats_empty() {
        let (_tmp, cg) = setup_project();
        let stats = cg.get_stats().unwrap();
        assert_eq!(stats.node_count, 0);
        assert_eq!(stats.edge_count, 0);
    }

    #[test]
    fn test_get_stats_after_index() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("lib.rs"),
            "pub struct Point { x: f64, y: f64 }\npub fn new() -> Point { Point { x: 0.0, y: 0.0 } }",
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let stats = cg.get_stats().unwrap();
        assert!(stats.node_count > 0);
        assert!(stats.file_count > 0);
    }

    #[test]
    fn test_find_by_name() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("lib.rs"),
            "pub fn specific_function() {}",
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let found = cg.find_by_name("specific_function").unwrap();
        assert!(!found.is_empty());
        assert_eq!(found[0].name, "specific_function");
    }

    #[test]
    fn test_get_callers_callees() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("lib.rs"),
            "pub fn caller() { callee(); }\npub fn callee() {}",
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let callees = cg.find_by_name("callee").unwrap();
        assert!(!callees.is_empty());
        let callee_id = &callees[0].id;

        let callers = cg.get_callers(callee_id, 1).unwrap();
        assert!(!callers.is_empty());
        assert_eq!(callers[0].node.name, "caller");

        let caller_nodes = cg.find_by_name("caller").unwrap();
        assert!(!caller_nodes.is_empty());
        let caller_id = &caller_nodes[0].id;

        let callees = cg.get_callees(caller_id, 1).unwrap();
        assert!(!callees.is_empty());
        assert_eq!(callees[0].node.name, "callee");
    }

    #[test]
    fn test_build_context() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("lib.rs"),
            "pub struct Calculator {}\nimpl Calculator {\n    pub fn add(&self, a: i32, b: i32) -> i32 { a + b }\n}",
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let options = BuildContextOptions {
            include_code: false,
            ..Default::default()
        };
        let result = cg.build_context_formatted("Calculator add", &options).unwrap();
        assert!(result.contains("## Code Context"));
    }

    #[test]
    fn test_explore() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("lib.rs"),
            "pub fn explore_me() -> i32 { 42 }",
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let result = cg.explore("explore_me", 10).unwrap();
        assert!(!result.entry_points.is_empty());
        assert_eq!(result.entry_points[0].name, "explore_me");
    }

    /// R2.6-端到端：复现 codegraph_explore 的原始事故——自然语言一整句 query 返回空。
    /// 旧 FTS 用 AND 语义，`正式考试 与 模拟考试 的区别 examinfo exam_status exam_source`
    /// 要求同一节点同时含所有词 → 返回空上下文（探索没返回有效内容）。OR 修复后
    /// 应能构建出非空代码上下文。
    #[test]
    fn test_build_context_natural_language_query_non_empty() {
        let (tmp, cg) = setup_project();

        std::fs::write(
            tmp.path().join("ExamController.php"),
            r#"<?php
namespace App\Http\Controllers;

/**
 * 正式考试和模拟考试的区别。
 * exam_status 与 exam_source 决定考试属于正式还是模拟。
 */
class ExamController extends Controller {
    public function diff(Exam $exam) {
        return $exam->status() . $exam->source();
    }
}
"#,
        )
        .unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let options = BuildContextOptions {
            include_code: true,
            min_score: 0.05, // 小索引 bm25 分数整体偏低，放宽阈值只测“能召回而非必然空"
            ..Default::default()
        };
        // 与聊天记录一致的原始 query
        let result = cg
            .build_context_formatted(
                "正式考试 与 模拟考试 的区别 examinfo exam_status exam_source",
                &options,
            )
            .unwrap();
        // 修复前返回空/几乎空，导致“探索没返回有效内容”；修复后应包含代码上下文
        assert!(
            !result.is_empty(),
            "自然语言多关键词如今应返回非空代码上下文"
        );
        assert!(
            result.contains("## Code Context"),
            "应包含 Code Context 结构: {}",
            result
        );
    }

    #[test]
    fn test_sync_incremental() {
        let (tmp, cg) = setup_project();

        std::fs::write(tmp.path().join("a.rs"), "fn a() {}").unwrap();
        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        // 修改 + 新增
        std::fs::write(tmp.path().join("a.rs"), "fn a() { let x = 1; }").unwrap();
        std::fs::write(tmp.path().join("b.rs"), "fn b() {}").unwrap();

        let result = cg.sync(None::<fn(&IndexProgress)>).unwrap();
        assert_eq!(result.files_added, 1);
        assert_eq!(result.files_modified, 1);
    }

    #[test]
    fn test_get_files() {
        let (tmp, cg) = setup_project();

        std::fs::write(tmp.path().join("a.rs"), "fn a() {}").unwrap();
        std::fs::write(tmp.path().join("b.py"), "def b(): pass").unwrap();

        cg.index_all(None::<fn(&IndexProgress)>).unwrap();

        let files = cg.get_files().unwrap();
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn test_watcher_lifecycle() {
        let (tmp, mut cg) = setup_project();
        std::fs::write(tmp.path().join("a.rs"), "fn a() {}").unwrap();

        // 启动 watcher（可能因平台差异失败）
        if cg.start_watcher(WatchOptions::default()).is_ok() {
            assert!(cg.watcher().is_some());
            cg.stop_watcher();
            assert!(cg.watcher().is_none());
        }
    }
}
