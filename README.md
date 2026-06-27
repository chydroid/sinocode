# CnCoder

> 🚀 **CnCoder** - 中国人的编码神器
>
> AI 开发框架，支持 GUI 和 CLI 双界面，完全兼容 Claude Code 插件生态与 MCP 协议。

## 项目状态

🟡 **Alpha** | 版本 `0.1.6-alpha`

核心引擎已稳定，覆盖 Agent Loop、上下文管理、工具系统、安全沙箱、插件生态与桌面 GUI。当前阶段以稳定性打磨与生态兼容为主。

## 主要特性

- **多模型适配**：OpenAI / Anthropic / DeepSeek / 通义千问 / 智谱 / 文心 / MiMo / Ollama / LM Studio / 自定义 OpenAI & Anthropic 端点
- **Agent Loop 状态机**：4 层上下文压缩管线、检查点/回退、连续超时熔断、自动重试与指数退避
- **工具系统**：内置工具（read/write/edit/grep/glob/bash 等）+ MCP 客户端 + BM25 工具检索
- **安全沙箱**：域名白名单（防 SSRF）、路径归一化（防穿越）、命令白名单、文件系统隔离、审计日志、macOS seatbelt
- **插件生态**：兼容 Claude Code 的 Skills / Hooks / Subagents / Slash Commands，支持 `.claude/skills/`、`.claude/commands/`、`.mcp.json`、`AGENTS.md`
- **会话持久化**：JSON 权威源 + SQLite 元数据索引，支持断线重连（SSE `Last-Event-ID`）、`--resume last`、跨会话历史
- **CLI 体验**：rustyline Tab 补全、TUI 全屏交互、Headless 模式（CI/CD）、MCP Server 模式
- **GUI 桌面应用**：Tauri + React 18 + Monaco Editor，含文件树、Diff 审查、终端、内联补全、会话历史
- **Dreaming 引擎**：空闲时自动从会话中提取长期记忆，去重入库

## 快速开始

### 前置依赖

- Rust toolchain（stable，见 [rust-toolchain.toml](rust-toolchain.toml)）
- Node.js 18+ 与 npm（仅 GUI 需要）

### 构建

```bash
# 克隆仓库
git clone https://github.com/cncoder-community/cncoder.git
cd cncoder

# 构建 CLI 与所有 crate
cargo build --workspace

# 构建 GUI（前端 + Tauri 后端）
cd gui && npm install && npm run tauri build
```

### 运行

```bash
# CLI 交互模式
cargo run -p cncoder-cli

# CLI 单次执行（Headless）
cargo run -p cncoder-cli -- -p "解释 src/main.rs"

# CLI 恢复上次会话
cargo run -p cncoder-cli -- --resume last

# GUI 开发模式
cd gui && npm run tauri dev
```

### 测试

```bash
# 全部 Rust 测试
cargo test --workspace --lib

# Lint（严格模式）
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查
cd gui && npx tsc --noEmit
```

## 项目结构

```
cncoder/
├── crates/
│   ├── cncoder-core/       # 核心引擎：Agent Loop、上下文、会话、记忆、调度
│   ├── cncoder-models/     # 模型抽象层：多 provider 适配、effort 路由
│   ├── cncoder-tools/      # 工具系统：内置工具、MCP 客户端、工具检索
│   ├── cncoder-sandbox/    # 安全沙箱：权限、隔离、审计
│   ├── cncoder-plugins/    # 插件系统：Skills/Hooks/Subagents/Commands
│   ├── cncoder-cli/        # CLI：TUI、Headless、补全、MCP Server
│   └── cncoder-server/     # 本地 HTTP 服务：供 GUI 调用
├── gui/
│   ├── src/                # React 前端
│   └── src-tauri/          # Tauri Rust 后端
├── scripts/                # 辅助脚本
├── tests/                  # 场景测试
├── CHANGELOG.md
└── Cargo.toml              # Workspace 根配置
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

交互模式下支持 35+ 内置斜杠命令（`/help` 查看），并兼容 `.claude/commands/*.md` 自定义命令。

## 兼容性

- **Claude Code**：兼容 `.claude/skills/<name>/SKILL.md`、`.claude/commands/*.md`、`.claude/hooks/hooks.json`、`AGENTS.md`
- **MCP**：兼容 `.mcp.json`（`mcpServers` 字段）与 `.cncoder/mcp.json`；可作为 MCP Server 通过 stdio 暴露工具
- **模型 API**：兼容 OpenAI / Anthropic 协议；本地模型通过 Ollama / LM Studio 接入

## 质量指标（0.1.6-alpha）

- **测试**：764 lib tests passed / 0 failed / 1 ignored
- **Clippy**：0 警告（`-D warnings` 严格模式，含 `--all-targets`）
- **TypeScript**：`tsc --noEmit` 无错误
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一

详见 [CHANGELOG.md](CHANGELOG.md)。

## 开发路线图

| 阶段 | 状态 | 目标 |
|------|------|------|
| Phase 0 | ✅ 完成 | 项目骨架与核心引擎 |
| Phase 1 | ✅ 完成 | CLI MVP + 35+ 斜杠命令 |
| Phase 2 | ✅ 完成 | CLI 增强（TUI、补全、Headless） |
| Phase 3 | ✅ 完成 | GUI MVP（Tauri 桌面应用） |
| Phase 4 | 🟡 进行中 | GUI 增强、稳定性打磨、生态兼容 |
| Phase 5 | ⏳ 待定 | 正式发布 |

## 许可证

Apache License 2.0
