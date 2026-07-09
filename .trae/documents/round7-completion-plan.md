# Round 7 提升计划：对照主流 Code-Agent 补齐短板

## 背景与现状

对照 Claude Code / Codex CLI / MiMo Code / OpenCode / QCode / Aider 等主流 code-agent 做差距分析后，识别出 6 项提升点。本计划基于代码库实际状态制定（已通过 Grep/Read 验证）。

### 已验证的当前状态

| 任务 | 函数实现 | match 分支 | registry 注册 | 状态 |
|------|---------|-----------|--------------|------|
| 并行执行安全修复 | - | - | - | ✅ 已完成 (agent.rs:3701) |
| git_push | ✅ executor.rs:5673 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| create_pull_request | ✅ executor.rs:5731 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| git_stash | ✅ executor.rs:5813 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| git_checkout | ✅ executor.rs:5883 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| git_merge | ✅ executor.rs:5935 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| git_rebase | ✅ executor.rs:5991 | ❌ 缺失 | ❌ 缺失 | 部分完成 |
| check_code | ❌ 缺失 | ❌ 缺失 | ❌ 缺失 | 未开始 |
| auto_fix_after_edit | ❌ 缺失字段 | - | - | 未开始 |
| docker_run | ❌ 缺失 | ❌ 缺失 | ❌ 缺失 | 未开始 |
| 版本升级 0.1.21→0.1.22 | - | - | - | 未开始 |

### 已有但未被调用的代码
- `post_edit.rs:208 format_code()` 函数已实现但从未被调用（dead code）
- `agent.rs:4935 run_post_edit_hooks()` 只调用 `run_lint`，不调用 `format_code`，无重试循环
- `AgentLoopConfig` 已有 `auto_lint_after_edit` / `auto_test_after_edit` / `auto_commit_after_task`，但缺 `auto_fix_after_edit`

### 已确认存在的主流能力（无需重复实现）
- 67+ 内置工具（含 apply_patch、undo_edit、web_search、web_fetch、todo_write、task、repo_map、grep_search、symbol_search 等）
- 21+ 斜杠命令、Dreaming、Max Mode、Distill、Compose Mode、Plan Mode、Architect Mode
- CodeGraph（14 个 MCP 工具）、MCP 支持、插件系统、Subagent、密钥扫描、目标评估、Pipeline
- GUI：Inline Diff、Replay、i18n、@ 引用、会话分支、扩展思考控制

## 实施步骤

### 步骤 1：完成 6 个 Git 工具的接入（Tasks #227/#228 收尾）

函数实现已完成，仅需添加 match 分支和 registry 注册。

**文件 1：`crates/cncoder-tools/src/executor.rs`**
- 在 `match_tool_and_execute` 函数中，`"git_blame" => execute_git_blame(args, context).await,`（行 1774）之后添加 6 个 match 分支：
```rust
"git_push" => execute_git_push(args, context).await,
"create_pull_request" => execute_create_pull_request(args, context).await,
"git_stash" => execute_git_stash(args, context).await,
"git_checkout" => execute_git_checkout(args, context).await,
"git_merge" => execute_git_merge(args, context).await,
"git_rebase" => execute_git_rebase(args, context).await,
```

**文件 2：`crates/cncoder-tools/src/registry.rs`**
- 在 `register_builtin_tools` 中，`git_blame` 注册块（行 1152-1169）之后、`// ── 代码分析工具（新增） ──`（行 1171）之前，插入 6 个工具注册：
  - `git_push`：RiskLevel::High（可能覆盖远程），parallelizable=false
  - `create_pull_request`：RiskLevel::Medium，parallelizable=false
  - `git_stash`：RiskLevel::Medium（pop/apply/drop 会改动工作区），parallelizable=false
  - `git_checkout`：RiskLevel::Medium（切换分支），parallelizable=false
  - `git_merge`：RiskLevel::High（可能冲突），parallelizable=false
  - `git_rebase`：RiskLevel::High（可能冲突），parallelizable=false
- 每个工具调用 `.with_parameters(json!({...}))` 声明参数 schema，与函数实现中的参数对齐

### 步骤 2：新增 check_code 诊断工具（Task #229）

对标 OpenCode 的 LSP diagnostics 和 Cursor 的代码检查。轻量级：不依赖 LSP 服务器，直接调用项目原生 checker。

