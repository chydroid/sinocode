---
name: sentry-triage
description: Use this skill when you need to diagnose a Sentry error issue by fetching details, events, breadcrumbs, and suspect commits, then map stack frames to local source code and propose a fix.
version: 1.0.0
tags:
  - sentry
  - debugging
  - error-triage
author: CnCoder
triggers:
  - sentry 错误
  - 诊断 sentry
  - error triage
  - 线上错误
  - sentry issue
---

# sentry-triage

诊断 Sentry 错误问题。拉取问题详情、事件、面包屑、可疑提交，将堆栈帧映射到本地源代码，直接提出修复方案。

## 前置条件

- 拥有 Sentry 项目的访问权限
- 已配置 Sentry API token（通过环境变量 `SENTRY_AUTH_TOKEN` 或 `SENTRY_TOKEN`）
- 知道 Sentry 组织名和项目名（或 issue URL/ID）

## 工作流

### 1. 获取问题详情

从 issue URL 或 ID 开始：

```bash
# 从 issue URL 提取组织、项目和 issue ID
# 格式: https://sentry.io/organizations/<ORG>/issues/<ISSUE_ID>/

# 获取 issue 详情
curl -s -H "Authorization: Bearer $SENTRY_AUTH_TOKEN" \
  "https://sentry.io/api/0/issues/<ISSUE_ID>/"
```

关键字段：
- `title`：错误标题
- `culprit`：可疑的文件/函数
- `metadata.value`：错误消息
- `first_seen` / `last_seen`：首次和最近出现时间
- `count`：发生次数
- `level`：错误级别

用 `run_command` 执行 curl，或用 `http_request` 工具直接调用 API。

### 2. 拉取事件和堆栈

获取最近的事件详情（含完整堆栈）：

```bash
# 获取 issue 的事件列表
curl -s -H "Authorization: Bearer $SENTRY_AUTH_TOKEN" \
  "https://sentry.io/api/0/issues/<ISSUE_ID>/events/?per_page=5"

# 获取单个事件的完整详情（含堆栈、上下文）
curl -s -H "Authorization: Bearer $SENTRY_AUTH_TOKEN" \
  "https://sentry.io/api/0/events/<EVENT_ID>/"
```

从事件中提取：
- **exception 堆栈**：错误发生的调用链，每帧包含文件名、行号、函数名
- **上下文变量**：出错时的局部变量值
- **请求信息**：URL、method、headers（脱敏后）

### 3. 获取面包屑（Breadcrumbs）

面包屑记录了错误发生前的事件序列，是定位触发条件的关键：

```bash
# 事件详情中已包含 breadcrumbs
# 或单独查询
curl -s -H "Authorization: Bearer $SENTRY_AUTH_TOKEN" \
  "https://sentry.io/api/0/issues/<ISSUE_ID>/events/<EVENT_ID>/json/"
```

关注：
- 错误前最后几个用户操作（点击、导航）
- 最后几次 API 调用
- 最近的日志输出

### 4. 获取可疑提交

Sentry 的 commit tracking 能关联导致错误的提交：

```bash
# 获取 issue 关联的可疑提交
curl -s -H "Authorization: Bearer $SENTRY_AUTH_TOKEN" \
  "https://sentry.io/api/0/organizations/<ORG>/issues/<ISSUE_ID>/commits/"
```

如果关联了提交，用 `git_show` 查看这些提交的 diff，理解最近改了什么。

### 5. 映射堆栈到本地源码

这是诊断的核心步骤。把 Sentry 的堆栈帧映射到本地代码：

1. 从堆栈提取帧信息：
   ```
   frame: src/handlers/tools.rs:145 in cncoder_tools::executor::execute_run_command
   ```

2. 定位本地文件：
   - `read_file_lines`：精确读取报错行附近的代码（前后各 20 行）
   - 如果文件路径不匹配（如 release 构建路径不同），用 `search_files` 按文件名查找

3. 结合堆栈上下文逐帧分析：
   - 顶部帧：错误发生点，重点分析
   - 中间帧：调用链，理解如何走到错误点
   - 底部帧：入口点，了解触发场景

4. 检查相关变量值：
   - 事件中的 `context` 字段记录了出错时的变量值
   - 用这些值验证你的假设

### 6. 提出修复方案

基于诊断结果，给出具体的修复方案：

```
## 诊断结论

### 根因
<错误发生的根本原因，结合堆栈和变量值分析>

### 触发条件
<什么场景下会触发，为什么之前没发现>

### 修复方案
<具体的代码修改建议，精确到文件和行号>

### 验证方法
<如何验证修复有效，建议的测试用例>
```

如果需要直接实施修复：
1. `edit_file` 修改代码
2. `run_command` 运行相关测试
3. `git_commit` 提交修复

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 调用 Sentry API | `run_command`（curl）或 `http_request` |
| 读取源码上下文 | `read_file_lines`（精确到行号） |
| 查找文件 | `search_files` |
| 搜索相关代码模式 | `search_content` |
| 查看 commit diff | `git_show` |
| 修复代码 | `edit_file` |
| 运行测试验证 | `run_command` |

## 最佳实践

- **先看堆栈顶帧**：最顶部的帧通常是错误发生点，优先分析。
- **关注变量值**：堆栈中的变量值能区分"代码 bug"和"数据 bug"。
- **对比正常路径**：如果不确定某段逻辑是否异常，搜索类似的正常实现做对比。
- **检查最近变更**：如果 issue 是新出现的，重点看最近的相关 commit。
- **标注环境差异**：注意错误是否只在特定平台/版本出现。

## 常见陷阱

- 只看错误消息不看堆栈，错过真正的错误位置
- 忽略面包屑，无法复现触发条件
- 堆栈帧的行号对应的是 release 构建，与本地代码行号有偏差（如经过 macro 展开）
- 忽略环境差异（如生产环境的配置与开发环境不同）
- 修复了症状而非根因，同类错误以其他形式再次出现
