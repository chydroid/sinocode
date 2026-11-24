# SinoCode ↔ DeepSeek Harness (DSH) 全面差距分析

日期：2026-11-23
对照仓库：`https://github.com/deepseek-ai/deepseek-harness`（本地 `D:\develop\sinocode-ref\deepseek-harness`，`master` @ `4b399c39`，2026-11-22）
本项目基线：`v1.0.593`（`bf482713`）

> 定位说明：DSH 是 TypeScript + Cordis 的「一切皆插件」harness，SinoCode 是 Rust + Tauri
> 的桌面/CLI 编码助手。两者不是同类竞品；本文只取**可移植的工程能力与产品能力**，
> 不照搬 Cordis 运行时，也不为对齐而削弱本项目已有的沙箱/审批/审计优势。

## 0. 结论摘要

1. **SinoCode 的「能力面」约为 DSH 的 1/4**：DSH 有 33 个工具包、76 个模型可见工具名、
   65 个 Web 客户端 `ui-*` 插件包；SinoCode 有 16 个内置工具（5 常驻 + 11 按需）、
   约 50 个 GUI 组件。缺口集中在 LSP、持久终端、后台作业控制、交付物、
   Office/浏览器/桌面操作。
2. **最致命的不是功能数量，而是「验证系统」**：DSH 有 369 个 keyless 录制会话快照场景、
   每文件 100% 覆盖率门禁、88 个 `verify-*` 生成物/文档门禁、基准预算；
   SinoCode 有 4,879 个 Rust 单测，但**没有会话级重放快照、没有覆盖率门禁、没有性能预算门禁**。
   这解释了「单测绿、产品坏」类事故为何仍会发生。
3. **安全上有两处结构性差距**：Windows 只有 Job Object 资源限制，没有文件系统写隔离
   （DSH 用受限令牌 + capability SID 做 `workspace-write`/`read-only`）；审批在**没有
   UI 应答者时回退到 `check_operation` 结果**，属于 fail-open，而 DSH 的
   `ApprovalOutcome` 对 `unavailable` 一律拒绝（fail-closed）。
4. **本项目在若干维度领先**：Windows 进程树回收、MCP 协议一致性门禁与 stdio 常驻 reader、
   Claude Code 插件兼容、`script` 两阶段沙箱脚本、记忆/做梦引擎、单文件 300 万行级
   Rust 工作区的接线棘轮。**这些不应为对齐 DSH 而削弱。**
5. **本轮可实施**：审批审计对 + fail-closed 选项、`job_list/job_output/job_kill` 工具、
   文档链接门禁。其余进入分阶段路线图，按「先验证系统、再安全、再能力面」排序。

## 1. 规模与形态

| 维度 | DSH | SinoCode | 说明 |
|---|---|---|---|
| 语言/构建 | TypeScript，pnpm workspace，406 个包 | Rust workspace，10 个 crate，~307,533 行 | 语言不同，不能按 LOC 直接比 |
| 源码行数 | packages/src ~568,474 行 | crates ~307,533 行 | DSH 另含快照/文档 30MB |
| 入口形态 | `dsh web` / `headless` / `sdk` / `acp` / `desktop` | TUI / headless / RPC / HTTP server / Tauri GUI | SinoCode 入口更贴近桌面 |
| 插件模型 | Cordis：服务/事件/可逆 effect，profile+bundle 组合 | 兼容 Claude Code 的 Skills/Hooks/Subagents/Commands + 市场 | 设计目标不同 |
| 会话模型 | append-only `SessionEvent` 日志，消息由日志**派生** | JSON 权威 + append-only JSONL 镜像（双写）+ `entry_tree` | SinoCode 已有镜像与审计 |
| 工具面 | 33 个工具包、76 个模型可见名 | 16 个内置（5 常驻 + 11 按需）+ MCP 动态工具 | 见 §3.2 |
| 测试 | 2,141 个测试文件；369 个快照场景；每文件 100% 覆盖 | 4,879 个 `#[test]`；492 个前端用例；1 个 e2e spec | 见 §3.5 |
| 文档 | 855 个 md；生成式目录 + 88 个 `verify-*` 脚本 | 22 个 md；无链接/生成物门禁 | 见 §3.5 |

## 2. 逐域对比

### 2.1 Agent loop / 会话 / 压缩

