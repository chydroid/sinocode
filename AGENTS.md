# SinoCode 项目规则（人类与 AI Agent 共同遵守）

本文件是**本仓库**的开发规则，优先级高于通用习惯。用户项目里的 `SINOCODE.md` /
`CLAUDE.md` / `AGENTS.md` 是被本工具读取的**用户指令**，与本文件无关。

## 1. 第一原则：移植 → 接线 → 验证接线

`docs/pi-gap-analysis-2026-10.md` §2 曾查出 7,724 行「实现了但全仓零调用」的死代码，
其中两个模块明确标注「借鉴 Pi」。此后同类问题又出现过（一等扩展 `Extension::tools()`、
`context_selector.rs`、`swarm.rs`）。因此：

- 新增模块**不算完成**，必须有**真实生产调用点**（不是 `pub use` 重导出、不是只有测试调用）。
- 声明「能力已具备」之前，先 grep 调用点并在回复里给出 `文件:行号`。
- 每个接线点补一条能证明调用发生的测试；`scripts/check-wiring.ps1` 用契约断言防接线被删。
- CI 的 `Wiring Contracts` job 硬门禁是接线契约；零引用模块台账**只是候选**（含 re-export
  假阳性），**不得**仅凭台账删除代码，必须人工核实。

## 2. 验证顺序（改代码后，按序跑完再汇报）

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p sinocode-tools --test mcp_conformance   # MCP 协议基线回归判定
pwsh ./scripts/check-wiring.ps1
cd gui && npm run typecheck && npm run test
cd gui && npx playwright install chromium && npm run test:e2e
```

- 只改文档时跳过 Rust/前端编译，但仍要跑 `check-wiring.ps1`（文档可能改了契约说明）。
- 门禁口径：前端 vitest 在 Windows 上默认并发会抢写模块缓存报 `EPERM`，且会**少跑文件**。
  正解：`$env:TEMP/$env:TMP` 指向项目内临时目录 + `npx vitest run --no-file-parallelism`
  （37 文件 / 472 passed / 1 skipped），跑完删临时目录。
- e2e 由 `playwright.config.ts` 的 `webServer` 自己起 Vite（端口 1420），**不需要**
  构建 Tauri GUI / 显示服务。CI 的 `gui-e2e` job 负责 `playwright install --with-deps chromium`。
  首次在本机跑需先执行一次 `cd gui && npx playwright install chromium`。
- `extension-wasm` 是**有意默认关闭**的 feature（wasmtime 约 20MB 编译增量不进核心
  二进制）。CI 的 `Feature Combos` job 专门覆盖「开」的一面。不要把它当 bug 改成默认开；
  发布二进制不含 WASM 扩展是产品决策，若需求变化须先讨论体积与安全边界。

## 3. 版本、发布与变更记录

- 版本号**唯一源**是根 `Cargo.toml` 的 `[workspace.package].version`；其余由
  `scripts/sync-version.ps1` 同步，禁止手改 `tauri.conf.json` / `package.json` / README。
- 发版只走 `pwsh scripts/publish.ps1 -Version X.Y.Z`；先 `-WhatIf` 核对「待提交改动」清单。
  脚本内建版本回读校验与产物名校验，不要跳过。
- 每个发布版本在 `CHANGELOG.md` **顶部**新开 `## [X.Y.Z] — 日期` 段，写根因/证据/验证结果。
- **硬约束**：任何以释放配额、腾空间为目的的清理，都不得删除历史 release 目录、
  Gitee 历史 release 及其附件。禁止 `-PruneHistory`。

## 4. Git 与文件安全

- 提交格式：`<type>: <description>`（`feat/fix/refactor/docs/chore/test`）。
- 多个 Agent 可能并行改同一工作树：**只提交本次自己改的文件**，`git add <path1> <path2>`；
  禁止 `git add -A` / `git add .`；提交前 `git status` 复核。
- 禁止 `git reset --hard`、`git checkout .`、`git clean -fd`、`git stash`、`--no-verify`、
  force push。`publish.ps1` 会自行提交并打 tag。
- 删除自己写出的源码/项目文件必须走 Windows 回收站（`Remove-ToRecycleBin`），
  只有 `target*/`、`node_modules`、构建缓存等可再生文件可永久删除。

## 5. 代码约定

