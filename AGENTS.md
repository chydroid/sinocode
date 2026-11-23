# SinoCode 项目规则（人类与 AI Agent 共同遵守）

本文件是**本仓库**的开发规则，优先级高于通用习惯。用户项目里的 `SINOCODE.md` /
`CLAUDE.md` / `AGENTS.md` 是被本工具读取的**用户指令**，与本文件无关。

## 1. 第一原则：移植 → 接线 → 验证接线

`docs/pi-gap-analysis-2026-10.md` §2 曾查出 7,724 行「实现了但全仓零调用」的死代码，
其中两个模块明确标注「借鉴 Pi」。此后同类问题又出现过（一等扩展 `Extension::tools()`、
`context_selector.rs`、`swarm.rs`；前者已接线，后两者于 2026-11-14 核实零引用后删除）。因此：

- 新增模块**不算完成**，必须有**真实生产调用点**（不是 `pub use` 重导出、不是只有测试调用）。
- 声明「能力已具备」之前，先 grep 调用点并在回复里给出 `文件:行号`。
- 每个接线点补一条能证明调用发生的测试；`scripts/check-wiring.ps1` 用契约断言防接线被删。
- 新增 `pub mod` 还会进入**零引用棘轮**：没有真实装配点，CI 直接失败；确属假阳性或
  有意暂存，须人工核实后 `-UpdateBaseline` 登记并 review diff。扫描会排除整行注释
  （旧版曾被 `swarm.rs` 文件头「均未调用任何 `swarm::` API」这句自述骗过），禁止靠
  注释、空调用或仅供测试调用伪造引用。
- 台账项**只是候选**（含 re-export 假阳性），**不得**仅凭台账删除代码，必须人工核实。