| 能力 | DSH | SinoCode | 判断 |
|---|---|---|---|
| 事件来源 | `SessionEventMap` 是唯一事实源，`deriveMessages()` 派生模型历史（`docs/subsystems/session.md`） | `SessionData.messages` 权威；`session_store/jsonl_mirror.rs` 追加镜像，`load_from_mirror` 可重建 | 等价度较高，但派生链是两条 |
| 回合状态机 | turn/step + `agent/pre-step`、`agent/request` waterfall；`assistant/attempt` 保留失败/重试/取消 | `agent/state_machine.rs`、`run_loop.rs`、`step_infer.rs` | 本项目建设完整，缺 `attempt` 级持久化 |
| 压缩 | `compaction/start|summary|end` 三段持久化，`start` 无 `end` 即崩溃孤儿锁；摘要走 `surfaceOp: replace` | `context/compaction.rs`、`compaction_safety.rs`、`compaction_event.rs`（内存统计） | 缺**持久化锁与孤儿检测** |
| 压缩后一致性 | 摘要后重建 system head，范围按 seq 精确替换 | 有 `carry_over_message_ids`、`tool_result_store` 保护、摘要 digest | 本项目已强，不列为缺口 |
| 分支/回退 | fork 存父前缀，`inheritedEventCount` | `entry_tree` + rewind + 分支摘要，已闭环 | **本项目领先**（GUI 无树 UI 是已知边界） |
| 重试 | 保留 assembly，请求序列 `startsRequestSeries` | 指数退避 + 熔断 + circuit_breaker.rs | 本项目不弱 |
| 会话检索 | `session-query`：SQLite FTS + surface 分类 + lineage | `session_search.rs` 内存索引 + CLI search | 中；缺 lineage/事件级 trace |
| 会话标题 | `ctx.sessionTitle` 单一 provider | memorable_name / title 逻辑 | 小 |

**可移植结论**：不改成 Cordis；只补两块——**压缩持久锁/孤儿检测**与**会话级重放快照**。

### 2.2 工具、沙箱、审批

| 能力 | DSH | SinoCode | 判断 |
|---|---|---|---|
| 工具注册 | 作用域注册（per-agent/preset），每步准入 schema | 分层：核心常驻 + `deferred` 按需装载（`registry/mod.rs:54,185`） | 本项目思路更省 token，保留 |
| 执行管线 | `tools/pre-execute|execute|post-execute` waterfall | `finalize_tool_call` 单一后处理路径 | 等价，本项目已统一 |
| 沙箱模式 | `read-only`/`workspace-write`/`danger-full-access`（`packages/sandbox/sandbox/src/index.ts:38`） | `strict_mode` + 路径/命令/域名白名单 + OS 沙箱 | 模式语义不对齐 |
| Windows 文件隔离 | 受限令牌 + capability SID + Low integrity（`packages/sandbox/sandbox-windows-acl/README.md`） | **仅 Job Object 资源限制**（`os_sandbox.rs:466+`） | **P0 安全缺口** |
| Linux/macOS | bwrap/Landlock/Seatbelt | bwrap/`sandbox-exec`（`os_sandbox.rs:7-8`） | 基本对齐 |
| 审批结果 | 封闭枚举 `allowed-once|rejected|cancelled|unavailable`，**fail-closed** | `Approved|Denied|AutoApproved`；无应答者时回退 `check_operation`（`guard.rs:151-167`） | **P0 fail-open** |
| 审批审计 | `approval/asked` + `approval/decided` 成对，绑定 request id | 单条 `AuditEntry`，含 `permission_request_id`（`audit.rs:52-70`） | 缺 asked 阶段，崩溃后无法复盘 |
| 会话级策略持久化 | `approval/policy` 事件，replay 可重建 | `strict_mode` 全局配置，无会话级覆盖 | 中 |
| 后台作业 | `job_list/job_output/job_kill` + 完成通知 | 有后台进程表与 `list/kill/check`（`impl_background.rs:744,829`），**无模型工具** | **可直接补齐** |
| 输出溢写 | spill 存全文 + locator + 检索指引 | `tool_result_store` + `read_tool_result`（内存/进程级） | 本项目够用，缺磁盘 locator |
| 截止时间 | `guard` 每回合 deadline enforcer | 单工具超时 + 脚本总预算 | 缺回合预算 |

### 2.3 扩展性与集成

