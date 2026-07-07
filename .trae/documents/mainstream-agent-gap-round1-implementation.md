# 对照主流 Code Agent 的差距提升 — Round 1 实施计划

## 摘要

对照 Cursor / Aider / Cline 等主流 code agent，本项目在**代码导航工具完整度**和**质量检查工具独立性**方面存在差距。Round 1 聚焦于补全 7 个高价值低复杂度工具，全部复用现有底层逻辑：

| 新工具 | 底层逻辑来源 | 对标主流 agent |
|--------|-------------|---------------|
| `codegraph_references` | `CodeGraph::find_usages()` | Cursor find-all-references |
| `codegraph_hierarchy` | `CodeGraph::get_type_hierarchy()` | Cursor type hierarchy |
| `codegraph_dead_code` | `CodeGraph::find_dead_code()` | Aider dead code detection |
| `codegraph_circular` | `CodeGraph::find_circular_dependencies()` | Cline dependency analysis |
| `lint` | 复用 `post_edit.rs` 逻辑（重新实现） | Aider 独立 lint 命令 |
| `format` | 复用 `post_edit.rs` 逻辑（重新实现） | Aider 独立 format 命令 |
| `check_dependencies` | 新实现（cargo/npm/pip outdated + audit） | Cursor 依赖分析 |

## 现状分析（Phase 1 探索结论）

### 已有能力
- `crates/cncoder-tools/src/codegraph_tools.rs` 已注册 10 个 codegraph 工具（init/sync/search/callers/callees/impact/node/explore/status/files）
- `crates/cncoder-core/src/post_edit.rs` 有 `run_lint()` / `format_code()` / `run_tests()`，但仅作为 post-edit 钩子调用，未暴露为独立工具
- `crates/cncoder-codegraph/src/facade.rs` 有 4 个方法已实现但未暴露为 MCP 工具

### 关键约束
- **`cncoder-tools` 不能依赖 `cncoder-core`**（cncoder-core 已依赖 cncoder-tools，反向依赖会形成循环）。因此 `lint` / `format` / `check_dependencies` 工具必须在 `cncoder-tools` 内重新实现命令调用逻辑（逻辑简单，约 30 行/工具）。
- CodeGraph 工具执行模式：`spawn_blocking` + `open_codegraph()` + 调用 facade 方法 + 格式化输出。
- 注册模式：`register_codegraph_tools()` 内集中注册 codegraph 工具；`register_builtin_tools()` 内注册其他工具。

## 提议变更

