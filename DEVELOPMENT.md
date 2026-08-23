# 开发文档

本文档面向 CnCoder 的开发者，整理项目结构、工程质量指标与开发路线图。用户使用指南见 [README.md](README.md)。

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
│   ├── cncoder-server/     # 本地 HTTP 服务：供 GUI 调用
│   └── cncoder-codegraph/  # 代码图：符号索引、依赖解析、代码上下文
├── gui/
│   ├── src/                # React 前端
│   └── src-tauri/          # Tauri Rust 后端
├── scripts/                # 辅助脚本（构建、发布 Gitee 等）
├── tests/                  # 场景测试
├── skills/                 # 内建 Skills 技能包
├── CHANGELOG.md
└── Cargo.toml              # Workspace 根配置
```

架构与模块划分的深入说明见 [ARCHITECTURE.md](ARCHITECTURE.md)。

## 工程质量要求

CnCoder 对代码质量有严格要求，任何提交合入前都应满足以下门槛：

- **测试通过**：`cargo test --workspace --lib` 全部通过，每次迭代需进行多轮验证（渲染、功能、按钮响应等）
- **Lint 干净**：`cargo clippy --workspace --all-targets -- -D warnings` 零警告
- **前端类型检查**：`cd gui && npx tsc --noEmit` 无错误
- **版本一致性**：全部 Cargo.toml + package.json + tauri.conf.json 版本号统一
- **变更记录**：每个发布版本在 [CHANGELOG.md](CHANGELOG.md) 记录修复/新增/变更要点

### 发布规范

- 版本号遵循 SemVer，发布前必须同步更新各 Cargo.toml、package.json、tauri.conf.json、README 与 CHANGELOG
- 每次发布默认构建 EXE 安装包（`CnCoder_<version>_x64-setup.exe`），并创建 git tag 与 Gitee Release（见 `scripts/publish_gitee.ps1`）
- MSI 版本仅在明确需要时构建

## 开发路线图

| 阶段 | 状态 | 目标 |
|------|------|------|
| Phase 0 | ✅ 完成 | 项目骨架与核心引擎 |
| Phase 1 | ✅ 完成 | CLI MVP + 35+ 斜杠命令 |
| Phase 2 | ✅ 完成 | CLI 增强（TUI、补全、Headless） |
| Phase 3 | ✅ 完成 | GUI MVP（Tauri 桌面应用） |
| Phase 4 | ✅ 完成 | 多轮 Bug 修复 + Code Agent 能力补齐（Repo Map / 原子编辑事务 / 调度器 / Web Fetch / Ollama 探测 / GUI DiffViewer） |
| Phase 5 | ✅ 完成 | 第二轮能力补齐（Git 写操作 / 行级编辑 / 代码执行 / @ 引用 / Token 计数 / 文件监听 / 上下文智能选择 / 批量与语法感知编辑 / MCP 工具发现） |
| Phase 6 | ✅ 完成 | 借鉴 MiMo-Code 改进（持久化记忆 / 上下文重建 / 目标评估 / Compose 工作流 / Distill 技能提炼 / 树形任务 / Max Mode / 多 Agent 模式 / GUI 增强） |
| Phase 7 | ✅ 完成 | 稳定性打磨、生态兼容、性能优化、UX 精致化（Diff 视觉 / 流式光标 / inline 补全 / CodeGraph 集成） |
| Phase 8 | ✅ 完成 | 正式发布 v1.0.0 |

当前处于维护与增量增强阶段，重点方向：
- 国内模型体验优化（提供商配置、模型自动路由、故障自动恢复）
- 长期任务稳定性（上下文管理、总结质量、循环检测）
- 与主流 AI Code 工具的体验对齐