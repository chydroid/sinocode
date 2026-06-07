# CnCoder

> 🚀 **CnCoder** - 中国人的编码神器
>
> AI 开发框架，支持 GUI 和 CLI 双界面，完全兼容 Claude Code 插件生态。

## 项目状态

🟡 **Phase 0 - Alpha** | 核心框架搭建中

## 快速开始

```bash
# 克隆仓库
git clone https://github.com/cncoder-community/cncoder.git
cd cncoder

# 构建
cargo build

# 运行 CLI
cargo run -p cncoder-cli

# 运行测试
cargo test
```

## 项目结构

```
cncoder/
├── crates/
│   ├── cncoder-core/       # 核心引擎：Agent Loop、上下文管理
│   ├── cncoder-models/     # 模型抽象层：多模型适配器
│   ├── cncoder-tools/      # 工具系统：内置工具 + MCP 客户端
│   ├── cncoder-sandbox/    # 安全沙箱：权限控制、审计日志
│   ├── cncoder-plugins/    # 插件系统：Skills/Hooks/Subagents
│   ├── cncoder-cli/        # CLI 界面
│   └── cncoder-server/     # 本地 HTTP 服务
├── docs/                    # 文档
├── tests/                   # 集成测试
└── examples/                # 示例配置
```

## 开发路线图

| 阶段 | 时间 | 目标 |
|------|------|------|
| Phase 0 | 1-2月 | 项目骨架搭建 |
| Phase 1 | 3-4月 | CLI MVP |
| Phase 2 | 5-7月 | CLI 增强 |
| Phase 3 | 8-10月 | GUI MVP |
| Phase 4 | 11-14月 | GUI 增强 |
| Phase 5 | 15-18月 | 正式发布 |

## 许可证

Apache License 2.0