# CnCoder

> 🚀 **CnCoder** — 中国人的编码神器
>
> AI 开发框架，支持 GUI 与 CLI 双界面，兼容 Claude Code 插件生态与 MCP 协议。

🟢 **Stable** | 当前版本 `1.0.194`

## 主要特性

- **多模型适配**：OpenAI / Anthropic / DeepSeek / 通义千问 / 智谱 / 文心 / MiMo / Ollama / LM Studio / 自定义 OpenAI & Anthropic 端点；支持国内模型开箱即用
- **Agent Loop 状态机**：4 层上下文压缩管线、检查点/回退、超时熔断、自动重试与指数退避
- **工具系统**：60+ 内置工具（file 操作 / git / bash / 代码执行 / 符号检索 / MCP 等）+ MCP 客户端 + BM25 工具检索
- **Git 写操作**：`git_add` 暂存、`git_commit` 提交、`git_blame` 查看文件历史
- **行级与批量编辑**：`insert_at_line`、`replace_lines`、`multi_edit`、`syntax_aware_edit`、`undo_edit`，支持多文件原子编辑事务
- **@ 引用上下文**：`@file:path` / `@symbol:name` / `@docs:keyword` / `@url:url`，进入上下文前自动展开
- **精确 Token 计数**：词级别 BPE 模拟，ASCII 按词分组、CJK 每字符 1.5 token
- **Repository Map**：自动扫描项目符号树（函数/类/结构体），为模型提供全局上下文
- **安全沙箱**：域名白名单（防 SSRF）、路径防穿越、命令白名单、文件系统隔离与审计日志
- **插件生态**：兼容 Claude Code 的 Skills / Hooks / Subagents / Slash Commands（`.claude/`、`.mcp.json`、`AGENTS.md`）
- **子代理系统**：最多 7 个并行子代理，支持 3 层嵌套派生，每个子代理拥有独立上下文、MCP 实例和权限
- **MCP 健康检查**：调用 MCP 工具前自动检查服务器可用性，避免无效调用
- **原子批量编辑**：`multi_edit` 重构，支持先定位后应用的安全编辑策略
- **GUI 消息队列**：发送队列支持排队消息，停止功能独立至标签右键菜单
- **补充消息 steering**：Agent 运行中可连续发多条补充消息，在任务内安全点实时 follow-up，输入框上方面板显示排队中/已发送状态
- **会话持久化**：JSON 权威源 + SQLite 元数据索引，支持断线重连与跨会话历史
- **CLI**：TUI 全屏交互、Headless 模式（CI/CD）、MCP Server 模式、rustyline Tab 补全
- **GUI 桌面应用**：Tauri + React + Monaco Editor，含文件树、Diff 审查、终端、内联补全、会话历史
- **Dreaming 引擎**：空闲时从会话中自动提取长期记忆

## 快速开始

### 前置依赖

- Rust toolchain（stable，见 [rust-toolchain.toml](rust-toolchain.toml)）
- Node.js 18+ 与 npm（仅 GUI 需要）

### 从源码构建

```bash
git clone https://gitee.com/chydroid/cncoder.git
cd cncoder

# CLI 与所有 crate
cargo build --workspace

# GUI（前端 + Tauri 后端），产物在 target/release/bundle/
cd gui && npm install && npm run tauri build
```

### 运行

```bash
# CLI 交互模式
cargo run -p cncoder-cli

# CLI 单次执行（Headless）
cargo run -p cncoder-cli -- -p "解释 src/main.rs"

# 恢复上次会话
cargo run -p cncoder-cli -- --resume last

# GUI 开发模式
cd gui && npm run tauri dev
```

### 安装包

每个稳定版本会发布 `CnCoder_<version>_x64-setup.exe` 安装包，可从 [Releases](https://gitee.com/chydroid/cncoder/releases) 页下载安装。

### 测试

```bash
# 全部 Rust 测试
cargo test --workspace --lib

# Lint（严格模式）
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查
cd gui && npx tsc --noEmit
```

## CLI 命令速查

| 子命令 | 说明 |
|--------|------|
| `config` | 配置管理（模型、API Key、权限等） |
| `plugin` | 插件管理（Skills / MCP / Commands） |
| `session` | 会话管理（list / preview / delete / export） |
| `doctor` | 环境诊断 |
| `models` | 列出可用模型 |
| `tools` | 列出已注册工具 |
| `version` | 版本信息 |
| `completions <shell>` | 生成 Shell 补全脚本 |

交互模式支持 35+ 内置斜杠命令（`/help` 查看），并兼容 `.claude/commands/*.md` 自定义命令。

## 兼容性

- **Claude Code**：兼容 `.claude/skills/<name>/SKILL.md`、`.claude/commands/*.md`、`.claude/hooks/hooks.json`、`AGENTS.md`
- **MCP**：兼容 `.mcp.json`（`mcpServers` 字段）与 `.cncoder/mcp.json`；可作为 MCP Server 通过 stdio 暴露工具
- **模型 API**：兼容 OpenAI / Anthropic 协议；本地模型通过 Ollama / LM Studio 接入

## 文档

- [开发文档](DEVELOPMENT.md) — 项目结构、质量指标、开发路线图
- [架构设计](ARCHITECTURE.md) — 模块划分与内部设计
- [贡献指南](CONTRIBUTING.md) — 如何参与贡献
- [变更历史](CHANGELOG.md) — 各版本更新记录
- [问题模板](BUG_REPORT.md) — 提交 Bug 报告

## 许可证

[Apache License 2.0](LICENSE)