## 2. 验证顺序（改代码后，按序跑完再汇报）

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p sinocode-tools --test mcp_conformance   # MCP 协议基线回归判定
pwsh ./scripts/check-wiring.ps1                      # 接线契约 + 零引用棘轮
cargo metadata --locked --format-version 1 > /dev/null  # 锁文件与 manifests 一致
cd gui && npm run typecheck && npm run test
cd gui && npx playwright install chromium && npm run test:e2e
```

- **分层验证：局部改动先跑靶向，别一上来跑 workspace 全量**（2026-11-23 实测教训）。
  `sinocode-core` 是 2500+ 单测的巨型 crate，`[profile.test]` 是 `opt-level = 1`，
  `sinocode-tools` 又被单独设成 `opt-level = 3`。工作区里任一 crate 有改动，一次
  `cargo test --workspace` 的编译成本就是 **1 小时量级**（实测：只改 core 一个函数，
  全量跑 62 分钟仍未结束，被迫 kill），且跑不完会一直占着 `target/.cargo-build-lock`，
  把后续所有验证堵死。按下述顺序递进：
  1. `cargo check -p <crate>` —— 先确认能编
  2. `cargo test -p <crate> --lib <模块过滤>` —— 只跑受影响模块，如
     `cargo test -p sinocode-core --lib harness_intel`
  3. `cargo test -p <crate>` —— 该 crate 全量（含集成测试）
  4. 上面的完整序列 —— 提交前收尾跑一次，或交给 CI
  改 core 的公共 API 会强制重编所有下游 rlib（实测约 20 分钟/次），因此**一次改完
  再验证**，不要边改边逐个 crate 跑。前端 vitest 不受此影响，随时可跑。
- 只改文档时跳过 Rust/前端编译，但仍要跑 `check-wiring.ps1`（文档可能改了契约说明）。
- `cargo metadata --locked` **不要加 `--no-deps`**：实测它会跳过锁文件校验，
  把工作区版本从 `1.0.573` 改成 `1.0.574` 后，`--no-deps` 仍返回 0，完整解析才报
  exit 101「cannot update the lock file ... --locked was passed」。CI 的
  `Reproducible Dependencies` job 用完整解析口径。
- 门禁口径：前端 vitest 在 Windows 上默认并发会抢写模块缓存报 `EPERM`，且会**静默少跑文件**
  （2026-11-15 实测：35/38 文件、286/473 用例、3 errors、exit 1）。`gui/package.json` 的
  `test` 已固化为 `vitest run --no-file-parallelism`（37 文件 / 472 passed / 1 skipped）；
  发布质量门与 CI 都走 `npm run test`，**不要退回裸 `vitest run`**。手动跑时如需进一步
  隔离缓存，可再把 `$env:TEMP/$env:TMP` 指向项目内临时目录。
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
- **同一文件里混有他人未提交改动时**（2026-11-23 实测）：`git add <file>` 会把整个
  工作区版本入索引，把同事的改动一起带走——`scripts/check-wiring.ps1` 这类多人共用的
  清单文件最容易中招（当时 `git add` 一整个文件带进了 3 条别人的契约）。正确做法是
  用基线重建索引版本：
  ```bash
  git show HEAD:<file> > .tmp && <用脚本插入自己的改动> \
    && HASH=$(git hash-object -w .tmp) \
    && git update-index --cacheinfo 100644,$HASH,<file> && rm .tmp
  ```
  `git apply --cached` 在 `core.autocrlf=true` 下常报 `patch does not apply`，别用它。
  暂存后必须 `git diff --cached <file>` 逐 hunk 核对，确认只含自己的改动。
- 另注：`cargo fmt --all` 会顺手格式化工作树里他人未提交的代码，使其 diff 掺入格式化
  噪音。只改自己文件时用 `rustfmt --edition 2021 <file>`，把 `cargo fmt --all --check`
  留到收尾。
- 禁止 `git reset --hard`、`git checkout .`、`git clean -fd`、`git stash`、`--no-verify`、
  force push。`publish.ps1` 会自行提交并打 tag。
- 删除自己写出的源码/项目文件必须走 Windows 回收站（`Remove-ToRecycleBin`），
  只有 `target*/`、`node_modules`、构建缓存等可再生文件可永久删除。
  **本机例外（2026-11-14 实测）**：安全策略禁止 `Add-Type` 编译 .NET 与 COM
  实例化，两条常见回收站 API 路径都被拦。此时对 **git 已跟踪且已提交** 的源码
  用 `git rm`，靠 `git restore --source=<commit> -- <path>` 完整恢复，可逆性
  不低于回收站；禁止改用 `rm` / `Remove-Item` 直接删源码来绕过。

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
- 改 MCP **server** 侧（`mcp_server.rs` 的能力声明 / 通知 / `serve` 循环）时，
  同步跑 `cargo test -p sinocode-tools --test mcp_server_protocol`。它用内存
  duplex 驱动生产 `serve()`，断言的**时序**（握手前不发、响应之后发、不重复、
  多次变更合并）无法靠单测内部函数替代；不要把它改成只测 `handle_request`。
- 工具结果改写只走 `HookEvent::ToolResult` + `HookManager::fold_tool_result`，
  契约见 `docs/sdk.md` §4。**三条**生产路径都必须接：GUI `finalize_tool_call`、
  CLI `process_tool_calls`、异步 `apply_async_completion`；缺一路会出现模型与
  UI/审计看到不同内容。`PostToolUse` 保持只读 Observer，不要给它加改写能力。
- `/reload`（以及 `/trust`、插件安装等复用 `reload_plugin_runtime` 的路径）
  重建 `PluginRuntime` 后必须做三件事：重新 `register_sdk_extension_tools`、
  把新 `hook_manager` 句柄注入 `AgentLoop`、按 `SessionStop → 重建 →
  SessionStart` 通知扩展并带 `reason=reload`。只换 runtime 会让工具与 hook
  仍指向旧句柄。
- provider 级观测只走 `HookEvent::ProviderRequest` / `ProviderResponse` +
  `HookManager::observe`（返回 `()`，结果不可消费）。**两条**推理路径都必须接：
  `stream_inference.rs` 的 `try_stream_inference` / `try_route_stream_inference` /
  `try_route_non_stream_inference`（含流式、非流式回退、路由四分支），以及
  `run_single.rs::infer_stream`（子代理单轮，含 mid-stream retry）；缺一路会让
  插件只看到半截请求链。两个事件与 `PostToolUse` 一样保持只读，**不得**下放
  header / payload 改写（core 层拿不到 HTTP headers/status，且开放改写等于允许
  插件篡改鉴权头）。契约见 `docs/sdk.md` §4。
- stdio 传输只允许**一个常驻 reader 独占 stdout**：请求侧必须先向
  `ResponseRouter` 注册 oneshot 再写 stdin，通知统一交 `handle_stdio_notification`。
  不要退回「每个请求自己持 stdout 锁读行」——那会让空闲期下行无人读，并需要
  `early_responses` 暂存表给并发请求擦屁股。契约见 `docs/mcp-conformance.md` §6。
- 消息稳定 id **只在会话持久化里出现**：`ChatMessage` 的自定义 `Serialize`
  有意不输出 `id`（provider 请求体 / RPC / headless JSONL 字节保持不变，
  不影响 prompt 前缀缓存）；`SessionData` / `SessionSnapshot` /
  `MessageRewindSnapshot` 的 `messages` 走 `serialize_messages_with_ids` 注入，
  旧文件由 `ensure_message_ids` 按「会话 id + 位置 + 内容」确定性回填。导出条目
  日志的条目 id 必须取 `msg.id`，不要退回位置式 `m{i}`，否则 `context_edit` /
  分支摘要无法跨导出定位。
  **整段重写消息的路径必须继承 id**：上下文压缩三路（LLM 摘要 / 规则压缩 /
  降级）统一调 `carry_over_message_ids`；检查点对话快照统一用
  `AgentLoop::conversation_snapshot_json`（内部走 `persisted_message_value`）。
  新写的「重建后直接赋值 `self.messages`」路径若绕过这两者，压缩/回滚后 id
  会整体漂移（落盘时才按内容派生）。
  **新增/修改接线契约 needle 后必须跑一次 `cargo fmt --all` 再跑门禁**：
  rustfmt 折行会让含 `.router.register(` 这类 needle 静默失效（本轮实测）。
  needle 也不能出现在注释或测试里——那会让 `minFiles` 计数虚高、门禁假通过
  （本轮两次踩到：`serialize_messages_with_ids` 被文档注释计数、
  `persisted_message_value(m)` 命中同文件的 `mod tests`）。负向实证同理：
  **注释掉的代码行仍含 needle**，摘接线做负向验证时必须整行删除。
  新增门禁只扫 `git ls-files` 已跟踪文件——新文件必须先 `git add` 再跑门禁，
  否则计数缺文件、minFiles 假失败/假通过（本轮实测）。
  **needle 必须与实际调用点的书写一致**：`runtime_entry_tree(&session)` 与
  `runtime_entry_tree(session)` 因一个 `&` 就差一个文件（本轮实测）；
  needle 取值时宁可短到只含函数名，也不要盯着某一处的实参写法。
  **同一文件内的多处调用点用 `minHits` 而非 `minFiles`**：`minFiles` 按文件
  计数，两条落盘路径都在 `session_store/mod.rs` 时永远无法表达「两处都要有」
  （本轮 `empty-session-tree-guard` 实测）。

- 运行时条目树（P4）**投影只在请求构建时生效，`messages` 永远保存原始历史**：
  `AgentLoop.entry_tree`（`session_tree.rs`）持有非活动分支（`OffPathBranch`）
  与追加式编辑（`ContextEditState`）；`project_context_edits` 在三个请求构造点
  （step_infer 路由/直连 + tool_execution 续写）应用删除/替换，tool 结果与
  带 tool_calls 的 assistant 移除时降级为占位符保 API 配对。压缩/rewind/
  checkpoint/UI/导出全部看原始数据，不要把投影结果写回 `self.messages`。
  **宿主保存/恢复必须成对**：`/save`、退出自动保存统一经 `runtime_entry_tree()`
  取树（不能沿用 existing 的旧值，`/clear` 后必须写 `None` 覆盖），`/resume`
  重建引擎后必须 `set_entry_tree`。只做一半的结果是「保存了但读不回」或
  「读回了但是旧树」，两种都表现为重启后分支消失。
  **分支绝不自动删除**：压缩重写消息链可能摘要掉分支点，此时分支不可切回，
  由 `/tree` 标注「⚠ 分支点已不在当前路径」+ 压缩后 warn 日志暴露，不做修剪。
  切换分支的确定性摘要走 `ContextManager::generate_branch_summary`（无 LLM）；
  分支/编辑随 `SessionData.entry_tree` 持久化（`OffPathBranch.messages` 也走
  `serialize_messages_with_ids` 钩子——默认 serde 会丢 id），恢复时分支消息 id
  与活动路径碰撞则按 `{session_id}/branch/{n}/{j}` 确定性重派生。条目日志导出
  顺序**分支/摘要在前、活动链在后、context_edit 最后**（parent=活动叶子）——
  解析侧 leaf 取最后一条条目，顺序错了活动路径投影就走偏。子代理
  （run_single）与 goal_gate/review 等辅助调用不挂投影（无编辑来源，刻意边界）。

## 6. 已知技术债（动之前先读，别重复立项）

| 项 | 状态 | 依据 |
|---|---|---|
| ~~`context_selector.rs` / `swarm.rs`~~ | **已删除**（2026-11-14，共 1,549 行）：全仓核实除 `pub use` 重导出外零生产引用；`swarm` 曾被注释里的 `swarm:: API` 自述骗过扫描。防复发改由 §1 零引用棘轮承担 | `git show df380b98:<path>` 可完整恢复 |
| MCP OAuth | 挂起，评估结论「现在不做」 | `docs/mcp-oauth-assessment.md:116` |
| task graph 阻塞变化回调 | 未做，不宣称完整调度可用 | `docs/pi-gap-analysis-2026-10.md:511` |
| `script` 会话级隔离 | 未实现；`tools.result_json` / `tools.search` / `tools.describe` 已落地 | `docs/plan-script-tool.md` §12 |
| 官方 `@modelcontextprotocol/conformance` 未接入 | 需先协议升级 + OAuth 决策 + HTTP server 或 adapter；离线自建套件已进 CI | `docs/mcp-conformance.md` §3-4 |
| `notifications/tools/list_changed` | **client 侧已接线**（代次 → 轮次边界刷新）；**server 侧已声明并下发**（响应后按代次补发、多次变更合并）。两侧同受 stdio 单流限制：空闲时推送要等下一条请求 | `docs/mcp-conformance.md` §6 |
| ~~stdio 常驻 reader~~ | **已接线**（2026-11-15，v1.0.575 后）：`stdio_reader::drive_stdio_reader` 独占 stdout + `ResponseRouter` 按 id 投递 oneshot；空闲期下行可实时读到，`early_responses` / `MAX_MISMATCH` 已删。cancel / Drop / 300s 超时 / EOF 诊断语义保持，restart 换 router。**边界**：本项目自带 MCP server 仍只在响应后补发 list_changed；client 不重入 `tools/list`，刷新仍在轮次边界。27 条接线契约中 3 条专属且经三条负向实证 | `docs/mcp-conformance.md` §6、`mcp/stdio_reader.rs`、`mcp/mod.rs` |
| `trajectory.rs` | **已补只读导出**：`sinocode session trajectory <ID>`（`--kind` / `--limit` / `--json`），坏行跳过不废文件；只读视图，仍是本地审计流、非遥测契约 | `trajectory.rs::read_session`、`commands.rs`、`docs/rpc.md` |
| Playwright e2e | **已进 CI**（`gui-e2e` job），5 个用例 / 本机与 Linux 均实测通过 | `gui/e2e/`、`ci.yml` |
| 模型能力元数据双源 | `model_catalog`（按模型精确值）与 `ProviderConfig::max_context_window`（provider 保守预算）**语义不同、有意并存**。强行统一会让 `gpt-4` 的压缩预算从 200k 掉到 8k，属行为变更，需独立实测 | `model_catalog.rs`、`provider/types.rs` |
| `<deferred_tools>` 静态索引 / `search_tools` 只在有 MCP 时注册 | 均为**有意设计**：前者保 Tier1 前缀字节稳定，后者不给基线会话增加工具负担。改成动态检索会动到所有会话的 prompt cache，需独立立项 | `registry/mod.rs:283, 826` |
| 依赖逐项 exact-pin | **有意不做**：caret 范围便于接收兼容安全补丁，精确版本由入库的 `Cargo.lock` / `package-lock.json` 固定；CI 用 `--locked`（禁 `--no-deps`）+ `npm ci` + rustsec audit 保证可复现 | `SECURITY.md` §4、`ci.yml` 的 deps job |
| `ProtocolEvent::ToolProgress` 零生产调用 | **不是死代码，不要接线到 `run_command`**：整套 `ProtocolEvent` 是 SDK 开放交换格式（仅 `lib.rs` 导出 + 协议单测），运行时流是 `AgentStreamEvent`，已有 `CommandOutput` 逐行流式输出，等价于 Pi `tool_execution_update`。headless 忽略它是「刻意保持 wire 稳定」的显式决定。把两套协议混接会造假接线 | `protocol.rs:499`、`agent/mod.rs:1225`、`headless_adapter.rs:195` |
| ~~`context_edit` 运行时化~~ | **已接线**（2026-11-15，P4）：运行时条目树落地——`AgentLoop.entry_tree`（`session_tree.rs`）持非活动分支与追加式编辑；`branch_at`（原位分支，配对安全复用 rewind 语义）/`switch_branch`（切换 + 确定性分支摘要注入）/`context_edit`（按稳定 id 删除/替换，分支相对锚点）；投影在 3 个请求构造点生效，tool 配对目标降级占位符。随 `SessionData.entry_tree` 持久化（id 防碰撞重派生），JSONL 导出树形（Pi v2 兼容）+ meta 保真往返。CLI `/branch` `/tree` `/checkout` `/context-edit`（别名 `/branches` `/co` `/edit-ctx`）。44 条契约中 14 条专属、5 条负向实证。**宿主持久化闭环（同日补齐）**：`runtime_entry_tree()` 统一供 `/save` 与退出自动保存取树，`resume_session_into` 恢复树（此前只恢复 messages，重启后分支全丢）；空会话保存时清树（TUI `/clear` 后保存不再留不可达分支）。**`/rewind` 已树化**：回滚前留快照，回滚后按消息身份公共前缀把被丢弃的尾部存为可切换分支（同一位置去重），文件回退仍由 `rewind_undo_snapshot` 负责。**剩余边界**：GUI 无条目树 UI（core API 与持久化已就绪）；子代理是独立会话（system + 任务描述，不继承父历史），**不挂投影是刻意边界**；压缩重写消息链可能摘要掉分支点 → 分支不可切回，`/tree` 标注「⚠ 分支点已不在当前路径」且压缩后打 warn，分支**绝不自动删除**；TUI 不持有 `AgentLoop`，无分支命令 | `session_tree.rs`、`agent/entry_tree.rs`、`session.rs`、`session_entry_log.rs`、`slash/session.rs`、`repl/status.rs` |
| ~~消息稳定 id / 会话存储迁移~~ | **已接线并补齐运行时重写路径**（2026-11-15，v1.0.575 后）：新构造器发 uuid、旧会话确定性回填（`ensure_message_ids`），协议 Serialize 不输出 id（wire 零变化），会话 JSON / 镜像 / 快照 / rewind 快照经持久化钩子注入，导出条目 id 取 `msg.id`。**整段重写也不丢 id**：压缩三路走 `carry_over_message_ids`（尾部未改动消息继承原 id、新消息即时 uuid），检查点快照走共用 `conversation_snapshot_json`。32 条接线契约中 5 条专属且逐条负向实证；旧会话兼容回放、跨进程稳定、provider wire 不含 id、压缩/rewind/checkpoint 保 id 均有测试 | `types.rs`、`session_store/mod.rs`、`session.rs`、`jsonl_mirror.rs`、`session_entry_log.rs`、`message_rewind.rs`、`agent/mod.rs` |
| `Scheduler::evaluate_all` / `should_wake` / `sleep_remaining_ms` / `failed_dependencies` 零外部调用 | **不是「未接线的调度循环」，禁止为接线而接线**：规划 M4 明确定义 `Scheduler` 是只读派生视图 API；`run_loop.rs` 的 task 接线只 emit `AgentRun` 事件，项目**没有可执行任务队列**。硬接进轮次边界只会变成「调用后丢结果」的空调用（§1 明令禁止）。`evaluate` 已被 `consume.rs` 生产消费 | `task/sched.rs:10-14,118`、`agent/run_loop.rs:325`、`task/consume.rs:105` |
| ~~provider 级观测钩子~~ | **已接线**（2026-11-15，v1.0.575 后）：`HookEvent::ProviderRequest/Response` 只读 Observer，两条推理路径各接一对请求/响应，24 条接线契约中 4 条专属且经三条负向实证。**边界**：core 拿不到 HTTP headers/status，刻意不开放 header 改写；goal_gate / review / digest / 连通性探测等辅助调用未覆盖，不宣称完整；stdout wire 未变 | `docs/sdk.md` §4、`agent/hooks_sandbox.rs`、`scripts/check-wiring.ps1` |
| Virtual Models / per-model compaction overrides | 真实未覆盖，仍需独立立项：Virtual Models 要逐请求路由 + sticky cache + 分支状态（P4 条目树已提供分支状态基座，但模型路由切换条目 `model_change` 仍未进运行时）；compaction overrides 触碰事故驱动的阈值。会话内条目树**运行时已落地**（见上「context_edit 运行时化」行）。勿与传输层/存储迁移外的改动混做 | `docs/pi-gap-analysis-2026-10.md` §12、`D:\develop\pi\packages\coding-agent\docs\virtual-models.md` |
| `HookEvent::default_mode()` 零生产调用 | **本轮新发现，未接线、勿当已生效**：全仓仅 `hooks/tests.rs` 调用；`parse_single_hook` 未指定 `mode` 时写死 `async_run: false`，`execute_hooks` 也只看 `async_run`，实际默认恒为 Gate。把 `effective_mode()` 最后一档改成 `event.default_mode()` 会改变 Observer 类 hook 的执行语义（可能让某些 deny 不再生效），属**行为变更**，须独立实测后再立；本轮只读性改由 `HookManager::observe` + SDK 净化保证，不依赖它 | `hooks/mod.rs:276,324`（`effective_mode` / `default_mode`）、`hooks/tests.rs` |

## 7. 对照 Pi 的口径

Pi（`D:\develop\pi`）与本项目不是同类竞品，只取设计不抄代码。已证伪、不要再提的
「差距」见 `docs/pi-gap-analysis-2026-10.md` §1：工具输出双限、provider 溢出模式、
重试/熔断、卡死检测、崩溃恢复要么等价要么本项目更强。Pi 无内置权限系统
（其 `README.md:90`），本项目沙箱/审批/审计明显更强，不得为对齐而削弱。
