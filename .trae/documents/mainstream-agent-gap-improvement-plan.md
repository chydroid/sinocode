# 对照主流 Code Agent 的多轮提升方案

## Context（背景）

用户要求对照主流 code agent（Claude Code、Cursor、Aider、Cline）持续查找差距并实施多轮提升。

**调研发现的差距**（按价值/复杂度比排序）：

| 差距 | 现状 | 主流 agent | 价值 | 复杂度 |
|------|------|-----------|------|--------|
| CodeGraph 工具未完全暴露 | 4 个底层方法未暴露为 MCP 工具 | Cursor 有完整符号导航 | 高 | 低 |
| 无独立 lint/format 工具 | 仅作为 post-edit 钩子 | Aider 有独立 lint 命令 | 中 | 低 |
| 无依赖检查工具 | 无 | Cursor 有依赖分析 | 中 | 低 |
| 无自动提交 | 需手动 /commit | Aider 每次编辑后自动提交 | 高 | 中 |
| 无跨文件重命名 | 无 | Cursor/Cline 有 rename symbol | 高 | 高 |
| 无增量测试 | run_command 跑全部 | Aider 跑相关测试 | 高 | 高 |

## Round 1: 工具面扩展（7 个新工具，全部复用现有逻辑）

**目标**：补全代码导航和质量检查工具缺口，全部低复杂度（底层逻辑已存在）。

### 1.1 CodeGraph 工具扩展（4 个新工具）

在 `crates/cncoder-tools/src/codegraph_tools.rs` 新增 4 个工具，复用 CodeGraph facade 已有方法：

| 工具名 | 底层方法 | 用途 |
|--------|---------|------|
| `codegraph_references` | `CodeGraph::find_usages()` | 查找符号所有引用（find-all-references） |
| `codegraph_hierarchy` | `CodeGraph::get_type_hierarchy()` | 类型层次结构（继承/实现链） |
| `codegraph_dead_code` | `CodeGraph::find_dead_code()` | 检测死代码（未被调用的函数/类） |
| `codegraph_circular` | `CodeGraph::find_circular_dependencies()` | 检测循环依赖 |

每个工具遵循现有 codegraph_tools 模式：
- `register_codegraph_tools()` 中注册
- `execute_codegraph_*()` 异步执行函数
- `executor.rs` 的 `match_tool_and_execute` 添加分发臂
- 使用 `spawn_blocking` + `open_codegraph()` 模式

### 1.2 独立 lint/format 工具（2 个新工具）

在 `crates/cncoder-tools/src/registry.rs` 注册 2 个新工具，复用 `post_edit.rs` 已有逻辑：

| 工具名 | 底层函数 | 用途 |
|--------|---------|------|
| `lint` | `post_edit::run_lint()` | 对项目/文件运行 linter（clippy/eslint/ruff） |
| `format` | `post_edit::format_code()` | 对项目/文件运行格式化（rustfmt/prettier） |

在 `crates/cncoder-tools/src/executor.rs` 添加执行函数，调用 `cncoder_core::post_edit` 模块。

### 1.3 依赖检查工具（1 个新工具）

在 `crates/cncoder-tools/src/registry.rs` 注册 `check_dependencies` 工具：

- Rust 项目：`cargo outdated` + `cargo audit`
- Node 项目：`npm outdated` + `npm audit`
- Python 项目：`pip list --outdated`
- 输出结构化报告（过期依赖 + 漏洞依赖）

在 `crates/cncoder-tools/src/executor.rs` 添加执行函数。

### 1.4 测试

- 每个新工具至少 1 个单元测试（注册验证 + 参数验证）
- 全工作区 clippy + test 验证

## Round 2: 工作流自动化

**目标**：减少手动操作，提升连续开发效率。

### 2.1 自动提交
- 在 `crates/cncoder-core/src/agent.rs` 的任务完成逻辑中，添加可选自动提交
- 从对话上下文自动生成提交信息
- 配置项控制是否启用（默认关闭，避免意外提交）

### 2.2 增量测试运行器
- 新增 `test_affected` 工具
- 基于 CodeGraph 分析编辑文件的影响范围
- 仅运行受影响的测试模块

## Round 3: 高级重构工具

**目标**：支持跨文件重构操作。

### 3.1 跨文件重命名
- 新增 `rename_symbol` 工具
- 利用 CodeGraph 找到所有引用
- 批量编辑所有相关文件
- 自动运行 lint + test 验证

### 3.2 提取函数
- 新增 `extract_function` 工具
- 将选中代码提取为独立函数
- 自动处理变量作用域

## 关键文件（Round 1）

| 文件 | 改动 |
|------|------|
| `crates/cncoder-tools/src/codegraph_tools.rs` | 新增 4 个 codegraph 工具（references/hierarchy/dead_code/circular） |
| `crates/cncoder-tools/src/registry.rs` | 注册 lint/format/check_dependencies 工具 |
| `crates/cncoder-tools/src/executor.rs` | 添加 7 个分发臂 + lint/format/check_dependencies 执行函数 |
| `crates/cncoder-tools/src/lib.rs` | 可能新增模块声明 |

## 验证

1. `cargo clippy --workspace --all-targets -- -D warnings` 零警告
2. `cargo test --workspace --lib` 全部通过
3. 手动验证：在 CLI 中调用新工具确认功能正常

## 实施顺序

本次先实施 **Round 1**（7 个新工具，全部低复杂度、高价值）。Round 2/3 待 Round 1 完成后再启动。
