# SinoCode 项目规则（人类与 AI Agent 共同遵守）

本文件是**本仓库**的开发规则，优先级高于通用习惯。用户项目里的 `SINOCODE.md` / `CLAUDE.md` / `AGENTS.md` 是被本工具读取的**用户指令**，与本文件无关。

## 0. 会话记录位置

- SinoCode 工作聊天记录（会话 JSONL）位于 `C:\Users\CY\.sinocode\sessions`，例如 `session_202611292108397500000.jsonl`。
- 需要复盘某次工作过程、工具调用失败、重复总结或后台命令行为时，直接从该目录读取；不要误用 Codex 自身的会话目录。
- 会话记录只作为取证输入；分析结论需要沉淀时，另写入本项目 `docs/`。

## 1. 第一原则：移植 → 接线 → 验证接线

- 新增模块**不算完成**，必须有**真实生产调用点**（不是 `pub use` 重导出、不是只有测试调用）。
- 声明「能力已具备」前，先 grep 调用点并在回复里给出 `文件:行号`。
- 每个接线点补一条能证明调用发生的测试；`scripts/check-wiring.ps1` 用契约断言防接线被删。
- 新增 `pub mod` 进**零引用棘轮**：没有真实装配点 CI 直接失败；假阳性或有意暂存须人工核实后 `-UpdateBaseline` 并 review diff。扫描排除整行注释，禁止靠注释、空调用或仅供测试调用伪造引用。
- 台账项**只是候选**（含 re-export 假阳性），不得仅凭台账删除代码，必须人工核实。

## 2. 验证顺序（改代码后，按序跑完再汇报）

```bash
pwsh ./scripts/preflight.ps1                          # 提交/推送前必跑：CI 同参 lint + Linux cfg（见下条）
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings
cargo test --workspace
cargo test -p sinocode-plugins --features extension-wasm
cargo test -p sinocode-tools --test mcp_conformance   # MCP 协议基线
pwsh ./scripts/check-wiring.ps1                       # 接线契约 + 零引用棘轮
cargo metadata --locked --format-version 1 > /dev/null
cd gui && npm run typecheck && npm run test
cd gui && npx playwright install chromium && npm run test:e2e
```

- **提交/推送前必须跑 `pwsh ./scripts/preflight.ps1`**：它按 CI 的命令矩阵复刻
  `cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings`、
  Feature Combos 的 `-p sinocode-plugins --features extension-wasm` clippy、
  `cargo metadata --locked`、接线/文档/体积棘轮，再通过 WSL 在 **Linux cfg** 上
  跑同一批 clippy。WSL 缺失时脚本直接失败（`-SkipLinux` 仅用于确实没有 WSL 的机器）；
  发布前的完整回归用 `pwsh ./scripts/preflight.ps1 -Full`。
- **平台 cfg 死代码只有 Linux 能看见**：Windows 本机 `cargo clippy` 根本不编译
  `cfg(not(windows))` 分支。2026-12-09 事故：`CommandInvocation::CmdRaw` 只在
  `#[cfg(windows)]` 里构造，本机 clippy 全绿，GitHub 的 `Clippy` 与
  `Feature Combos（extension-wasm）` 两个 job 因 `-D warnings` 全红。
  平台专属的枚举变体/函数/导入一律用 `#[cfg(...)]` 收口，不要靠本机 clippy 背书；
  publish.ps1 的质量门会先跑同一预检，禁止用「本机绿」替代。

- **分层验证**：局部改动先跑靶向，别一上来跑 workspace 全量。`sinocode-core` 是 2500+ 单测的巨型 crate，`[profile.test]` 为 `opt-level=1`、`sinocode-tools` 为 `opt-level=3`，任一 crate 改动触发全量编译就是 1 小时量级，且跑不完会一直占 `target/.cargo-build-lock` 堵死后续验证。递进顺序：`cargo check -p <crate>` → `cargo test -p <crate> --lib <模块过滤>` → `cargo test -p <crate>` → 上面的完整序列（提交前收尾或交 CI）。改 core 公共 API 会强制重编所有下游 rlib，因此**一次改完再验证**。
- 只改文档跳过 Rust/前端编译，但仍跑 `check-wiring.ps1`（文档可能改了契约说明）。
- `cargo metadata --locked` **不要加 `--no-deps`**：它会跳过锁文件校验（实测版本号改动后 `--no-deps` 仍返回 0，完整解析才报 101）。CI 的 `Reproducible Dependencies` job 用完整解析口径。
- 前端 vitest 在 Windows 上默认并发会抢写模块缓存报 `EPERM` 且**静默少跑文件**；`gui/package.json` 的 `test` 已固化为 `vitest run --no-file-parallelism`，发布质量门与 CI 都走 `npm run test`，**不要退回裸 `vitest run`**。手动隔离缓存可把 `$env:TEMP/$env:TMP` 指向项目内临时目录。
- e2e 由 `playwright.config.ts` 的 `webServer` 自起 Vite（端口 1420），**不需要**构建 Tauri GUI / 显示服务；首次本机跑先 `cd gui && npx playwright install chromium`。
- `extension-wasm` 是**有意默认关闭**的 feature（wasmtime 约 20MB 编译增量不进核心二进制），CI 的 `Feature Combos` job 覆盖「开」的一面；不要当 bug 改成默认开。

