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
│   └── sinocode-watchdog/   # GUI 外部退出码看门狗（sidecar）
├── gui/
│   ├── src/                # React 前端
│   └── src-tauri/          # Tauri Rust 后端
├── scripts/                # 辅助脚本（构建、发布 Gitee 等）
├── tests/                  # 场景测试
├── skills/                 # 内建 Skills 技能包
├── CHANGELOG.md
└── Cargo.toml              # Workspace 根配置
```

> **关于代码地图 / Repo Map**：历史版本曾有 `sinocode-codegraph/`（符号索引、
> 依赖解析），v1.0.384 随 tree-sitter 全家桶一并移除；v1.0.455 进一步撤回
> 静态 `repo_map` 系统提示注入（每条消息重生成约 2k token、击穿前缀缓存、
> 快照不可追问）。对照 Pi：`D:\develop\pi` **没有** code map / `/map` /
> tree-sitter / LSP / 符号索引，模型靠 `ls` / `find` / `grep` / `read` 按需探索
> （`README.md:19` 明确把这类特性交给扩展）。本项目保持同一口径：结构发现由
> `list_directory(recursive=true)`、`search_files`、`grep_content` 与 GUI 按需
> `search_symbols` 完成，**不做预建索引、不注入系统提示**。详见本文件末的决策记录。

架构与模块划分的深入说明见 [ARCHITECTURE.md](ARCHITECTURE.md)。

## 工程质量要求

SinoCode 对代码质量有严格要求，任何提交合入前都应满足以下门槛：

- **测试通过**：`cargo test --workspace --lib` 全部通过，每次迭代需进行多轮验证（渲染、功能、按钮响应等）
- **Lint 干净**：`cargo clippy --workspace --all-targets -- -D warnings` 零警告
- **上传前预检**：`pwsh scripts/preflight.ps1`（发布前加 `-Full`）。脚本按 CI 命令矩阵复刻 clippy（含 `-D warnings` 与 extension-wasm 组合），并通过 WSL 在 Linux cfg 上重跑——Windows 本机看不到 `cfg(not(windows))` 分支，只在 CI 报红的平台死代码必须在这里提前发现
- **前端类型检查**：`cd gui && npx tsc --noEmit` 无错误
- **版本一致性**：全部 Cargo.toml + package.json + tauri.conf.json 版本号统一
- **变更记录**：每个发布版本在 [CHANGELOG.md](CHANGELOG.md) 记录修复/新增/变更要点

### 发布规范

- 版本号遵循 SemVer。**唯一版本源是根 `Cargo.toml` 的 `[workspace.package].version`**，其余（各 crate、`tauri.conf.json`、`package.json`、README）一律由 `scripts/sync-version.ps1` 同步，不要手改
- 每次发布默认构建 EXE 安装包（`SinoCode_<version>_x64-setup.exe`），并创建 git tag 与 Gitee Release

#### 构建命令

| 命令 | 用途 | 耗时 |
|------|------|------|
| `pwsh .sinocode\cli_gnu_build.ps1` | 日常本地构建 CLI（GNU 工具链，产物 `target-gnu-cli`） | 视增量 |
| `pwsh .sinocode\nsis_build.ps1` | 本地构建 GUI + NSIS 安装包（GNU 工具链，产物 `target-gnu-gui`） | +13~16m |
| `pwsh scripts\publish.ps1 -Version X.Y.Z` | 发版全流程：构建 + 提交 + Gitee Release + 附件（见下方发版顺序） | 约 1~3m（复用已构建产物时） |

> NSIS 必须在 `gui\` 目录下构建。脚本已处理，手工执行时注意：
> 在仓库根跑 tauri 会 panic `Couldn't recognize the current folder as a Tauri project`。

#### 两条内置防线（v1.0.435 起）

`publish.ps1` 已内建版本同步与产物校验，**不要手工跳过**——它们针对的是两类「静默产出错误产物」的故障：

1. **构建前同步 + 回读校验**：`tauri.conf.json` 版本落后于 `Cargo.toml` 时，Tauri **不会报错**，照常编译新代码，却让 makensis 按旧版本号命名产物，并静默覆盖同名旧包（实测：编译 1.0.435 的代码，产出 `SinoCode_1.0.434_x64-setup.exe`）。脚本会先同步、再回读 `tauri.conf.json` 确认一致，不一致直接中止。
2. **打包后校验产物名**：比对 `SinoCode_<Cargo.toml版本>_x64-setup.exe` 是否存在，不一致即失败并列出实际产出。

> 换句话说：只要走 `publish.ps1`，发版产物命名与版本同步都会被脚本显式校验，避免发出名实不符的包。

#### 发版顺序
1. 改代码，并在根 `CHANGELOG.md` 顶部写新版本段（版本号 = 当前 tag +1）
2. 干跑确认计划：`pwsh scripts\publish.ps1 -Version X.Y.Z -WhatIf`——打印版本 bump / 构建 / git / Gitee release / 历史清理计划，重点核对「待提交改动」清单是否等于本次实际改动的文件
3. 真发布：`pwsh scripts\publish.ps1 -Version X.Y.Z`（去掉 -WhatIf）——脚本自动完成：Cargo.toml bump + sync-version 同步、GNU 增量重编 CLI + NSIS（版本变更时强制）、生成 CLI zip、提交 + tag + push、创建 Gitee Release + 上传双附件（历史 release 默认全部保留，见下方硬约束）
4. 核对：`git status --porcelain` 应为空；`git describe --tags --exact-match HEAD` 应等于新 tag