| 能力 | DSH | SinoCode | 判断 |
|---|---|---|---|
| 运行时自省/自改 | `plugin_manager`、`cordis_inspect`、extensions | 市场安装 + `/reload` + SdkExtension 工具 | 本项目弱在自省 |
| 子代理 | 委托 + fork + 外部 provider（Codex/Claude Code）+ 控制工具 | 进程隔离、3 层、并行批次 | **本项目领先**（隔离更强） |
| 子代理控制 | `list_agents/send_message/wait_agent/interrupt_agent` | 仅派生，无消息/中断工具 | P1 |
| 团队任务板 | `team/*` + 4 个任务工具 | `task_tree` + `todo_write`/TaskGraphPanel | 本项目有轻量等价 |
| 工作流 | `workflow` + PTC（`run_code`） | `script`（Rhai 两阶段） | 思路等价，语言不同 |
| 计划/目标/日程 | plan mode + goals + schedule（RFC5545） | `plan_mode` 配置态；无 `exit_plan_mode`/goal/schedule 工具 | P1/P2 |
| 交付物 | `present` + deliverables + worktree 工具 | 无 | P2 |
| SDK | TS + Python + JSON-RPC；ACP | RPC + HTTP/SSE + headless JSONL（`docs/sdk.md` 明示无稳定 SDK） | P2 |
| MCP | 客户端 + 资源工具 | 客户端 + **server 模式 + 一致性门禁 + 常驻 reader** | **本项目领先** |
| 技能 | skill 目录/加载工具 | Skills + 兼容 Claude Code | 对齐 |

### 2.4 GUI / UX

| 能力 | DSH | SinoCode | 判断 |
|---|---|---|---|
| 客户端 | Web（Electron 桌面）；65 个 `ui-*` 插件包 | Tauri + React；~50 组件单目录 | 规模差距大 |
| 会话渲染 | `ConversationNodeDefinition` 注册式节点/工具卡 | `ChatPanel.tsx` 硬编码消息渲染 | 扩展性差距 |
| 审批 UI | `ui-approval` + `ui-permission-presets` 一等公民 | `ConfirmDialog` + 设置项 | P1 |
| 作业/计划/目标/日程/团队面板 | 各自独立 `ui-*` 包 | 无 | P2 |
| 轨迹视图 | `ui-trajectory`、`ui-agent-team` | 仅 CLI `session trajectory` | P2 |
| 附件 | attachment store + 拖拽 + 图片卸载 | 图片内联，无附件存储/卸载 | P1（长会话爆上下文） |
| i18n | 强制 locale 字典，`verify-client-ui-i18n` | 中文硬编码为主 | 产品决策，P3 |
| 编辑器/终端/Diff | Monaco 通过 sidebar 插件 | **Monaco + Diff + 内联补全 + 终端** | **本项目领先** |

### 2.5 工程质量系统（最值得抄的一域）

| 门禁 | DSH | SinoCode | 判断 |
|---|---|---|---|
| 单测 | 2,141 文件 | 4,879 用例 | 本项目不弱 |
| **会话重放快照** | 369 场景（`snapshots/**/snapshot.yml`），keyless replay，录制/刷新/回放三态（`docs/testing.md`） | **0** | **P0** |
| 覆盖率 | 每文件 100%（`test:coverage`） | 无 | P1 |
| 性能预算 | `benchmarks/` + Linux PR 双分片门禁 | `performance-analysis.md` 文档 | P1 |
| 文档门禁 | `verify-md-links`/`verify-doc-refs`/`verify-doc-budgets`/生成式 tool/cordis catalog | 无 | **P1 且便宜** |
| 生成物新鲜度 | module-graph、config-catalog、cli-help 均校验 | 无 | P2 |
| 重复代码 | `.jscpd.json` 跨文件克隆检测 | 无 | P2 |
| 空 catch/未知断言 | `verify-empty-catch`、`verify-no-unknown-casts` | clippy `-D warnings` 覆盖一部分 | 部分等价 |
| 接线棘轮 | 无同等物（Cordis effect 自动回收） | **`check-wiring.ps1` 97 条契约** | **本项目领先** |
| 真实入口 smoke | built `lib/` + plain node + 真 API e2e | 1 个 Playwright spec；headless 有集成测试 | P1 |

**结论**：SinoCode 的「接线防死代码」比 DSH 强，但「产品级验证」远弱。
第一优先应是**快照重放 + 覆盖率 + 文档门禁**，而不是继续加工具。

### 2.6 Prompt / 上下文 / token