**文件 1：`crates/cncoder-tools/src/executor.rs`**
- 新增 `execute_check_code(args, context) -> ToolResult<ToolExecutionResult>` 函数
- 参数：`file`（可选，指定单文件）、`fix`（可选 bool，是否自动修复）
- 逻辑：
  1. 调用 `detect_project_type_tool(&context.working_dir)`（已存在的 pub(crate) 函数）检测项目类型
  2. 按项目类型执行 checker：
     - Rust: `cargo check --message-format=short`
     - Python: `ruff check --output-format=concise`
     - JS/TS: `npx tsc --noEmit`
     - Go: `go vet ./...`
  3. 若 `fix=true`，运行带 `--fix` 的命令（ruff/eslint）或跳过不支持的（cargo/tsc）
  4. 解析输出，统计 error/warning 数量
  5. 使用 `CREATE_NO_WINDOW` 隐藏 Windows 控制台
- 插入位置：在 `execute_git_rebase` 函数之后（约行 6050）

**文件 2：`crates/cncoder-tools/src/executor.rs` match 分支**
- 在步骤 1 添加的 git match 分支后添加：
```rust
"check_code" => execute_check_code(args, context).await,
```

**文件 3：`crates/cncoder-tools/src/registry.rs`**
- 在 Git 工具注册块后、代码分析工具前注册：
  - `check_code`：ToolCategory::CodeAnalysis，RiskLevel::Low（只读检查；fix=true 时为 Medium）
  - parallelizable=true（只读诊断可并发）
  - 参数 schema：`file`(string, optional)、`fix`(boolean, optional, default false)

### 步骤 3：新增 auto_fix_after_edit 自动修复循环（Task #230）

对标 Aider 的自动 lint 修复循环。当前 `run_post_edit_hooks` 只报告 lint 错误，不自动修复。

**文件 1：`crates/cncoder-core/src/agent.rs`**
- 在 `AgentLoopConfig` 结构体中（行 799 `auto_commit_after_task` 之后）添加字段：
```rust
/// 是否在文件编辑后自动运行 format→lint→re-lint 修复循环
///
/// 借鉴 Aider 的自动修复机制：
/// 1. 编辑后先运行 formatter（cargo fmt / ruff format / prettier / gofmt）
/// 2. 再运行 linter 检查剩余问题
/// 3. 若 lint 失败且 formatter 可修复（如 clippy --fix），再次格式化
/// 4. 最多重试 2 次，避免无限循环
#[serde(default)]
pub auto_fix_after_edit: bool,
```
- 在 `Default` impl 中（行 824 `auto_commit_after_task: false` 之后）添加：`auto_fix_after_edit: false,`

**文件 2：`crates/cncoder-core/src/agent.rs` 的 `run_post_edit_hooks`（行 4935）**
- 在 `// 自动 lint` 块（行 4969）之前插入 `// 自动修复循环` 块：
  1. 若 `self.config.auto_fix_after_edit`：
     - 调用 `crate::post_edit::format_code(&working_dir).await`（已存在函数）
     - 若 format 成功，调用 `run_lint` 检查
     - 若 lint 仍失败，再调用一次 `format_code`（第二轮）
     - 最多 2 轮，将每轮结果 push 到 `results`
  2. 保留原有 `auto_lint_after_edit` 逻辑（向后兼容）
- 修改 import：`use crate::post_edit::{format_code, format_feedback, run_lint, run_tests};`

### 步骤 4：新增 docker_run 工具（Task #231）

对标 Codex CLI 的沙箱执行和 OpenCode 的容器化。

**文件 1：`crates/cncoder-tools/src/executor.rs`**
- 新增 `execute_docker_run(args, context) -> ToolResult<ToolExecutionResult>` 函数
- 参数：
  - `image`（必须）：Docker 镜像名
  - `command`（必须）：容器内执行的命令
  - `working_dir`（可选）：容器工作目录，默认 `/workspace`
  - `mount`（可选）：是否挂载当前工作目录到 `/workspace`，默认 true
  - `remove`（可选）：执行后是否删除容器，默认 true
  - `env`（可选）：环境变量 Map
- 逻辑：
  1. 检测 `docker --version` 是否可用
  2. 构建 `docker run` 命令：`docker run --rm [-v {cwd}:/workspace] [-w {working_dir}] {image} {command}`
  3. 设置超时（默认 120s，可通过 `timeout` 参数覆盖）
  4. 使用 `CREATE_NO_WINDOW` 隐藏 Windows 控制台
  5. 捕获 stdout/stderr，截断到 50000 字符
