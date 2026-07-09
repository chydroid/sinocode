# Round 7: 对照主流 Code Agent 提升计划

## Context

对照 Claude Code、Codex、MiMo Code、OpenCode、Aider、Cursor 等主流 code-agent，对 cncoder 进行全面功能审计后，发现 cncoder 已具备极丰富的功能（84 个内置工具、Dreaming/Max Mode/Distill 三大引擎、CodeGraph 14 工具、完整斜杠命令系统、内联 AI 补全、会话分支/导出、CNCODER.md 项目指令等）。

但审计发现 **6 个验证性缺口**，其中包含 1 个安全 bug 和 1 个死代码问题：

| # | 缺口 | 影响 | 复杂度 |
|---|------|------|--------|
| 1 | **并行工具执行 bug** | `is_parallelizable` 标志被忽略，`git_add`+`git_commit` 等写入工具可能并发竞争 | Low（安全修复） |
| 2 | **Git PR 创建** | 无法完成 issue→PR 端到端工作流 | Low |
| 3 | **Git 高级操作** | 缺少 stash/checkout/merge/rebase | Low |
| 4 | **代码诊断工具** | 无文件级实时诊断（LSP 替代方案） | Medium |
| 5 | **Auto-fix 循环** | `format_code` 函数存在但从未调用；lint 错误不自动修复 | Medium |
| 6 | **Docker 集成** | 无容器隔离执行 | Medium |

## 实现步骤

### 1. 并行工具执行安全修复（最高优先级）

**问题**：`agent.rs::step_execute` 将所有非 `task` 工具放入 `concurrent_calls`，忽略 `is_parallelizable` 标志。`git_add`+`git_commit` 在同一 assistant 响应中会并发执行，导致 git index 竞争。

**修复**：
- 文件：`crates/cncoder-core/src/agent.rs`（`step_execute` 函数，~行 3696-3706）
- 改动：在 layer-split 循环的条件中，将非并行工具也分到 `serial_calls`：
  ```rust
  // 现有逻辑只排除 task 工具
  if tc.function.name == "task" {
      serial_calls.push(tc);
  } else {
      concurrent_calls.push(tc);
  }
  
  // 修复后：非并行工具也走串行
  if tc.function.name == "task" || !registry.is_parallelizable(&tc.function.name) {
      serial_calls.push(tc);
  } else {
      concurrent_calls.push(tc);
  }
  ```
- 验证：编写测试验证两个 `git_commit` 调用串行执行

### 2. Git PR 创建工具

**新增工具**：`git_push`、`create_pull_request`

**文件**：
- `crates/cncoder-tools/src/registry.rs`：在 `git_blame` 后注册两个工具
- `crates/cncoder-tools/src/executor.rs`：添加 match arm + `execute_git_push` + `execute_create_pull_request` 函数

**实现**：
- `git_push`：`git push -u origin <branch>`，RiskLevel::High，`parallelizable=false`
- `create_pull_request`：先检测 `gh` CLI 是否可用，然后 `gh pr create --title <title> --body <body>`，解析返回的 PR URL
- 复用 `execute_git_add` 的参数解析和错误处理模式
- Windows 上使用 `CREATE_NO_WINDOW` flag

### 3. Git 高级操作工具

**新增工具**：`git_stash`、`git_checkout`、`git_merge`、`git_rebase`

**文件**：同上

**实现**：
- `git_stash`：action 枚举（push/pop/apply/drop/list），RiskLevel::Medium
- `git_checkout`：支持 `git checkout <branch>` 和 `git checkout -b <new_branch>`，RiskLevel::Medium
- `git_merge`：`git merge <branch>`，RiskLevel::High，冲突时原样输出冲突信息
- `git_rebase`：`git rebase <branch>`，RiskLevel::High
- 所有工具 `parallelizable=false`
- 验证分支名防止路径遍历（复用 `validate_plugin_name` 模式）

### 4. 代码诊断工具（LSP 轻量替代）

**新增工具**：`check_code`

**文件**：
- `crates/cncoder-tools/src/registry.rs`：注册 `check_code`
- `crates/cncoder-tools/src/executor.rs`：添加 `execute_check_code` 函数

**实现**：
- 复用 `post_edit::detect_project_type` 检测项目类型
- 按类型执行对应检查器并解析 JSON 输出：
  - Rust → `cargo check --message-format=json 2>&1`
  - TypeScript/JavaScript → `npx tsc --noEmit --pretty false`
  - Python → `python -m pyright --outputjson` 或 `ruff check --output-format=json`
  - Go → `go vet ./...`
- 返回结构化诊断列表：`[{file, line, severity, message}]`
- RiskLevel::Low，`parallelizable=true`（只读）
- 超时 60s

### 5. Auto-fix 循环

**问题**：`format_code` 函数存在于 `post_edit.rs` 但从未被调用；`auto_lint_after_edit` 只报告 lint 错误不自动修复。

**文件**：
- `crates/cncoder-core/src/agent.rs`：`AgentLoopConfig` 新增 `auto_fix_after_edit: bool`（默认 false）
- `crates/cncoder-core/src/post_edit.rs`：`run_post_edit_hooks` 增加自动修复逻辑

**实现**：
- 新增 `auto_fix_after_edit` 配置字段
- 在 `run_post_edit_hooks` 中，当 `auto_fix_after_edit` 为 true 时：
  1. 先调用 `format_code`（格式化）
  2. 再运行 `run_lint`（检查）
  3. 如果 lint 失败，再调用一次 `format_code` + `run_lint`（最多重试 2 次）
  4. 仍有错误则将残余错误作为反馈附加（现有行为）
- 确保 `format_code` 失败不掩盖 lint 结果

### 6. Docker 集成

**新增工具**：`docker_run`

**文件**：
- `crates/cncoder-tools/src/registry.rs`：注册 `docker_run`
- `crates/cncoder-tools/src/executor.rs`：添加 `execute_docker_run` 函数

**实现**：
- 先检测 Docker 可用性（`docker info`）
- 执行 `docker run --rm -v <cwd>:/workspace -w /workspace <image> <command>`
- 复用 `execute_run_command` 的流式输出/超时/`CREATE_NO_WINDOW` 管道
- Windows 路径转换：`E:\develop\cncoder` → `/e/develop/cncoder`
- RiskLevel::High，`parallelizable=false`
- 不自动拉取镜像（失败时返回引导信息）

## 验证方案

1. **质量门禁**：
   - `tsc --noEmit`（0 errors）
   - `vitest run`（全部通过）
   - `cargo clippy --workspace -- -D warnings`（0 warnings）
   - `cargo test --workspace`（全部通过）
   - `cargo check --workspace`（编译通过）

2. **功能验证**：
   - 并行修复：验证两个 `git_commit` 工具调用串行执行
   - Git PR：验证 `git_push` 和 `create_pull_request` 正确调用 git/gh
   - Git 高级操作：验证 stash/checkout/merge/rebase 各 action 正确执行
   - 代码诊断：验证 `check_code` 对 Rust/TS/Python 项目返回结构化诊断
   - Auto-fix：验证 `auto_fix_after_edit` 启用后 format→lint→re-lint 循环
   - Docker：验证 `docker_run` 在容器内执行命令并返回输出

3. **版本号**：0.1.21 → 0.1.22（所有 Cargo.toml + package.json + tauri.conf.json）

4. **构建**：`npm run tauri build` 生成安装包

5. **提交**：git commit