## 3. 版本、发布与变更记录

- 版本号**唯一源**是根 `Cargo.toml` 的 `[workspace.package].version`；其余由 `scripts/sync-version.ps1` 同步，禁止手改 `tauri.conf.json` / `package.json` / README。
- 发版只走 `pwsh scripts/publish.ps1 -Version X.Y.Z`；先 `-WhatIf` 核对「待提交改动」清单。脚本内建版本回读与 GitHub release 回读，不要跳过。
- **仓库体积硬约束（2026-12-27 起由维护者决定）：总占用 ≤ 80 GB**。`publish.ps1` 质量门后内置体积闸门：`clean-build-cache.ps1 -Guard -LimitGB 80` 超标自动逐级清理（incremental/examples → debug 全树 → release 中间产物，保留 bundle/与 *.exe），清完用 `-MeasureOnly` 复核，仍超标即中止发布；`-SkipChecks` 不跳过该闸门。日常膨胀手动跑 `pwsh scripts/clean-build-cache.ps1 -Guard`。清理只碰可再生构建产物（永久删除、不进回收站），源码保护由 `Assert-AllowedDeletePath` 兜底。新增 `target*` 根目录会被脚本自动发现纳入清理；接线契约 `publish-repo-size-gate` / `publish-repo-size-recheck` / `clean-cache-target-root-autodiscover` 防闸门再被静默断线（2026-12-22 发行源迁移时曾断线，仓库堆到 376 GB）。
- 每个发布版本在 `CHANGELOG.md` **顶部**新开 `## [X.Y.Z] — 日期` 段，写根因/证据/验证结果。
- **发行源迁移（2026-12-22 起由维护者决定）**：**GitHub 是唯一发行源**，Gitee **只同步源码与 tag，不再上传 release 安装包**。
  - Gitee 网关对大附件持续 RST/重置连接（2026-10-30~12-22 多次实测；v1.0.681 只传上安装包、缺 CLI zip 与 `SHA256SUMS.txt`），已停用 Gitee Release；`publish.ps1` 不再调用 Gitee Release API、不再本地构建/打包、默认只提交 + 打 tag + push 到 Gitee（`origin = gitee`，**不要为 GitHub 单独加 push 远端**，代码/tag 由 Gitee 单向同步）。本地 GNU CLI / NSIS 构建脚本仅保留给开发自测，不再是发版步骤。
  - 历史 Gitee releases 已清空；`git tag` 不删，`release/<历史版本>/` 构建产物目录与 `CHANGELOG.md` 历史段保留。旧参数 `-Build` / `-KeepHistory` / `-NoPrune` / `-LimitRateKB` 仅兼容保留，已忽略；`-MaxRepoSizeGB` 自 2026-12-27 起重新生效为体积闸门阈值（默认 80 GB，见上条）。
  - 国内主页/下载源由维护者后续另行增加，届时再扩展更新源配置；不要擅自把第三方域名写死进客户端。
