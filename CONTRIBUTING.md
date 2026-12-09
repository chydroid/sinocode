# 贡献指南

感谢你对 SinoCode 项目的关注！本文档描述如何参与开发。

## 开发环境

- **Rust**: stable 工具链（通过 `rust-toolchain.toml` 锁定）
- **Node.js**: >= 18
- **操作系统**: Windows / macOS / Linux

## 快速开始

```bash
# 克隆仓库
git clone <repo-url>
cd sinocode

# 构建 CLI
cargo build --release

# 启动 GUI 开发模式
cd gui
npm install
npm run tauri dev
```

## 代码规范

### Rust

- 通过 `cargo clippy --workspace --all-targets -- -D warnings`（零警告）
- 通过 `cargo test --workspace`（全部测试）
- 使用 `rustfmt` 默认格式化

### TypeScript / React

- 通过 `npx tsc --noEmit`（零错误）
- 使用函数式组件 + Hooks
- 避免使用 `any` 类型，提供具体类型声明

## 提交规范

提交信息格式：

```
<type>: <description>

- <detail 1>
- <detail 2>
```

type 可选值：`feat`（新功能）、`fix`（修复）、`refactor`（重构）、`docs`（文档）、`chore`（杂项）、`test`（测试）

## 项目结构

```
crates/
  sinocode-core/      # 核心引擎：Agent Loop、上下文管理、会话管理
  sinocode-models/    # 模型抽象层：多模型统一接口
  sinocode-tools/     # 工具系统：内置工具 + MCP 客户端
  sinocode-sandbox/   # 安全沙箱：权限控制、沙箱隔离
  sinocode-plugins/   # 插件系统：Skills/Hooks/Subagents/Commands
  sinocode-cli/       # CLI 界面
  sinocode-server/    # 本地 HTTP 服务
gui/                 # Tauri GUI 桌面应用
```

## 测试

```bash
# 提交 / 推送前（推荐先跑这一条：与 CI 同参数，含 Linux cfg 对等检查）
pwsh scripts/preflight.ps1

# Rust 测试
cargo test --workspace

# 类型检查
cd gui && npx tsc --noEmit

# Clippy 严格模式
cargo clippy --workspace --all-targets -- -D warnings

# Feature 组合（extension-wasm 默认关闭，CI 单独跑这一面）
cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings
cargo test -p sinocode-plugins --features extension-wasm
```

> `preflight.ps1` 会用 WSL 在 Linux cfg 上再跑一遍 clippy：Windows 本机看不到
> `cfg(not(windows))` 分支，只在 CI 暴露的「平台专属死代码 / 未使用依赖」
> 必须靠这一步提前拦住（2026-12-09 CI 事故复盘见 AGENTS.md §2）。

## 版本发布

1. 统一更新所有 `Cargo.toml`、`package.json`、`tauri.conf.json` 的版本号
2. 更新 `CHANGELOG.md`
3. 构建安装包：`cd gui && npx tauri build`
4. Git 提交并打标签

## 许可证

本项目使用 Apache License 2.0，贡献内容同样适用此许可证。