- Rust：`clippy -D warnings` 零告警；`rustfmt` 默认格式；避免在 async 执行器上做同步阻塞 I/O。
- `crates/sinocode-core/src/agent/` 已由巨型 `agent.rs` 拆成目录，改动仍要**小步 + 全量回归**；
  串行/并行工具后处理必须共用 `finalize_tool_call` 路径，不要再造第二套。
- 工具结果有多层截断语义（执行器层 / 上下文兜底 / 历史上限），改阈值前先查
  `docs/pi-gap-analysis-2026-10.md` §7 与 CHANGELOG 里的事故记录。
- 前端：函数式组件 + Hooks，禁 `any`；`tsconfig.typecheck.json` 含测试文件，CI 用它。
- 改前端 Tauri 调用、或升级 `@tauri-apps/api` 时，同步检查 `gui/e2e/mock-tauri.ts`：
  该 mock 必须提供 v2 的 `metadata.currentWindow` / `transformCallback` /
  `__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener`，且所有启动期 `invoke`
  命令都要给真实形状的返回值（返回 `null` 会让前端对 `null.length` 崩到错误边界）。
  `smoke.spec.ts` 的「页面无运行时错误」用例会拦下这类回归。
- 新增外部接口（RPC / JSONL / HTTP）时，同步更新 `docs/rpc.md`、`docs/json.md`、
  `docs/sdk.md` 与对应的事件快照测试；README「文档」段同步补链接。
- 改 MCP 握手/版本/请求头/通知/结果解析时，必须同步更新
  `crates/sinocode-tools/tests/mcp_conformance.rs` 的 scenario 并复核基线，
  规则见 `docs/mcp-conformance.md` §5。禁止把真实失败直接登记进 `failing`。

## 6. 已知技术债（动之前先读，别重复立项）

| 项 | 状态 | 依据 |
|---|---|---|
| `context_selector.rs` / `swarm.rs` | 文件头自述从未生产构造，待接线或删除 | 两文件头部注释 |
| MCP OAuth | 挂起，评估结论「现在不做」 | `docs/mcp-oauth-assessment.md:116` |
| task graph 阻塞变化回调 | 未做，不宣称完整调度可用 | `docs/pi-gap-analysis-2026-10.md:511` |
| `script` 会话级隔离 | 未实现；`tools.result_json` / `tools.search` / `tools.describe` 已落地 | `docs/plan-script-tool.md` §12 |
| 官方 `@modelcontextprotocol/conformance` 未接入 | 需先协议升级 + OAuth 决策 + HTTP server 或 adapter；离线自建套件已进 CI | `docs/mcp-conformance.md` §3-4 |
| `notifications/tools/list_changed` 刷新链路 | **已接线**（通知代次 → 轮次边界刷新），但 stdio 无常驻 reader，空闲时推送不实时 | `docs/mcp-conformance.md` §6 |
| `trajectory.rs` 只写不读、无对外导出 | 本地 JSONL 审计流，非遥测契约 | `docs/rpc.md` |
| Playwright e2e | **已进 CI**（`gui-e2e` job），5 个用例 / 本机与 Linux 均实测通过 | `gui/e2e/`、`ci.yml` |
| 模型能力元数据双源 | `model_catalog`（按模型精确值）与 `ProviderConfig::max_context_window`（provider 保守预算）**语义不同、有意并存**。强行统一会让 `gpt-4` 的压缩预算从 200k 掉到 8k，属行为变更，需独立实测 | `model_catalog.rs`、`provider/types.rs` |
| `<deferred_tools>` 静态索引 / `search_tools` 只在有 MCP 时注册 | 均为**有意设计**：前者保 Tier1 前缀字节稳定，后者不给基线会话增加工具负担。改成动态检索会动到所有会话的 prompt cache，需独立立项 | `registry/mod.rs:283, 826` |

## 7. 对照 Pi 的口径

Pi（`D:\develop\pi`）与本项目不是同类竞品，只取设计不抄代码。已证伪、不要再提的
「差距」见 `docs/pi-gap-analysis-2026-10.md` §1：工具输出双限、provider 溢出模式、
重试/熔断、卡死检测、崩溃恢复要么等价要么本项目更强。Pi 无内置权限系统
（其 `README.md:90`），本项目沙箱/审批/审计明显更强，不得为对齐而削弱。
