---
name: skill-creator
description: 创建或改进 CnCoder skill 的指南。确保遵循结构规范、最佳实践和常见陷阱。适用于需要编写新 skill、改进现有 skill 或了解 skill 系统架构时。
version: 1.0.0
tags:
  - meta
  - skill
  - authoring
author: CnCoder
triggers:
  - 创建 skill
  - skill creator
  - 编写 skill
  - 技能开发
disable_model_invocation: true
---

# skill-creator

创建有效 CnCoder skill 的指南。Skill 是按需加载的工作流知识，描述"何时使用我"和"如何完成特定任务"。本 skill 指导你编写符合规范的 SKILL.md。

## Skill 的核心原则

### 1. 简洁优先

Skill 是给 AI 看的工作流指南，不是给人看的文档。

- **描述符常驻上下文**：frontmatter 中的 `description` 会一直占用上下文，必须精简为一句话。
- **正文按需加载**：只有触发时才加载完整内容，但仍应避免冗余。
- **每段话都要回答"所以呢"**：如果删掉某段不影响 AI 执行任务，就删掉。

```
❌ "在本节中，我们将详细探讨如何通过一系列步骤来完成代码审查..."
✅ "## 代码审查步骤
    1. ... 2. ... 3. ..."
```

### 2. 适当的自由度

Skill 不是死脚本，而是工作流框架。要平衡"明确指引"和"灵活判断"：

- **流程要明确**：步骤顺序、检查点、工具选择要具体。
- **判断要留白**：不规定每个细节，让 AI 根据实际情况决策。

```
❌ "第一步必须调用 read_file 读取 package.json，第二步必须..."
✅ "1. 理解项目结构：阅读配置文件（package.json / Cargo.toml）确定技术栈和依赖"
```

### 3. 工具导向

Skill 的每一步都应该能映射到具体的工具调用。避免抽象描述。

```
❌ "检查代码质量"
✅ "用 `search_content` 搜索常见的代码异味模式（unwrap、clone、todo）"
```

## 结构规范

### 目录结构

```
skills/
└── my-skill/
    ├── SKILL.md            # 必需，skill 定义
    ├── reference.md        # 可选，详细参考资料
    └── scripts/
        └── helper.sh       # 可选，确定性脚本
```

### SKILL.md 格式

```markdown
---
name: my-skill
description: Use this skill when <触发条件，一句话描述何时使用>.
version: 1.0.0
tags:
  - <分类标签>
author: <作者>
triggers:
  - <触发关键词>
---

# my-skill

<一段话简介：这个 skill 做什么，为什么需要它>

## 何时使用

- <场景1>
- <场景2>

## 工作流

### 1. <步骤名>
<步骤说明，含工具调用建议>

### 2. <步骤名>
...

## 工具使用要点

| 场景 | 工具 |
|------|------|
| <场景> | <工具名> |

## 最佳实践

- <实践1>
- <实践2>

## 常见陷阱

- <陷阱1>
- <陷阱2>
```

### Frontmatter 字段说明

| 字段 | 必需 | 说明 |
|------|------|------|
| `name` | 是 | skill 唯一标识，小写连字符（如 `create-plan`） |
| `description` | 是 | 一句话描述何时使用，面向人和 AI 双目标。用户触发的 skill 用人类可读的描述，AI 触发的 skill 包含触发措辞 |
| `version` | 否 | 语义化版本号，默认 `1.0.0` |
| `tags` | 否 | 分类标签，便于检索 |
| `triggers` | 否 | 触发关键词列表，用户输入匹配时建议该 skill |
| `author` | 否 | 作者标识 |
| `disable-model-invocation` | 否 | 设为 true 则禁止 AI 自动调用（有副作用的 skill 应设为 true） |
| `argument-hint` | 否 | 用户调用时的参数提示，如 `"版本范围或标签"` |

### 正文写作要求

