---
name: mcp-builder
description: Use this skill when you need to design and build a high-quality MCP (Model Context Protocol) server that integrates external tools and data into AI assistants.
version: 1.0.0
tags:
  - mcp
  - integration
  - architecture
author: CnCoder
triggers:
  - 创建 MCP 服务器
  - mcp server
  - model context protocol
  - mcp 开发
---

# mcp-builder

创建高质量 MCP (Model Context Protocol) 服务器的指南。MCP 是连接 AI 助手与外部工具/数据源的标准化协议。本 skill 指导你设计、实现和测试符合 MCP 规范的服务器。

## 何时使用

- 需要让 AI 助手访问外部 API、数据库或服务
- 构建可复用的工具集供多个 AI 客户端使用
- 为 CnCoder 集成新的外部能力（如 Sentry、Jira、Linear 等）

## 设计原则

### 1. 为工作流构建，而非简单包装 API

**错误做法**：把 REST API 的每个端点原样暴露为一个 MCP 工具。

```
❌ get_users, get_user, create_user, update_user, delete_user,
   get_posts, get_post, create_post, update_post, delete_post ...
```

**正确做法**：围绕用户的真实工作流组织工具，组合多个 API 调用为一个有意义的操作。

```
✅ search_users_by_skill      # 搜索具备特定技能的用户（内部组合搜索+过滤）
✅ assign_reviewer_to_pr      # 把 PR 分配给评审者（内部组合查询用户+分配）
✅ get_my_action_items        # 获取我待办的所有事项（聚合多个数据源）
```

设计问题清单：
- 用户用这个 MCP 服务器要完成什么任务？
- 哪些 API 调用组合是高频的？能否封装为一个工具？
- 哪些 API 参数对用户无意义？能否自动填充或隐藏？

### 2. 优化有限上下文

AI 助手的上下文窗口有限，工具描述和返回值都会占用空间。

**工具数量**：一个 MCP 服务器建议不超过 10-15 个工具。超出则拆分为多个服务器。

**描述精炼**：
```
❌ "这个工具允许你通过传入用户ID来获取用户的详细信息，包括姓名、邮箱、角色等字段..."
✅ "获取指定用户的完整资料。输入: user_id。"
```

**返回值精简**：
- 只返回用户需要的信息，去掉内部字段（如 `internal_id`、`_meta`）
- 长列表支持分页，不要一次返回上千条
- 用结构化格式（JSON）而非大段文本

### 3. 可操作的错误消息

错误消息要告诉用户**怎么修**，而不只是**什么坏了**。

```
❌ Error: 401 Unauthorized
✅ 认证失败：API token 无效或已过期。请在配置中更新 SENTRY_AUTH_TOKEN。

❌ Error: validation failed
✅ 参数错误：project_slug 不能为空。请提供 Sentry 项目标识符（如 "my-app"）。
```

错误消息要素：
- 什么错了（现象）
- 为什么错（根因，如能判断）
- 怎么修（可操作的下一步）

### 4. 工具命名规范

- **动词 + 名词**：`create_issue`、`get_log_stream`、`search_docs`
- **小写下划线**：`list_deployments` 而非 `listDeployments`
- **避免缩写**：`configuration` 而非 `cfg`，除非缩写是通用约定（如 `pr`、`ci`）
- **一致的前缀**：同一资源的操作用相同前缀，如 `user_get` / `user_search` / `user_create`

## 实现指南

### 项目结构

```
my-mcp-server/
├── src/
│   ├── index.ts          # 入口，注册工具
│   ├── tools/            # 工具实现
│   │   ├── search.ts
│   │   └── create.ts
│   ├── api/              # 外部 API 客户端
│   │   └── client.ts
│   └── types.ts          # 类型定义
├── tests/
│   └── tools.test.ts
├── package.json
└── README.md
```

### 工具定义模板

```typescript
{
  name: "search_issues",
  description: "在项目中搜索匹配条件的 issue。支持按标题、状态、标签过滤。",
  inputSchema: {
    type: "object",
    properties: {
      project: {
        type: "string",
        description: "项目标识符，如 'my-app'"
      },
      query: {
        type: "string",
        description: "搜索关键词，匹配 issue 标题和描述"
      },
      status: {
        type: "string",
        enum: ["open", "closed", "all"],
        default: "open",
        description: "issue 状态过滤"
      }
    },
    required: ["project", "query"]
  }
}
```

### 输入验证

- 标记 `required` 字段
- 用 `enum` 约束枚举值
- 用 `pattern` 校验格式（如邮箱、URL）
- 提供合理的 `default` 值，减少用户输入

### 传输方式

- **stdio**：本地运行，适合 CLI 工具集成
- **HTTP/SSE**：远程服务，适合多客户端共享

CnCoder 支持通过配置文件注册 MCP 服务器：
```json
{
  "mcpServers": {
    "my-server": {
      "command": "node",
      "args": ["path/to/server/index.js"],
      "env": {
        "API_TOKEN": "..."
      }
    }
  }
}
```

## 测试与评估

### 单元测试

- 每个工具独立测试输入验证和输出格式
- Mock 外部 API，不依赖真实服务
- 测试错误场景（网络失败、认证过期、参数缺失）

### 集成测试

- 用真实 API（或本地 mock server）跑端到端流程
- 验证工具返回值能被 AI 正确理解

### 评估清单

- [ ] 工具数量合理（< 15 个）
- [ ] 每个工具描述 < 2 行，清晰说明用途
- [ ] 输入参数有验证和默认值
- [ ] 错误消息可操作
- [ ] 返回值精简，无内部字段泄漏
- [ ] 敏感信息（token）通过环境变量传入，不硬编码
- [ ] 有基本的单元测试覆盖

## 最佳实践

- **渐进式暴露**：核心工具少而精，高级功能通过参数扩展。
- **幂等设计**：查询类工具应无副作用，写入类工具支持重复调用。
- **缓存策略**：对不常变的数据（如项目列表）做适当缓存，减少 API 调用。
- **日志与可观测**：记录工具调用日志，方便排查问题。
- **版本管理**：工具签名变更要有迁移策略，避免破坏已集成的客户端。

## 常见陷阱

- 把整个 REST API 1:1 映射为 MCP 工具，工具爆炸
- 工具描述过长或过于技术化，AI 无法正确选择
- 错误消息只有错误码，用户不知道怎么修
- 返回原始 API 响应，包含大量无关字段，浪费上下文
- 把 API token 硬编码在代码里，而非用环境变量
- 没有测试，改动后不知道是否破坏了工具
