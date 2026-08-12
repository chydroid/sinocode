---
name: gh-fix-ci
description: 检查 GitHub PR 的 CI 检查状态，拉取失败的 GitHub Actions 日志，摘要失败上下文，制定修复计划并实施。适用于 CI checks 失败、Actions 报错或需要诊断构建/测试失败时。
version: 1.0.0
tags:
  - github
  - ci
  - debugging
author: CnCoder
triggers:
  - CI 失败
  - 修复 CI
  - fix ci
  - actions 失败
  - checks failed
disable-model-invocation: true
---

# gh-fix-ci

检查 GitHub PR 的 CI 检查状态，拉取失败的 GitHub Actions 日志，摘要失败上下文，制定修复计划并实施。

## 前置条件

- 已安装 `gh` CLI 并完成认证
- 当前分支已关联 PR
- CI 失败的检查项使用的是 GitHub Actions（其他 CI 需手动查日志）

## 工作流

### 1. 检查 CI 状态

```bash
# 查看当前分支 PR 的检查状态
gh pr checks <PR_NUMBER>

# 或查看当前分支的检查
gh pr checks
```

输出会列出每个 check 的名称和状态（pass/fail/pending/skip）。

重点关注 `fail` 和 `error` 状态的检查。`pending` 的可以等待，`pass` 的跳过。

### 2. 拉取失败日志

对每个失败的检查，拉取日志：

```bash
# 获取失败的 run ID
gh run list --status failure --branch <BRANCH_NAME> --limit 5

# 查看具体 run 的详情
gh run view <RUN_ID>

# 下载失败 job 的日志
gh run view <RUN_ID> --log-failed

# 或下载完整日志到本地
gh run download <RUN_ID> --log
```

日志可能很长，重点提取：
- 失败步骤的名称
- 错误信息和堆栈
- 失败前的最后几步输出（定位上下文）

### 3. 摘要失败上下文

把日志中的关键信息提炼成摘要：

```
## CI 失败摘要

### 失败 1: test (ubuntu-latest)
- 步骤: Run tests
- 错误: thread 'auth_test::test_login' panicked at 'assertion failed: result.is_ok()'
- 文件: crates/cncoder-core/tests/integration/agent_test.rs:142
- 上下文: 测试期望登录成功，但返回了 Err("invalid token")

### 失败 2: lint (windows-latest)
- 步骤: cargo clippy
- 错误: warning: unused variable: `ctx`
- 文件: src/handlers/tools.rs:88
```

### 4. 制定修复计划

基于失败摘要，判断：

- **真实 Bug**：测试失败说明代码逻辑有问题 → 需要修复代码
- **环境差异**：只在某个 OS 失败 → 可能是路径/权限/平台特定问题
- **测试本身的问题**：测试断言过严或依赖外部状态 → 修复测试
- **Lint/格式**：clippy/rustfmt 报错 → 按提示修正
- **依赖问题**：依赖版本冲突或下载失败 → 更新 Cargo.lock 或缓存

用 `todo_write` 记录修复步骤，按优先级排序。

### 5. 实施修复

1. `read_file` / `read_file_lines` 查看失败涉及的源码
2. `edit_file` 实施修复
3. 本地验证：
   ```bash
   # 复现 CI 的测试命令
   run_command: cargo test <test_name>
   run_command: cargo clippy --all-targets -- -D warnings
   run_command: cargo fmt --check
   ```
4. `git_commit` 提交修复
5. `git_push` 推送，触发 CI 重跑

### 6. 验证 CI 通过

```bash
# 等待并查看新的检查状态
gh pr checks <PR_NUMBER> --watch
```

如果仍有失败，回到步骤 2 继续处理。

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 查看检查状态 | `run_command`（`gh pr checks`） |
| 拉取日志 | `run_command`（`gh run view --log-failed`） |
| 阅读源码 | `read_file` / `read_file_lines` |
| 修改代码 | `edit_file` |
| 本地测试 | `run_command`（`cargo test` / `npm test`） |
| 提交修复 | `git_commit` |
| 推送触发 CI | `git_push` |
| 监控 CI 结果 | `run_command`（`gh pr checks --watch`） |

## 最佳实践

- **先看日志再动手**：不要靠猜，先拉日志确认失败原因。
- **本地复现**：尽量在本地用相同命令复现失败，快速迭代，避免反复 push 等 CI。
- **区分真实失败和 flaky**：如果测试偶尔失败，可能是 flaky test，重跑确认。
- **修复要彻底**：不要只让测试通过，要理解根因。
- **一次修一个**：多个失败逐个修复，每个独立提交，便于定位。

## 常见陷阱

- 只看错误最后一行，忽略上下文中的真正原因
- 修改测试断言让测试"通过"，而非修复真实 bug
- 忘记本地验证直接 push，浪费 CI 资源
- 忽略平台差异（如路径分隔符、换行符），导致只在部分平台失败
- 日志过长时遗漏关键错误行