- **标题用 `##`**：正文从一级标题 `#` 开始，章节用 `##`，子章节用 `###`
- **工具名用反引号**：如 `read_file`、`search_content`
- **代码示例用代码块**：标注语言（```bash / ```typescript）
- **避免 HTML**：纯 markdown，不嵌入 HTML 标签

## CnCoder 工具参考

编写 skill 时，按需引用以下工具：

| 类别 | 工具名 | 用途 |
|------|--------|------|
| 文件读取 | `read_file`, `read_file_lines` | 读取文件内容/指定行 |
| 文件写入 | `write_file`, `edit_file`, `multi_edit` | 创建/编辑文件 |
| 文件管理 | `move_file`, `copy_file`, `delete_file` | 文件操作 |
| 搜索 | `search_content`, `search_files` | 内容搜索/文件名匹配 |
| 目录 | `list_directory`, `create_directory` | 目录列举/创建 |
| 执行 | `run_command` | 执行 shell 命令 |
| Git | `git_log`, `git_diff`, `git_show`, `git_commit` | Git 操作 |
| 任务 | `todo_write` | 任务列表管理 |
| 协作 | `ask_user` | 向用户提问 |
| 子代理 | `task` | 委派子任务 |
| Web | `web_search`, `web_fetch` | 网络检索 |

## 最佳实践

### Description 写法

Description 是 skill 最重要的部分——它决定 AI 是否会在正确时机选择这个 skill。

```
# User-invoked skill（disable-model-invocation: true）
✅ "从 git 提交历史自动生成面向用户的变更日志。适用于用户要求生成 release notes 时。"

# Model-invoked skill（默认）
✅ "面向棘手缺陷和性能回退的诊断循环。适用于用户说 'diagnose' / 'debug this'，或报告某些东西 broken、throwing、failing、slow 时。"

❌ "This skill helps with planning."  （太模糊）
❌ "A comprehensive guide to..."  （太啰嗦）
```

Description 三要素：
1. **何时使用**（when）：触发场景
2. **做什么**（what）：核心动作
3. **关键约束**（可选）：范围限定

两种类型区分：
- **User-invoked**：description 面向人类，简洁说明"有什么用"
- **Model-invoked**：description 面向 AI，包含丰富的触发措辞（如 "diagnose"、"debug"、"broken"）

### 正文组织

- **按执行顺序组织**：工作流步骤按实际执行顺序排列。
- **每步可独立验证**：步骤之间有清晰的检查点。
- **表格优于段落**：工具映射、字段说明用表格更清晰。
- **示例代码要可运行**：不要写伪代码，写能直接执行的命令。

### Trigger 关键词

选择用户实际会输入的词：
```
✅ triggers: [制定计划, plan mode, 执行计划, 怎么实现]
❌ triggers: [plan, p, 计划制定执行流程]  （不自然）
```

## 常见陷阱

### 1. Description 太长或太模糊

```
❌ description: 这是一个用于处理各种代码相关任务的综合性 skill，包括但不限于代码审查、重构建议、最佳实践分析...
```

问题：AI 无法判断何时该用，何时不该用。保持一句话，聚焦一个场景。

### 2. 正文堆砌废话

```
❌ "在软件开发的过程中，代码审查是一个非常重要的环节。通过代码审查，我们可以发现潜在的问题..."
```

问题：AI 不需要被说服代码审查很重要。直接给步骤。

### 3. 工具名错误

```
❌ "用 Bash 工具执行命令"   （CnCoder 用 run_command）
❌ "用 Read 工具读取文件"   （CnCoder 用 read_file）
```

问题：AI 按错误工具名调用会失败。用 CnCoder 的实际工具名。

### 4. 步骤过于死板

```
❌ "第一步执行 git status，第二步执行 git diff，第三步执行 git log --oneline -5"
```

问题：把 AI 当脚本执行器。应该描述目标，让 AI 选择工具。

### 5. 混入与人无关的内容

```
❌ "请用户耐心等待..." / "建议团队建立代码审查文化..."
```

问题：Skill 是 AI 的工作指南，不是给团队的流程文档。聚焦 AI 能做的事。
