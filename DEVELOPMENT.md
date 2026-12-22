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
├── scripts/                # 辅助脚本（发布、版本同步、门禁等）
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
- 2026-12-22 起：**发行包统一只发布到 GitHub Releases**，由 `.github/workflows/release.yml` 在 tag 推送后构建（Linux / macOS amd64+arm64 / Windows CLI + Windows NSIS 安装包 + SHA256SUMS.txt）。**Gitee 仅同步源码与 tag，不再上传任何 release 安装包**
- 发布动作走 `scripts/publish.ps1`：版本同步 + 质量门 + commit/tag/push 到 Gitee（`origin`），tag 经 Gitee 单向同步到 GitHub 触发 release CI；脚本只做 GitHub release 只读回读，不上传本机产物

#### 构建命令

| 命令 | 用途 | 耗时 |
|------|------|------|
| `pwsh .sinocode\cli_gnu_build.ps1` | 本地日常构建 CLI（GNU 工具链，产物 `target-gnu-cli`） | 视增量 |
| `pwsh .sinocode\nsis_build.ps1` | 本地构建 GUI + NSIS 安装包（GNU 工具链，产物 `target-gnu-gui`） | +13~16m |
| `pwsh scripts\publish.ps1 -Version X.Y.Z` | 发版全流程：质量门 + 版本同步 + 提交/tag/push + GitHub 回读（不本地构建、不传 Gitee Release） | 约 1~3m（依赖质量门测试耗时） |

> 本地 `.sinocode\*_build.ps1` 仅用于开发自测；发布产物以 GitHub Actions 为准（MSVC 工具链，覆盖全平台）。NSIS 本地构建必须在 `gui\` 目录下，手工执行时注意：在仓库根跑 tauri 会 panic `Couldn't recognize the current folder as a Tauri project`。

#### 发版顺序
1. 改代码，并在根 `CHANGELOG.md` 顶部写新版本段（版本号 = 当前 tag +1）
2. 干跑确认计划：`pwsh scripts\publish.ps1 -Version X.Y.Z -WhatIf`——打印版本 bump / git / 回读计划，重点核对「待提交改动」清单是否等于本次实际改动的文件
3. 真发布：`pwsh scripts\publish.ps1 -Version X.Y.Z`（去掉 -WhatIf）——脚本自动完成：Cargo.toml bump + sync-version 同步 + Cargo.lock 刷新、精确暂存 + commit + tag + push 到 Gitee；Gitee → GitHub 同步 tag 后 `release.yml` 自动构建并发布 GitHub Release（6 个资产 + `SHA256SUMS.txt`）
4. 核对：`git status --porcelain` 应为空；`git describe --tags --exact-match HEAD` 应等于新 tag；GitHub `GET /repos/chydroid/sinocode/releases/tags/vX.Y.Z` 返回 200 且 `assets == 6`（CI 异步，刚推送可能 404 / 附件未齐全，稍后复查；构建 job 失败则该 tag 没有 release）

> `build.ps1` 已退役：日常本地编译走 `.sinocode\cli_gnu_build.ps1` / `.sinocode\nsis_build.ps1`，发版全流程走 `publish.ps1`，不再需要手动提交、手动创建 Gitee Release、手动推 tag，也不再在本地打包上传。
>
> 可选参数：`-SkipChecks`（跳过质量门，仅紧急发布）、`-SkipGitHubCheck`（跳过发布后的 GitHub release 回读）、`-Note "说明"`（附到 commit）、`-OnlyPaths a,b`（多 Agent 共享工作树时只提交白名单）。旧参数 `-Build` / `-KeepHistory` / `-NoPrune` / `-LimitRateKB` / `-MaxRepoSizeGB` 仅为兼容保留，已忽略。
>
> 幂等：重跑同一命令不会重复创建 tag（已指向 HEAD 则跳过，缺 tag 自动补建）。

- MSI 版本仅在明确需要时构建

#### 释放配额 / 清理时的硬约束（用户约定）

**任何以释放配额、腾磁盘/仓库空间、清理为目的的操作，都不得删除本地历史 release 目录中的文件。** 各版本发布产物（NSIS 安装包、CLI zip）属发布归档、不可再生，一律保留。
2026-11-28 起曾默认清理 **Gitee 上的其它版本 release 及其附件**；**2026-12-22 起 Gitee Release 已整体停用并清空**（仅保留源码与 tag 同步），该策略随之退役。GitHub Release 由 `release.yml` 统一构建发布，不得在本地手工上传/改写。
- `git tag` 不删，本地 `release/<版本>/` 产物与 `CHANGELOG` 历史段仍一律保留。
- 仍禁止：以「腾附件配额 / 清仓库空间」为**目的**去删除本地 release 归档或 CHANGELOG 历史段。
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