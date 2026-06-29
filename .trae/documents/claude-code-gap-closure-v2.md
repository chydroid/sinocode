# Claude Code 对照差距闭环 v2

> 生成时间：2026-06-29
> 基线版本：0.1.11-alpha → 目标版本：0.1.12-alpha

## 一、对照分析结论

经全维度调研，CnCoder 在 10 大核心维度（斜杠命令、工具系统、MCP、子代理、Hooks、权限模型、上下文管理、配置系统、Skills、会话管理）均已对标 Claude Code 实现完整功能。本轮聚焦于**交互式管理命令缺失**与**兼容性细节差距**两个层面的 8 项可实施提升。

## 二、差距清单与提升计划

### 阶段一：交互式管理斜杠命令（核心差距）

| # | 差距 | 现状 | 目标 |
|---|------|------|------|
| 1 | `/permissions` 命令 | 缺失，仅 `--permission-mode` 启动参数 | REPL 内查看/添加/删除 allow/deny/ask 规则 |
| 2 | `/memory` 命令 | 缺失，记忆文件只能手工编辑 | REPL 内查看路径、打开编辑器、显示摘要 |
| 3 | `/hooks` 命令 | 缺失 | REPL 内按事件分组列出已配置 hooks |
| 4 | `/mcp` 命令 | 缺失，仅启动时读配置 | REPL 内 list/add/remove MCP 服务器 |

### 阶段二：兼容性增强

| # | 差距 | 现状 | 目标 |
|---|------|------|------|
| 5 | `.gitignore` 解析 | 部分（仅硬编码目录） | 文件搜索工具尊重项目 .gitignore |
| 6 | `SessionEnd` 事件别名 | 缺失（只有 SessionStop） | 解析 "SessionEnd" 字符串作为 SessionStop 别名 |
| 7 | Claude Code 兼容环境变量 | 缺失 | 支持 `CLAUDE_CODE_HIDE_ACCOUNT_INFO` 等 |
| 8 | `.claude/settings.json` permissions | 部分（仅 hooks 字段） | 加载 permissions/env 字段合并到配置 |

## 三、实施细节

### 1. `/permissions [list|add|remove|clear] [allow|deny|ask] <rule>`

- 无参数：显示当前 allow/deny/ask 三列表
- `add allow Bash(git push:*)`：追加规则并持久化
- `remove deny Write(.env)`：移除匹配规则
- `clear allow`：清空指定列表
- 持久化到 `~/.cncoder/config.toml` 的 `[agent.tool_permissions]`

### 2. `/memory [show|open|path]`

- 无参数或 `show`：显示已加载记忆文件路径列表 + 各文件大小
- `open`：用 `$EDITOR`（回退 notepad）打开项目根 CNCODER.md
- `path`：仅打印路径

### 3. `/hooks [list|event <EventName>]`

- 无参数或 `list`：按 13 个事件分组显示已配置 hooks（类型/命令/matcher）
- `event PreToolUse`：只显示指定事件的 hooks

### 4. `/mcp [list|add|remove] [name] [command] [args...]`

- `list`：显示已加载 MCP 服务器名、传输类型、连接状态、工具数
- `add <name> <command> [args...]`：写入 `.mcp.json` 并热加载
- `remove <name>`：从 `.mcp.json` 移除并热加载

### 5. `.gitignore` 解析

- 新增 `crates/cncoder-tools/src/gitignore.rs`：解析 .gitignore 文件为 Glob 规则集
- `executor.rs` 的 `should_skip_path` 增加项目 .gitignore 规则匹配
- 支持 `!` 取反、`**` 递归、目录尾部 `/`

### 6. SessionEnd 别名

- `hooks.rs` 的 `HookEvent::from_str` 增加 `"SessionEnd" => SessionStop`

### 7. 环境变量兼容

- `CLAUDE_CODE_HIDE_ACCOUNT_INFO`：隐藏账户信息显示
- `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`：禁用非必要网络
- `MAX_THINKING_TOKENS`：思考预算上限

### 8. settings.json permissions 兼容

- `config.rs` 加载 `.claude/settings.json` 的 `permissions.allow/deny/ask` 数组
- 合并到 `PermissionRules`（settings.json 优先级低于 config.toml）

## 四、验证标准

- `cargo clippy -- -D warnings`：0 警告
- `cargo test`：全量通过
- `tsc --noEmit`：0 错误
- 11 个文件版本号统一为 0.1.12-alpha
- Git 提交并推送 Gitee