### 变更 1：新增 4 个 CodeGraph 工具

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs`

#### 1.1 注册 4 个新工具（在 `register_codegraph_tools()` 末尾添加）

遵循现有 `codegraph_callers` 注册模式（`Tool::new(...).with_parallelizable(true).with_timeout(30).with_parameters(json!({...}))`）：

```rust
// codegraph_references: 查找符号所有引用
registry.register(
    Tool::new(
        "codegraph_references",
        "查找指定符号的所有引用位置（find-all-references）。返回所有引用该符号的代码位置，包含文件路径和行号。用于评估修改影响范围、查找使用示例。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(true)
    .with_timeout(30)
    .with_parameters(json!({
        "type": "object",
        "properties": {
            "node_id": {"type": "string", "description": "目标符号的节点 ID（可通过 codegraph_search 获取）"}
        },
        "required": ["node_id"]
    })),
)?;

// codegraph_hierarchy: 类型层次结构
registry.register(
    Tool::new(
        "codegraph_hierarchy",
        "获取类型（class/struct/interface/trait）的层次结构，包含父类型、子类型、实现关系。用于理解继承链、查找实现类、分析接口契约。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(true)
    .with_timeout(30)
    .with_parameters(json!({
        "type": "object",
        "properties": {
            "node_id": {"type": "string", "description": "目标类型的节点 ID"}
        },
        "required": ["node_id"]
    })),
)?;

// codegraph_dead_code: 死代码检测
registry.register(
    Tool::new(
        "codegraph_dead_code",
        "检测项目中的死代码（未被任何地方调用的函数/方法/类）。帮助识别可安全删除的代码、减少维护负担。可按符号类型过滤。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(true)
    .with_timeout(60)
    .with_parameters(json!({
        "type": "object",
        "properties": {
            "kinds": {
                "type": "array",
                "items": {"type": "string"},
                "description": "要检测的符号类型（默认 [\"function\", \"method\", \"class\"]）。可选值：function/method/class/struct/interface/trait/enum 等"
            }
        }
    })),
)?;

// codegraph_circular: 循环依赖检测
registry.register(
    Tool::new(
        "codegraph_circular",
        "检测项目文件间的循环依赖。循环依赖会导致编译/链接问题、增加维护难度。返回所有循环依赖链（文件路径序列）。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(true)
    .with_timeout(60)
    .with_parameters(json!({
        "type": "object",
        "properties": {}
    })),
)?;
```

#### 1.2 新增 4 个执行函数（文件末尾、测试模块前添加）

遵循 `execute_codegraph_callers` 模式：解析参数 → `spawn_blocking` → `open_codegraph` → 调用 facade → 格式化 → 返回。

**关键点**：
- `find_usages` 返回 `Vec<NodeEdgePair>` → 复用现有 `format_node_edge_pairs()` 
- `get_type_hierarchy` 返回 `Subgraph`（含 nodes/edges/roots）→ 新增 `format_subgraph()` 辅助函数
- `find_dead_code` 返回 `Vec<Node>` → 复用现有 `format_node_brief()` 
- `find_circular_dependencies` 返回 `Vec<Vec<String>>` → 内联简单格式化

新增辅助函数：
```rust
/// 格式化 Subgraph（用于 type_hierarchy）
fn format_subgraph(sg: &Subgraph, title: &str) -> String {
    let mut lines = Vec::new();
    lines.push(format!("**{}:**", title));
    if sg.nodes.is_empty() {
        lines.push("无结果".to_string());
        return lines.join("\n");
    }
    lines.push(format!("\n**节点 ({}):**", sg.nodes.len()));
    let mut nodes: Vec<&Node> = sg.nodes.values().collect();
    nodes.sort_by(|a, b| a.kind.as_str().cmp(b.kind.as_str()).then(a.qualified_name.cmp(&b.qualified_name)));
    for n in nodes {
        lines.push(format_node_brief(n));
    }
    if !sg.edges.is_empty() {
        lines.push(format!("\n**关系 ({}):**", sg.edges.len()));
        for e in &sg.edges {
            let line_info = e.line.map(|l| format!(":{}", l)).unwrap_or_default();
            lines.push(format!("- `{}` →[{}] `{}` @ {}",
                e.source, e.kind.as_str(), e.target, line_info));
        }
    }
    lines.join("\n")
}
```

`Subgraph` 需要在 import 中添加：`use cncoder_codegraph::{..., Subgraph};`

#### 1.3 更新测试

`test_register_codegraph_tools` 测试中的 `tool_names` 数组添加 4 个新工具名，断言全部注册。

### 变更 2：executor.rs 添加 4 个分发臂

**文件**：`crates/cncoder-tools/src/executor.rs`（第 1798-1808 行的 CodeGraph 工具分发块）

在 `"codegraph_files" => ...` 之后添加：
```rust
"codegraph_references" => crate::codegraph_tools::execute_codegraph_references(args, context).await,
"codegraph_hierarchy" => crate::codegraph_tools::execute_codegraph_hierarchy(args, context).await,
"codegraph_dead_code" => crate::codegraph_tools::execute_codegraph_dead_code(args, context).await,
"codegraph_circular" => crate::codegraph_tools::execute_codegraph_circular(args, context).await,
```

### 变更 3：新增 `lint` 工具

**文件**：`crates/cncoder-tools/src/registry.rs`（`register_builtin_tools()` 中，CodeGraph 注册块之前）

注册：
```rust
self.register(
    Tool::new(
        "lint",
        "对项目运行 linter 检查代码质量和风格问题。自动检测项目类型：Rust(cargo clippy -D warnings)、Python(ruff check)、JS/TS(eslint)、Go(go vet)。返回检查结果和错误详情。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(false)
    .with_timeout(120)
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "file_path": {"type": "string", "description": "可选：仅检查指定文件（目前按项目整体检查）"}
        }
    })),
)?;
```

**文件**：`crates/cncoder-tools/src/executor.rs`

新增执行函数 `execute_lint()`，逻辑：
1. 检测 `context.working_dir` 下的项目类型（Cargo.toml/package.json/pyproject.toml/go.mod）
2. 选择对应 linter 命令（同 `post_edit.rs` 的映射）
3. 使用 `tokio::process::Command` 执行（复用现有 `execute_run_command` 的 Windows 隐藏窗口模式）
4. 格式化输出：通过/失败 + 错误数 + 详细输出（截断到 30000 字符）

由于不能依赖 `cncoder-core::post_edit`，在 executor.rs 内实现轻量版项目类型检测（约 15 行）。

### 变更 4：新增 `format` 工具

**文件**：`crates/cncoder-tools/src/registry.rs`

注册：
```rust
self.register(
    Tool::new(
        "format",
        "对项目运行代码格式化工具。自动检测项目类型：Rust(cargo fmt)、Python(ruff format)、JS/TS(prettier --write)、Go(gofmt -w)。直接修改文件，谨慎使用。",
        ToolCategory::FileSystem,
        RiskLevel::Medium,
    )
    .with_parallelizable(false)
    .with_timeout(60)
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {}
    })),
)?;
```

**文件**：`crates/cncoder-tools/src/executor.rs`

新增 `execute_format()`，逻辑同 `lint` 但运行 formatter 命令（cargo fmt / ruff format / prettier --write / gofmt -w）。

### 变更 5：新增 `check_dependencies` 工具

**文件**：`crates/cncoder-tools/src/registry.rs`

注册：
```rust
self.register(
    Tool::new(
        "check_dependencies",
        "检查项目依赖的过期和漏洞情况。自动检测项目类型：Rust(cargo outdated + cargo audit)、Node(npm outdated + npm audit)、Python(pip list --outdated + pip-audit)。返回过期依赖列表和已知漏洞。",
        ToolCategory::CodeAnalysis,
        RiskLevel::Low,
    )
    .with_parallelizable(false)
    .with_timeout(120)
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {}
    })),
)?;
```

**文件**：`crates/cncoder-tools/src/executor.rs`

新增 `execute_check_dependencies()`，逻辑：
1. 检测项目类型
2. 运行 outdated 命令（如 `cargo outdated` / `npm outdated` / `pip list --outdated`）
3. 运行 audit 命令（如 `cargo audit` / `npm audit` / `pip-audit`）
4. 合并输出为结构化报告
5. 若命令不存在（如 cargo-audit 未安装），友好提示而非报错

### 变更 6：executor.rs 添加 lint/format/check_dependencies 分发臂

在 `match_tool_and_execute` 的工具分发块中添加：
```rust
"lint" => execute_lint(args, context).await,
"format" => execute_format(args, context).await,
"check_dependencies" => execute_check_dependencies(args, context).await,
```

### 变更 7：新增辅助函数与测试

**辅助函数**（executor.rs 内私有）：
```rust
/// 检测项目类型（cncoder-tools 内部轻量版，避免循环依赖 cncoder-core::post_edit）
fn detect_project_type_tool(working_dir: &Path) -> &'static str {
    if working_dir.join("Cargo.toml").exists() { "rust" }
    else if working_dir.join("package.json").exists() { "javascript" }
    else if working_dir.join("pyproject.toml").exists() || working_dir.join("setup.py").exists() { "python" }
    else if working_dir.join("go.mod").exists() { "go" }
    else { "unknown" }
}

