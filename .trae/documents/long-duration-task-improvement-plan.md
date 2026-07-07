# 长时任务支持改进方案

## Context（背景）

用户完成了 CodeGraph Rust 移植（原本 2 周工作量）后，要求审查项目在"连续长时间的项目代码规划和编写"方面的不足并实施改进。

**调研发现的关键缺口**：
1. `TaskTree` 模块（`crates/cncoder-core/src/task_tree.rs`）已实现完整的树形任务管理（T1/T1.1 层级 ID、状态传播、Markdown 序列化），但**未集成到 agent loop**且**无磁盘持久化**——重启后任务树丢失
2. 无 `/verify` 命令——质量门禁（clippy/test/tsc）需手动逐个运行
3. 无 `/progress` 命令——长时间任务中断后无法快速恢复上下文

**已存在的能力**（无需改动）：
- `CheckpointManager`：文件快照 + 对话历史 + rewind
- `ContextManager`：Token 预算 + 自动压缩 + 质量验证
- `PersistentMemoryStore`：SQLite 持久化记忆（project/checkpoint/note/task_progress/decision 类别）
- `SubagentManager`：并行执行 + Fork 模式

## 实施方案（3 个阶段）

### Phase 1: TaskTree 磁盘持久化 + Agent 集成

**目标**：任务树跨会话保留，agent 启动时自动加载。

#### 1.1 `task_tree.rs` 新增磁盘方法

```rust
/// 保存任务树到 .cncoder/task_tree.md
pub async fn save_to_disk(&self, project_root: &Path) -> CoreResult<()>

/// 从 .cncoder/task_tree.md 加载（文件不存在返回空树）
pub async fn load_from_disk(project_root: &Path) -> CoreResult<Self>

/// 同步版本（用于测试）
pub fn save_to_disk_sync(&self, project_root: &Path) -> CoreResult<()>
```

复用现有 `to_markdown()` / `from_markdown()`。目录创建复用 `save_trusted_tools` 模式（agent.rs:1589）。

#### 1.2 `agent.rs` 集成

- `AgentLoop` 结构体新增字段：`task_tree: crate::task_tree::TaskTree`
- `set_project_root()`（agent.rs:2058）中自动调用 `TaskTree::load_from_disk()`
- 新增 `task_tree()` / `task_tree_mut()` / `save_task_tree()` 公共方法
- `save_task_tree()` 复用 `save_trusted_tools` 的 async + tokio::fs 模式

#### 1.3 测试

- `test_save_load_roundtrip`：保存后加载，断言 `total_count()` 和 `completion_rate()` 一致
- `test_load_missing_file`：不存在的路径返回空树
- `test_save_creates_cncoder_dir`：目录不存在时自动创建

### Phase 2: `/verify` 质量门禁命令

**目标**：一条命令运行全部质量检查。

#### 2.1 `slash_commands.rs` 新增 `Verify` 变体

遵循现有 6 点接线模式（parse/name/description/builtin_commands/list_commands/list_commands_with_category）：
- 解析：`"verify" | "check" => Self::Verify`
- 描述："运行质量验证（clippy/test/tsc/doc）"

#### 2.2 `build_verify_prompt` 实现

生成提示词，指导 agent 按顺序运行：
1. `cargo clippy --workspace --all-targets -- -D warnings`
2. `cargo test --workspace --lib`
3. `npx tsc --noEmit`（若 gui/ 存在）
4. `cargo doc --workspace --no-deps`（可选，`--doc` 时运行）

输出 Markdown 表格：检查项 / 状态 / 警告数 / 错误数 / 耗时。

#### 2.3 测试

- `test_parse_verify_command`：`/verify` 和 `/check` 解析为 `Verify`
- `test_build_verify_prompt`：断言提示词含 "clippy"、"test"、"tsc"

### Phase 3: `/progress` 进度仪表盘命令

**目标**：中断后快速恢复上下文。

#### 3.1 `slash_commands.rs` 新增 `Progress` 变体

- 解析：`"progress" | "status" => Self::Progress`
- 描述："显示项目进度仪表盘"

#### 3.2 `build_progress_prompt` 实现

生成提示词，指导 agent 汇总：
1. **任务完成情况**：读取 `.cncoder/task_tree.md`，显示完成率 + 当前任务 + 下一任务
2. **最近决策**：查询 PersistentMemoryStore 最近 5 条 decision/note
3. **最近检查点**：列出最近 3 个检查点
4. **Git 状态**：`git status --short` + `git log --oneline -5`
5. **下一步建议**：基于以上信息建议 1-3 个任务

#### 3.3 测试

- `test_parse_progress_command`：`/progress` 和 `/status` 解析为 `Progress`
- `test_build_progress_prompt`：断言提示词含 "任务完成情况"、"Git 状态"、"下一步建议"

### Phase 4: 更新现有测试断言

`slash_commands.rs` 中 3 处硬编码计数需更新：
- 第 813 行：`assert_eq!(cmds.len(), 19)` → `21`
- 第 881 行：同上
- 第 975 行：同上

## 关键文件

| 文件 | 改动 |
|------|------|
| `crates/cncoder-core/src/task_tree.rs` | 新增 `save_to_disk`/`load_from_disk`/`save_to_disk_sync` + 3 个测试 |
| `crates/cncoder-core/src/agent.rs` | 新增 `task_tree` 字段 + `set_project_root` 自动加载 + `save_task_tree` 方法 |
| `crates/cncoder-core/src/slash_commands.rs` | 新增 `Verify`/`Progress` 变体 + 2 个 `build_*_prompt` + 4 个测试 + 更新 3 处计数断言 |

## 验证

1. `cargo clippy --workspace --all-targets -- -D warnings` 零警告
2. `cargo test --workspace --lib` 全部通过（含新增测试）
3. 手动验证：在 CLI 中输入 `/verify`、`/progress`、`/tasks save` 确认命令识别

## 非目标（明确排除）

- CodeGraph 语言覆盖扩展（22 种语言）——单独的 2 周项目
- CodeGraph 框架解析模块（23 个框架）——单独项目
- 自动质量门禁（任务完成后自动触发 `/verify`）——未来增强
- 失败模式自动学习——未来增强
