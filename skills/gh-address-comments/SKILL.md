---
name: gh-address-comments
description: 处理 GitHub PR 上的评审评论。拉取当前分支关联的 PR 评论，编号摘要后由用户选择要处理的条目，逐条应用修复并回复。适用于 code-review 完成后需要落实具体修改意见时。
version: 1.0.0
tags:
  - github
  - code-review
  - pr
author: CnCoder
triggers:
  - 处理 PR 评论
  - 评审意见
  - review comments
  - address comments
disable-model-invocation: true
---

# gh-address-comments

处理 GitHub PR 上的评审评论。拉取当前分支关联的 PR 评论，编号摘要后由用户选择要处理的条目，逐条应用修复。

## 前置条件

- 已安装 `gh` CLI 并完成认证（`gh auth status` 检查）
- 当前分支已关联 PR
- 有仓库的读写权限

## 工作流

### 1. 获取当前分支的 PR

```bash
# 查找当前分支关联的 PR
gh pr view --json number,title,url,state
```

如果当前分支没有关联 PR，提示用户指定 PR 编号或 URL。

### 2. 列出所有评审评论

拉取评审评论和 review 状态：

```bash
# 获取所有评审评论（含已解决/未解决状态）
gh pr view <PR_NUMBER> --json comments,reviews

# 也可以用 api 获取更详细的评论线程信息
gh api repos/:owner/:repo/pulls/<PR_NUMBER>/comments
```

区分两类评论：
- **行内评审评论**：针对具体代码行，需要重点处理
- **普通评论**：PR 级别的讨论，按需回应

### 3. 编号并摘要

把评论整理成编号列表，每条包含：

```
[#1] 文件: src/auth.rs:42  作者: @reviewer
     "这里建议用 Result 而不是 Option，因为失败需要携带错误信息"
     状态: 未解决

[#2] 文件: gui/src/App.tsx:88  作者: @reviewer2
     "这个 useEffect 缺少 cleanup，会导致内存泄漏"
     状态: 未解决
```

摘要原则：
- 提取评论的核心诉求，不要照抄原文
- 标注涉及的文件和行号，方便定位
- 标注评论状态（已解决/未解决/已回复）

### 4. 用户选择要处理的

用 `ask_user` 工具让用户选择：

```
请选择要处理的评论编号（多选，逗号分隔）：
1, 2, 3 ... 或 all（全部）或 done（退出）
```

用户选择后，逐条进入修复流程。

### 5. 应用修复

对每条选中的评论：

1. **理解诉求**：`read_file` / `read_file_lines` 查看评论涉及的代码上下文
2. **判断合理性**：如果评论合理则修复；如果认为不需要改，准备回复说明理由
3. **实施修复**：`edit_file` 修改代码
4. **回复评论**：

```bash
# 回复行内评论（保持线程）
gh api repos/:owner/:repo/pulls/<PR_NUMBER>/comments \
  --method POST \
  -f body="已修复，见 commit <SHA>" \
  -F in_reply_to=<COMMENT_ID>
```

5. **提交改动**：`git_commit` 并在 commit message 中引用 PR 编号

### 6. 收尾

- 确认所有选中的评论都已处理
- 列出已修复和已回复但未改代码的条目
- 提示用户 push 改动：`git_push`

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 查看 PR 信息 | `run_command`（`gh pr view ...`） |
| 拉取评论 | `run_command`（`gh pr view --json comments` 或 `gh api ...`） |
| 阅读代码上下文 | `read_file` / `read_file_lines` |
| 修改代码 | `edit_file` |
| 回复评论 | `run_command`（`gh api ... --method POST`） |
| 提交改动 | `git_commit` |
| 让用户选择 | `ask_user` |

## 最佳实践

- **逐条处理**：一次只处理一条评论，避免改动混杂。
- **保持线程**：回复行内评论时用 `in_reply_to`，不要新开顶级评论。
- **回复要具体**：不要只说"已修复"，说明怎么改的、为什么这样改。
- **合理拒绝**：如果评论不合理，礼貌解释原因，不要默认全盘接受。
- **批量提交**：多条评论的修复可以合并到一个 commit，但 commit message 要列明处理的评论编号。

## 常见陷阱

- 忘记检查 `gh auth status`，命令失败后才发现未认证
- 回复评论时新开线程而非 reply，导致讨论碎片化
- 只改代码不回复评论，评审者不知道已处理
- 忽略已解决（resolved）的评论，重复处理已完成项