/// 运行命令并捕获输出（Windows 隐藏窗口）
async fn run_tool_command(program: &str, args: &[&str], working_dir: &Path, timeout_secs: u64) -> Result<(i32, String, String), String> {
    // 复用 execute_run_command 中的 Windows CREATE_NO_WINDOW 模式
    // ...约 25 行
}
```

**测试**（codegraph_tools.rs 测试模块）：
- 更新 `test_register_codegraph_tools`：`tool_names` 数组添加 4 个新工具
- 新增 `test_lint_format_check_dependencies_registered`：验证 3 个新工具在 registry 中注册

## 假设与决策

1. **不复用 `cncoder-core::post_edit`**：因循环依赖约束，在 cncoder-tools 内重新实现约 15 行的项目类型检测。逻辑简单，维护成本低。
2. **`lint`/`format`/`check_dependencies` 工具放 executor.rs**：与现有 `execute_run_command` 等工具执行函数同位置，保持一致性。如文件过长可考虑后续抽取到 `quality_tools.rs` 模块。
3. **`codegraph_dead_code` 默认检测 function/method/class**：这三类是用户最关心的死代码类型；用户可通过 `kinds` 参数自定义。
4. **`check_dependencies` 容错**：`cargo audit` / `pip-audit` 等工具可能未安装，命令失败时返回友好提示（"建议安装 cargo-audit 以检查漏洞"）而非整体失败。
5. **格式化输出统一用 Markdown**：与现有 codegraph 工具输出风格一致，便于 Agent 解析。

## 验证步骤

1. **编译检查**：`cargo build --workspace` 无错误
2. **Clippy 严格模式**：`cargo clippy --workspace --all-targets -- -D warnings` 零警告
3. **测试全通过**：`cargo test --workspace --lib` 
4. **工具注册验证**：新测试断言 14 个 codegraph 工具（10 旧 + 4 新）+ 3 个质量工具（lint/format/check_dependencies）全部注册
5. **功能验证**（可选，需手动）：
   - 在 cncoder 项目根目录调用 `codegraph_dead_code` 确认返回死代码列表
   - 调用 `lint` 确认运行 `cargo clippy` 并返回结果
   - 调用 `check_dependencies` 确认运行 `cargo outdated`

## 实施顺序

1. 修改 `codegraph_tools.rs`：添加 4 个注册 + 4 个执行函数 + 1 个辅助函数 + 更新测试
2. 修改 `registry.rs`：添加 3 个工具注册（lint/format/check_dependencies）
3. 修改 `executor.rs`：添加 7 个分发臂 + 3 个执行函数 + 2 个辅助函数
4. 运行 `cargo clippy --workspace --all-targets -- -D warnings`
5. 运行 `cargo test --workspace --lib`
6. 修复发现的问题，迭代直到全绿
