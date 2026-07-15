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

use std::path::{Path, PathBuf};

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

/// 判断项目是否已初始化
pub fn is_initialized(project_root: &Path) -> bool {
    get_codegraph_dir(project_root).is_dir()
}

impl CodeGraph {
    /// 初始化新的 CodeGraph 项目
    ///
    /// 创建 `.codegraph/` 目录与空数据库。不运行索引。
    pub fn init(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref().to_path_buf();
        if is_initialized(&root) {
            return Err(CodeGraphError::NotInitialized(format!(
                "CodeGraph already initialized in {}",
                root.display()
            )));
        }
        let codegraph_dir = get_codegraph_dir(&root);
        std::fs::create_dir_all(&codegraph_dir)?;
        let db_path = get_database_path(&root);
        let db = DatabaseConnection::initialize(&db_path)?;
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

    /// 初始化或打开（幂等：已存在则打开，不存在则创建）
    pub fn init_or_open(project_root: impl AsRef<Path>) -> CodeGraphResult<Self> {
        let root = project_root.as_ref();
        if is_initialized(root) {
            Self::open(root)
        } else {
            Self::init(root)
        }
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
        let q = self.queries();
        self.sync_engine().sync(&q, &self.extraction_engine, on_progress)
    }

    /// 索引指定文件列表
    pub fn index_files(&self, rel_paths: &[String]) -> CodeGraphResult<usize> {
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
    fn test_init_twice_fails() {
        let tmp = TempDir::new().unwrap();
        CodeGraph::init(tmp.path()).unwrap();
        let result = CodeGraph::init(tmp.path());
        assert!(result.is_err());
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