- **GitHub 侧 release**：代码含 tag 由 Gitee 单向同步到 GitHub（`chydroid/sinocode`），
  发布动作**全部交给 `.github/workflows/release.yml`**——它在 tag 推送时构建 Linux / macOS(amd64+arm64) /
  Windows(MSVC) CLI 与 NSIS 安装包，并直接发布（`draft: false` + `make_latest: true`），正文取
  `CHANGELOG.md` 对应版本段。
  - **禁止把 `draft` 改回 `true`**：2026-12-12 排查发现 v1.0.631..v1.0.650 的 12 个 release 全停在草稿
    （`GET /releases/tags/vX.Y.Z` 一律 404、`download_count` 全为 0、约 1GB 资产白占），GitHub 发布页对外
    等于不存在——这就是「release 没同步到 GitHub」的真实原因，不是同步缺失。
  - **不要在 `publish.ps1` 或本机手工上传产物到 GitHub**：同 tag 会与 CI 创建的 release 抢资产名，
    且本机只产 Windows/GNU 包（无 MSVC、无 Linux/macOS）；GitHub 侧一律以 CI 产物为准。
  - 构建 job 失败 ⇒ 该 tag 完全没有 release（v1.0.640 / 642 / 645 即如此，release 列表缺号）。发布后核对：
    `GET /repos/chydroid/sinocode/releases/tags/vX.Y.Z` 返回 200 且 `assets == 6`（Linux/macOS amd64+arm64/
    Windows 四个 CLI 包 + NSIS 安装包 + `SHA256SUMS.txt`；token 优先环境变量 `GITHUB_PAT`，兼容
    `GITHUB_TOKEN`；注意本机 `curl` 被网络栈拦截返回 000，改用 .NET / `Invoke-WebRequest`）。
  - **GitHub 侧 `SHA256SUMS.txt` 由 release.yml 生成（2026-12-12 起）**：缺少校验和文件时客户端会退回
    「跳过校验并告警」，不要在 CI 里删掉该步骤。
  - **发布后回读核对已内置**：`publish.ps1` 推送 Gitee 源码/tag 后会只读查 GitHub
    `GET /repos/chydroid/sinocode/releases/tags/vX.Y.Z`，核对 `draft=false`、附件数 6
    且含 `SHA256SUMS.txt`（不符时会打印实际资产名，便于定位哪个 build job 挂了）。
    镜像/CI 异步常有延迟，404 或附件不符只 Warn 不判发布失败；确认不需要时可
    `-SkipGitHubCheck` 跳过。-WhatIf 下不核对。
  - **发布新版本时提交工作树全部改动，不论作者**（2026-12-13 起，维护者确认）：`publish.ps1` 的待提交清单来自
    `Get-ChangedPaths`（全量 `git status --porcelain`），**默认不带 `-OnlyPaths`**，
    把所有人未提交的改动一起 commit 并打上 tag；发版前用 `-WhatIf` 核对完整清单即可。
    `-OnlyPaths a,b` 仍保留为可选收窄手段（只提交白名单 + 版本同步确定性产物
    `Cargo.toml` / `Cargo.lock` / `gui/package.json` / `gui/package-lock.json` /
    `gui/src-tauri/tauri.conf.json` / `README*.md`），但**不再是默认要求**；
    用了它时 `CHANGELOG.md` 不在自动名单内，须显式列入。
- **检查更新单源（2026-12-22 起）**：CLI `crates/sinocode-cli/src/updater.rs::check_for_updates`
  与 GUI `gui/src-tauri/src/update.rs::check_update` 直接查 GitHub
  `api.github.com/repos/chydroid/sinocode/releases`（过滤 `draft=true`）；不再访问 Gitee release API，
  也不再保留 `tags.atom`/`GITEE_TOKEN` 匿名兜底。按同一套平台/架构/形态过滤取**版本号最高**者；
  GitHub 可选 `GITHUB_TOKEN`（或本机约定的 `GITHUB_PAT`，两者取前者优先，仅提升限流额度，客户端全程只读）；
  未设置时匿名只读（60 次/小时，25 分钟一次检查远够）。CLI/GUI 更新失败提示中的手动下载链接、
  `/upgrade` 指引统一指向 `https://github.com/chydroid/sinocode/releases`。

## 4. Git 与文件安全

- 提交格式：`<type>: <description>`（`feat/fix/refactor/docs/chore/test`）。
- 多个 Agent 可能并行改同一工作树：**日常提交只提交本次自己改的文件**，`git add <path1> <path2>`；禁止 `git add -A` / `git add .`；提交前 `git status` 复核。**例外：发布新版本时提交全部改动、不论作者**（见 §3，由 `publish.ps1` 默认全量提交）。
- **同一文件混有他人未提交改动时**：`git add <file>` 会把整个工作区版本入索引、带走同事改动。正确做法是用基线重建索引版本：
  ```bash
  git show HEAD:<file> > .tmp && <用脚本插入自己的改动> \
    && HASH=$(git hash-object -w .tmp) \
    && git update-index --cacheinfo 100644,$HASH,<file> && rm .tmp
  ```
  `git apply --cached` 在 `core.autocrlf=true` 下常报 `patch does not apply`，别用。暂存后必须 `git diff --cached <file>` 逐 hunk 核对。