| 能力 | DSH | SinoCode | 判断 |
|---|---|---|---|
| system prompt 组装 | section 源 + `systemUpdates()` + `source.reset` | `context/prompt.rs` 增量构建 + 静态哈希 + `prompt_cache.rs` | 等价 |
| 工具 schema 准入 | 每步准入，作用域 | Tier1 常驻 + `<deferred_tools>` 索引 | 本项目更省 |
| token 计量 | `token-meter`：按 surface 节点定价 + usage 锚点 + 图像计价 | `token_counter.rs` BPE 模拟 + 校准因子 | DSH 更精确 |
| 上下文来源 | working-directory、session-reference、AGENTS.md、时间 | `@file/@symbol/@docs/@url`、项目指令、目录指令 | 本项目引用更全 |
| 图片/附件 | 附件存储 + 图像卸载（`image/offload`） | 内联 data URL | 长会话风险 |
| 压缩触发 | 精确 surface 定价 | 估算 + 阈值 | 中 |

## 3. 差距矩阵（按优先级）

| ID | 差距 | DSH 证据 | SinoCode 证据 | 影响 | 优先级 |
|---|---|---|---|---|---|
| G1 | 无会话级重放快照测试 | `docs/testing.md`；`snapshots/**/snapshot.yml` 369 场景 | `rg -l snapshot crates/*/tests` → 0；仅 1 个 e2e spec | 单测绿但产品坏的回归无法拦 | P0 |
| G2 | 审批无 UI 应答者时 fail-open | `docs/subsystems/approval.md`（`unavailable` → 拒绝） | `sandbox/guard.rs:151-167` 回退 `check_operation` | headless/CI 可能静默放行需审批操作 | P0 |
| G3 | Windows 无文件系统写隔离 | `sandbox-windows-acl/README.md` | `sandbox/os_sandbox.rs:466+` 仅 Job Object | 模型可越界写用户目录 | P0 |
| G4 | 审批审计缺 `asked` 阶段 | `approval/asked` + `approval/decided` | `sandbox/audit.rs:52-70` 单条终态 | 崩溃/超时后无法复盘请求 | P1 |
| G5 | 无覆盖率门禁 | `docs/testing.md` 每文件 100% | CI 无 coverage job | 死代码/未测分支无人发现 | P1 |
| G6 | 无性能预算门禁 | `benchmarks/` + PR 双分片 | 仅文档 | 长会话/大文件回归无感 | P1 |
| G7 | 无文档链接/引用门禁 | `scripts/verify-md-links.ts` 等 | `docs/` 21 个 md，无校验 | 文档腐化（本轮已见 README 链接风险） | P1 |
| G8 | 后台作业无模型工具 | `job_list/job_output/job_kill` | 有后端能力 `impl_background.rs:744,829`，无工具 | 模型只能 read_file + taskkill，易丢作业 | P1 |
| G9 | 无 LSP 工具 | `packages/lsp/*` + `lsp` 工具 | `rg -i lsp crates` 仅 1 条注释（`types.rs:395`） | 无法做定义/引用/诊断级重构 | P1 |
| G10 | 无持久终端工具 | `terminal_*` 6 个工具 + PTY 服务 | GUI 有终端面板，模型无工具 | 交互式命令/长驻 shell 不可用 | P1 |
| G11 | 附件存储与图像卸载 | `attachment` + `image/offload` | 图片内联 data URL | 含图长会话迅速撑爆上下文 | P1 |
| G12 | 压缩无持久锁/孤儿检测 | `compaction/start|summary|end` | `compaction_event.rs` 仅内存统计 | 压缩中崩溃后状态不可判定 | P1 |
| G13 | 子代理无控制面 | `list_agents/send_message/wait_agent/interrupt_agent` | 仅 `run_subagents_parallel` | 无法追问/中断/等待子代理 | P2 |
| G14 | 无计划/目标/日程工具 | `exit_plan_mode`/`create_goal`/`schedule_*` | `plan_mode` 仅配置；`exit_plan_mode` 等 0 命中 | 计划模式不可由模型正常退出 | P2 |
| G15 | 无交付物/工作树工具 | `present`、`enter_worktree/exit_worktree` | 0 命中 | 交付物与隔离开发流缺失 | P2 |
| G16 | 无运行时自省 | `cordis_inspect`、`plugin_manager` | 市场安装 + `/reload` | 排障与自改能力弱 | P2 |
| G17 | token 计量粒度粗 | `token-meter` 节点定价 + usage 锚点 | `token_counter.rs` 估算 | 压缩触发偏保守/偏晚 | P2 |
| G18 | 无生成式架构目录 | module-graph / config-catalog / cli-help 校验 | 无 | 架构漂移无门禁 | P2 |
| G19 | 无重复代码检测 | `.jscpd.json` | 无 | 复制粘贴扩散 | P2 |
| G20 | GUI 会话渲染不可扩展 | `ConversationNodeDefinition` | `ChatPanel.tsx` 硬编码 | 新工具卡需改核心 UI | P2 |
| G21 | 无会话级审批策略 | `approval/policy` 事件 | 全局 `strict_mode` | 不同会话无法独立策略 | P2 |
| G22 | 无团队/作业/计划面板 | `ui-jobs`/`ui-plan`/`ui-agent-team` | 无 | 功能不可见 | P3 |
| G23 | 无 voice/live-share | `ui-*` 对应包 | 无 | 差异化功能 | P3 |
| G24 | 死代码：`session_log.rs` 未接线 | —（SinoCode 自身规则 §1） | `memory_accessors.rs:723` 的 `set_session_log` 零调用；`log_entry` 恒为 no-op | 虚假「append-only 日志」能力；约 500 行死代码 | P1 |