> `build.ps1` 已退役：日常本地编译走 `.sinocode\cli_gnu_build.ps1` / `.sinocode\nsis_build.ps1`，发版全流程走 `publish.ps1`，不再需要手动提交、手动创建 Gitee Release、手动推 tag。
>
> 可选参数：`-KeepHistory`（本次保留全部历史 release；**默认不保留**——脚本自 2026-11-28 起默认只保留最新 release，见 AGENTS.md §3）、`-NoPrune`（兼容旧参数，等价 `-KeepHistory`）、`-Note "说明"`（附到 commit 与 release 正文）、`-Build`（强制全量重编）。
>
> 幂等：重跑同一命令不会重复创建 release/tag/附件；上传中断直接重跑即可续传。

- MSI 版本仅在明确需要时构建

#### 释放配额 / 清理时的硬约束（用户约定）

**任何以释放配额、腾磁盘/仓库空间、清理为目的的操作，都不得删除本地历史 release 目录中的文件。** 各版本发布产物（NSIS 安装包、CLI zip）属发布归档、不可再生，一律保留。
唯一例外（2026-11-28 维护者确认）：发版脚本默认清理 **Gitee 上的其它版本 release 及其附件**，目的是让发布页只呈现当前版本；本地归档与 git tag 不受影响。

- 发布流程（2026-11-28 变更）：默认**只保留最新 release**，发版后删除 Gitee 上其它 release 及其附件（幂等，可重跑续删）；`git tag` 不删，本地 `release/<版本>/` 产物与 `CHANGELOG` 历史段仍一律保留。需要保留全部时加 `-KeepHistory`。
- 仍然禁止：以「腾 Gitee 附件配额 / 清仓库空间」为**目的**去删除 release 归档；本条只放开「发布页只呈现当前版本」这一策略，不等于允许为省空间而清理归档。
- 本地清理：`clean-build-cache.ps1` 已保护 `release/bundle/`（NSIS 包）与 release 根下 `*.exe`；`-Aggressive`（清空整个 target 根）和 `Invoke-ReleaseClean` 会触及 release 目录，执行前必须排除历史 release 产物，不得删其中文件。
- 清空回收站 / 手动清理：若含历史 release 产物，须先恢复，不得一并永久删除。

#### 文件删除规则（回收站）

区分两类文件，删除方式不同：

| 类别 | 例子 | 删除方式 |
|------|------|----------|
| 生成过程中用到、可重新下载/重新构建的文件 | `target*/`、`node_modules/.vite`、`gui/dist`、`%TEMP%\sinocode_pub_*`、发布临时文件 | 可永久删除（`lib\Permanently.ps1` 的 `Remove-DirPermanently` / `Remove-FilesPermanently`，不经回收站） |
| 我们自己写出的代码/项目文件 | `crates/`、`gui/src/`、`gui/src-tauri/src/`、`scripts/`、`tests/`、`skills/`、`docs/`、根目录 `Cargo.toml` / `README.md` / `CHANGELOG.md` 等 | 必须进 Windows 回收站（`Remove-ToRecycleBin`），保留可恢复 |

守卫已内置，不是口头约定：

- `Remove-DirPermanently` / `Remove-FilesPermanently` 遇到源码路径会直接抛错，禁止绕过；
- `clean-build-cache.ps1` 的 `Assert-AllowedDeletePath` 复用同一判定 `Test-IsSourcePath`，误匹配即中止；
- `Remove-ToRecycleBin` 用 `Microsoft.VisualBasic.FileIO.FileSystem` + `RecycleOption::SendToRecycleBin` 实现，若该 API 不可用则抛错，不得降级为永久删除。

## 开发路线图

| 阶段 | 状态 | 目标 |
|------|------|------|
| Phase 0 | ✅ 完成 | 项目骨架与核心引擎 |
| Phase 1 | ✅ 完成 | CLI MVP + 35+ 斜杠命令 |
| Phase 2 | ✅ 完成 | CLI 增强（TUI、补全、Headless） |
| Phase 3 | ✅ 完成 | GUI MVP（Tauri 桌面应用） |
| Phase 4 | ✅ 完成 | 多轮 Bug 修复 + Code Agent 能力补齐（Repo Map / 原子编辑事务 / 调度器 / Web Fetch / Ollama 探测 / GUI DiffViewer） |
| Phase 5 | ✅ 完成 | 第二轮能力补齐（Git 写操作 / 行级编辑 / 代码执行 / @ 引用 / Token 计数 / 文件监听 / 上下文智能选择 / 批量与语法感知编辑 / MCP 工具发现） |
| Phase 6 | ✅ 完成 | 改进（持久化记忆 / 上下文重建 / 目标评估 / Compose 工作流 / Distill 技能提炼 / 树形任务 / Max Mode / 多 Agent 模式 / GUI 增强） |
| Phase 7 | ✅ 完成 | 稳定性打磨、生态兼容、性能优化、UX 精致化（Diff 视觉 / 流式光标 / inline 补全 / CodeGraph 集成） |
| Phase 8 | ✅ 完成 | 正式发布 v1.0.0 |

当前处于维护与增量增强阶段，重点方向：
- 国内模型体验优化（提供商配置、模型自动路由、故障自动恢复）
- 长期任务稳定性（上下文管理、总结质量、循环检测）
- 与主流 AI Code 工具的体验对齐