- `cargo fmt --all` 会格式化工作树里他人未提交的代码。只改自己文件用 `rustfmt --edition 2021 <file>`，`cargo fmt --all --check` 留收尾。
- 禁止 `git reset --hard`、`git checkout .`、`git clean -fd`、`git stash`、`--no-verify`、force push。`publish.ps1` 会自行提交并打 tag。
- 删除自己写出的源码/项目文件必须走 Windows 回收站，只有 `target*/`、`node_modules`、构建缓存等可再生文件可永久删除。**本机例外**：安全策略禁止 `Add-Type` 与 COM 实例化，此时对 git 已跟踪且已提交的源码用 `git rm`，靠 `git restore --source=<commit> -- <path>` 完整恢复；禁止 `rm` / `Remove-Item` 直删源码。

## 5. 代码约定

- Rust：`clippy -D warnings` 零告警、`rustfmt` 默认格式、避免 async 执行器上同步阻塞 I/O。前端：函数式组件 + Hooks、禁 `any`，`tsconfig.typecheck.json` 含测试文件。
- `agent/` 改动小步 + 全量回归；串行/并行工具后处理必须共用 `finalize_tool_call`。
- 工具结果有多层截断语义（执行器层 / 上下文兜底 / 历史上限），改阈值前先查 CHANGELOG 事故记录。
- 改前端 Tauri 调用或升级 `@tauri-apps/api` 时，同步检查 `gui/e2e/mock-tauri.ts`：必须提供 v2 的 `metadata.currentWindow` / `transformCallback` / `__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener`，且所有启动期 `invoke` 命令给真实形状返回值（返回 `null` 会让前端 `null.length` 崩到错误边界）。
- 新增外部接口（RPC / JSONL / HTTP）同步更新 `docs/rpc.md`、`docs/json.md`、`docs/sdk.md` + 事件快照测试，README「文档」段补链接。
- MCP 握手/版本/请求头/通知/结果解析变更：同步 `sinocode-tools/tests/mcp_conformance.rs` scenario 并复核基线（规则见 `docs/mcp-conformance.md` §5），禁止把真实失败登记进 `failing`。改 MCP server 侧（能力声明/通知/`serve` 循环）必须跑 `cargo test -p sinocode-tools --test mcp_server_protocol`——它断言的**时序**（握手前不发、响应后发、不重复、多次变更合并）无法靠单测内部函数替代。
- 工具结果改写只走 `HookEvent::ToolResult` + `HookManager::fold_tool_result`，**三条**生产路径都要接：GUI `finalize_tool_call`、CLI `process_tool_calls`、异步 `apply_async_completion`；`PostToolUse` 保持只读 Observer。
- `/reload`（及 `/trust`、插件安装等复用 `reload_plugin_runtime` 的路径）重建 `PluginRuntime` 后必须：重新 `register_sdk_extension_tools`、把新 `hook_manager` 注入 `AgentLoop`、按 `SessionStop → 重建 → SessionStart` 通知扩展并带 `reason=reload`。
- provider 级观测只走 `HookEvent::ProviderRequest/Response` + `HookManager::observe`（返回 `()`）。**两条**推理路径都要接：`stream_inference.rs` 的 `try_stream_inference` / `try_route_stream_inference` / `try_route_non_stream_inference`（含流式/非流式回退/路由四分支）+ `run_single.rs::infer_stream`（子代理单轮，含 mid-stream retry）。两个事件保持只读，**不得**下放 header/payload 改写。契约见 `docs/sdk.md` §4。
- stdio 传输只允许**一个常驻 reader 独占 stdout**：请求侧先向 `ResponseRouter` 注册 oneshot 再写 stdin，通知交 `handle_stdio_notification`。不要退回「每请求自己持 stdout 锁读行」。契约见 `docs/mcp-conformance.md` §6。
- 消息稳定 id **只在会话持久化里出现**：`ChatMessage` 的自定义 `Serialize` 有意不输出 id（provider 请求体 / RPC / headless JSONL 字节不变）；`SessionData` / `SessionSnapshot` / `MessageRewindSnapshot` 走 `serialize_messages_with_ids`，旧文件由 `ensure_message_ids` 确定性回填；导出条目 id 取 `msg.id`。整段重写必须继承 id：压缩三路走 `carry_over_message_ids`、检查点快照走 `conversation_snapshot_json`。
- 接线 needle：新增/修改后先跑 `cargo fmt --all` 再跑门禁（rustfmt 折行会让 needle 静默失效）；needle 不得出现在注释或测试里（会让 `minFiles` 虚高假通过），负向验证须整行删除；新增文件先 `git add`；needle 取函数名即可（`&session` 与 `session` 差一个文件）；同文件多处调用用 `minHits` 而非 `minFiles`。
- 运行时条目树（P4）：投影只在请求构建时生效、`messages` 永远保存原始历史；`/save` 与退出保存走 `runtime_entry_tree()`，`/resume` 后 `set_entry_tree`；分支绝不自动删除（压缩摘要掉分支点时 `/tree` 标注 + warn）；分支/编辑随 `SessionData.entry_tree` 持久化。详见 `session_tree.rs`。