- 插入位置：在 `execute_check_code` 函数之后

**文件 2：`crates/cncoder-tools/src/executor.rs` match 分支**
```rust
"docker_run" => execute_docker_run(args, context).await,
```

**文件 3：`crates/cncoder-tools/src/registry.rs`**
- 注册 `docker_run`：ToolCategory::System，RiskLevel::High（容器执行），parallelizable=false
- 参数 schema 与函数对齐

### 步骤 5：版本升级（Task #232 第一部分）

将版本从 0.1.21 升级到 0.1.22，需修改的文件：
1. `Cargo.toml`（根，version = "0.1.22"）
2. `crates/cncoder-core/Cargo.toml`
3. `crates/cncoder-tools/Cargo.toml`
4. `crates/cncoder-codegraph/Cargo.toml`
5. `crates/cncoder-plugins/Cargo.toml`
6. `crates/cncoder-llm/Cargo.toml`
7. `crates/cncoder-mcp/Cargo.toml`
8. `crates/cncoder-cli/Cargo.toml`
9. `crates/cncoder-tui/Cargo.toml`
10. `gui/src-tauri/Cargo.toml`
11. `gui/src-tauri/tauri.conf.json`（version 字段）
12. `gui/package.json`（version 字段）

### 步骤 6：质量验证 + 构建 + 提交（Task #232 第二部分）

**质量门禁（按顺序）：**
1. `cargo check --workspace` — 编译检查
2. `cargo clippy --workspace -- -D warnings` — Clippy 严格模式
3. `cargo test --workspace` — Rust 测试
4. 在 `gui/` 目录：`npm run build`（包含 `tsc && vite build`）— TypeScript 类型检查 + 前端构建
5. 在 `gui/` 目录：`npx vitest run` — 前端单元测试（需 ≥111 通过）
6. `npm run tauri build` — Tauri 打包（MSI + NSIS）

**提交：**
- 使用 Conventional Commits 格式
- 标题：`feat(tools): add git advanced ops, check_code, auto-fix loop, docker (v0.1.22)`
- 正文说明新增工具和能力

## 决策与假设

1. **check_code 不依赖 LSP**：直接调用项目原生 checker（cargo check/tsc/ruff/go vet），避免 LSP 服务器启动开销和复杂性。这与 cncoder 现有 `lint` 工具互补——`lint` 是 Agent 主动调用的修复工具，`check_code` 是轻量级诊断工具。

2. **auto_fix_after_edit 默认 false**：与现有 `auto_lint_after_edit` / `auto_test_after_edit` 保持一致的默认关闭策略，避免意外修改用户代码。

3. **docker_run 风险等级 High**：容器执行可能访问挂载的宿主文件系统，需用户审批。

4. **Git 工具风险等级**：push/merge/rebase 为 High（可能破坏性），stash/checkout 为 Medium，create_pull_request 为 Medium。

5. **不新增 GUI 前端**：本轮聚焦后端工具能力，GUI 设置项暂不扩展（auto_fix_after_edit 可通过配置文件设置）。

6. **版本号 0.1.22**：小版本递增，符合 SemVer。

## 验证步骤

1. **编译验证**：`cargo check --workspace` 通过
2. **Clippy 验证**：`cargo clippy --workspace -- -D warnings` 无警告
3. **Rust 测试**：`cargo test --workspace` 全部通过
4. **TypeScript**：`npm run build` 在 gui/ 通过（tsc 0 errors）
5. **Vitest**：`npx vitest run` ≥111 测试通过
6. **Tauri 构建**：生成 MSI 和 NSIS 安装包
7. **工具注册验证**：编写单元测试或手动验证 `registry.contains("git_push")` 等返回 true
8. **Git 提交**：提交所有变更

## 风险与缓解

| 风险 | 缓解 |
|------|------|
| Tauri 构建耗时（~6 分钟） | 使用后台命令运行，避免阻塞 |
| Clippy 严格模式可能报新 lint | 逐个修复，参考 project_memory 中的 Lessons Learned |
| docker_run 在无 Docker 环境报错 | 函数内先检测 `docker --version`，不可用时返回友好错误 |
| auto_fix_after_edit 可能与 auto_lint_after_edit 重复执行 | 修复循环在 lint 之前运行，lint 仅检查修复后状态 |
