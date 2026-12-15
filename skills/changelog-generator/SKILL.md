---
name: changelog-generator
description: 从 git 提交历史自动生成面向用户的变更日志。适用于用户要求生成 release notes、发布说明，或总结某段时间内的改动时。
version: 1.0.0
tags:
  - git
  - documentation
  - release
author: SinoCode
triggers:
  - 生成变更日志
  - changelog
  - release notes
  - 发布说明
disable-model-invocation: true
argument-hint: "版本范围或标签（如 v1.0.0..v1.0.1）"
---

# changelog-generator

从 git 提交历史自动生成面向用户的变更日志。把技术性的 commit message 翻译成用户能看懂的发布说明。

## 何时使用

- 准备发版，需要生成 release notes
- 用户要求总结某段时间内的改动
- 需要把内部开发历史转化为对外公告

## 工作流

### 1. 扫描 git 历史

确定变更范围：

```
# 两个版本之间的提交
git_log --from=<last_tag> --to=<current_ref>

# 或指定时间范围
git_log --since="2025-01-01" --until="2025-02-01"
```

用 `git_log` 工具拉取提交列表。如果需要看具体改动，用 `git_show` 查看单个 commit 的 diff。

同时拉取版本标签，确定起止点：
```
run_command: git tag --sort=-creatordate | head -n 5
```

### 2. 分类

把提交按以下类别归类（遵循 Keep a Changelog 规范）：

| 类别 | 说明 | 识别线索 |
|------|------|----------|
| 🚀 新功能 | 用户能感知的新能力 | `feat:`、`add:`、新增模块/命令 |
| 🔧 改进 | 已有功能的优化 | `refactor:`、`perf:`、`optimize:`、UI 调整 |
| 🐛 修复 | Bug 修复 | `fix:`、`bugfix:`、`patch:` |
| ⚠️ 破坏性变更 | 需要用户适配的改动 | `BREAKING:`、API 删除/重命名、配置格式变更 |
| 🔒 安全 | 安全相关修复 | `security:`、`CVE`、权限/认证相关 |

忽略的类别（不写入用户 changelog）：
- 纯内部重构（无外部影响）
- CI/构建脚本调整
- 测试补充
- 文档拼写修正

### 3. 翻译技术术语

把开发者视角的 commit message 转化为用户视角：

| 技术描述（原） | 用户描述（翻译后） |
|----------------|---------------------|
| `refactor: extract auth module from session.rs` | 重构认证模块，提升会话处理稳定性 |
| `feat: add --stream flag to run_command` | 新增命令流式输出模式 |
| `fix: handle None in context_rebuilder line 142` | 修复特定场景下会话上下文重建崩溃的问题 |
| `perf: cache token_counter results` | 优化长对话的响应速度 |

翻译原则：
- **说效果，不说实现**：用户关心"能做什么/不再崩溃"，不关心内部怎么改
- **去编号**：去掉 issue/PR 编号、文件名、行号
- **合并同类**：多个相关 commit 合并为一条
- **保留关键信息**：破坏性变更必须说明用户需要做什么

### 4. 格式化输出

标准输出格式：

```markdown
# v<版本号> - <日期>

## 🚀 新功能
- <条目1>
- <条目2>

## 🔧 改进
- <条目>

## 🐛 修复
- <条目>

## ⚠️ 破坏性变更
- <条目及迁移指南>

## 🔒 安全
- <条目>
```

如果某类别无内容，整段省略，不要留空标题。

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 拉取提交列表 | `git_log` |
| 查看 commit 详情 | `git_show` |
| 查看文件级变更 | `git_diff` |
| 获取标签列表 | `run_command`（`git tag ...`） |
| 写入 CHANGELOG.md | `edit_file`（content 整体写入，或 old_str/new_str 局部编辑） |

## 最佳实践

- **以用户语言输出**：项目是中文项目就输出中文，国际项目输出英文。
- **突出破坏性变更**：放在显眼位置，附迁移步骤。
- **关联版本号**：每条 changelog 对应明确的版本标签。
- **保持条目精炼**：每条不超过两行，细节链接到 PR/issue。
- **区分内部与外部**：开发者关心的 commit history ≠ 用户关心的 changelog。

## 常见陷阱

- 把所有 commit 原样罗列，没有翻译和合并
- 混入纯技术细节（如"将 HashMap 改为 BTreeMap"）
- 遗漏破坏性变更，用户升级后才发现不兼容
- 忽略合并提交（merge commit），漏掉分支上的功能
