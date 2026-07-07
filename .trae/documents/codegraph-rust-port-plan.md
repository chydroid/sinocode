# CodeGraph Rust 移植实现计划

## Context

用户要求将 [codegraph](file:///E:/develop/codegraph/codegraph)（TypeScript 代码知识图谱工具）的核心功能用 Rust 重写，作为 cncoder 的新 crate `cncoder-codegraph` 集成到项目中。目标是"尽量多参考原代码的实现思路，确保达到几乎同样的实现效果"。

codegraph 的核心价值：把代码库的符号、调用边、依赖关系预构建成 SQLite 知识图谱，让 AI Agent 一次查询即可拿到精准上下文（减少 grep/glob/Read 多次往返）。cncoder 已有基于正则的 `repo_map.rs`（无调用图、无符号级检索），codegraph 将补齐这一短板。

## 实现方案

### 新建 crate：`crates/cncoder-codegraph/`

依赖方向：`cncoder-codegraph` 是独立叶节点 crate（不依赖任何 cncoder 内部 crate），被 `cncoder-tools` 和 `cncoder-core` 共同依赖。

#### 目录结构

```
crates/cncoder-codegraph/
├── Cargo.toml          # tree-sitter×8 + rusqlite + notify + sha2 等
├── src/
│   ├── lib.rs          # //! rustdoc + pub mod 声明 + re-exports
│   ├── types.rs        # NodeKind(21) / EdgeKind(12) / Language / Node / Edge / FileEntry / ExtractionResult / Subgraph / SearchResult
│   ├── error.rs        # CodeGraphError (thiserror)
│   ├── extractor/
│   │   ├── mod.rs      # LanguageExtractor trait + ExtractorRegistry + ExtractorContext
│   │   ├── core.rs     # TreeSitterExtractor（AST 递归遍历，提取节点+边）
│   │   ├── helpers.rs  # get_node_text / get_child_by_field 等
│   │   ├── language_detect.rs  # 扩展名 → Language
│   │   └── languages/
│   │       ├── mod.rs
│   │       ├── rust_extractor.rs
│   │       ├── python_extractor.rs
│   │       ├── javascript_extractor.rs
│   │       ├── typescript_extractor.rs
│   │       ├── go_extractor.rs
│   │       ├── java_extractor.rs
│   │       ├── c_extractor.rs
│   │       └── cpp_extractor.rs
│   ├── db/
│   │   ├── mod.rs      # DatabaseConnection (initialize/open/PRAGMA/transaction)
│   │   ├── schema.rs   # 内嵌完整 SQL（7 表 + FTS5 + 触发器 + 索引）
│   │   ├── queries.rs  # QueryBuilder (CRUD + FTS5 search + batch)
│   │   └── models.rs   # row_to_node / row_to_edge / row_to_file_entry
│   ├── graph/
│   │   ├── traversal.rs  # GraphTraverser (BFS/DFS/callers/callees/impact/path)
│   │   └── queries.rs    # GraphQueryManager (context/deps/circular/dead_code)
│   ├── context/
│   │   ├── mod.rs        # ContextBuilder (build_context + explore)
│   │   ├── formatter.rs  # Markdown/JSON 格式化
│   │   └── query_utils.rs # 查询符号提取 + 评分
│   ├── sync/
│   │   ├── mod.rs        # SyncEngine (增量同步) + FileWatcher (notify)
│   │   └── ignore_policy.rs
│   └── codegraph.rs      # CodeGraph 门面类（open/index/sync/search/callers/...）
└── tests/
    ├── extraction_test.rs
    ├── graph_test.rs
    └── integration_test.rs
```

#### workspace Cargo.toml 修改

在 `[workspace] members` 增加 `"crates/cncoder-codegraph"`，在 `[workspace.dependencies]` 增加：
- `tree-sitter = "0.22"` + 8 个语言 grammar crate（rust/python/javascript/typescript/go/java/c/cpp）
- `cncoder-codegraph = { path = "crates/cncoder-codegraph" }`

### 核心类型（types.rs）

直接对应 codegraph 的 `src/types.ts`：
- **NodeKind**（21 种）：file, module, class, struct, interface, trait, protocol, function, method, property, field, variable, constant, enum, enum_member, type_alias, namespace, parameter, import, export, route, component
- **EdgeKind**（12 种）：contains, calls, imports, exports, extends, implements, references, type_of, returns, instantiates, overrides, decorates
- **Language**：Rust/Python/JavaScript/TypeScript/Tsx/Go/Java/C/Cpp/Unknown
- **Node**：id, kind, name, qualified_name, file_path, language, start/end line/col, docstring, signature, visibility, is_exported, is_async, is_static, is_abstract, decorators, type_parameters, return_type, updated_at
- **Edge**：source, target, kind, metadata, line, column, provenance
- **ExtractionResult**：nodes, edges, unresolved_references, errors, duration_ms

### SQLite Schema（db/schema.rs）

内嵌完整 SQL，对应 codegraph `src/db/schema.sql`：
- `nodes` 表（21 列 + PK id TEXT）
- `edges` 表（source/target/kind/metadata/line/col/provenance + 唯一索引 idx_edges_identity）
- `files` 表（path PK, content_hash, language, size, modified_at, indexed_at, node_count, errors）
- `unresolved_refs` 表
- `nodes_fts` FTS5 虚表（name, qualified_name, docstring, signature）+ AFTER INSERT/DELETE/UPDATE 触发器
- `name_segment_vocab`（WITHOUT ROWID，camelCase 拆分）
- `project_metadata` / `schema_versions`
- PRAGMA：WAL, foreign_keys=ON, synchronous=NORMAL, cache_size=-64000, mmap_size=268435456

### LanguageExtractor Trait（extractor/mod.rs）

对应 codegraph 的 `LanguageExtractor` 接口（`src/extraction/tree-sitter-types.ts`）：
```rust
pub trait LanguageExtractor: Send + Sync {
    fn language(&self) -> Language;
    fn ts_language(&self) -> tree_sitter::Language;
    // 节点类型映射
    fn function_types(&self) -> &'static [&'static str];
    fn class_types(&self) -> &'static [&'static str];
    fn method_types(&self) -> &'static [&'static str];
    fn interface_types(&self) -> &'static [&'static str];
    fn struct_types(&self) -> &'static [&'static str];
    fn enum_types(&self) -> &'static [&'static str];
    fn type_alias_types(&self) -> &'static [&'static str];
    fn import_types(&self) -> &'static [&'static str];
    fn call_types(&self) -> &'static [&'static str];
    fn variable_types(&self) -> &'static [&'static str];
    // 字段名
    fn name_field(&self) -> &'static str { "name" }
    fn body_field(&self) -> &'static str { "body" }
    fn params_field(&self) -> &'static str { "parameters" }
    // 提取钩子（有默认实现，语言可覆盖）
    fn get_signature(&self, _node: &TsNode, _source: &[u8]) -> Option<String> { None }
    fn get_visibility(&self, _node: &TsNode) -> Option<Visibility> { None }
    fn is_exported(&self, _node: &TsNode, _source: &[u8]) -> bool { false }
    fn is_async(&self, _node: &TsNode) -> bool { false }
    fn is_static(&self, _node: &TsNode) -> bool { false }
    fn get_return_type(&self, _node: &TsNode, _source: &[u8]) -> Option<String> { None }
    fn extract_import(&self, _node: &TsNode, _source: &[u8]) -> Option<ImportInfo> { None }
    fn visit_node(&self, _node: &TsNode, _ctx: &mut ExtractorContext) -> bool { false }
    // ...
}
```

### TreeSitterExtractor（extractor/core.rs）

对应 codegraph 的 `TreeSitterExtractor`（`src/extraction/tree-sitter.ts`）：
1. `parser.set_language(&extractor.ts_language())` → `parser.parse(source, None)`
2. 创建 file 节点入栈 → 递归 `visit_node(root)`
3. `visit_node` 分发：按 extractor 的类型映射判断节点是 function/class/struct/interface/enum/import/call/variable，调用对应提取方法
4. 每个提取方法通过 `ExtractorContext::create_node()` 创建 Node + contains 边
5. 函数体中遍历 call_expression → 创建 calls 边（未解析的入 unresolved_refs）

### 图遍历（graph/traversal.rs）

对应 codegraph 的 `GraphTraverser`（`src/graph/traversal.ts`）：
- `traverse_bfs` / `traverse_dfs`：enqueued 去重 + seen_edges 去重 + 批量 get_nodes_by_ids
- `get_callers(node_id, max_depth=1)`：递归沿 calls/references/imports/instantiates 入边
- `get_callees(node_id, max_depth=1)`：递归沿出边
- `get_impact_radius(node_id, max_depth=3)`：blast radius，排除 contains 向上，容器节点先下钻子节点
- `find_path(from, to)`：BFS 最短路径
- `get_ancestors` / `get_children`：沿 contains 边

### 8 个 MCP 工具（codegraph_tools.rs）

在 `cncoder-tools/src/codegraph_tools.rs` 注册到 ToolRegistry（ToolCategory::CodeAnalysis, RiskLevel::Low, parallelizable: true）：

| 工具 | 功能 |
|------|------|
| codegraph_search | 按名称搜索符号，返回位置 |
| codegraph_callers | 谁调用了 symbol |
| codegraph_callees | symbol 调用了谁 |
| codegraph_impact | 改动 symbol 的影响半径（depth 默认 2）|
| codegraph_node | 读文件全文或获取符号详情 |
| codegraph_explore | 自然语言查询，返回相关代码+调用路径 |
| codegraph_status | 索引健康检查 |
| codegraph_files | 索引文件树 |

### 集成点

1. **cncoder-tools/src/registry.rs**：在 `register_builtin_tools()` 末尾调用 `register_codegraph_tools(self)`
2. **cncoder-tools/src/types.rs**：`ToolContext` 增加 `codegraph: Option<Arc<CodeGraph>>` 字段（`#[serde(skip)]`）
3. **cncoder-tools/src/executor.rs**：`codegraph_*` 前缀工具统一路由到 `execute_codegraph_tool()`
4. **cncoder-core/src/context_selector.rs**：新增 `CandidateType::CodeGraphSymbol`，当 codegraph 可用时注入 explore 结果作为高相关性候选
5. **cncoder-core/Cargo.toml**：增加 `cncoder-codegraph = { workspace = true }`
6. **repo_map.rs 保持不变**：作为 codegraph 不可用时的 fallback

### 关键设计决策

- **tree-sitter Rust vs WASM**：Rust 原生解析比 WASM 快 3-5 倍，无需 worker 线程池（codegraph 的 parse-pool 多进程在 Rust 中不需要）
- **Node ID 生成**：`SHA256(file_path + qualified_name)` 截断，保证跨重索引稳定
- **生命周期管理**：GraphTraverser/ContextBuilder 借用 `&Connection`，在 CodeGraph 方法内创建临时实例
- **语言范围**：v1 支持 8 种语言（Rust/Python/JS/TS/TSX/Go/Java/C/Cpp），覆盖主流场景；codegraph 支持 27 种，后续可扩展
- **rusqlite 已在 workspace**：复用 `rusqlite = { version = "0.32", features = ["bundled"] }`

## 实施阶段

### Phase 1：Crate 骨架 + 核心类型 + DB 层（3-4 天）
- 创建目录结构 + Cargo.toml + workspace 修改
- 实现 types.rs（所有类型）、error.rs、db/（schema + migrations + queries + models）
- 验收：能初始化 DB，插入/查询 Node 和 Edge，FTS5 搜索返回结果

### Phase 2：Tree-sitter 提取管线（4-5 天）
- 实现 LanguageExtractor trait + ExtractorContext + TreeSitterExtractor
- 实现 4 个语言提取器：Rust、Python、JavaScript、TypeScript
- 验收：能解析 4 种语言代码，正确提取函数/类/导入/调用关系

### Phase 3：图遍历 + 查询层（3-4 天）
- 实现 GraphTraverser（BFS/DFS/callers/callees/impact/path）
- 实现 GraphQueryManager（context/deps/circular/dead_code）
- 验收：所有图遍历方法工作正确，callers/callees 互逆

### Phase 4：上下文构建 + 同步引擎 + 门面类（3-4 天）
- 实现 ContextBuilder（build_context + explore）
- 实现 SyncEngine（增量同步）+ FileWatcher（notify 监听）
- 实现 CodeGraph 门面类
- 验收：能索引 cncoder 自身代码库，explore 返回相关代码块

### Phase 5：工具注册 + ContextSelector 集成 + 测试（2-3 天）
- 注册 8 个 MCP 工具到 ToolRegistry
- 修改 ToolContext + executor 分发
- 增强 ContextSelector（CandidateType::CodeGraphSymbol）
- 端到端测试 + 性能测试
- 验收：8 个 MCP 工具可调用，ContextSelector 利用 CodeGraph 结果

## 验证方法

1. **单元测试**：每个模块独立测试（types 序列化、DB CRUD、提取器输出、图遍历算法）
2. **集成测试**：索引 cncoder 自身代码库（~200 文件），验证端到端流程
3. **MCP 工具测试**：通过 cncoder 的 MCP server 调用 8 个工具，验证返回格式正确
4. **质量门禁**：`cargo test --workspace` + `cargo clippy --workspace -- -D warnings` + `cargo doc --workspace --no-deps`
5. **性能基准**：索引 1000+ 文件项目耗时 < 30s，单个 explore 查询 < 100ms