## 6. 已知技术债（动之前先读，别重复立项）

| 项 | 状态 | 依据 |
|---|---|---|
| MCP OAuth | 挂起，评估结论「现在不做」 | `docs/mcp-oauth-assessment.md:116` |
| task graph 阻塞变化回调 | 未做，不宣称完整调度可用 | `task/sched.rs`（阻塞原因为无状态纯函数） |
| `script` 会话级隔离 | 未实现；`tools.result_json` / `tools.search` / `tools.describe` 已落地 | `registry/mod.rs`、`script/host.rs` |
| 官方 `@modelcontextprotocol/conformance` | 未接入；需协议升级 + OAuth 决策 + HTTP server/adapter；离线自建套件已进 CI | `docs/mcp-conformance.md` §3-4 |
| `notifications/tools/list_changed` | client 侧已接线（代次 → 轮次边界刷新），server 侧已声明并下发（响应后补发、多次变更合并）；两侧受 stdio 单流限制 | `docs/mcp-conformance.md` §6 |
| `trajectory.rs` | 已补只读导出（`--kind` / `--limit` / `--json`），坏行跳过；本地审计流、非遥测契约 | `trajectory.rs::read_session`、`docs/rpc.md` |
| Playwright e2e | 已进 CI（`gui-e2e` job） | `gui/e2e/`、`ci.yml` |
| 模型能力元数据双源 | `model_catalog`（精确值）与 `ProviderConfig::max_context_window`（保守预算）**语义不同、有意并存**，强行统一会改变压缩预算 | `model_catalog.rs`、`provider/types.rs` |
| `<deferred_tools>` 静态索引 / `search_tools` 仅 MCP 时注册 | 有意设计（保 Tier1 前缀字节稳定、不给基线会话增负担），改动态检索会动 prompt cache | `registry/mod.rs` |
| 依赖逐项 exact-pin | 有意不做：caret 范围 + 入库锁文件 + CI `--locked`（禁 `--no-deps`）+ `npm ci` + rustsec audit 保证可复现 | `SECURITY.md` §4 |
| `ProtocolEvent::ToolProgress` 零调用 | 不是死代码、不要接线到 `run_command`：它是 SDK 开放交换格式，运行时流是 `AgentStreamEvent`（已有 `CommandOutput` 逐行输出） | `protocol.rs`、`agent/mod.rs` |
| `context_edit` 运行时化 / 消息稳定 id / stdio 常驻 reader / provider 级观测钩子 | 均已接线并带回归契约；边界与实现见源码与 CHANGELOG，勿按旧描述当未做 | `session_tree.rs`、`agent/mod.rs`、`mcp/`、`hooks_sandbox.rs` |
| `Scheduler::evaluate_all` 等零外部调用 | 不是未接线循环：`Scheduler` 是只读派生视图 API，项目没有可执行任务队列；禁止为接线而接线的空调用 | `task/sched.rs`、`task/consume.rs` |
| Virtual Models / per-model compaction overrides | 真实未覆盖，需独立立项（逐请求路由 + sticky cache + 分支状态；compaction overrides 触碰事故阈值） | `D:\develop\pi\...\docs\virtual-models.md` |
| `HookEvent::default_mode()` 零生产调用 | 未接线、勿当已生效（默认恒为 Gate，改它会改变 Observer 语义，属行为变更须独立实测） | `hooks/mod.rs`、`hooks/tests.rs` |

## 7. 对照 Pi 的口径

Pi（`D:\develop\pi`）与本项目不是同类竞品，只取设计不抄代码。已证伪、不要再提的「差距」：工具输出双限、provider 溢出模式、重试/熔断、卡死检测、崩溃恢复要么等价要么本项目更强（详见 CHANGELOG 对标记录）。Pi 无内置权限系统，本项目沙箱/审批/审计明显更强，不得为对齐而削弱。
