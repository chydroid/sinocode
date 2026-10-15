# 开发文档

本文档面向 SinoCode 的开发者，整理项目结构、工程质量指标与开发路线图。用户使用指南见 [README.md](README.md)。

## 项目结构

```
sinocode/
├── crates/
│   ├── sinocode-core/       # 核心引擎：Agent Loop、上下文、会话、记忆、调度
│   ├── sinocode-models/     # 模型抽象层：多 provider 适配、effort 路由
│   ├── sinocode-tools/      # 工具系统：内置工具、MCP 客户端、工具检索
│   ├── sinocode-sandbox/    # 安全沙箱：权限、隔离、审计
│   ├── sinocode-plugins/    # 插件系统：Skills/Hooks/Subagents/Commands
│   ├── sinocode-cli/        # CLI：TUI、Headless、补全、MCP Server
│   ├── sinocode-server/     # 本地 HTTP 服务：供 GUI 调用
│   └── sinocode-codegraph/  # 代码图：符号索引、依赖解析、代码上下文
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

SinoCode 对代码质量有严格要求，任何提交合入前都应满足以下门槛：

- **测试通过**：`cargo test --workspace --lib` 全部通过，每次迭代需进行多轮验证（渲染、功能、按钮响应等）
- **Lint 干净**：`cargo clippy --workspace --all-targets -- -D warnings` 零警告
- **前端类型检查**：`cd gui && npx tsc --noEmit` 无错误
- **版本一致性**：全部 Cargo.toml + package.json + tauri.conf.json 版本号统一
- **变更记录**：每个发布版本在 [CHANGELOG.md](CHANGELOG.md) 记录修复/新增/变更要点

### 发布规范

- 版本号遵循 SemVer。**唯一版本源是根 `Cargo.toml` 的 `[workspace.package].version`**，其余（各 crate、`tauri.conf.json`、`package.json`、README）一律由 `scripts/sync-version.ps1` 同步，不要手改
- 每次发布默认构建 EXE 安装包（`SinoCode_<version>_x64-setup.exe`），并创建 git tag 与 Gitee Release

#### 构建命令

| 命令 | 用途 | 耗时 |
|------|------|------|
| `.\scripts\build.ps1` | 日常开发：版本同步 + `cargo build --release` | 视增量，10m~40m |
| `.\scripts\build.ps1 -WithNsis` | 发版：额外打 NSIS 安装包 | +13~16m |
| `.\scripts\build.ps1 -Release` | 发版全流程：NSIS + CLI zip | +13~16m |

> NSIS 必须在 `gui\` 目录下构建。脚本已处理，手工执行时注意：
> 在仓库根跑 tauri 会 panic `Couldn't recognize the current folder as a Tauri project`。

#### 两条内置防线（v1.0.435 起）

`build.ps1` 会自动完成版本同步与产物校验，**不要手工跳过**——它们针对的是两类「静默产出错误产物」的故障：

1. **构建前同步 + 回读校验**：`tauri.conf.json` 版本落后于 `Cargo.toml` 时，Tauri **不会报错**，照常编译新代码，却让 makensis 按旧版本号命名产物，并静默覆盖同名旧包（实测：编译 1.0.435 的代码，产出 `SinoCode_1.0.434_x64-setup.exe`）。脚本会先同步、再回读 `tauri.conf.json` 确认一致，不一致直接中止。
2. **打包后校验产物名**：比对 `SinoCode_<Cargo.toml版本>_x64-setup.exe` 是否存在，不一致即失败并列出实际产出。

> 换句话说：只要走 `build.ps1 -WithNsis`，就不可能再发出名实不符的包。
> 确需跳过同步时用 `-SkipVersionSync`，但要自己承担风险。

#### 发版顺序（易错，务必按序）

1. 改根 `Cargo.toml` 的 `[workspace.package].version`
2. 更新 `CHANGELOG.md`
3. `.\scripts\build.ps1 -Release`（自动同步版本号 + NSIS + CLI zip）
4. **提交并推送全部改动**（含版本号同步产生的改动）
5. 创建 Gitee Release 并上传附件
6. 推 tag——**必须在第4 步之后**。Gitee 创建 release 时会自动按当时的 master 打 tag；若此时还有未推送的提交，tag 会落后于实际发布内容
7. 用 `verify_release.py` 实际下载附件逐字节核对 sha256（唯一可信验收）

> 第 6 步的坑已真实发生过：`push tag` 报 `already exists`，远端 tag 由第 5 步自动创建且落后 2 个提交，需 `git push --force origin refs/tags/<tag>:refs/tags/<tag>` 修正。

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