> G24 的核实方法：
> `rg -n "set_session_log" crates` → 仅定义处 1 条；
> `rg -n "SessionLog::" crates` → 仅 `session_log.rs` 内测试；
> 因此 `AgentLoop.session_log` 永远 `None`，`log_entry` 不落盘。
> 修复方向二选一：接线（作为镜像之外的第二日志）或删除（推荐，因 `jsonl_mirror` 已覆盖）。

> **2026-11-24 实施状态**：G1（6 个重放夹具）、G2（`approval_policy=never` fail-closed）、
> G4（asked/decided 审计对）、G5（sandbox 覆盖率 ≥80%）、G7（文档链接门禁）、
> G8（job_* 工具）、G11（图片卸载）、G12（附件仓库）、G13（子代理控制面）、
> G17（token 计量粒度）、G24（删除 `session_log.rs`）已落地；G5 的门槛已扩围到
> `sinocode-tools`，G6 性能预算也已进 CI。见
> `docs/dsh-improvement-plan-2026-11-23.md` §6–§13。其余条目仍按原优先级推进。

## 4. 本项目领先、不得为对齐而削弱

1. **MCP**：`mcp_conformance` 离线套件 + stdio 单 reader + server 侧 `list_changed`（`docs/mcp-conformance.md`）。
2. **Windows 进程树**：Job Object `terminate_tree` + `BackgroundProcessHandle::Drop` 回收。
3. **子代理隔离**：真实子进程 + Job Object 回收，非线程隔离。
4. **`script` 沙箱**：两阶段登记/取结果 + 权限同一入口 + store 项目级持久化。
5. **接线棘轮**：97 条契约，DSH 无同等物（Cordis effect 自动回收，但跨仓死代码仍可能）。
6. **记忆/做梦**：`dreaming.rs`、`memory_graph.rs`、`distill.rs`。
7. **多入口一致性**：CLI/TUI/headless/RPC/server/GUI 共用 core。
8. **Claude Code 兼容**：Skills/Hooks/Subagents/Commands/`.mcp.json`。

## 5. 不建议照搬

| 项 | 原因 |
|---|---|
| Cordis 运行时/`ctx` 服务模型 | Rust 已有 trait + registry；移植等于重写，收益低于成本 |
| 406 包 monorepo 拆分 | DSH 为 npm 发布与插件市场服务；SinoCode 10 crate 更易维护 |
| U 盘式「一切皆插件」 | 会削弱现有沙箱/审批的单一强制入口 |
| Electron Web 客户端 | Tauri 已更轻；不重复造 |
| 每文件 100% 覆盖作为硬门槛 | Rust 巨型 crate 编译成本高；先做**增量/核心模块**门槛更现实 |
| 实验性包（browser-use/computer-use/office） | 依赖重、平台差异大；列为 P3 观察 |

## 6. 复现命令

```powershell
# DSH 规模
Get-ChildItem D:\develop\sinocode-ref\deepseek-harness\packages -Recurse -Directory |
  Where-Object { Test-Path (Join-Path $_.FullName 'package.json') } | Measure-Object

# SinoCode 测试数
(rg -n '#\[(tokio::)?test\]' crates -g '*.rs' | Measure-Object).Count

# G2 fail-open 证据
rg -n "has_notifier|auto_approve_low_risk" crates/sinocode-sandbox/src/guard.rs

# G8 后端已具备、工具缺失
rg -n "pub async fn (list_background_processes|kill_background_process|check_background_process)" crates/sinocode-tools/src/executor/impl_background.rs
rg -n '"job_list"|"job_output"|"job_kill"' crates/sinocode-tools/src

# G24 死代码
rg -n "set_session_log" crates
```
