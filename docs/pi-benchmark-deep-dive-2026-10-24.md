# SinoCode × Pi 逐文件深度对标报告

> **SinoCode 基线**：`v1.0.504`（HEAD `aadf18d7`，2026-10-24）
> **Pi 基线**：`36be9c612`（2026-10-23，`D:\develop\pi`）
> **方法**：逐文件读源码 + 全仓引用扫描 + 调用链核对；只读分析，未修改任何源码
> **与既有文档的关系**：`docs/pi-gap-analysis-2026-10.md` 已覆盖到 v1.0.503 的 A–F 对标；本报告做更深的逐文件核对，并**明确修正**其中已经过时的结论（见 §2.3、§10.1）。
>
> 标记约定：⚠️ 真差距（值得改）｜✅ 已领先（不要返工）｜🚫 不适用（架构不同，别抄）

---

## 0. 结论摘要

### 0.1 十条结论（按「值得投入」排序）

| # | 结论 | 性质 | 优先级 |
|---|---|---|---|
| 1 | **工作区信任是真空**：`WorkspaceTrustManager` 已实现但全仓无调用；项目 `.claude/.sinocode` 的 hooks、扩展、配置会被直接加载执行，克隆一个恶意仓库即可改写 `base_url`、执行 shell。 | ⚠️ 安全缺口 | **P0** |
| 2 | **工程门禁基本失效**：CI 只监听 `main/develop` 与 `v*` tag，而仓库日常在 `master` 上提交；`publish.ps1` 不跑测试、`git add -A`、默认删除历史 release。 | ⚠️ 流程缺口 | **P0** |
| 3 | **会话存储仍是「整份 JSON 覆写 + 消息数组」**，Pi 是「只追加条目树 + leaf 指针」。这决定了分支、回溯、压缩、崩溃恢复与长会话写入成本，是本轮最大的结构性差距。 | ⚠️ 架构差距 | P1 |
| 4 | **CLI 与 GUI 走两条工具后处理管线**：CLI `run_single → process_tool_calls`，GUI `run → finalize_tool_call`。v1.0.422 只统一了 `run()` 内部的串行/并行，模式分叉仍在。**v1.0.505 已统一（见 §2.4 实施状态）**。 | ✅ 已修复 | P1 |
| 5 | **压缩结果不是一等会话条目**：摘要只存在于 `ContextManager` + 消息数组里；压缩后保留段的 `tool` 消息被降级为 `user`，工具配对信息丢失。Pi 用 `compaction` 条目 + `firstKeptEntryId` + `systemMessage` 精确重放。**v1.0.505 已补压缩记录与工具配对（见 §4.3/§4.4 实施状态）；条目树仍留待会话 v2 阶段 B**。 | ✅ 已修复（树化待办） | P1 |
| 6 | **模型在系统里仍是一个字符串**：无 per-model 元数据（上下文窗口靠硬编码、价格双轨、未知模型 cost cap 失效）；`ReasoningEffort` 未接线、`structured_output` 无调用；OAuth 无刷新无锁。**v1.0.505 已补 per-model 目录、统一成本源、thinking 签名回放、reasoning_effort 接线与 OAuth 刷新/文件锁（见 §8.2/§8.3/§8.4 实施状态）；仅剩 `structured_output` 未接线**。 | ⚠️ 部分修复 | P1 |
| 7 | **工具层 SinoCode 的诊断更强，但有五个具体可借点**：批量多编辑、NFKC 模糊匹配、realpath 文件锁、命令行输出落盘、结构化 patch。 | 五个**全部落地（待 v1.0.505）**；过程中另修掉 Windows 非流式路径一个 >64KB 输出必挂的管道死锁（§5.4.1） | P2 |
| 8 | **扩展面是「声明式组件」对「进程内 typed API」**：短期不必追 JS runtime，先接信任门禁、配置分层、可复现安装、结构化 Hook 协议。 | ⚠️ 部分落地：信任门禁（§6）、配置分层（§10.2）、资源解析层与冲突诊断（§7.3）、可复现安装（§7.4）、结构化 Hook 协议（§7.7）已完成，待 v1.0.505；依赖解析与 GUI 来源展示待接线 | P1/P2 |
| 9 | **TUI 是代际差，但 SinoCode 的主界面是 Tauri GUI**：CLI/TUI 用户优先做编辑器、流式输入、工具卡片与审批补全；GUI 不在此报告深度内。 | ⚠️ 部分落地：审批分支闭合到执行器（§9.4）+ 四键可用性由执行器回答（§9.10）、生成期间输入可用 + follow-up 队列（§9.5）、编辑器第一批 词移动/kill-ring/undo（§9.6）、工具卡片化按卡选中展开（§9.12）——「静默吞指令」与「工具结果不留痕」的缺口已修；多行缓冲、steer 注入、键位配置化仍未做 | P2 |
| 10 | **上一版报告的两条重结论已过时**：`agent.rs` 28k 行/`step_execute` 双路径已通过 `cf165599` 拆分与 v1.0.422 `finalize_tool_call` 统一解决；`file_mutation_queue` 也已在 v1.0.419 接线。 | ✅ 已修复 | — |

### 0.2 一句话总结

**SinoCode 不是「能力不足」，而是「能力很多、边界与可复现性不足」。** 下一阶段最值钱的工作不是再加功能，而是把**信任、配置、CI、会话完整性**这四条地基补上；工具层的锦上添花应排在后面。

### 0.3 本报告相对上一版的增量

| 上一版结论 | 本版核对结果 | 证据 |
|---|---|---|
| `agent.rs` 28,343 行、单 `impl` 19,092 行 | **已过时**。`cf165599` 已拆为 `agent/` 模块树（36,358 行含测试），并引入 6,000 行体积门禁 | `crates/sinocode-core/src/agent/`、`scripts/check-file-sizes.ps1:36` |
| `step_execute` 串/并行双路径遗漏 | **已修复**。v1.0.422 提取 `finalize_tool_call`，串/并行共用；有回归测试 | `agent/async_tools/impl_finalize.rs:8-43`、`agent/tests/part1.rs:968-1094` |
| `file_mutation_queue` 是死代码、接线有死锁风险 | **已接线**（v1.0.419），且子代理共享同一 `Arc<ToolExecutor>`，队列是共享的 | `crates/sinocode-tools/src/executor/mod.rs:495-516` |
| CI 完全不运行 | **部分正确**：tag 会触发；但 `master` 日常推送与 PR 不触发，门禁仍形同虚设 | `.github/workflows/ci.yml:10-15` |
| 死代码 7,724 行已基本清理 | **仍有两处未被上一轮扫描覆盖的死机制**：`workspace_trust.rs`（636 行，零调用）、`SessionSnapshot`（生产零写入） | §6.2、§3.2 |

---

## 1. 基线、范围与方法

### 1.1 两个项目不是同类竞品

| | SinoCode | Pi |
|---|---|---|
| 形态 | Rust workspace（8 crate）+ Tauri GUI | TypeScript monorepo（13 包） |
| 主界面 | GUI 为主，CLI/TUI 为辅 | 终端 TUI 为唯一主界面 |
| 设计哲学 | 大而全的运行时：权限、审计、检查点、任务树、子代理、压缩管线 | 极简可扩展 harness：薄循环 + 钩子，其余交给扩展 |
| 强项 | 运行时鲁棒性、国内 provider、诊断信息、安全边界 | 会话模型、扩展 API、模型元数据、终端交互、工程化 |

**结论**：只能「取设计」，不能「抄代码」。本报告对每一项都标注是**真差距**、**已领先**还是**不适用**。

### 1.2 本轮实际读过的关键文件

- 主循环：`agent/run_loop.rs`、`agent/run_single.rs`、`agent/tool_execution.rs`、`agent/async_tools/impl_step.rs`、`impl_finalize.rs`、`agent/hooks_sandbox.rs`、`state_machine.rs`
- 会话：`session.rs`、`session_store/mod.rs`、`checkpoint.rs`；Pi `session-manager.ts`、`session.ts`
- 压缩：`context/mod.rs`、`context/compaction.rs`、`compaction_safety.rs`、`file_manifest.rs`；Pi `compaction/compaction.ts`、`branch-summarization.ts`
- 工具：`executor/write_edit.rs`、`read_file.rs`、`run_command.rs`、`search_shell.rs`、`file_mutation_queue.rs`、`tool_result_store.rs`、`validation.rs`；Pi `edit.ts`、`edit-diff.ts`、`read.ts`、`bash.ts`、`output-accumulator.ts`、`truncate.ts`、`file-mutation-queue.ts`
- 安全：`permission.rs`、`guard.rs`、`audit.rs`、`approval_queue.rs`、`os_sandbox.rs`、`workspace_trust.rs`；Pi `project-trust.ts`、`trust-manager.ts`
- 扩展：`plugins/runtime.rs`、`extensions.rs`、`hooks/mod.rs`、`marketplace.rs`、`skills.rs`；Pi `extensions/*`、`package-manager.ts`
- 模型：`sinocode-models/src/{auth,router,provider/*}.rs`；Pi `packages/ai/*`
- 界面：`sinocode-cli/src/{tui.rs,interactive.rs}`；Pi `packages/tui/*`
- 工程：`.github/workflows/*`、`scripts/publish.ps1`、`crates/sinocode-evals/*`

### 1.3 局限

- 未对真实 provider 做端到端压测；模型层部分结论基于静态调用图，而非线上表现。
- GUI 前端只核对了与后端契约相关的部分，未逐组件审计。
- Pi 的 commit 在持续变化，行号以 `36be9c612` 为准。

---

## 2. Agent 主循环与工具执行管线

### 2.1 Pi：薄循环 + 明确钩子

Pi 的 agent loop 只有几百行，核心是「一个循环 + 一组命名清晰的钩子」：

- 主循环：`packages/agent/src/agent-loop.ts:184-317`
- `prepareNextTurn`：每轮工具结果落地后、下一次请求前调用，可改写 `context/model/thinkingLevel`（`agent-loop.ts:195-210`，类型见 `types.ts:278`）
- `getFollowUpMessages`：agent 即将结束时取「停止时到达的消息」，非用户消息则保留（`agent-loop.ts:311-315`）
- 上下文变换与 LLM 消息转换是两个独立钩子：`transformContext` 与 `convertToLlm`（`types.ts:222-244`）
- 工具前后钩子：`beforeToolCall` / `afterToolCall`（`types.ts:326-341`）

**设计价值**：每一类「轮次间改写」都有唯一挂载点，压缩、模型切换、上下文注入不会散落在主循环的 if/else 里。

### 2.2 SinoCode 现状：钩子面已经不输，循环仍偏重

SinoCode 在 v1.0.502 已补齐 `PrepareNextTurn`，并且钩子面比 Pi 更宽：

- `PrepareRequest` / `PrepareNextTurn` / `FinishTurn` 均已存在（`crates/sinocode-plugins/src/hooks/mod.rs:54-75`）
- `PrepareNextTurn` 的实现与白名单改写：`crates/sinocode-core/src/agent/hooks_sandbox.rs:190-221`
- followUp 收尾消费：`crates/sinocode-core/src/agent/run_loop.rs:102`、`:1423`
- steering 队列：`run_loop.rs:17`

**结论**：✅ 钩子不是差距。真正剩下的差距在**执行路径的结构**，不在钩子数量。

### 2.3 修正：旧报告说的「双路径」已经换了一种形式

旧报告的结论是「`step_execute` 内串行/并行两份手工同步代码」，这个判断在 v1.0.422 后不再成立：

- 串行/并行的后处理已合并为 `finalize_tool_call`（`agent/async_tools/impl_finalize.rs:8-43`）；
- 回归测试明确断言两条路径结果一致（`agent/tests/part1.rs:968-1094`）；
- 巨型文件已被 `cf165599` 拆分，并有 6,000 行体积门禁（`scripts/check-file-sizes.ps1:36`）。

**但**：现在的分叉变成了 **CLI 与 GUI**：

| 入口 | 调用链 | 后处理实现 |
|---|---|---|
| CLI REPL | `sinocode-cli/src/repl/run.rs:279` → `agent/run_single.rs:115` → `run_single.rs:732` → `process_tool_calls` | `agent/tool_execution.rs:1609` 起（函数约 510 行），**Phase 3 内联**从 `:1864` 开始 |
| GUI / evals | `gui/src-tauri/src/commands/chat.rs:897` → `agent/run_loop.rs:268` → `async_tools/impl_step.rs:584/827` → `finalize_tool_call` | `agent/async_tools/impl_finalize.rs:43` 起（575 行） |

两份实现都在做同一组事：重复结果指纹、`store_tool_result`、上下文封顶、`ToolExecuted/Finished` 事件、`log_entry`、token 记账、连续失败熔断。**这正是历史上「补一处漏另一处」的土壤**——只是这次换成了按入口分叉。

> 证据（报告撰写时的状态）：`process_tool_calls` 的 Phase 3 从 `tool_execution.rs:1737` 开始，包含 `turn_result_fingerprints`、`store_tool_result`、`guard_context_overflow`、`cap_tool_output_for_history`、事件与日志；`finalize_tool_call` 在 `impl_finalize.rs:338-441` 重复了同一组步骤。
>
> **已修复（待 v1.0.505 发布）**：见 §2.4 的实施状态。

### 2.4 建议：让 `run_single` 复用同一后处理

- **方案 A（推荐，成本最低）**：让 `run_single` 内部改走 `run()` 的非流式模式，删除 `process_tool_calls` 的重复实现。风险是 `run_single` 依赖同步 CLI 事件语义，需要先对齐事件回放。
- **方案 B**：保留两条入口，但把 `process_tool_calls` 的 Phase 3 改为调用 `finalize_tool_call`，只保留「批量调度」差异。改动集中在 `tool_execution.rs:1737-2097`，可独立验证。
- **配套**：加一个「同一脚本化工具调用分别走 CLI/GUI 路径，断言 messages 与事件序列一致」的回归测试。现有的 `test_finalize_tool_call_is_identical_for_both_paths` 只覆盖 `run()` 内部，不覆盖入口分叉。

**实施状态（已完成，待 v1.0.505 发布）**：按方案 B 落地。`impl_finalize.rs` 现将后处理拆成四个共享步骤——
`try_tool_async_placeholder`（异步占位）、`record_tool_outcome`（记账：断路器 / 连续失败 /
冷却 / 写熔断 / 复用表）、`shape_tool_result_content`（轮询与同轮去重 / 编辑后钩子 /
封顶 / 截断提示）、`record_tool_result_effects`（token 审计 / hooks / 文件活动 / 事件总线 /
日志 / 软中断）；GUI 的 `finalize_tool_call` 与 CLI 的 `process_tool_calls` 都只负责
「消息入历史 + 事件运输 + 调度差异」。CLI 因此补齐了断路器、失败方案、编辑后钩子、
文件活动与软中断；GUI 补齐了冷却与写失败熔断挂接。权限延后（`pending_permission_denied`）
仍是 GUI 专属——CLI 没有审批消费者。回归断言为
`agent::tests::part1::test_cli_and_gui_paths_share_tool_post_processing`。

### 2.5 状态机：转换表仍对真实控制流无约束

- `transition_to` 只做赋值与日志，不校验合法性（`agent/state_machine.rs:195-204`）。
- 全仓仍有 13 处直接写 `self.state.state = ...`（如 `run_loop.rs:756/816/888/1172`），绕过 `handle_event` 的转换表。

**影响**：状态机的「合法性保证」是文档性的，不是执行性的。**优先级 P3**——不是当前 bug 来源，但会让后续改动难以推理。若要修，先在 debug 构建里给直接赋值加 `assert`，再逐步收敛。

---

## 3. 会话持久化、分支与回溯

### 3.1 两套模型的本质差异

| 维度 | SinoCode | Pi |
|---|---|---|
| 存储单元 | 一个会话 = 一个 JSON 文件（`SessionData`） | 一个会话 = 一个 JSONL 文件，逐条追加 |
| 写入方式 | 每次保存**序列化整份** `SessionData` 并原子覆写 | `appendFileSync` 追加一条 entry；仅在迁移/空文件时重写 |
| 历史结构 | `messages: Vec<ChatMessage>` 平铺数组 | `id/parentId` 树 + `leafId` 指针 |
| 分支 | `Session::branch()` 复制全部消息 + 前置一段确定性摘要 | `branch()` 只移动 leaf；下一条 append 自动形成新分支 |
| 压缩 | 摘要在 `ContextManager`，作为 `system` 消息插入消息数组 | 压缩是 `compaction` 条目，带 `firstKeptEntryId` + `systemMessage` |
| 元数据索引 | SQLite + JSON fallback（更强） | 扫描 JSONL 头部（并发受限） |
| 写入成本 | O(全部历史)，长会话越写越慢 | O(1) 追加 |

### 3.2 SinoCode 的代价（可观测证据）

1. **写放大**：`save_data` 克隆整份数据、`serde_json::to_string` 后原子写（`session_store/mod.rs:472-495`）。`atomic_write` 本身很扎实（同目录 tmp + `.bak` + `fsync` + rename，`session_store/mod.rs:596`），但每次保存都是全量。
2. **仓库自己承认会话文件会膨胀**：`compact_oversized` 的注释写明历史会长到「数百 MB」，导致启动/统计「数分钟、UI 假死」（`session_store/mod.rs:513-520`）。这是全量存储的直接后果。
3. **快照是死代码**：`Session::create_snapshot` 克隆全部消息，上限 50（`session.rs:515-544`）；但生产代码零调用，只有测试调用。GUI 读取的 `data.snapshots` 实际上永远是空数组。真正的回溯走 `checkpoint.rs`，两套机制并存。
4. **分支是全量拷贝**：`Session::branch()` 复制所有消息，并在前面加一条确定性摘要（`session.rs:700` 起）。分支越多，重复存储越多，且无法表达「两条分支共享同一段历史」。

### 3.3 Pi 的关键设计（值得借的四点）

1. **只追加 + 惰性持久化**：`_persist` 在首次用户/助手消息后才创建文件，之后每条 entry 追加（`session-manager.ts:1172-1196`）。
2. **树而非数组**：`_appendEntry` 设置 `parentId = leafId`，再把 `leafId` 指向新 entry（`session-manager.ts:1191-1196`）；`branch(id)` 只是移动 leaf（`session-manager.ts:1579` 起），不复制、不删除。
3. **压缩是一等条目**：`CompactionEntry` 含 `summary`、`firstKeptEntryId`、`tokensBefore`、可选 `systemMessage`（`session-manager.ts:91-104`）；`appendCompaction` 会捕获当前系统消息一并持久化（`session-manager.ts:1261-1285`）。
4. **上下文重建是纯函数**：`buildContextEntries(entries, leafId, byId)` 按树重建当前路径，遇到 compaction 就用 `firstKeptEntryId` 续接（`session-manager.ts:476-560`，`buildContextEntries` 在 `:1485`）。

补充一点**分支摘要**的差异：Pi 的 `branch-summarization.ts` 从最深公共祖先开始，按预算由新到旧收集被放弃路径，生成结构化 LLM 摘要并附文件清单；SinoCode 的 `branch()` 用确定性摘要（`session.rs:700` 起）。确定性更便宜、可复现，但对长分支会丢语义。建议默认保留确定性摘要，另提供受成本开关控制的 LLM 分支摘要，而不是直接替换。

### 3.4 具体影响场景

| 场景 | SinoCode 现状 | Pi 能力 |
|---|---|---|
| 从第 3 轮分叉再试一次 | 复制全部消息，两条历史各存一份 | leaf 移到第 3 轮，新分支共享旧前缀 |
| 从压缩前回溯 | 压缩摘要已是消息数组的一部分，回溯只能按消息索引，摘要位置语义模糊 | 压缩是条目，回溯到压缩前就是移动 leaf，摘要自然不被包含 |
| 压缩后重启 | 摘要作为 `system` 消息随 messages 落盘；系统提示重建依赖上下文状态 | 摘要随 compaction entry 落盘，`systemMessage` 精确重放 |
| 长会话每轮保存 | 全量序列化 + 原子写，成本随历史线性增长 | 追加一条 entry，成本近似常数 |
| 崩溃恢复 | 依赖 `.bak` 与原子写（强），但无「最后一条 entry 是否完整」的条目级校验 | JSONL 逐行，可截断到最后一条完整 entry |

### 3.5 建议：会话 v2 分三阶段，不要一次重写

- **阶段 A（低风险，1–2 周）**：新增 append-only JSONL **镜像**，与现有 JSON 双写；JSON 仍是读模型。目的是先拿到条目级审计、增量导出与崩溃校验，不影响现有 GUI。
- **阶段 B（2–4 周）**：为新会话引入 `message` 条目与 `parentId`；压缩写成 `compaction` 条目；分支改为 leaf 指针；旧 JSON 一次性迁移。保留 SQLite 索引（这是 SinoCode 的优势，不要丢）。
- **阶段 C**：读路径切换到条目树，JSON 退化为导出格式。
- **前置条件**：先补 §4 的「压缩条目」与 §2 的「后处理统一」，否则会话树会同时承载两套压缩语义。

### 3.6 不要照搬的点

- Pi 的 `appendFileSync` 是同步阻塞写；SinoCode 应使用带队列的异步追加，别把同步 I/O 引入 async 执行器。
- Pi 的会话列表靠扫描文件头；SinoCode 已有 SQLite 索引，应保留并扩展，而不是退回文件扫描。

---

## 4. 上下文压缩与恢复

### 4.1 SinoCode 已经很强的部分（不要返工）

| 能力 | 证据 |
|---|---|
| 4 层确定性管线（工具结果预算 → 历史裁剪 65% → 微压缩 → LLM 80%） | `context/mod.rs:1611` `compact_pipeline`；`:1632` 第 2 层 |
| 确定性 XML 摘要层级（actions/decisions/tool_calls/user_intents/context） | `context/mod.rs:1075` `compact` |
| 强制天花板 `enforce_context_ceiling`（零 LLM，4 级加力） | `context/mod.rs:866` |
| 文件清单跨压缩累积 | `file_manifest.rs:47,78` |
| 工具输出 2000 行 / 50KB 硬上限 | `context/compaction.rs:71` `hard_cap_tool_output` |
| 压缩请求携带工具 schema，复用主请求前缀缓存 | `agent/async_tools/impl_step.rs:1954-1998` |
| 摘要长度上限 6000 token / 6000 字符 | `context/mod.rs:159,163` |
| 质量校验、零删减防空转、幂等截断标记 | `context/mod.rs` 多处、`agent/async_tools/impl_step.rs:2038-2062` |

**结论**：✅ 上下文经济性整体强于 Pi。Pi 的压缩只有两个阈值与一个 cut 点，没有确定性天花板、没有 FileManifest、没有幂等标记。

### 4.2 Pi 值得借的四个机制

1. **cut 点绝不切工具结果**：`findCutPoint` 只考虑 user/assistant 消息，tool result 不会被切成孤立项（`compaction/compaction.ts:431-501`，注释在 `:436-437`）。
2. **split-turn 前缀摘要**：当 cut 落在轮次中间时，Pi 记录 `turnStartIndex/isSplitTurn`，对「轮次前半段」单独生成前缀摘要，而不是把整轮都保留或都丢弃（`compaction.ts:491-500`）。
3. **压缩条目 + 系统消息重放**：见 §3.3。`appendCompaction` 捕获 `systemMessage`，重启后能精确恢复压缩边界的系统提示与工具状态（`session-manager.ts:1261-1285`）。
4. **拒绝不完整摘要**：`stopReason === "error" | "length"` 的摘要一律不落盘（`compaction.ts:584-596`）；SinoCode 也做了类似拒绝，这一点已对齐。

### 4.3 真差距一：压缩不是一等条目（P1）

SinoCode 的摘要在 `ContextManager.compacted_summary`（`context/mod.rs:346`），压缩后由 `auto_compact` 作为 `system` 消息插到消息数组最前（`context/mod.rs:2909-2921`）。后果：

- 会话落盘时摘要只是普通 `system` 消息，无法与「它压缩了哪些条目」建立引用关系；
- 回溯/分支无法精确表达「压缩前/压缩后」；
- 重启后 `run_loop.rs:375` 需要专门处理「旧压缩摘要可能从会话恢复带入」的兼容逻辑。

**借法**：在会话 v2 中增加 `compaction` 条目，字段与 Pi 对齐（`summary/firstKeptEntryId/tokensBefore/systemMessage`），并让 `build_messages` 从条目重建，而不是从 `ContextManager` 状态注入。

**实施状态（已完成，待 v1.0.505 发布）**：新增 `CompactionRecord`（`summary / first_kept_index / messages_before / messages_after / tokens_before / mode / timestamp_ms`），规则压缩与 LLM 压缩两条路径都会产出一条记录（上限 64 条，超出从最旧淘汰）；记录挂在 `ContextSnapshot.compactions` 上，随会话 JSON **与会话 v2 JSONL 镜像**一同落盘，`apply_to` 恢复时回填。真正的条目树（阶段 B）仍按 §3.5 另行推进；本步先把「摘要压缩了哪些消息」变成可审计、可持久化的记录，避免 §3.5 阶段 B 同时承载两套压缩语义。

### 4.4 真差距二：压缩后保留段的工具消息被降级（P1）

`compacted_messages()` 的注释明确写道：`PromptMessage` 不存 `tool_call_id`，为避免孤立 tool 消息，**把所有 `tool` 消息转成 `user` 消息并加 `[工具结果]` 前缀**（`context/mod.rs:2975-2999`）。主压缩路径 `compact_with_llm` 成功后正是用它重建 `self.messages`（`agent/async_tools/impl_step.rs:2007-2011`）。

**影响**：

- 模型看到的是「用户说了一段工具输出」，而不是「某个工具调用的结果」，丢失工具名与调用关系；
- 多轮工具调用场景下，模型可能重复调用或误判结果归属；
- Pi 通过「cut 点不切工具对 + 保留原始条目」避免了这个问题。

**建议**：短期在 `compacted_messages` 中保留 tool 消息的 `tool_call_id` 与工具名（`PromptMessage` 增加可选字段），或让压缩后的保留段直接复用原始 `ChatMessage` 而不经过 `PromptMessage` 重建。这是**低风险、直接提升压缩后质量**的改动。

**实施状态（已完成，待 v1.0.505 发布）**：采用「保留原始 `ChatMessage`」方案，不改 `PromptMessage` 结构：

- `ContextManager` 新增 `compacted_keep: Vec<ChatMessage>`，规则压缩与 LLM 压缩收尾时留存**配对处理后的**保留段原始消息；`compacted_messages()` 优先返回「builder 中的 system 消息 + `compacted_keep`」，`assistant(tool_calls)` 与 `tool_call_id` 因此原样保留。只有无留存（旧状态 / 会话恢复）时才退回 builder 重建并保持旧的 `[工具结果]` 降级。
- LLM 收尾不再把保留段的**全部** tool 消息降级，改由 `normalize_compact_tail_pairing` 按 `call_id` 精确校验：配对完整则原样保留；assistant 的某个 call 没有结果、或其工具组里混入未被认领的 call_id，才把真正无法配对的部分降级为带标记的 user 占位（`[早期工具结果（配对消息已裁剪，仅保留片段）]` / `[孤立工具结果]`）。
- 回归测试：`test_llm_compaction_preserves_tool_pairing`、`test_compaction_record_is_first_class`、`test_orphan_tool_in_tail_downgraded_to_user`，以及三组 `normalize_compact_tail_pairing` 单测。

### 4.5 真差距三：没有 split-turn 处理（P2）

全仓未找到与 Pi `splitTurn` 等价的逻辑（`grep split_turn` 无生产命中）。SinoCode 的策略是「向前回退 cut 点直到 tool 配对成立，或放弃压缩」（`compaction_safety.rs`）。这保证了配对，但代价是：

- 当轮次很长时，回退可能保留远超预算的历史；
- 或者直接放弃压缩，导致水位继续升高。

**借法**：在 `safe_compaction_cutoff` 之后增加「轮次中间切分」分支：保留轮次起始的用户消息作为前缀摘要的锚点，对前半段单独摘要。成本中等，收益在长工具轮次场景明显。

### 4.6 真差距四：`safe_compaction_cutoff` 双实现（P2，已合并）

- ~~`crates/sinocode-core/src/compaction_safety.rs:138`~~ 已删除
- `crates/sinocode-core/src/context/compaction.rs:612`（保留，作为 Abort 语义的唯一入口名）

两份同名函数，修一个不惠及另一个。**建议**：保留 `compaction_safety` 为唯一实现，`context/compaction.rs` 改为 `pub use` 或删除。成本极低，属于「维护陷阱」类清理。

**实施状态（已完成，待 v1.0.505 发布）**：这一项分两步收敛，最终形态比原建议更严——
1. **算法只剩一份**（§8-3 时已完成）：`compaction_safety::safe_compaction_cutoff_with_policy(messages, cutoff, Unresolvable)` 是唯一实现，两条路径的差异只在策略参数（`Abort` = 返回 0 放弃压缩；`KeepOriginal` = 保持原 cutoff 继续截断）。
2. **同名歧义本轮消除**：删掉 `compaction_safety::safe_compaction_cutoff`（KeepOriginal 特化包装），硬截断路径 `agent/async_tools/impl_step.rs:1099-1102` 改为显式传 `Unresolvable::KeepOriginal`，并在注释里写清为什么这里不能是 Abort（悬空 ToolResult 由下游 `repair_unpaired_tool_calls` 兜底）。`compaction_safety` 单测里的 10 处调用改用测试内助记 `cutoff()`，注释点名「策略不该藏在函数名里」。
3. 现在 crate 里 `safe_compaction_cutoff` 这个名字**只有一个含义**（`context/compaction.rs` 的 Abort 入口，`lib.rs:171` 对外再导出的也是它），不会再出现「读到一个名字、两种失败语义、取决于在哪个模块」。
4. 验证：`cargo test -p sinocode-core --lib` 2155 例全绿（含 `compaction_safety` 的 11 例与 `context/tests.rs` 的 4 例 cutoff 回归），clippy 无新增告警。

---

## 5. 工具系统逐项对比

### 5.1 总表

| 维度 | 谁更强 | 结论 |
|---|---|---|
| 编辑诊断（stale/read-before-edit/nearest mismatch） | **SinoCode** | ✅ 保留 |
| 编码/BOM/CRLF 处理 | **SinoCode**（多编码、BOM、CRLF 多数派） | ✅ 保留 |
| 批量多编辑 | ~~**Pi**~~ → **已对齐**（v1.0.505 `edits[]` 原子应用） | ✅ 已借 |
| Unicode 模糊匹配 | ~~**Pi**~~ → **已对齐**（v1.0.505 NFKC 层） | ✅ 已借 |
| 结构化 patch | ~~**Pi**~~ → **已对齐**（v1.0.505 `metadata.patch`） | ✅ 已借 |
| 文件写锁 | ~~**Pi**（realpath）~~ → **已对齐**（v1.0.505 realpath 锁键） | ✅ 已修 |
| 命令输出内存边界 | **Pi**（有界缓冲 + 临时文件） | ⚠️ 可借 |
| 大文件读取/分页 | **SinoCode**（PAGING、编码、流式） | ✅ 保留 |
| 工具结果本地留存 | **SinoCode**（`tool_result_store`） | ✅ 保留 |
| Schema 校验缓存 | **SinoCode**（缓存编译） | ✅ 保留 |
| 截断语义统一 | 各自都有，SinoCode v1.0.504 正在迁移 | ⚠️ 收尾 |

### 5.2 编辑：SinoCode 的「诊断」更强，Pi 的「表达」更强

**SinoCode**（`crates/sinocode-tools/src/executor/write_edit.rs`）：

- 匹配三级：逐字精确 → 行尾容忍（LF/CRLF）→ 整行空白容忍并保留原缩进（v1.0.505 已扩为四级，中间插入 NFKC 模糊层：阶梯在 `write_edit.rs:462` `find_edit_matches`，容错提示在 `:270-285`）
- 文件陈旧检测（`:146`）、最近不匹配提示（`:548`、`:1352`）、相似文件深搜（`:111`）
- 多匹配消歧：`start_line ±5` 行窗口内取距离唯一最近的一处（等距才报错）、或 `replace_all`（`write_edit.rs:570` `select_spans_for_request`）
- 编码/BOM/CRLF 保留（`:108` 读、`:151` CRLF 多数派、`:745` 写）
- 内容对齐 diff（`similar::TextDiff`，`:640` `generate_edit_diff_with_stats`；格式契约 `diff_view.rs`，§9.26）

**Pi**（`packages/coding-agent/src/core/tools/edit.ts`、`edit-diff.ts`）：

- `edits[]` 批量编辑：每条独立校验唯一性与不重叠，最后一次写入（`edit.ts` 多编辑分支；`edit-diff.ts:264` 重复错误）
- 模糊归一化：NFKC、去行尾空白、智能引号/破折号/空格（`edit-diff.ts:28-37`）
- 模糊命中后**未改动行保持原字节**，避免整段重写（`edit-diff.ts:130-140`、`:182-200`）
- 返回 `details { diff, patch, firstChangedLine }`，便于 UI/重放

**可借点（按 ROI）**：

1. **批量多编辑**：SinoCode 一次只能改一处，多改要多次往返，且中间态可能被其他工具看到。建议给 `edit_file` 增加可选 `edits[]`，保持现有单编辑参数兼容；所有编辑先校验再一次性原子写。
2. **NFKC 模糊层**：在现有「整行空白容忍」之前加一层 NFKC + 智能标点归一化，但必须沿用 Pi 的「唯一性 + 不重叠 + 未改动行原字节」约束，否则会把错误区域改坏。
3. **结构化 patch**：在 `generate_edit_diff_with_stats` 之外生成 unified patch，写入工具结果 `details`，供 UI 展示、审计与回滚。成本低。
4. **不要借**：Pi 的 `prepareArguments` 兼容 shim（JSON 字符串/单对象/旧字段名）是历史包袱，SinoCode 已有更清晰的参数校验与错误提示。

**实施状态（1–3 项已完成，待 v1.0.505 发布）**：

- **批量 `edits[]`**（`write_edit.rs:82` `execute_edit_file`、`:352` `parse_edit_requests`）：`edit_file` 新增可选 `edits[]`，顶层 `old_str`/`new_str` 单编辑形态保持兼容，两者混用直接报错而不是静默择一。每条编辑都**对原文件**匹配（不做增量匹配），逐条做唯一性/`start_line ±5`/`replace_all` 选定后，按原文字节位置排序并校验**互不重叠**（`:213` 重叠错误点名两条编辑的序号与行号）。全部校验通过才一次性构建新内容并**单次原子写盘**；任一条未命中则整批不写，错误点名 `edits[i]`。上限 50 条（`:349`），防止一次调用把整个文件重排。
- **NFKC 模糊层**（`:1221` `fuzzy_normalize`、`:1264` `map_fuzzy_char`、`:1188` `find_fuzzy_spans`）：匹配阶梯由三级扩为四级——逐字精确 → LF/CRLF 行尾容忍 → **NFKC 模糊** → 整行空白容忍（`:462` `find_edit_matches`），模糊层插在整行容忍之前，避免整行容忍把标点差异也一并吞掉。归一化 = 去 `\r` + 逐字符 NFKC + 智能引号/破折号/各类不间断空格映射到 ASCII + 行尾空白丢弃；命中区间通过 `FuzzyText.origin` 字符下标表**回映射回原文字节偏移**，因此替换区间外的字节一律不动，未改动行的原有缩进/CRLF/制表符不被重写（`:1221` 的 pending 丢弃只影响行尾空白，不影响写回）。写回仍走 `adapt_eol` 复原 CRLF。命中模糊层时结果里显式标注 `[容错匹配] 已按 NFKC 归一化…`，不让模型误以为逐字命中。
- **结构化 patch**（`:553` `generate_unified_patch`）：用 `similar::TextDiff` 生成 unified diff（4 行上下文），连同 `changed_lines`、`first_changed_line` 一起写入 `ToolExecutionResult.metadata`。**刻意不进正文**——模型侧已能看到既有的行级 diff，再塞一份 patch 只是重复消耗 token；metadata 供 UI/审计/回滚消费，超 64KB 截断。
- **下游一致性**：`extract_affected_files`（core 与 tools 两处）读的是顶层 `file_path`，批量形态路径仍在顶层，无需改动。`failure_guard::anchor_edit_signature` 的 `edit_file` 分支原先只读顶层锚点，批量调用取不到锚点即返回 None、**整类绕过写失败熔断**；已修为顶层缺失时收集 `edits[]` 全部锚点，并补回归测试 `test_anchor_edit_signature_covers_batched_edit_file`。
- **eval 用例**：`fs-multi-edit` 从两次 `edit_file` 往返改为一次 `edits[]` 批量提交，工具序列收敛为 `["edit_file"]`。
- **未借**：Pi 的 `prepareArguments` shim 照旧不引入。

### 5.3 文件写锁：只差 realpath 这一步（已补齐）

SinoCode 的 `file_mutation_queue` 已接线（v1.0.419），且所有子代理共享同一 `Arc<ToolExecutor>`，锁是跨子代理生效的（`executor/mod.rs:495-516`）。**剩余问题**：

- ~~`normalize_path` 是纯词法规范化，不解析符号链接（`file_mutation_queue.rs:97-121`）~~ → v1.0.505 已改为 realpath 优先，词法兜底（见下方实施状态）；
- Pi 对存在的文件用 `realpath`，不存在才回退 `resolve`（`file-mutation-queue.ts:17-22`）。

**影响**：同一文件经不同 symlink 路径、或 Windows 大小写不同路径访问时，可能绕过互斥。**修法**：对已存在路径先 `canonicalize`，失败回退词法；Windows 下额外做大小写归一。成本约半天。

**实施状态（已完成，待 v1.0.505 发布）**：

- 锁键由词法升级为 realpath（`file_mutation_queue.rs:139` `lock_key`）：先词法归一，再 `std::fs::canonicalize`；文件尚不存在（新建）时按 Pi 的 ENOENT 回退语义直接用词法结果。Windows 额外剥掉 `canonicalize` 返回的 `\\?\` / `\\?\UNC\` 扩展前缀（`:150`），否则真实键与词法键永不相等；再做 ASCII 大小写折叠（`:165`，POSIX 保持区分大小写）。折叠只作用于锁键，不参与任何文件操作，不会写坏文件。
- 顺带修掉一个**潜伏自死锁**：`lock_affected_files`（`executor/impl_cache.rs:210-224`）原先按**原始字符串**排序去重后逐个取锁，同一文件的两种拼写（`a.txt` 与 `a/./a.txt`、symlink 两条路径、大小写不同）会各自映射到同一把 tokio Mutex，而该锁**不可重入** → 同一任务取第二次当场挂死。现在改为先按写工具同一基准（`context.working_dir`）补成绝对路径、取锁键，再**按键去重排序**。当前可达的写工具每次只影响 1 个文件，所以这条路径还没被触发过，但它是多文件编辑落地前的必修项。
- 基准目录必须与 `resolve_path` 一致：相对拼写与绝对拼写若落到两把锁，互斥直接失效——这是本次一并修正的第二类绕过。
- 测试：`lock_key_is_idempotent_for_existing_and_missing_paths`、`lock_key_falls_back_to_lexical_for_missing_file`、`lock_key_resolves_symlink_to_same_lock`（`#[cfg(unix)]`）、`lock_key_folds_case_on_windows`（`#[cfg(windows)]`，同时断言 `\\?\` 前缀已剥离）。后两个用「持第一把锁时取第二把必须超时」判定同一把锁，沿用本文件既有约定（tokio Mutex 不可重入，直接 await 会挂死测试）。
- 开销：每次写工具调用多一次 `canonicalize` 系统调用，相对 IO 可忽略。

### 5.4 命令输出：SinoCode 把最多 15MB 放在内存里（已补齐）

- ~~SinoCode：`append_capped` 把 stdout 限到 10MB、stderr 5MB，**都在内存**（`run_command.rs:289-294`、`:424`、`:450`）；没有全量输出文件。~~ → 已改为有界窗口 + 全量落盘 ✅
- Pi：`OutputAccumulator` 有界内存，超限后写临时文件；`readFullOutput` 分块读取首尾（`output-accumulator.ts`）。

**影响**：并发子代理各跑长命令时，内存峰值叠加；且模型只能看到截断后的文本，无法取回完整输出。SinoCode 的 `tool_result_store` 能存 1MB/条、32MB 总量（`tool_result_store.rs`），但命令的原始输出在进入 store 前已被 10MB 截断。

**借法**：命令输出超过阈值（如 256KB）后落临时文件，工具结果只带尾部 + 文件路径；`read_tool_result` 或 `read_file` 可按路径分页取回。这与现有 `tool_result_store` 互补，不重复。

**实施状态（已完成，待 v1.0.505 发布）**

1. 新增 `crates/sinocode-tools/src/executor/output_spool.rs`（376 行，8 个单测）：`OutputSpool` = 头部预算 + 滚动尾部 + 越阈值逐字节全量落盘。流式路径的两个 `append_capped` 调用点（原 10MB/5MB 全量驻留）全部替换为 spool。
2. 预算：stdout 头 128KB + 尾 384KB、stderr 头 64KB + 尾 192KB，`*_SPILL_AT` 恒等于两者之和（构造函数 `debug_assert` 守住不变量——阈值若小于窗口和，滚出的内容会既不在内存也不在文件里）。
3. 落盘位置 `.sinocode/cmd-output/cmd-{pid}-{seq}.log`：与 v1.0.439 后台日志同一策略（工作区内 → `read_file` 无需越权；`.gitignore` 已忽略 `.sinocode/`）。`prune_output_dir` 保证目录有界（>24h 删除 + 最多留 24 个）。
4. 渲染给模型的是「头 + 缺口标注（省略量与路径）+ 尾」再走原有 `truncate_output_smart(50000/10000)`，末尾附一行 `[本次输出共 N 字节 / M 行，已全量写入 …；用 read_file 传 offset/limit 分页读取]`。**落盘失败退化为纯内存**并如实标注「落盘不可用，无法取回」，命令本身绝不因此失败。
5. **比 Pi 多的一层**：本仓库的「错误行优先截断」只作用于最终渲染，救不回**已滚出内存窗口**的中间行。故 `roll_tail` 在丢弃时顺手把命中关键词的行收进有界 `key` 区（64KB），关键词表从 `truncate_with_error_priority` 内部提升为 `args_truncate::ERROR_KEYWORDS` + `line_is_error_bearing()` 单点复用。效果：1MB 输出里第 400KB 那行 `error` 不会因为窗口滚动而从模型视野消失。
6. 回归测试：`test_run_command_spills_large_output_to_readable_file`（1.2MB，首/中/末三锚点，中间锚点只能从落盘文件找回）、`test_run_command_small_output_does_not_spill`（小输出不得产生目录与标注）。

### 5.4.1 顺手挖出的存量缺陷：Windows 非流式路径的管道死锁（已修）

这不是计划内的一项，是写上面那条 1.2MB 回归测试时暴露的：测试最初失败为 `TimeoutError("命令执行超时 (180000ms)")`。

**根因**（`crates/sinocode-tools/src/process_tree.rs` 的 `run_command_windows`）：子进程 stdout/stderr 用管道接，代码顺序是 `WaitForSingleObject(进程退出)` **之后**才 `child.stdout.take()` + `read_to_end`。Windows 匿名管道缓冲约 64KB：子进程写满即永久阻塞在 `WriteFile`，而等待方正在等它退出 → **双向死锁**。到点后 `job.terminate(1)` 杀掉整棵树，**已产出的输出全部丢失**，模型看到的是「命令超时」而不是截断。

**影响面**：非流式路径的入口条件是「没有 `output_callback`」——正是 `sinocode-cli/src/headless.rs:601`、`sinocode-server/src/main.rs:200,629`、`mcp_server.rs:67` 这些生产路径。也就是说 **headless / server 模式下，Windows 上任何输出 >64KB 的命令必然失败**，而 `cargo build` 带几个警告就超 64KB。实测分界：27KB 通过（336ms）、110KB 起必挂到超时；`cmd /C type` 自身不慢（直写 NUL 0.069s、经管道 0.081s），排除了「命令慢」这种误诊方向。

**修法**：把两条管道的 `read` 放进线程，**先起读线程、再等进程退出**；超时分支终止 Job 后写端关闭，线程自然 EOF（`JoinHandle` 丢弃即分离）。同时因为「排空」不再是事后动作，必须给驻留封顶，否则修好死锁等于打开 OOM 口子：`MAX_SYNC_CAPTURE_BYTES = 32MB`/流，超限后**继续读但不再缓存**（继续读是死锁修复本身的一部分），并在字节流尾部追加 `...[输出超过 33554432 字节上限，另有 N 字节未捕获]...` 让模型知道不完整。回归测试：`test_run_command_non_streaming_large_output_does_not_deadlock`（1MB，实测 1.4s 通过，首末锚点都在）。

**仍未做（诚实记录）**：unix 分支的 `child.wait_with_output()` 没有死锁（tokio 并发排空），但**内存无界**——这是改动前就存在的，本次没动它，因为它需要把 unix 也改成手动分块读，属于另一件事。建议后续与 §5.4 的落盘统一收口：非流式路径改为「子进程 stdio 直接重定向到 `.sinocode/cmd-output` 文件」，从根上消灭管道这一类问题（不死锁、不占内存、天然全量可取回），代价是超时分支也能返回部分输出。


### 5.5 读取、搜索与截断

- `read_file`：SinoCode 明显更强——分页元数据 `[PAGING next_offset=N]`、多编码、>8MB 流式读取、目录预检、Levenshtein 路径纠错（`read_file.rs` 多处）。
- `search_files`：SinoCode 单工具双模式（glob / ripgrep），Pi 拆成 `grep` + `find`。**不是差距**，只是产品选择。
- 截断：v1.0.504 已将 `search_files`/`list_directory` 迁到双限语义；但 `truncate_output_smart` 仍有约 10 处生产调用，且 `truncate_output_smart_v2` 只覆盖 7 处。**收尾建议**：逐个确认剩余调用点的语义（命令诊断、stderr、web 预览可保留独立语义），不要机械替换。

### 5.6 Schema 校验

- SinoCode 有缓存编译（`validation.rs`），默认 `Lenient`，可选 `Strict`。这比 Pi 的 TypeBox 运行时校验更适合动态工具集。
- **潜在问题**：默认 Lenient 会放过未声明的额外参数，模型传错字段名时可能静默忽略。**建议**：对 schema 显式声明 `additionalProperties` 的工具启用严格模式；或在错误信息中列出「被忽略的字段」。

---

## 6. 权限、沙箱与工作区信任

### 6.1 SinoCode 的强项（不要被 Pi 的极简哲学带偏）

- 权限分级、审批队列、持久化规则、审计日志、OS 沙箱：`permission.rs`、`approval_queue.rs`、`audit.rs`、`os_sandbox.rs`
- 危险命令黑名单在白名单之前判定（`run_command.rs`）
- 路径越界、受保护路径、危险 PowerShell 启发式：`guard.rs`、`search_shell.rs`

**Pi 没有权限系统**，它把安全责任交给容器化。**不要**因为 Pi 简单就删掉 SinoCode 的权限层。

### 6.2 P0：工作区信任是真空

**事实链**：

1. `WorkspaceTrustManager` 已实现 636 行（`crates/sinocode-core/src/workspace_trust.rs`），但全仓只有 `lib.rs` 的导出与自身测试，**无任何生产调用**。
2. 项目级 hooks 会被直接加载：`PluginRuntime::new` 读取 `.sinocode/settings.json` 与 `.claude/settings.json` 的 `hooks`（`plugins/runtime.rs:242,257-270`），`HookManager` 解析后可按事件执行 shell 命令（`hooks/mod.rs:466-483`）。
3. 项目级扩展会被直接加载：`.sinocode/extensions/*/extension.json` 声明命令型工具，自动注册进工具表（`extensions.rs:20-25`、`runtime.rs:134`）。
4. 项目级配置会**整体替代**用户配置：`find_config_file` 返回第一个存在的项目配置，不存在合并（`config.rs:664`）。克隆一个仓库即可改 `default_provider`、`base_url`、`allowed_commands`。
5. 已实现的信任策略默认**自动信任 git 仓库、家目录工作区、带 `.sinocode` 配置的工作区**（`workspace_trust.rs:83-105`）——即使接线，按默认策略也几乎等于没有门禁。

**Pi 的对照**：项目信任是显式两阶段——未信任时只加载用户/CLI 扩展（`package-manager.ts:532-538`），项目资源全部跳过（`resource-loader.ts:1248-1274`），由 `project_trust` 事件决定是否信任（`project-trust.ts:47-97`）。

### 6.3 建议（P0，1–2 天）

1. **接线**：在 `PluginRuntime::new/reload`、配置加载、MCP 加载前调用 `WorkspaceTrustManager`；未信任时只加载全局资源。
2. **改默认策略**：`trust_git_repos` / `trust_configured_workspaces` 默认改为 `false`，首次打开工作区为 `Unconfirmed`；只有在用户显式确认后才置 `Trusted`。git 仓库不是信任凭据——恶意仓库也是 git 仓库。
3. **展示差异**：确认前展示「将加载的 hooks/扩展/配置项」摘要，尤其是会执行命令的 hook 与会改 `base_url` 的配置。
4. **配置合并**：项目配置与用户配置深合并，未知键告警，并在 `/config` 中标注每个值的来源（project/user/default）。
5. **CLI/GUI 双入口**：CLI 提供 `/trust`，GUI 首次打开工作区弹确认；`--dangerously-skip-trust` 仅供自动化。

---

## 7. 扩展、技能、包管理与自动化接口

### 7.1 总表

| 维度 | Pi | SinoCode | 结论 |
|---|---|---|---|
| 扩展 API | 进程内 typed API，40+ 生命周期事件，可注册工具/命令/快捷键/provider/MCP/UI | 进程内 SDK 已落地（§7.8 M1–M3：Rust trait 一等扩展 + WASM 沙箱 feature + manifest 分发/信任门/装配，hook/tool 两注册面，20 事件 typed 对齐）；provider/UI 注册面未做（等对应功能落地再开） | ✅ 核心差距已收口（工具注册装配面等首个真实 guest） |
| 加载优先级 | 显式 rank 0–5 + 冲突诊断 | ~~`.claude` 基础 + `.sinocode` 覆盖；merge 多为 `extend`，无去重/诊断~~ → **v1.0.505 已补 rank + 冲突诊断**（见 §7.3 实施状态） | ✅ 已借 |
| 信任 | 两阶段 + project_trust 事件 | 有管理器但未接线 | ⚠️ P0（见 §6） |
| 包管理 | npm/git/local，版本钉死、过滤器、锁 | GitHub 清单 + `git clone` 复制，无 ref/SHA/锁 | ⚠️ 可借 |
| Skills | 规范校验 + XML 注入 + 完整参数替换 | SKILL.md + 按需加载（更强）；名称/描述校验、命令 YAML frontmatter、`$1/$@/${N:-默认}` 参数替换已补（§7.5 实施状态），XML 注入不做（无跨生态需求） | ✅ 局部差距已收 |
| 自动化 | JSONL RPC（id 关联，~40 命令）+ SDK | `--mode rpc` JSONL 控制面已落地（§7.9 M1：持久会话 + id 关联 + 事件流，四命令）；steer/队列/切模型等 M2+ | ✅ 第一块已落 |
| 配置 | schema + 深合并 + 迁移 + 诊断 | 单 TOML + 整体替代 + 极少校验 | ⚠️ P0/P1 |

### 7.2 扩展 API：差的是「执行模型」，不是「事件数量」

Pi 的扩展是进程内对象：`registerTool/registerCommand/registerShortcut/registerProvider/registerMcpServer/registerVirtualModel`，并有 `ExtensionUIContext` 约 30 个 UI 方法（`packages/coding-agent/src/extensions/types.ts:1596-1922`）。SinoCode 的扩展只能声明「命令型工具 + 文本/文件/glob 资源」（`extensions.rs:87-97`），无法注册 provider、MCP、UI、快捷键。

**短期不要追 TS/jiti runtime**。先把 17 个 Hook 事件与 Pi 的事件名/payload 对齐，让现有生态脚本可复用；再补结构化 decision（见 §7.7）。

### 7.3 加载与优先级

SinoCode 的 `merge` 对 rules/skills/hooks/commands 一律 `extend`、不去重（`plugins/compat.rs:87-106`）；同名技能命中取决于数组顺序（查找侧一律 `iter().find()`，`runtime.rs:520,571,797`）；项目设置与用户设置是「前者存在即整体替代」（`config.rs:664`）。（前两句描述的是重构前的现状，见下方实施状态；配置一句已由 §10.2 的深合并取代。）

**借法**：引入单一资源解析层，输出 `{resource, source, rank}`，同名冲突汇总为诊断而不是静默取第一个；项目/用户配置深合并。

**实施状态（已完成，待 v1.0.505 发布）**：新增 `crates/sinocode-plugins/src/resolution.rs`（来源分类 + rank + 冲突汇总，8 个单测），并把 `compat.rs` 里散落的五段去重收口到它。

1. **来源变成显式的值**：`ResourceSource::{Project,User,ProjectPackage,UserPackage,Unknown}` × `DotDir::{Sinocode,Claude}`，由 `classify(path, project_root, home)` 从加载目录**词法**判定（刻意不 canonicalize——符号链接与 `\\?\` 前缀会把同源路径判成不同源；Windows 上大小写不敏感，否则 `d:\` vs `D:\` 会静默退回旧行为）。`ClaudeCodePlugin` 加 `#[serde(skip, default)] source`，由 `load_plugins_from_dir` 盖戳——同一个方法同时服务项目 `.sinocode`/`.claude` 与每个插件包目录，因此「包内资源」第一次有了可判定的身份。
2. **rank 刻意复刻现状**：项目 `.sinocode`(0) > 项目 `.claude`(1) > 用户 `.sinocode`(2) > 用户 `.claude`(3) > 项目插件包(4) > 用户插件包(5) > 未盖戳(6)，同 rank 回落「先加载者优先」。单测 `rank_reproduces_previous_load_order_priority` 把这条不变量钉住。**这一轮只让顺序可见，没有顺手改判定**——插件包排在散放资源之后未必合理，但改顺序应当是一次单独说清楚的变更。
3. **五段手写 retain 收口**：`load_all` 现按旧的 push 顺序收集加载单元，把 rules/skills/hooks/commands/subagents 摊平成 `Vec<Sourced<T>>` 后交给 `resolve_sourced`（稳定排序按 rank，输出仍保持加载顺序）。`merge()` 不再参与 `load_all`，标量与 MCP 走 `merge_scalars_from`，MCP 兜底仍在「项目两目录之后、全局与插件包之前」，优先级与重构前一致。
4. **两处行为变更，都是修 bug**：(a) **rules 此前从未去重**，同名规则文件会被重复注入上下文；(b) hook 的身份键是 `event|matcher|name`，而旧的「项目 vs 全局」只比 `name`——而扁平/嵌套两种格式的 `name` 都直接取命令字符串，于是项目里挂在 `PreToolUse` 的 `echo lint` 会吃掉全局挂在 `PostToolUse` 上的同一个脚本。插件包之间的同名 hook 也第一次进入去重。
5. **冲突不再静默**：被盖掉的项汇总成 `ResolutionReport`，`load_all` 逐条 `warn!`（默认上限 20 行，其余折叠成一条计数），形如「技能「demo」由 项目 .sinocode 生效，用户 .sinocode 的同名项被忽略」。
6. 验证：`sinocode-plugins` 209 例全绿，含 6 个新的跨来源集成测试（盖戳正确性、项目盖全局并报出冲突、规则去重、同命令不同事件两者都存活、两包同名技能两侧都进诊断、互不重名时零冲突）；workspace lib+bins 全绿，fmt/clippy 无新增告警，体积棘轮通过。

**尾注收口（v1.0.505 第二批，已完成）**：上面那句「尚未接线」的三件事都已接上——

1. **`settings.json` hooks 接入统一注册入口**：`Hook::identity_key()`（`hooks/mod.rs:238`，`event|matcher|name`）成为判定「同一个 hook」的单一尺子，资源解析层（`compat.rs:143` 的 `hook_dedup_key` 改为委托它）与 `HookManager::register`（`hooks/mod.rs:729`）共用。register 由纯 push 改为按身份键查重、返回是否新注册；`load_from_settings` 的解析结果走同一个入口。修掉的双执行路径：hooks.json 与 settings.json 之间的同名 hook、`.sinocode` 与 `.claude` 两份 settings.json 之间的同名 hook——此前同一条命令会注册两次、**执行两遍**（副作用也是两遍）。加载顺序即优先级（hooks.json → `.sinocode/settings.json` → `.claude/settings.json`），与 `ResourceSource::rank` 的项目内顺序一致。
2. **宿主扩展接入 `resolve_sourced`**：`load_extensions_from_dir`（`extensions.rs:348`）返回 `(Vec<HostExtension>, Vec<Conflict>)`——同名（同 id）扩展按解析层 rank 去重（项目 `.sinocode` > `.claude`），被盖掉的来源进报告。此前两份同名扩展都进列表，消费侧 `find` 永远只命中先扫到的 `.sinocode` 那份，`.claude` 的是静默死数据。`ResourceKind` 补 `Extension` 变体。
3. **`ResolutionReport` 不再只进日志**：`PluginCompatLayer` 新增 `load_all_with_report`（`compat.rs:1246`），`PluginRuntime` 持有 `resolution_report`（含扩展冲突，reload 更新，`runtime.rs:269` 供读取）；`plugin list` 末尾输出「⚠ 同名资源冲突」段（`commands.rs:601`）——不翻日志的用户第一次能看见「自己的配置为什么没生效」。该路径只读文件解析、不注册不执行，不构成对信任门禁的绕过。

验证：`sinocode-plugins` 230 例全绿（+3：register 身份键去重含事件/matcher 变体与 remove 后重注册、settings.json 重复条目不翻倍、同名扩展只留高优先级来源且进报告）。配置深合并与来源标注（`ConfigSourceReport`）已在 §10.2/#13 单独落地。

### 7.4 包管理：先补可复现性

SinoCode 的市场安装是 `git clone --depth 1 --branch` 后整目录复制（`marketplace.rs:1076-1176`），不记录 ref/SHA、不装依赖、无锁文件；`plugin update` 实为卸载+重装（`sinocode-cli/src/commands.rs:726-739`）。

**借法（P1，3–5 天）**：安装元数据 `{source, ref, sha, version}` + `fetch/checkout/原子替换/回滚`。npm 源可以后置。

**实施状态（已完成，待 v1.0.505 发布）**：

- **安装记录**：新增 `crates/sinocode-plugins/src/install_record.rs`（11 个单测），锁文件为 `<scope base>/plugins.lock.json`（`~/.sinocode` 或 `<project>/.sinocode`）。每条记录 `{name, kind, path, origin, version, commit, previous_commit, installed_at}`，`origin` 分 `git` / `marketplace` / `local` 三型，除 URL/分支外还记 **`entry_path`（仓库内子路径）**——集合仓库只装其中一个技能时，没有它就复现不出「当初装的到底是哪一份」。缺文件/坏 JSON 一律 warn + 空表：记录服务诊断与回滚，不该反过来卡住安装。
- **唯一落盘路径**：`marketplace.rs` 的五条安装/更新/回滚入口原先各自复制一份「先删后装」，现全部收口到 `place()`：暂存（`<scope base>/.install-tmp/`，刻意在 `plugins/`、`skills/` 之外，避免被 compat 层当成已安装资源，同时与目标同卷以保证 `rename` 原子）→ 校验标记文件（`SKILL.md` / `.claude-plugin/plugin.json`）→ 旧目录让位、新目录换入 → 换入失败原样放回，放回也失败时错误里给出旧内容的确切路径。校验不过则目标目录一字节不动，R-FIX-2026-10-12 的幽灵安装从结构上不可能再发生。
- **按提交取数**：`git ls-remote` 给出上游提交号，与记录相同即判空转（不克隆、不改记录）；不同才浅克隆取内容。`install_git_at_commit` 用 `clone --depth 1` + `fetch --depth 1 origin <sha>` + `checkout FETCH_HEAD`，失败退回完整克隆后 `checkout`（多数自建 Git 服务没开 `uploadpack.allowAnySHA1InWant`，本地路径仓库也常拒绝按 SHA 抓取），检出后还要复核 `rev-parse HEAD == 目标`。提交号先过 `is_commit_sha`（7–40 位十六进制）才允许拼进 git 参数。
- **回滚**：`rollback_install` 读 `previous_commit` 按提交重新抓取，因此换版后旧内容仍可从原仓库抓到；`place()` 结转提交号，回滚本身也可再回滚（ping-pong）。
- **入口接线**：CLI `plugin install --git --commit <sha>`、`plugin update`（改为走记录，输出 `已是最新（提交 xxxxxxx）` / `（old → new，可回滚）` / Skipped 原因）、`plugin rollback <name> --scope X`、`plugin list` 每项下补一行来源（`git <url>[:子路径] v? @ sha7（上一版 xxxxxxx）`，无记录则不打印也不编造）；REPL `/plugin` 同步支持 `install --commit`、`rollback`。GUI 安装签名未变，卸载补了「只删落盘目录已不存在的同名记录」的清理（`.claude/` 与 `.sinocode/` 各有一份时不连坐）。
- **顺带修掉的安全缺口**：`install_from_git` 的 GitHub `/tree/<branch>/<path>` 子路径此前直接 `join`，未做遍历检查；现与暂存、定位统一走 `join_within`（canonicalize 包含校验）。
- **验证时发现的两个自引入问题**（已修）：`place()` 漏建父目录，导致首次装进一个还没有 `skills/` 的作用域时 `rename` 报 os error 3；回归测试里的裸 `remove_dir_all` 会在新锁文件里留幽灵记录，改走 `MarketplaceClient::uninstall`。
- **测试**：`crates/sinocode-plugins/tests/install_reproducibility.rs`（5 例，真 git 夹具 + project 作用域 tempdir，不写真实 `~/.sinocode`）覆盖记录取数、空转更新、换版结转、回滚复现旧内容、按提交复现、失败不动已有内容与记录。本机端到端另跑通 install/update/list/rollback/uninstall 全链路与 `--commit` 的两个守卫。
- **尾注收口（v1.0.505 第二批，已完成）**：原「未做」三条中的两条落地，第三条（`plugin list` 展示 `ResolutionReport`）已由 §7.3 尾注收口顺手完成。

  1. **依赖解析**：新文件 `crates/sinocode-plugins/src/dependency.rs`——plugin.json 的 `dependencies`（名 → 版本约束）此前**有字段、零消费**，装一个声明了依赖的插件包，依赖不会被装，第一次使用才以「找不到技能/命令」暴露。现在 `MarketplaceClient::install_skill_with_dependencies`（`dependency.rs:177`）先按原语义装主条目，成功后读落盘 plugin.json 的依赖声明、从**同一市场**递归补装。语义边界都是刻意收窄的：版本约束只支持 `*`/`^`/`~`/`>=`/精确 五种（npm 的 `^0.x` 锁 minor 特例同随），解析不了的写法回退任意并告警——市场条目的 version 常不可靠，为它硬失败会把「装个插件」变成「先学会写 semver」；已装且满足 → 跳过（`installed_at` 不变，测试锚定），已装不满足 → 告警但**不自动升级**（升级是 `plugin update` 的职责，静默改别人的版本比缺依赖更难排查）；循环依赖（a→b→a）由递归链集合截断，菱形底部（a→{b,c}→d）只装一次；市场不提供或安装失败 → 告警后继续，**不回滚主体**——主体是用户点名的，缺依赖降级为主包自己报错，比整次安装失败更可诊断。只在市场安装路径做（`install_from_git` 没有可查依赖的市场清单）。npm 源仍后置。
  2. **GUI 来源展示与回滚入口**：`PluginInfo` 补 `source_detail`（人类可读来源行：`git <url>[:子路径] @ sha7` / `market <名> @ sha7` / `local <path>`，数据来自 user+project 两份安装记录合并，与 CLI `plugin list` 的 `print_origin` 同语义；无记录的历史安装为 `None`，不编造来源）与 `can_rollback`（记录里有 `previous_commit`）；GUI 插件面板包条目详情显示来源行、`can_rollback` 时亮「回滚上一版」按钮 → 新 Tauri 命令 `rollback_plugin`（`gui/src-tauri/src/commands/plugins.rs:346`；来源行 `origin_line:312`）——作用域由后端自动探测（先 project 后 user，按找到记录的那个回滚，前端不该替用户猜作用域），成功后重载插件运行时。CLI `plugin install`（市场分支）与 GUI 两处安装入口全部改走 `install_skill_with_dependencies`。
  3. 验证：`dependency.rs` 单测 2 项（约束表驱动 24 组判例 + 非 semver 宽松回退与自由文本版本视为满足）；`tests/dependency_resolution.rs` 集成 5 例（local 市场夹具、project 作用域 tempdir、不需要 git：递归+传递依赖、已装满足跳过（记录 `installed_at` 原样）、缺依赖不阻断主体、循环截断、菱形只装一次）；GUI `tsc --noEmit` 零错误。

### 7.5 Skills：SinoCode 的按需加载更好

SinoCode 用 `SKILL.md` + frontmatter，元数据常驻、正文经 `skill://` 按需加载（`runtime.rs:548-560,926-953`），这比 Pi 把技能描述注入上下文更省 token。**保留**。需要补的是：

- 名称/描述校验（Pi `skills.ts:92-127`）
- `<available_skills>` XML 注入（若要与 Pi 生态兼容）
- 命令/子代理 frontmatter 用真正的 YAML 解析，而不是逐行前缀（`commands.rs:90-112`）
- 参数支持 `$1/$@/${N:-默认}`，目前只替换 `$ARGUMENTS`（`commands.rs:130-132`）

**实施状态（已完成四项之三，待发布）**：

1. **名称/描述校验**（`skills.rs` 的 `validate_metadata`，两档语义）：**拒绝加载**——name 为空、含路径分隔符或空白（无法寻址，或可被拼进 `skill://` 路径做注入），在 `load_single_skill` 挂载（warn + 跳过）；**保留但告警**——描述为空（模型按需加载靠 description 判断「何时使用我」，空描述只能被显式点名）、名字 >64 字符、描述 >1024 字符（常驻上下文过大）。**刻意不做** kebab-case/大小写强校验：Pi 校验字符集，但 SinoCode 的 skill 名允许中文——生态差异，照抄会误伤中文 skill。
2. **命令 frontmatter 真 YAML 解析**（`commands.rs`）：逐行前缀匹配换成 `serde_yaml::from_str::<CommandFrontmatter>`——列表值（`allowed-tools:` 多行数组）、带引号值、多行字符串从此可解析；`allowed-tools` 收 `serde_yaml::Value` 统一转换（字符串逗号分隔与列表两种写法都认）。**实测教训**：`argument-hint: [file]` 这种生态惯写法在 YAML 里是 flow sequence——直接收 `Option<String>` 会让**整个 frontmatter 解析失败**降级到「描述取正文首行」（既有测试当场抓到）；改收 Value、sequence 手拼紧凑形式还原 `[file]` 字面（`serde_yaml::to_string` 产块形式 `- file`，不是想要的）。坏 YAML 降级：忽略 frontmatter、描述回退正文首行，命令仍可用（不因格式错误丢功能）。
3. **参数替换**（`expand_parameters`，手写单遍扫描不用 regex）：`$ARGUMENTS`/`$@`（整串原样，生态兼容保留）、`$1..$9`（空白分词，缺位空串）、`${N}`、`${N:-默认}`（缺位取默认）。边界钉在测试里：**`$10` 原样保留**（`$N` 后不再跟数字才匹配，否则 `$100` 会被 `$1` 吞成 `00`——首版实测翻车）；字面 `$HOME`/`${PATH}` 原样保留；中文混排不丢字符（按 UTF-8 边界扫描）。
4. **`<available_skills>` XML 注入未做**：这是「与 Pi 生态共享 prompt 模板」的兼容项，SinoCode 的技能发现走自己的系统提示形态——等有跨生态复用需求再做（Pi 生态的 XML 块注入对本项目的收益不成立）。

### 7.6 自动化控制面

SinoCode 的服务端不弱：HTTP 24 路由、SSE 六类事件、`Last-Event-ID` 补齐（`session_router.rs:62-130`）。**缺的是控制面**：无 id 关联的请求/响应、无运行中 steer/排队/切模型（仅 cancel）、无审批与扩展 UI 通道、无 fork/tree、无进程内 SDK。

**借法（P2）**：新增 `--mode rpc` JSONL（id 关联 + 全量事件），复用现有事件流；这是 CI/IDE 集成的最低成本入口。

**实施状态（M1 已完成，待发布，见 §7.9）**：`--mode rpc` JSONL 控制面落地——持久会话 + id 关联 + 全量事件流；协议形态对标 Pi `modes/rpc`（请求 `{id?, type, ...params}` / 响应 `{id?, type:"response", command, success, data?}` / 事件 `{type:"event", ...}`，LF-only 严格 framing），命令集 M1 收窄到四命令（prompt/abort/get_state/get_messages）。见 §7.9 实施状态。

### 7.9 实施状态：--mode rpc JSONL 控制面 M1（已完成，待发布）

Pi 对标（§7.1 自动化行）的直接落点：JSONL RPC（id 关联）+ 事件流。协议形态细读 Pi `modes/rpc/{types,jsonl}.ts` 后对齐——**`id` 是请求的顶层字段**（`{"id": "...", "type": "prompt", ...}`），实现用 `#[serde(flatten)]` + internally tagged 组合承载（直接放 enum 变体会被静默丢弃，第一版就栽在这）；framing 用 **LF-only 严格 JSONL**（Pi jsonl.ts 的教训：readline 按 U+2028/U+2029 分裂合法 JSON——serde 转义保证载荷内无裸 `\n`，测试钉住）。

- **headless 重构（复用地基，不养第二份循环）**：`run_headless` 此前是「装配 + 一次 prompt 的完整 agent 循环」单体（~900 行）。拆出 `AgentCore`（装配产物：路由器/执行器/工具表/effort 派生参数 + 取消令牌）、`TurnState`（跨轮状态：messages/tokens/iterations）、`run_turn`（单轮循环：事件经 `sink: &(dyn Fn + Send + Sync)`、工具日志经 `tool_log`、`cancel` 令牌在迭代边界检查）——**rpc 与 headless 共享同一份循环实现**（§7.7 五处收口以来「不养第二份语义」的延续）；`run_headless` 变薄壳（assemble → run_turn → 输出格式化），事件序列与行为不变，既有测试护航。行为差异经回调收口：headless 的 `emit_event`（JsonStream 直写 stdout）与工具日志 eprintln（按 OutputFormat 分流）变成两个闭包——rpc 侧事件包 `{"type":"event",...}` 转发、工具日志走 tracing（**不污染 stdout 协议流**）。
- **rpc 模式**（`rpc_mode.rs`）：`RpcSession`（core + 共享 `TurnState` + busy 门 + abort 句柄）——`prompt`（busy CAS 门：正在跑的 turn 期间拒绝新 prompt，M1 不做队列/steer）、`abort`（**双通道**：取消令牌打断工具执行/迭代检查 + tokio task abort 打断推理 await）、`get_state`/`get_messages`（短锁快照）。管线：stdin 逐行 → 分发（spawn turn）→ 全部出站经单一 mpsc → 单写 task 顺序写 stdout（事件与响应不交错撕裂）；EOF 退出且等 busy turn 落定。
- **取消语义（M1，如实登记）**：tokio abort 在推理 await 点直接打断（最后一条 user 消息已入列、assistant 可能未入列——下次 prompt 模型看到孤立 user 消息，可接受）；工具执行内的取消经 `CancellationToken`（executor 同款机制）在工具边界生效。
- **测试（+7，fake streaming provider 零新依赖）**：坏 JSON parse 错误；**prompt 跑一轮且上下文跨轮累积**（messages 4 条=rpc 的核心价值：持久会话）+ id 关联回响应 + 输出回传；busy 时第二条 prompt 被拒；**abort 停止运行中的 turn**（busy 复位 + `was_running` 回报）；get_state/get_messages 快照；出站行 LF-framing 不含裸换行。测试教训：fake 的脚本轮次耗尽后返回 pending 流——**短回复触发 run_turn 的续写检测循环会耗尽脚本并挂死在 pending 流上**（还持有 state 锁，get_state 跟着挂），测试数据必须用长回复绕过续写阈值。
- **已知边界（M2+ 候选）**：①steer/排队/切模型/压缩命令未做（Pi ~40 命令的其余部分，按需求牵引）；②busy 期间无队列——CI 场景顺序发即可，IDE 场景需要排队时升 M2；③审批/扩展 UI 通道未做；④abort 的推理中断可能留下孤立 user 消息（上文）；⑤`--mode` 只接受 `rpc`（其他值报错）。

### 7.7 Hook 协议结构化

当前判定靠 stdout 文本：以 `deny` 开头的词即阻断（`hooks/mod.rs:1742`）。**借法**：兼容 stdout 的同时支持 `{"decision":"allow|deny|modify","reason","updatedInput"}`；事件名对齐 Pi，便于生态脚本迁移。

**实施状态（已完成，待 v1.0.505 发布）**：动手后发现的真实缺口比原描述更窄、也更准——JSON 载荷解析（P0-1 PrepareRequest 时已建）本就存在，坏在「不认生态写法」与「拒绝判定被复制成五套」。四处修掉：

- **认生态协议**（`hooks/mod.rs:1767` `parse_command_hook_payload`）：新增顶层 `decision` 键，`deny|block|reject` 拒绝并取同层的 `reason`，`allow|approve|modify` 及其他取值放行；`decision` 存在时优先于自有 `deny` 键（有测试固定这条优先级，避免同一份输出两个键互相打架）。改写载荷的别名表从 `modified_request`/`modified_input`/`updated_request` 扩到生态的 `updatedInput`/`updated_input`；注入侧 `additional_context`/`context` 原本就支持。Claude Code / Pi 的钩子脚本因此可以直接改入参与原因，不必再包一层本项目私有键。
- **拒绝判定收口为单一谓词 + 单一入口**：文本形态的拒绝规则抽成 `stdout_text_denies`（`hooks/mod.rs:1742`，整行 `deny` 或任一变体以 `deny` 开头），在解析阶段就折算进 `HookResult.proceed`；批处理判定抽成 `results_should_proceed` / `results_denial_reason`（`hooks/mod.rs:1725,1730`）。原先同一份结果在**五处**各判一遍：`HookManager::should_proceed`、`PluginRuntime::should_proceed`（`runtime.rs:472`，扫关键词）、server 的 chat handler（`handlers/chat.rs:161`，抄了一遍关键词扫描）、core 的 `step_prompt.rs:69`（UserPromptSubmit 门禁，内联 `all(|r| r.proceed)` + `find(!proceed)`）与 `hooks_sandbox.rs` 的 `hook_denial_reason` + `check_pre_tool_use`（`:182`、`:288`，同样两份内联）。五处现全部改为调用同一对函数，`runtime.rs` 保留一次兜底扫描但复用同一谓词，只覆盖调用方手工组装结果的场景。收口后「拒绝」在代码库里只剩解析层一处解释、一处批处理规则。
- **兼容层不再谎报**：`PluginRuntime::execute_hooks` 过去把 `HookExecutionResult` 的 `modified_input`/`additional_context` 硬写成 `None`（`runtime.rs:287-299`），而 `agent/hooks_sandbox.rs:45-60,209-213` 的消费端一直在读这两个字段——走兼容层时注入与改写被静默丢弃。现在两个字段随载荷一并带上，缓存也改存原始 `HookResult`。
- **事件名解析表驱动**（`hooks/mod.rs:517` `parse_event_name`）：改为 `const NAMES: &[(&str, HookEvent)]` 并补 `PrepareNextTurn`——该变体在枚举里存在、解析表里没有，配置写这个名字只会得到一条 warn 后静默失效；另加生态别名 `SessionEnd` → `SessionStop`。配一个穷举测试 `every_hook_event_round_trips_through_parse_event_name`，17 个变体按 serde 名解析回自身，防止将来再漏。

验证：`cargo test -p sinocode-plugins` 227 项 lib 通过，新增 `decision_deny_carries_reason`、`decision_allow_and_modify_proceed`、`decision_wins_over_legacy_deny_key`、`plain_text_deny_prefix_folds_into_proceed`、`stdout_text_denies_predicate_is_the_single_rule`、`hook_execution_result_carries_structured_payload`；`cargo test --workspace --lib --bins` 3,511 项通过（含 core agent 的 2,155 项，覆盖改过的三处门禁调用点），`cargo test -p sinocode-plugins -p sinocode-core --tests` 集成 95 项通过；clippy 全工作区无新增告警，体积棘轮 452 文件 / 10 预警通过。

未做真机端到端：钩子门禁发生在推理请求之前，但要跑通完整 CLI 链路仍需一次真实的模型调用配置；本轮验证停在「解析层 + 五处消费点」的单元/集成覆盖，与既有子进程回归测试（`hooks/tests.rs:43` 的 `echo ok`、core `part2.rs:3300` 的 `echo deny`）合起来覆盖「子进程 stdout → 解析 → 批处理判定」全链。

**追加实施（PreToolUse `updatedInput` 端到端接线，已完成，待 v1.0.505 发布）**：上面那轮只把「认生态协议」建到解析层，改写载荷在 `PreToolUse` 上**无人消费**——钩子返回 `{"decision":"modify","updatedInput":{...}}` 会被判放行，但入参原样送进执行器，改写被静默丢弃（与 §7.7「兼容层不再谎报」同一类「字段有人写、没人读」缺口）。四处补齐：

- **`check_pre_tool_use` 改收可变入参**（`agent/hooks_sandbox.rs:264`）：形参由 `&serde_json::Value` 改为 `&mut`，放行分支在批处理判定之后调用新增关联函数 `apply_pre_tool_use_rewrite`（`:311`），改写生效时记一条 info；拒绝路径与返回值语义不变。
- **改写规则**：只接受 JSON **对象**补丁，字符串/数组/`null`/布尔一律忽略——工具入参必须是对象，塞进别的东西只会在执行器里报类型错，等于把钩子的格式问题变成整轮任务失败；**整体替换**而非深合并（钩子必须给完整入参，免得「只改一个键」的写法意外保留模型给的其余键）；多钩子都给了改写时取**第一个**，与 `prepare_request` 的 `modified_request` 同一条规则，两处路径对「谁赢」只有一个答案。
- **三处调用点改为可变 args**：`agent/tool_execution.rs:1702,1708`、`agent/async_tools/impl_step.rs:400,413`、`agent/async_tools/impl_step.rs:660,673`。改写发生在 `check_config_protection` 与 `check_sandbox_guard` **之前**（`tool_execution.rs:1698`、`impl_step.rs:396`、`impl_step.rs:650`），后续门禁读的就是改写后的参数——钩子不能借改写绕过配置保护或沙箱守卫。
- **已知边界**：`missing_params_message`（`tool_execution.rs:1565`）在 PreToolUse **之前**判定，钩子补不上模型漏掉的必填参数（那条调用已在更早的分支被跳过）；`impl_step.rs` 的参数 JSON 解析失败分支同理——改写只在参数已是合法 JSON 时生效。

验证：core 新增 7 项（`agent/tests/part2.rs:4841-4967`）——4 项纯函数钉住规则（整体替换、非对象忽略、首个胜出、无补丁即 no-op），3 项经真 `HookManager` 的端到端（`echo deny` 拦截且不动入参、`echo ok` 放行且不动入参、`{"decision":"modify","updatedInput":{...}}` 真正替换入参）。端到端那条用临时文件 + `type`/`cat`（`part2.rs:4822`）让钩子把 JSON 原样打到 stdout：`powershell -NoProfile -Command "Write-Output '<json>'"` 在本机实测不可行——执行器用 `cmd /C <整条命令>` 起进程，参数转义会把载荷里的 `"` 变成 `\"`，钩子 stdout 不再是合法 JSON，解析按纯文本协议回退（放行但无改写），链路走不到改写这一环。合并计数：`cargo test --workspace --lib --bins` 3,546 项通过，`cargo test -p sinocode-core --tests` 2,239 项通过，clippy 全工作区只剩 1 条存量告警（就是下面那条，已按确认删除），体积棘轮 452 文件 / 10 预警通过。

**顺带发现的存量缺陷（本轮已按确认删除）**：`agent/tests/part2.rs` 的 `pnt_json_cmd`（HEAD 即存在、全仓库零调用，也就是上面那条 clippy 存量告警）Windows 分支正是那种不可行的写法——`cmd /C` 的引号转义决定它**从未可能**吐出合法 JSON。将来谁拿它写 PrepareNextTurn 的 JSON 钩子测试，会得到「放行但没有改写」的假通过。已删除，需要时改用上面的临时文件方案；删后 `cargo clippy --workspace --all-targets` **零告警**（此前一直是这一条存量噪音）。

**尾注收口（v1.0.505 第二批，已完成）**：上面两条「尚未做」全部落地——

1. **事件名对齐（补齐有真实触发点的生态事件）**：对照 Claude Code 官方 hooks 事件全集（Pi 兼容该生态；来源 [code.claude.com/docs/en/hooks](https://code.claude.com/docs/en/hooks)），SinoCode 此前已覆盖 13 个官方名（含 `SessionEnd` 别名）。本轮补 3 个**在 SinoCode 有真实触发点**的事件并接线：`PostCompact`（`step_compact_with` 成功路径触发，与开头的 `PreCompact` 对称）、`PermissionRequest`（`run_loop.rs` 进入 WaitingApproval 即触发，携带首个待审工具名）、`PermissionDenied`（用户显式拒绝的两处分支：doom_loop 与常规审批；channel 关闭的自动拒绝不算「用户拒绝」不触发）。枚举与 `parse_event_name` 表同步，穷举测试 `every_hook_event_round_trips_through_parse_event_name` 自动扩到 20 个变体。**刻意不凑数**：官方 30+ 事件里其余的（`TaskCreated`、`PostModelSwitch`、`Elicitation` 等）在 SinoCode 没有统一生命周期触发点——把名字塞进解析表只会制造「配了没反应」的假象，留给对应功能落地时一起接。
2. **第二套 core 死引擎已删除**（用户确认）：`crates/sinocode-core/src/hooks.rs`（934 行，下一段有完整核实记录）与 `lib.rs` 的 `pub mod hooks` / `pub use hooks::{...}` 一并移除——全仓库零外部调用方，删除后 `cargo check` 即证明无可达引用。活代码里的 Hook 引擎只剩 `sinocode_plugins::hooks` 一套，「拒绝」只剩解析层一处语义。

**收口时新发现（已按用户确认删除，见上条尾注收口 2）**：`crates/sinocode-core/src/hooks.rs` 曾是第二套完整的 Hook 引擎（934 行，自带 `HookEvent`/`HookManager`/`HookDefinition`/`HookContext`，拒绝语义是另一套规则——`blocked = exit_code != 0`，`hooks.rs:160`，与解析层的 stdout/JSON 判定互不相干），在 `lib.rs:204-207` 全量再导出，但**全仓库没有任何外部调用方**：`create_builtin_hooks`、`global_hook_manager` 只被该文件自己的 `mod tests`（`:834`）与 `lib.rs` 的再导出提及，agent / cli / server / gui 实际用的都是 `sinocode_plugins::hooks`（`agent/mod.rs:60`、`agent/hooks_sandbox.rs:182`、`server/handlers/chat.rs:161`、`cli/src/slash/handlers.rs:374`、`gui/src-tauri/src/commands/changes.rs:186`）。它自 v1.0.492（`f6764787`）起就是死机制，与 §6.2 的 `workspace_trust.rs` 同性质；登记一轮后经用户确认，v1.0.505 第二批已整文件删除。上面五处收口完成后，**活代码里的拒绝判定只剩解析层一处**；若将来有人接回这套 core 引擎，「拒绝」会重新变成两套语义，因此**在把它接回任何工具入参路径之前，应先废弃它**（本轮的 `updatedInput` 接线只落在活代码 `sinocode_plugins::hooks` 上，没有触碰这套死引擎）。

### 7.8 设计稿：进程内扩展 SDK（Rust trait + WASM typed hook/tool，未实施）

> 本节是**设计**与实施记录。范围已经用户拍板：M1–M3 全做。落地前对 Pi 实现做了一轮细读（`core/extensions/{types,loader,runner}.ts` 共 4,752 行 + `agent-session.ts` 的挂点），Pi 细节逐条映射见下方「Pi 实现细节对照」；两个设计点据此修正（fail-closed、executeTool 走管线）。写设计的时机由 §12.5 的前置条件决定：「先把事件契约、信任、优先级、包可复现性做好」——这四件在 v1.0.505 已全部就位（§7.7 事件 20 变体 + 结构化 decision、§6 信任接线、§7.3 rank/冲突、§7.4 记录/锁/回滚），执行模型本身成了剩下的那件事。

**要解的差距（§7.2 的判定）**：SinoCode 扩展只有两个执行形态——声明式 `HostExtension`（`extensions.rs:87`，命令式 Custom 工具 = `{{param}}` 模板替换后 spawn 子进程，`impl_mcp_undo.rs:422`）与子进程 Hook（stdio JSON）。扩展无法在进程内注册可编程行为；`ToolRegistry`（`registry/mod.rs:39`）是**纯数据注册表**（`Tool` 结构体，没有执行体槽位）——所有 builtin 工具的执行都硬编码在 executor 的 match 分支里，没有 Rust trait 面。Pi 的差距不在事件数量（20 个已对齐生态）而在「扩展是进程内对象」。

**Pi 实现细节对照（细读结论，M1 语义的直接来源）**：

- **API 形态**：Pi 是工厂函数 `factory(api)` + `api.on(event, handler)` 订阅制（`types.ts:1596` `ExtensionAPI`），handler 是闭包、注册进扩展自己的 handler 表；Rust 侧对应物是 trait 分事件方法（订阅制要 trait object per handler，Rust 里 trait 方法更 typed 且免去 downcast）。
- **生命周期状态机**（`loader.ts:256`）：`loading → active | failed`，每个 API 方法入口 `assertActive()`；注册即校验（`registerTool` 校验 schema 必须是对象，`loader.ts:294`），校验错抛在注册点，扩展进 failed，**不中断其他扩展加载**（`loader.ts:704` errors 收集继续）。
- **事件分发**（`runner.ts`）：顺序遍历（扩展加载序 × handler 注册序），**不并发**；每个 handler 独立 try/catch，错误进 `emitError` 给错误监听器，**不中断后续 handler、不中断轮次**——**唯一例外是 `tool_call`**：`agent-session.ts:675-679` 把 handler 异常 rethrow 并标注「Extension failed, blocking execution」，即**工具路径上的扩展异常是 fail-closed（拒绝执行）**。
- **结果合并按事件各异**：`tool_call` = block 即短路返回、否则最后一个非 block 结果生效（`runner.ts:1249-1266`）；`project_trust` = 第一个 yes/no 胜出、undecided 继续（`runner.ts:310`）；`cache_warming` = last override wins；`session_before_*` = cancel 即短路。**映射到 SinoCode**：扩展 hook 结果并入 `HookResult` 列表后，批处理判定（`results_should_proceed`/`results_denial_reason`，§7.7 收口）自动获得「任一 deny 即拒」语义——与 Pi 的 block 短路等效，且**不需要为 SDK 写第二套合并规则**。
- **零开销检查**：`hasHandlers("tool_call")` 为假直接跳过整个分发（`agent-session.ts:663`）——无扩展时 hook/工具路径的代价是一次判空。
- **pre-bind 排队**（`loader.ts:217-236`）：runtime 未初始化时 `registerProvider` 等进 pending 队列，`bindCore()` 统一 flush——「扩展加载早于依赖装配」的解法。SinoCode M1 的对应物：扩展工具在装配序列里注册，`ToolRegistry` 本就支持运行时注册（RwLock），无需排队机制。
- **ctx 失效**（`loader.ts:196-203`）：session 替换/reload 后旧 ctx 调用即抛 stale——防扩展长期持有 ctx。Rust 的借用检查天然挡住这一点（`&ToolContext` 不能逃出调用），无需运行时机制。
- **工具调工具走完整管线**（`types.ts:383-395` `ExtensionToolContext.executeTool`）：Pi **允许**扩展工具调别的工具，但调用走「与模型发起的调用相同的 validation、hooks、permission 检查」，调用 id 变 `<parent>/<n>`、不进 transcript、失败转 `isError: true`。**这修正了本设计稿第 6 条**：堵（不给）不如疏（走门禁）——SinoCode 的对应能力列入 M2+（`<parent>/<n>` 记账与 transcript 隔离是独立工程），M1 的 `ToolContext` 保持只读。
- **exec 能力**：`api.exec` 直接跑子进程（`types.ts:1767`）——Pi 对一等扩展不设限。SinoCode 的扩展工具要 spawn 时走宿主同一沙箱/审批门禁（设计稿第 6 条保留）。

**设计的核心决策与理由**：

1. **两个执行模型、一个 trait 面，刻意不对齐 Pi 的 API 宽度**。Pi 的 40+ 事件 + `registerProvider/registerMcpServer/registerVirtualModel/ExtensionUIContext`（30 个 UI 方法）整体照抄 ROI 低：provider 注册涉及模型层安全面，UI 注册在 TUI/GUI 双前端下没有共同抽象。第一版 SDK 只做 **typed hook（映射现有 20 个 `HookEvent`）+ typed tool（注册进 `ToolRegistry`）**——这两件事在现有架构上各有唯一正确的挂靠点，其余注册面等对应功能落地时再开。
2. **Rust trait 层 = 一等扩展（编译期）**：`trait Extension { id(); 分事件 hook 方法 }`，hook 用**分事件方法 + default no-op impl**（typed 的意义就在类型安全；default impl 让 trait 加方法不 breaking）。tool 侧 `#[async_trait] trait ToolHandler`，复用现有 `Tool` 结构（`custom_command: None`），`ToolRegistry` 增加 handler 槽（`RwLock<HashMap<String, Arc<dyn ToolHandler>>>`），`execute_inner` 在 Custom 分支**之前**查槽——executor 的最小侵入点，builtin 路径零改动。**故障模型照抄 Pi 的两分法**（Pi 细读修正，原文的「统一 catch_unwind」作废）：**工具路径上的 hook/扩展异常 fail-closed**——pre_tool_use 分发 panic 转为拒绝（reason 注明扩展名），与 Pi `agent-session.ts:675` 的「blocking execution」同语义；非工具事件分发 panic 吞掉 + error 日志，与 Pi `runner.ts` emit 的通用模式同语义。工具执行体自身 panic 不包（一等扩展 panic=bug，应当炸出来）——M2 的 WASM guest trap 才转 failure。
3. **WASM 层 = 第三方扩展（运行时沙箱）**：wasmtime **Component model + WIT**，不手写 ABI——typed 是本设计的核心词，WIT 生成 guest 宿主两端的类型绑定，也是 Rust 官方生态方向（wasi 0.2）。**wasmtime 进 cargo feature（`extension-wasm`）默认关**：wasmtime 编译产物约 20MB 级增量，核心二进制不该为没人用的能力买单；CI 加一个 feature 组合构建防 feature 腐烂。沙箱语义：默认零能力（不开 WASI fs/net），宿主能力经显式 host function 注入（第一版仅 `log`），WASM manifest 声明 `permissions`，未声明的能力调用直接 trap；**fuel/epoch 限时**对齐现有子进程 hook 的超时语义，防死循环；guest trap 一律转 `ToolExecutionResult::failure` / `HookOutcome::Error`，不传染宿主。
4. **与现有三形态的关系是「并列新增」，不是替换**：settings.json 子进程 hook（生态兼容层，Claude/Pi 脚本直接跑）保留；声明式 `HostExtension`（零代码入口）保留；SDK 是代码形态的第三入口。三者在 `HookManager` 里并列（hook 来源三型），判定优先级复用解析层 rank（§7.3），拒绝语义共用同一对函数（§7.7 收口的 `results_should_proceed`/`results_denial_reason`）——**SDK 不能创造第二种「拒绝」语义**，这是 §7.7 五处收口的直接推论。工具命名空间强制前缀（`ext_<id>_<tool>`），与 MCP 的 `mcp__server__tool` 惯例同构，权限面板可按前缀归组展示。
5. **信任接线复用已有两道门**：Rust trait 无运行时信任问题（构建期选定）；WASM 走 plugin install（§7.4 的记录/锁/回滚已就位）→ plugin.json 增加 `extension: { wasm, permissions }` 段 → 加载过 workspace trust 门禁（项目级 WASM 在未信任工作区不加载，与 hooks/扩展同一闸）。
6. **工具上下文的最小化（M1）与 executeTool 走管线（M2+，Pi 细读修正）**：M1 的 `ToolHandler` 拿到的 `&ToolContext` 保持只读事实（working_dir、配置快照），不暴露 executor 全量能力。**工具调工具**：Pi 的答案是允许但强制走「与模型发起的调用相同的 validation、hooks、permission 检查」（`types.ts:383`），调用 id 记 `<parent>/<n>`、不进 transcript——堵不如疏，SinoCode 的 `executeTool` 能力按此设计，但 M1 不做（父子记账与 transcript 隔离是独立工程，登记为 M2+ 能力项），M1 阶段扩展工具需要 spawn 时走宿主同一审批/沙箱门禁。

**分阶段落地（拍板点）**：

- **M1：Rust trait 内核（约 3–5 天，零新依赖）**——`Extension`/`ToolHandler` trait + `ExtensionRegistry` + `ToolRegistry` handler 槽 + `HookManager` 第三 hook 源 + 一个内置示例扩展（如会话内 recall 工具）+ 测试。验收：executor 注册 handler 后 `execute` 走 trait 路径；trait hook 的 deny 与子进程 hook 走同一条批处理判定；deny > 授权的优先级不变（§9.10 语义）。→ **已完成（本批，见下方实施状态）**
- **M2：WASM runtime（约 1–2 周，feature flag）**——wasmtime 依赖 + WIT 0.1 定义（`sinocode:extension` package，版本化起步）+ guest SDK crate + fuel/epoch 限时 + host function 注入 + Rust 写的示例 guest（pre-tool-use 审计）。验收：guest trap 不带崩宿主；fuel 超限可控；未声明能力 trap；开/关 feature 两个构建都过全量门禁。→ **已完成（本批，见下方实施状态）**
- **M3：分发与版本（约 1 周）**——plugin.json 扩展段 + 安装链路（复用 §7.4）+ `plugin list` 展示扩展能力与权限 + WIT 版本协商（宿主拒绝不兼容 package 版本并给可读错误）。→ **已完成（本批，见下方实施状态）**

**已知风险**：wasmtime 的体积与编译时间（feature flag + CI 组合构建缓解）；`ToolRegistry` handler 槽与既有 `RwLock` 注册路径的并发语义（同锁同风格，无新机制）；WIT 演进纪律（package 版本化 + 宿主兼容检查，宁可拒绝加载不可静默错解）；WASM 生态冷启动（没有 guest 生态时 feature 无人开——所以 M1 先行，Rust trait 承载第一波真实需求，M2 由需求牵引）。

**M1 实施状态（已完成，本批）**：

- **工具面（`sinocode-tools`）**：`ToolHandler` trait（`registry/handler.rs:32`，`async fn execute(name, args, &ToolContext)`，context 只读、不含 executor——executeTool 走管线按设计稿列 M2+）+ `ToolHandlerRegistration`（定义与执行体成对，分开注册会漂移）+ `ToolRegistry` 的 handler 槽（`registry/mod.rs:103`，`RwLock<HashMap<String, Arc<dyn ToolHandler>>>`）。注册入口 `register_handler_tool`（`registry/mod.rs:342`）**成对收口**：定义注册失败（撞 builtin 名报 `NameConflict`，不覆盖——扩展工具顶掉 builtin 是装配错误）时执行体不入槽；注销 `unregister_handler_tool`（`handler.rs:69`）两者一并移除。executor 分流在 Custom 子进程分支**之前**（`impl_core.rs:1225` 起 6.4 分支）：命中即进程内调用，超时包裹与子进程路径同语义（future 被丢弃 + 超时 failure），权限门禁照常（前置检查读 Tool 定义）。
- **Hook 面（`sinocode-plugins/src/sdk.rs`，667 行）**：`Extension` trait（`:82`）——`id()` + **20 个分事件方法全量 + default no-op**（参数按事件拆成明确类型，不是 `HookContext` 大杂烩；trait 增方法不 breaking）+ `tools()`（返回裸名注册项，前缀由宿主加）。返回统一 `ExtensionHookOutcome`（`:28`：Silent/Deny/AdditionalContext/ModifiedInput），分发层折叠成与子进程 Hook **同形**的 `HookResult`。`ExtensionRegistry`（`:238`）id 去重（幂等）+ `dispatch`（`:270`）panic 两分法（`is_tool_event` `:327`：工具路径 panic → 拒绝并注明扩展名，非工具路径 panic → 跳过 + error 日志；`futures::FutureExt::catch_unwind(AssertUnwindSafe)`）。
- **接线（零消费点改动）**：`HookManager` 增 `extensions` 字段（`hooks/mod.rs:459`）+ `register_extension`（`:491`，&self + 内部锁，装配重跑安全）；`execute_hooks` 开头先分发扩展、结果插最前（`:734`）——**§7.7 收口的五处批处理判定零改动**，扩展的 deny/改写/附加上下文自动走与子进程钩子完全相同的消费路径，「SDK 不创造第二种拒绝语义」由结构保证而非纪律约束。空表零开销（一次判空）。顺序是刻意选择：一等扩展可信级最高且先产出 deny reason 可省后续 spawn；子进程 Hook 仍全部执行（不引入短路变更，测试钉住）。
- **示例扩展 = 测试夹具**（设计稿的「内置示例扩展」修正为夹具形态：生产二进制不带演示功能）：`DenyRunCommand`/`RewriteArgsExt`/`PanicExt`/`EchoHandler`/`HangingHandler`。
- **测试（+11）**：tools 4 项（进程内执行结果确来自 trait 而非模板路径、撞名时执行体不入槽的成对语义、注销成对移除、超时终止同子进程路径）；plugins 7 项（deny 折叠含 `ext:` 前缀与 reason、`ModifiedInput` 原样到达 HookResult、工具路径 panic fail-closed、非工具 panic 吞掉、id 去重、HookManager 合并顺序 + 与子进程钩子并存且经**同一** `results_should_proceed` 判定、空表 no-op）。
- **验证**：`cargo test --workspace --lib --bins` **3,646 通过 / 0 失败**（3,635 + 11）；`cargo clippy -p sinocode-tools -p sinocode-plugins --all-targets --no-deps -- -D warnings` 零告警（`double_must_use` 两处豁免：async_trait 给返回 Result/带 must_use 语义返回值的 async 方法叠 `#[must_use]`，trait 级 allow 注明原因）；棘轮 478 文件 / 10 预警无新增（`sdk.rs` 667 行、`handler.rs` 83 行）。
- **已知边界**：①`ExtensionRegistry` 已在 `HookManager` 就位但**生产装配零注册**（无生产扩展，行为零变化——既有 hook 测试全绿是证据）；②`Extension::tools()` 尚无消费方（装配方接线随 M2/M3 的 manifest 驱动装配一起做，`ext_<id>_` 前缀规则那时强制）；③panic 隔离用 `AssertUnwindSafe`——跨 await 的内部可变性由实现方自行保证（与 Pi 对 handler 无隔离约束一致，文档写在 trait 处）；④executeTool 走管线（父子调用记账）未做，M2+。

**M2 实施状态（已完成，本批）**：

- **WIT 契约**（`crates/sinocode-plugins/wit/sinocode-extension.wit`，102 行）：package `sinocode:extension@0.1.0`——`interface hooks`（`hook-event` 枚举 20 变体、`hook-context` record 复杂值一律 JSON 字符串、`hook-outcome` variant 四型、单一 `dispatch` 函数）+ `interface host`（第一版仅 `log`，五级日志）+ world `extension`。与 Rust 侧 `sdk::Extension` 同构：M2 沙箱扩展与一等扩展走**同一个** `ExtensionRegistry`/`HookManager`/批处理判定管线。
- **宿主运行时**（`sdk_wasm.rs`，497 行，`#[cfg(feature = "extension-wasm")]`）：`bindgen!` 生成绑定（wasmtime 50 的 async 已改为**按函数粒度**配置：`exports: { default: async }`，与旧版全局 `async: true` 不兼容）；`WasmExtension`（`:124`）实现 `Extension` trait 的 20 个方法（各自把本事件字段填进 `HookContext`），`run`（`:148`）是沙箱语义收口：**每次 dispatch 新建 `Store` + 实例化**（无状态语义——guest 无法跨调用携带内存状态，代价是毫秒级实例化，登记已知边界）→ epoch 限时（共享 `Engine`（`:66`）开 `epoch_interruption`，后台线程 10ms `increment_epoch`，deadline 500 tick = **5 秒**（`:62`））→ trap 折算（`outcome_for_trap`（`:192`）：工具路径 fail-closed 为 Deny 并注明扩展名，非工具路径吞掉 + error 日志——与 M1 的 panic 两分法完全同语义）。`ModifiedInput` 的 JSON 解析失败按 Silent 处理（改写载荷坏了不升级成拒绝，与子进程钩子的宽容解析同风格）。
- **沙箱语义（对设计稿的修正与落实）**：设计稿写「不开 WASI、默认零能力」。实施中发现 **wasm32-wasip2 target 的 std 会向 component 固定注入 `wasi:io/poll` 与 `wasi:clocks/monotonic-clock`**（任务调度支撑）——曾尝试 `wasm32-unknown-unknown` + no_std 产出零 WASI import 的 guest，但该 target 只产**核心模块**而非 component（component 编码需要 wasip2 的 rustc 支持），后处理转换需要引入 wasm-tools 外部工具链。最终采用 wasmtime 生态标准语义：**`wasmtime-wasi` 全套接口接入 + `WasiCtx` 空配置**（`WasiCtxBuilder::new().build()`：无预开目录、无 socket、无 env/args/stdin）——接口面存在但**每个实体能力调用都拿不到资源**；沙箱的真正能力面 = 宿主显式注入的 host function（当前仅 `log`）+ 空配置。TCB 变化如实登记：WASI 实现代码进宿主二进制（feature 下），但配置为零。
- **示例 guest**（`crates/sinocode-extension-example`，独立 workspace 不进 members；`rustup target add wasm32-wasip2` 一次性安装）：一个 component 按工具名演示三种行为——`wasm_trap` → `unreachable!`（trap 验收）、`wasm_loop` → 死循环（限时验收；**`std::hint::black_box` 防止 LLVM 把无副作用循环优化成空转**——首版没加，release 下「死循环」0.1 秒「跑完」，验收失去意义）、其余 → 审计（`rm -rf` 拒绝 + host log 记录）。构建产物提交为测试 fixture（`tests/fixtures/audit-guest.wasm`，87KB），测试不依赖本机 wasm target。
- **测试（+7，`tests/wasm_extension.rs`，feature 下才编译）**：审计 deny / 良性放行 / **trap fail-closed 不带崩宿主** / **死循环被 epoch deadline 掐断（实测 5.26s ≈ 5s 限时）** / 非工具事件 Silent / **WASM 扩展结果经 `HookManager` 走同形折叠（`ext:` 前缀 + 同一批处理判定）** / 非法字节加载失败给可读错误。
- **验证**：开 feature `cargo clippy -p sinocode-plugins --features extension-wasm --all-targets --no-deps -- -D warnings` 零告警；**关 feature 全量 `cargo test --workspace --lib --bins` 3,646 通过 / 0 失败**（wasmtime 不参与编译，核心二进制零增量）；棘轮 480 文件 / 10 预警无新增。
- **已知边界**：①**每次 dispatch 重实例化**（毫秒级），高频 hook 场景的实例化开销未做池化（wasmtime 的 pooling allocator 可后续开）；②版本协商只有「实例化/链接期可读错误」，显式 metadata 读取列 M3；③`wasmtime`/`wasmtime-wasi` 依赖只在 feature 下编译，**CI 尚未覆盖 extension-wasm 组合**（设计稿的「CI 加 feature 组合构建」待 CI 门禁完善时补）；④WASM 工具注册面（guest 导出 execute）未做——hook 面已验证全部沙箱机制，工具面是机械复用，随 M3 装配一起做。

**M3 实施状态（已完成，本批）**：

- **分发清单**（`wasm_manifest.rs`，347 行，feature 无关的纯文件层）：plugin.json 的 `extension` 段（`{"wasm": 路径, "permissions": []}`）——`parse_extension_section`（`:120`，坏 JSON/缺段/类型不对一律 None + warn，不阻断插件加载）；`resolve_within`（`:102`）词法拒绝绝对路径与 `..` 越界（与 §7.4 `join_within` 同一安全语义，manifest 声明的文件可能不存在所以不做 canonicalize）；`HOST_CAPABILITIES`（`:52`，当前 `["log"]`）核对声明与宿主能力面——声明未知能力 warn 但不拒绝（宿主没提供的能力调用不到，多声明只是噪声；宿主能力面扩张时这里先亮出来）。`discover_wasm_extensions`（`:164`）扫用户级 + 项目级插件包目录。
- **装配入口**（`runtime.rs`）：`assemble_wasm_extensions`（`:164`）+ `load_one_wasm_extension`（`:200`）——两道门的裁决：**信任门**（未信任工作区的项目级 WASM 扩展跳过，与 hooks/扩展同一道闸；发现层故意返回全部，裁决在装配层——未信任用户才能在诊断里看见「有个项目级扩展被拦了」）+ **feature 门**（默认构建不带 WASM 运行时：清单合法但 `SkippedNoFeature` + info，不阻断启动也不静默吞掉）。加载失败（版本不匹配/非法字节）记 `Failed` 携可读原因。`WasmExtensionStatus`（`:57`）四态全量暴露（`wasm_extensions()` `:234`），new/reload 一致接线（R13-F17 教训；reload 装配进刚换上的新 hook_manager，旧扩展随旧管理器一起替换）。feature 开时 `WasmExtension::from_path` 注册进 `HookManager` 第三源——**包目录名即扩展 id**。
- **安装链路零新增**：`place()`（§7.4）整包复制天然带上 .wasm；§7.4 的记录/锁/回滚对含扩展的包照常生效——M3 没有为扩展另开安装路径。
- **`plugin list` 展示**：两处 `• [插件包]` 行下补扩展能力行（`cli/commands.rs:513,552`，`扩展: audit.wasm · 能力: log（需启用 extension-wasm feature）`）——纯文件解析（与 §7.3 冲突展示同一先例），不依赖运行时与 feature。
- **版本协商（与 M2 边界 ② 的收口）**：WIT interface 名内嵌版本（`sinocode:extension/hooks@0.1.0`），component 与宿主 bindgen 不匹配在实例化/链接期失败给可读错误、装配状态记 `Failed`——显式 metadata 读取经评估**不做**：interface 名即版本载体，再读一遍元数据没有额外信息量。
- **测试（+8）**：manifest 层 5 项（段解析、坏段宽容 None、`..`/绝对路径拒绝与包内相对路径通过、信任门过滤与 name 键优先、展示行）；装配层 3 项（feature 下：信任时装载且**审计 deny 经 PluginRuntime 的 hook_manager 真实生效**、未信任时项目级 SkippedUntrusted 且未注册、非法 component 记 Failed 可读原因）。
- **验证**：关 feature 全量 `cargo test --workspace --lib --bins` **3,651 通过 / 0 失败**；开 feature `tests/wasm_extension.rs` **10 项全绿**（M2 的 7 + M3 装配 3）；双态 clippy 零告警；棘轮 483 文件 / 10 预警无新增。guest crate 补 `.gitignore`（独立 target 目录不被根忽略——M2 收尾自查发现）。
- **已知边界**：①宿主能力面只有 `log`（第一版刻意最小；fs/net 等能力待真实 guest 需求牵引，每加一个能力都是一次显式的安全评审）；②CI 的 feature 组合构建仍未覆盖（沿 M2 登记）；③WASM 工具注册面仍未做（沿 M2 登记——hook 面已验证全部沙箱机制，工具面等价机械复用，由第一个真实 guest 需求牵引）；④`Extension::tools()` 的 Rust trait 侧装配（`ext_<id>_` 前缀强制）仍无生产消费方——与 ③ 同属「装配面等需求」。

**尾注收口（CI feature 组合构建，M2 边界 ③ / M3 边界 ②，已完成）**：`.github/workflows/ci.yml` 新增 `features` job（ubuntu，独立缓存键 `features-ext-wasm`）——默认的 clippy/test job 永远不编译 `extension-wasm` 门控代码，feature 坏了 CI 不会红，本 job 把「开」的一面补进门禁：`cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings`（门控代码全量 lint）→ `cargo test -p sinocode-plugins --features extension-wasm`（WASM 沙箱验收 10 项）→ `cargo check --workspace --features sinocode-plugins/extension-wasm`（下游 crate 带 feature 编译，集成面不被污染）；「关」的一面由既有 workspace clippy/test 覆盖，不重复。本地预验证：开 feature 编译 ✓、`sinocode-plugins` 测试 10 项全绿（含 guest 审计 deny、trap fail-closed、epoch 限时三个沙箱语义验收）、双态 clippy 零告警、workspace 带 feature 编译 2m37s 通过（决定 CI 放独立 job 而不是塞进 test 矩阵的原因——wasmtime 编译代价大，不该让每个 OS 矩阵项都付一遍）。M2 边界 ③ 与 M3 边界 ② 随之关闭；「待需求牵引」清单只剩 WASM 工具注册面、Rust trait 工具装配、宿主能力面扩张三项（全部等真实 guest 需求）。

---

## 8. 模型层与 Provider

### 8.1 总评

Pi 把 80% 工程量投入「模型数据与协议表达力」；SinoCode 把工程量投入「运行时鲁棒性」。**容错 SinoCode 不输甚至更强；模型目录、认证、协议表达力、扩展方式四项显著落后。**

### 8.2 模型目录与元数据（P1）

- Pi：`Model` 是完整 schema，含 `reasoning`、`thinkingLevelMap`、`promptCache`、`contextWindow/maxTokens`、`compat`、阶梯价（`packages/ai/src/types.ts:854-887`、`providers/model-schema.ts:42-86`）；42 家静态目录由脚本生成并校验（`models.generated.ts:47-309`），运行时用 ETag 增量叠加（`remote-catalog-provider.ts:119-169`）。
- SinoCode：`ProviderConfig` 只有 provider 级能力位（`provider/types.rs:103-158`），无 per-model 元数据；上下文窗口靠硬编码 match，未知模型一律 200K（`router.rs:1391-1413`）；`/models` 只拉名字，5 分钟 TTL（`router.rs:833-895`）。

**影响**：压缩阈值只能用 provider 级窗口；自动路由只能靠关键词猜复杂度（`router.rs:88-125`）；价格与推理能力无法按模型判断。

**借法**：先定义 per-model schema（`contextWindow/maxTokens/pricing/reasoning` 四字段），生成静态表并加校验脚本，替换 `router.rs:1391` 与 `agent/mod.rs:1341` 两处硬编码。3–5 人日，同时修路由、压缩、成本三处正确性。（**已落地**：`router.rs:1391` 现查 `model_catalog::context_window`，`agent/mod.rs` 的硬编码表已删。）

**实施状态（已完成，待 v1.0.505 发布）**：

- 新增 `crates/sinocode-models/src/model_catalog.rs`：`ModelMeta { context_window, max_output_tokens, pricing: Option<ModelCost>, reasoning }` 静态目录，覆盖 OpenAI / Anthropic / Gemini / DeepSeek / Qwen / GLM / Moonshot 的常用模型。匹配规则为「精确 → 前缀+分隔符」，支持日期后缀（`claude-sonnet-4-20250514`）与 provider 前缀（`openai/gpt-4o`），避免 `gpt-4` 误匹配 `gpt-4o`；未知价格显式 `None`，不编造。
- `ModelRouter::get_context_window` 改为查目录（未知模型仍兜底 200K）；Agent 请求的 `max_tokens` 改走 `effective_max_output_tokens()`（目录优先、provider 配置兜底），替换 `run_single.rs` / `step_infer.rs` / `tool_execution.rs` 四处调用。
- 成本数据源统一：`pricing::resolve_cost` = 静态目录 → models.dev 缓存；`agent::estimate_cost_with_cache` 删除本地 `PRICING_TABLE`，CLI `/cost` 的单模型价格也改查目录，`pricing::estimate_cost`（token 估算入口）同样走 `resolve_cost`。静态条目优先于缓存，保证人工审核价不被覆盖。
- 目录自带校验测试：条目唯一、窗口/输出上限/价格非负、具体条目优先、日期与 provider 前缀解析、`reasoning` 位。

### 8.3 认证（P1）

- Pi：`Credential = ApiKey | OAuth`，跨进程文件锁 + 0600（`auth-storage.ts:37,130,280`）；PKCE、device code、动态 client 注册、刷新提前 5 分钟并在锁内双检（`auth/resolve.ts:102-191`）。
- SinoCode：`auth.rs` 只有 213 行，`OAuthToken` 有 `refresh_token` 字段但**无刷新逻辑、无文件锁、无加密**（`sinocode-models/src/auth.rs`）；实际只有文心 OAuth2 换 token（`provider/wenxin.rs:89-110`）。

**借法**：先做 refresh + 文件锁（1–2 天），再做 PKCE loopback，device code 最后。多 key 轮换是 SinoCode 的强项（`multi_key.rs:199-279`），保留。

**实施状态（refresh + 文件锁已完成，待 v1.0.505 发布；PKCE/device code 未做）**：

- 跨进程锁：`AuthTokenStore` 新增 `lock` / `lock_async` / `try_lock`，锁文件为 `<dir>/<provider>.lock`，原子 `create_new` 创建；持锁超过 30 秒视为崩溃并回收，锁文件写入「获取时刻 + 唯一 nonce」，Drop 时仅在内容仍属于自己时删除，避免回收竞态误删后来者的锁。`save` / `remove` 默认持锁，`save_unlocked` / `remove_unlocked` 供已持锁的刷新流程使用；临时文件改为沿用 sanitize 后的文件名，Unix 下写盘前收紧为 0600。
- 刷新：新增 `OAuthTokenManager::ensure_valid(provider, config)` 与 `OAuthRefreshConfig`（token_url / client_id / client_secret / scope / 提前续期窗口 / 超时）。语义对齐 Pi 的双检锁：锁外读缓存 → 未进续期窗口直接返回（零网络）→ 进窗口则加锁并**锁内重读**（其它进程已刷新就复用）→ POST `grant_type=refresh_token` → 同一把锁内落盘；服务端轮换 refresh_token 时采用新值，未给 `expires_in` 时沿用旧值。
- 错误分层：`AuthError::{NotAuthenticated, ReauthRequired, RefreshFailed, Io}`，HTTP 失败携带状态码与截断后的响应片段（≤300 字符），刷新失败不覆盖旧令牌。
- 测试：锁互斥/释放、过期锁回收、新鲜锁不被抢占、6 线程并发写、缓存免网络、无 refresh_token 需重登、刷新+轮换+落盘+请求表单、HTTP 400 透出、5 并发刷新只发 1 个请求，共 9 个新用例（models 317 例全绿）。
- **未接线**：当前唯一 OAuth provider（文心）走 `client_credentials`，不使用 refresh_token；`OAuthTokenManager` 是为后续 PKCE loopback / device-code 登录流准备的基座。

### 8.4 协议表达力（P1，最伤的是 thinking signature）

- SinoCode 实际只有 5 类协议，其余多为 OpenAI 兼容薄包装（`provider/mod.rs:67-95`）。OpenAI 请求不发 `reasoning_effort`、`response_format`（`provider/openai.rs:199-264`）；thinking 只识别 `reasoning_content` 文本，无签名回放（`openai.rs:587-633`）；Gemini 无 `thinkingConfig`，Bedrock 无 `cachePoint`。
- `ReasoningEffort` 类型只被会话 effort 使用，`effective_reasoning_effort` 除测试外无生产调用方；provider 请求构造从不发送 `reasoning_effort`。`structured_output` 全仓无任何调用方。两者都处于「实现了但没接线」状态。
- Pi：`thinkingSignature`、`redacted`、`thoughtSignature` 全程回放；Anthropic 4 个 cache 断点；OpenAI 近 10 种 thinking 格式；30 余个 compat 开关按 URL 自动探测。

**影响**：Anthropic/Google 的多轮工具调用可能因签名缺失被拒或降智。**借法**：补 `thinkingSignature` 回放（每家约百行），并把已有的 `ReasoningEffort` 真正接进请求体（`openai.rs` 的请求构造）。3–5 人日。

**实施状态（已完成，待 v1.0.505 发布）**：

- 数据模型：`ThinkingBlock` 增加 `signature`；`ChatMessage` 新增 `thinking_signature`（`serde(default)` + skip-none，旧会话文件可直接读），`ChatRequest` 新增 `reasoning_effort` 与 `with_reasoning_effort`，`ChatStreamChunk` 新增 `thinking_signature` 承载 `signature_delta`。
- 采集链路：流式路径从 `signature_delta` 累加签名；非流式路径此前**整体丢弃** `ChatResponse.thinking`，本次一并修复（改为回填 `last_inference_reasoning` / 签名 / had_thinking）。签名仅在推理文本非空时随助手消息持久化，写入会话 JSON 但不进 OpenAI 请求体。
- 回放链路：`AnthropicProvider::convert_messages` 在 `extended_thinking.enabled` 时把 `thinking` 块（含精确 signature）作为助手消息**首个** content block 回放；无签名或缺开关时保持原有纯文本字节格式，不影响旧行为。
- ReasoningEffort 接线：`effective_reasoning_effort()` 三重门禁（provider `supports_reasoning_effort()` → `model_catalog::supports_reasoning` → provider/model 阶梯夹取），会话覆盖优先于 effort-level；OpenAI/OpenRouter 请求体按需写入 `reasoning_effort`。gpt-4o 等不支持模型与非 OpenAI 协议模型均返回 `None`，不改变原请求字节。
- 测试：models 307 例（含签名序列化/回放/`signature_delta`/空签名忽略）、core 2153 例（含门禁与阶梯夹取的三个用例）全绿；`cargo clippy --workspace --all-targets` 无 error；文件体积棘轮通过。
- **未做**：Gemini `thinkingConfig`、Bedrock `cachePoint`、`response_format` 接线，以及 OpenAI 各家 thinking 格式差异（仍按 `reasoning_content` 文本处理）。

### 8.5 容错（✅ SinoCode 更强）

- 每次重试换新 client、`x-should-retry`、可取消 sleep（`transport.rs:248-418`）
- 网络恢复探测（`network_retry.rs:384-407`）
- 三态 failover、配额/凭证失败识别、切换前成本提示（`failover.rs:163-371`）
- 熔断 3 次起、30s 起、600s 封顶（`provider_health.rs:96-285`）
- 中文溢出指纹、MiMo 空输出判定（`overflow_detect.rs:101-203`）

**唯一弱于 Pi 的点**：重试分层不清——transport 重试 + router 候选 + multi_key 两轮，最坏情况请求数相乘。**借法**：transport 只做单请求重试，router 做候选切换，multi_key 只管凭证，设总预算上限。约 3 人日。

### 8.6 成本（P1）

- SinoCode 价格双轨（**诊断时**）：`pricing.rs` 走 models.dev（24h 缓存），`agent/mod.rs` 另有 23 条硬编码「美元/1K tokens」表，注释自认「粗略估算」；`lookup_price` 用 `contains` 首个匹配。硬编码表与 `lookup_price` 已删除（见下方实施状态；`agent/mod.rs` 注释自认「模型价格表已收敛到 `sinocode_models::model_catalog` 与 `sinocode_models::pricing`，本文件不再维护副本」）。
- 未登记模型直接返回 `None`，注释承认 **cost cap 对该模型失效**（`agent/mod.rs:1398-1410`：`resolve_cost` 未命中即告警并返回 `None`——此项**仍未做**）。
- **借法**：删除硬编码表，统一到 pricing；未知模型给启发式估值而不是 `None`；回填 provider 实报成本。1–3 人日。

**实施状态（已完成，待 v1.0.505 发布）**：删除 `agent/mod.rs` 的 23 条硬编码价格表与 `contains` 查找，新增 `pricing::resolve_cost`（静态目录 `model_catalog` → models.dev 缓存），`estimate_cost_with_cache`、`pricing::estimate_cost`、CLI `/cost` 全部走同一解析。静态条目优先，避免人工审核价被缓存覆盖；Anthropic 缓存计价优先使用目录给出的显式缓存价，缺失时回退 10% / 125% 协议倍率。**未做**：未知模型的启发式估值（仍返回 `None`）与 provider 实报成本回填，留待后续。

### 8.7 扩展方式（P2）

新增 provider 要改五处：枚举、`as_str`、工厂、构造函数、models.dev 映射（`provider/types.rs:9-54`、`provider/mod.rs:67-95`、`pricing.rs:124-149`）。**借法**：把「协议实现」与「厂商标识」解耦，配置声明 `api` 类型 + `compat` 覆盖，新增厂商尽量零代码。8–12 人日，长期收益最大。

**首段收口（v1.0.505 第二批，已完成）**：`ProviderEntry` 新增 `api: Option<String>`（`config.rs:331`）——「协议实现」与「厂商标识」正式解耦。`create_provider_from_entry` 开头加协议快速路径：`api = "openai"|"anthropic"` 时跳过厂商 match 直接选实现（key 池包装收口为 `wrap_key_pool:2361` 供两条路径共用），`provider_type` 从此只是厂商标识——自定义厂商名接 Anthropic 兼容端点（自建代理/私有部署）**零代码**；内建厂商名也可被 `api` 覆盖重定向。拼写错误在创建时报错（不静默回落，`api_declaration_typo_fails_loudly` 钉住）；缺省 `None` 走历史映射，行为完全向后兼容。`create_router` 的路由参数判断同步（`config.rs:1857-1860`：显式 `api="anthropic"` 与内建 anthropic 同一套 RouterConfig）。config.toml 示例段已补。**刻意留在后面的**：`compat` 键的请求级覆盖（改请求体字段）、`ProviderType::Custom` 枚举透传（让 pricing/models.dev 识别自定义厂商）——那是同一方向的第二段，本段只解「新增厂商必须改代码」这一半。验证：config 新增 4 测（未知厂商走 anthropic 协议、None 回落不变、拼写早失败、TOML round-trip）；CLI/GUI/core 全部 `ProviderEntry` 构造点补 `api: None`（13 处），全量 lib+bins 3,592 通过。

**第二段收口（v1.0.505 第二批，已完成）**：`ProviderEntry` 新增 `compat: BTreeMap<String,bool>`（白名单请求级开关）——聚合网关对标准字段的兼容性参差，不支持的字段（如 `reasoning_effort`）返回误导性 400，此前唯一的办法是换网关。两个有真实消费点的开关落地：

1. `reasoning_effort = false` → `extra["compat_reasoning_effort"]="off"` → `OpenAiProvider::supports_reasoning_effort` 返回 false（OpenRouter wrapper 委托主实现，覆盖同样生效）→ core 的 `effective_reasoning_effort` 不再选阶梯值，请求里不出现该字段。显式 `true` 幂等清键（内建行为原样）。
2. `stream_options = true|false` 三态覆盖：`on` 压过 host 白名单强制发送、`off` 压过 `send_stream_options` 强制关闭，未配置走既有逻辑——自动探测降级（`stream_options_ok`）在所有分支仍生效，网关拒绝后不会再发。

映射收口在 `apply_compat_switches`（config 层，与 cache_ttl/cache_routing_key 同一个填充函数链）；白名单外的键 `warn!` 忽略（拼错的开关名不该静默失效，也不该中断启动）。config 示例段补用法。验证：config 新增 2 测（映射进 extra + round-trip、三态幂等与白名单），全量 lib+bins **3,596** 通过。

---

## 9. TUI / GUI 交互

> **前置说明**：SinoCode 的主界面是 Tauri GUI，Pi 的主界面是终端 TUI。本节比较的是 **SinoCode CLI/TUI** 与 **Pi TUI**；GUI 的卡片、审批、diff 等能力不在本节结论内。对只使用 GUI 的用户，本节优先级可整体下调。

### 9.1 结论：TUI 是代际差（B−）

Pi 有一套独立的终端 UI 框架（`packages/tui` 约 1.96 万行、44 个测试文件）；SinoCode 实际维护两套界面：默认 rustyline 行式 REPL + `--tui` 下的 ratatui 全屏实现。

| 维度 | Pi | SinoCode |
|---|---|---|
| 渲染 | 组件 `render(width): string[]`；16ms 合并重绘；只重写变化行；同步输出 `ESC[?2026h/l`；组件/宽度缓存 | 默认路径事件回调直接 `print!`；`--tui` 每 50ms 无条件 `terminal.draw`（`tui.rs:2149`，行号按 §9.23 后校准）；对话区内容已按签名增量重建（`App::sync_chat_cache`，`tui.rs:821`，§9.14），渲染函数只画现成文档；终端 IO 的 cell 级 diff 由 ratatui 自带 |
| 编辑器 | 2473 行自研：多行、字素光标、粘贴折叠、kill-ring、undo、词移动、鼠标、Ctrl+G 外部编辑器、防抖补全 | rustyline 单行；多行靠 ``` 围栏；TUI 中 Enter/Ctrl+S 都直接发送（经键位表，`tui.rs:954`，§9.17）；**已落地**：词移动 + kill-ring + undo（§9.6）、**多行缓冲 + 换行键 + 行感知 kill**（§9.18）；粘贴折叠已由 §9.23 落地；模糊补全、外部编辑器仍未做 |
| 键位 | action schema + 默认表 + 平台覆盖 + JSON 校验 + 冲突检测 + `/hotkeys` | **已配置化**（§9.17）：声明式键位表（`tui/keymap.rs`）+ 用户级/项目级 JSON 覆盖 + 冲突检测 + `sinocode hotkeys`；提示条已联动键位表（§9.17 尾注收口）；编辑态 ↑↓ 归移行 `move_line_up`/`move_line_down`（§9.22）；TUI 内 `/hotkeys` 与平台默认表未做 |
| 会话内交互 | 工具卡片按 toolCallId 聚合流式参数/部分结果/diff；运行中可输入，提交入 steer/follow-up；审批内联；选择器可搜索预览 | 默认 REPL 处理消息期间阻塞（`interactive.rs:228-250`）；**TUI 审批分支已补**（§9.4）、**TUI 生成中可提交入队**（§9.5）、**审批条四键可用性由执行器回答**（§9.10）、**工具卡片化已完成**（§9.12，折叠/聚焦/展开）；仍缺 steer 注入 |
| 富内容 | GFM 表格、语法高亮、OSC 8 链接、LaTeX、Kitty/iTerm2 图片、主题 | 仅围栏/标题/分隔线/引用/列表，且剥掉行内标记（`formatter.rs:73-176`）；无表格/高亮/链接/图片 |
| 性能/测试 | 缓存 + 脏标记 + 44 测试文件 | 内容签名缓存已落地（§9.14）；`tui::` 90 项（`tui/tests.rs` 36 + `tui/render_tests.rs` 25 + `tui/wrap.rs` 10 + `tui/keymap.rs` 8 + `tui/render_card.rs` 6 + `tui/rows.rs` 5）+ `tui_edit.rs` 9 项；宽度/CJK 快照已补（§9.2 #6 第一块），键位表见 §9.17 |

### 9.2 建议（按 ROI）

1. **编辑器升级**（最高 ROI）：多行、粘贴标记、undo/redo、kill-ring、词移动、`@` 文件与 slash 参数模糊补全、Ctrl+G 外部编辑器。可以换 reedline 或自研组件。→ **已完成**：词移动 + kill-ring + undo + 撤销栈（§9.6）、多行缓冲 + 换行键 + 行感知 kill（§9.18）；粘贴折叠已由 §9.23 落地；模糊补全、外部编辑器未做。
2. **流式期间保持输入可用**：提交入 steer/follow-up 队列，队列可见可取回，Esc 与中断解耦。这是从「命令行」变成「会话式 agent」的关键。→ **TUI follow-up 队列已完成**（§9.5）；steer（注入运行中的循环）与默认行式 REPL 的非阻塞输入未做。
3. **工具卡片化 + 内联审批**：按 toolCallId 聚合参数/部分结果/diff，默认折叠，可展开；补齐 TUI 缺失的审批分支（当前是功能缺口，不只是体验问题）。→ **审批分支已完成**（§9.4），**路径粒度授权与白名单持久化闭环已完成**（§9.7），**「始终允许」跨会话持久化已完成**（§9.8），**四键（y/a/s/p）可用性全部由执行器回答已完成**（§9.10），**工具卡片化已完成**（§9.12，按卡选中展开）；**diff 卡片化已完成**（§9.20，写文件类工具结果内联着色 diff）；**diff 面板联动已完成**（§9.21，面板跟随聚焦卡片）。
4. **键位配置化**：Action 枚举 + 默认表 + JSON 覆盖 + 冲突检测 + `/hotkeys`。→ **已完成**（§9.17）：21 个动作、普通/编辑两模式共用一张表、用户级/项目级 JSON 覆盖、模式×焦点态冲突检测、`sinocode hotkeys` 展示生效值与诊断；提示条联动已收口（§9.17 尾注）；TUI 内 `/hotkeys`、平台默认表未做。
5. **渲染内核统一**：抽 Component/ChatDocument/EditorHost/StatusBar 四层；默认主屏增量渲染，`--tui` 作为全屏变体。→ **前置的渲染层文件拆分已完成**（§9.9）。→ **第一块已完成**（§9.14）：ChatDocument 内容模型（`tui/chat_doc.rs`，构建纯函数 + 卡片首行映射）+ 签名增量缓存（`App::sync_chat_cache`，内容变化才重建）+ 卡片聚焦滚动联动（逻辑行口径）；EditorHost/StatusBar 层与组件级抽象未做；**自管行类型（零拷贝渲染）已由 §9.16 落地**（`tui/rows.rs` 的 `CachedRow`/`borrow_rows` 以 `Cow::Borrowed` 借用缓存里的 `Rc<str>`，渲染只剩每行一个 `Vec<Span>` 骨架）。
6. **宽度与测试工程化**：`unicode-width`、resize 全量重绘、CJK/ANSI/超宽行/长输出快照测试。→ **第一块已完成**（§9.13）：TestBackend 快照 9 项（CJK 折行不丢字、宽字符双列、超长无空格行、审批条 80 列键控、卡片长结果、ANSI 正文可见、输入框光标按显示宽度、窄终端冒烟），顺带修掉输入框光标按字符数当列数的 CJK 错位；折行本身仍全交 ratatui `Paragraph::Wrap`，滚动按逻辑行数算的脱节留给 §9.2 #5。

### 9.3 不要照搬

- Pi TUI 的 LaTeX/终端图片/主题系统投入产出比低，SinoCode 可后置。
- SinoCode 已有的审批前 diff、检查点 rewind、plan 模式、子代理进度、批处理 worktree 是**优势**，不要为了对齐 TUI 而丢掉。

### 9.4 实施状态：TUI 审批分支已闭合（已完成，待 v1.0.505 发布）

**原缺口比体验问题更严重**：`--tui` 的 `run_agent_loop` 直接 `executor.execute()`，绕开了 core AgentLoop 的审批链路；执行器返回的 `ToolError::RequiresApproval` 只被当普通错误文本塞回对话，模型看不到「有人在等你点确认」，于是反复重试同一个工具——需审批的工具在 TUI 里是**静默失败**。

- **判定归属下沉**（与 §7.7 同一原则：不在前端抄第二份）：新增 `crates/sinocode-tools/src/executor/approval.rs` 承载「要不要问」与「批准后怎么放行」——`permission_decision()`（:68，行号按 §9.10 后校准，下同）是 `execute` 自己 3.1 门禁调的同一条规则（MCP 旁路、`runtime_overrides` 命中、全权模式、`PermissionRules` 四态、`Default` 按 `requires_approval && !skip_approval` 折算）；`needs_user_approval()`（:130）给前端预检；`approve_once()`（:215）/ `approve_for_session()`（:269）负责放行落地。
- **「本次允许」必须可撤销**：`ApprovalGrant`（:27）在 drop 时把工具名移出 `runtime_overrides`，且只移除自己插入的那个（会话级/信任级授权不受影响）。core 靠 `temp_approved_tools` + 一轮结束清理做同一件事，TUI 没有那套生命周期，所以用 RAII 守卫；`execute` 之后立刻显式 `drop`，下一次同名调用必须重新问。否则「批准一次＝永久放行」。→ **§9.10 起守卫还承载命令级临时放行**：批准 `run_command` 时把确认过的命令原文写进 `session_allowed_commands`，drop 一并撤销。→ **§9.11 起 core 也换用守卫**，`temp_approved_tools` 字段删除，两套生命周期归一。
- **会话级放行要连命令白名单**：`approve_for_session` 除工具名外，还把用户实际确认过的那条命令写进 `session_allowed_commands`（TUI 侧由 `session_command()` 只对 `run_command`/`bash` 取 `command`），否则执行器的 `is_command_allowed` 下次照样拦——工具级放行 ≠ 命令级放行（对齐 core 的 `ApprovedAll`）。
- **TUI 接线**：`AppEvent::ApprovalRequired`（含 oneshot 回执通道，`tui.rs:107`）、`TuiApproval{Once,Session,Reject}`（:147）、`PendingApproval`（:162）+ `App::pending_approval`（:348）、`AppStatus::AwaitingApproval`（:485，标题「等待审批...」在 `tui/render.rs:128`）；`handle_key_event` 顶部先拦截（:750→`handle_approval_key` :741，`y`/`a`/`n`/Esc，其余按键吞掉不外泄到输入框）；审批条 `render_approval_bar`（`tui/render.rs:219`）显示工具/参数/原因，左列约束按 `show_approval` 插拔；挂起点在 `executor.execute` **之前**（`tui.rs:1692-1793`），接收端被 drop（退出/abort）一律按拒绝，绝不默认放行。（行号按 §9.23 后校准。）

**验证**（截至本轮，后续 §9.5 §9.6 各自再抬一次总数）：`cargo test -p sinocode-cli --bins tui::` 8 项通过（原 1 项 + 本轮 7 项：审批事件挂起/状态、按键映射、按键不外泄、回答后回到 ToolCalling、`session_command` 范围，以及 2 个端到端——用 `ScriptedProvider` 驱动真 `run_agent_loop` + 真 `ToolExecutor` + `permission_rules.ask=["read_file"]`，断言 ToolCallStart 先于 ApprovalRequired、**回答前若已出现 ToolCallResult 即 panic**、批准后读到文件内容、循环结束后 `needs_user_approval` 仍为 true 证明「本次允许」没残留、拒绝时 `runtime_overrides` 为空）；`executor/tests/part3.rs` 新增 6 项（Ask/Deny、MCP 旁路、全权模式、守卫撤销、不撤销既有授权、会话级连命令）。全量门：`cargo test --workspace --lib --bins` 3,524 通过 / 0 失败；`-p sinocode-tools -p sinocode-cli --tests` 无失败；clippy 仅剩历史 `pnt_json_cmd` 一条；棘轮 452 文件 / 10 预警无新增（`tui.rs` 2,370 行）。

**已知边界（未处理，非本轮引入）**：
1. **工具卡片化仍未做**——参数/部分结果/diff 仍不按 toolCallId 聚合；审批是一条独立的 6 行栏（`Constraint::Length(6)` 插拔），不是 Pi 那种内联在对话流里、可展开的卡片。§9.2 #2 的 follow-up 队列已落地（§9.5），#1 编辑器升级未开工。
2. `check_permission` 对危险命令返回 `Some(reason)`，TUI 于是**先问**、用户批准后执行器仍按 `is_dangerous_command` 硬拒（`impl_core.rs:1334`，注释写着「绝不弹窗」）。core 走同一组合，所以 TUI 现在与 core 一致，但两条规则本身在「危险命令要不要出现在审批里」上互相矛盾，值得单独立项收口。→ §9.10 之后这条**表现变了**：危险命令场景 `can_grant=false`，审批条只剩 `[n]` 拒绝——不再「先问后拒」，但 `check_permission` 对危险命令返回 `Some` 仍是矛盾源头（§9.10 边界 2 的 deny 语义同源）。
3. GUI 独有的 `ApprovedWithPath`（按路径粒度放行）在 TUI 折叠成了工具级 `Session`，粒度粗于 GUI；`trusted_tools` / 命令规则的**跨会话落盘**仍只在 core 侧（`pub(super)`），TUI 的会话级授权不持久。→ 前半条**已由 §9.7 补齐**（TUI 新增 `[p]` 路径粒度授权，且路径白名单的读写抽成 `sinocode-core/src/path_allowlist.rs` 供三个前端共用）；后半条**已由 §9.8 补齐**（TUI 新增 `[s]`「始终允许」，落 `~/.sinocode/permissions.json` 的 allow 列表；落点与 core 不同是刻意的，见 §9.8 第一条）。
4. core AgentLoop 自己的审批落地（`run_loop.rs` 的 doom_loop 批准/`Approved`/`ApprovedWithPath` 回退、`step_decide.rs` 全权自动批准、`async_tools/impl_step.rs` 轮末清理）未改用到 `approve_once/approve_for_session`——它靠 `temp_approved_tools` 的一轮生命周期，语义等价但仍是第二份实现。→ **已由 §9.11 并入**（守卫换形，`approve_command_for_session` 补上「只放命令」的空档）。

### 9.5 实施状态：TUI 生成期间输入可用（已完成，待 v1.0.505 发布）

**原行为**：`send_message` 开头 `if self.is_generating { return; }`——输入框能打字，但 Enter/Ctrl+S 在推理期间**静默吞掉**按键，用户以为已经发了，实际什么都没发生。这不是慢，是丢指令。

- **follow-up 队列**：`App::follow_ups: VecDeque<String>`（`tui.rs:353`）。生成中提交改为 `push_back` 并清空输入框（:591），入队的那条不进 `messages`，因此不会伪装成已发送。
- **本轮结束后 FIFO 提交，一次一条**：`drain_follow_up()`（:678）在主循环排空 `AppEvent` 之后调用（:2110）。三个条件把它挡住——`is_generating`（本轮没结束）、`pending_approval`（后台循环只是挂起等审批，队列不能抢在审批前面发出去）、队列空。一次只 `pop_front` 一条，剩下的继续排；若写成一次性 flush，队列里的 N 条会同时起 N 个推理任务。
- **可见**：输入框标题追加「· 排队 N 条，空输入时 Esc 取回」（`tui/render.rs:383`）。
- **可取回**：编辑模式 Esc 改为先试 `recall_follow_up()`（:689，`pop_back` 回输入框并把光标放到末尾），取回后仍留在编辑模式；输入框非空时 Esc 保持原语义（不顺手丢掉用户正在写的东西）；队列空且输入空才退回 Normal（`handle_editing_mode` 的 Esc 分支）。
- **刻意没做 steer**：把排队消息注入正在运行的循环（Pi 的 steer）需要 `run_agent_loop` 在迭代之间读一条入站通道，并决定「插到本轮工具结果之后」还是「截断本轮」。这属于循环语义变更，跟 GUI/core AgentLoop 的对应机制要一起做，单独立项。本轮只做 follow-up（排队到本轮结束），风险面限于 UI。

**验证**（截至本轮，后续 §9.6 在此基础上再加 5 项）：`cargo test -p sinocode-cli --bins tui::` 12 项通过（新增 4 项：生成中提交入队且不进历史、FIFO 一次一条、生成中/待审批都不插队、Esc 取回优先于退出编辑）。全量门：`cargo test --workspace --lib --bins` 3,528 通过 / 0 失败；`cargo clippy --workspace --all-targets` 仅剩历史 `pnt_json_cmd`；棘轮 452 文件 / 10 预警无新增（`tui.rs` 2,533 行）。

**已知边界**：默认行式 REPL（不用 `--tui`）在 `interactive.rs:228-250` 处理消息期间仍完全阻塞读输入——本轮只覆盖 TUI 路径；REPL 要非阻塞得换掉 rustyline 的同步读，属于 §9.2 #5「渲染内核统一」一起做的事。

### 9.6 实施状态：TUI 编辑器第一批（已完成，待 v1.0.505 发布）

Pi 的编辑器是 2,473 行自研内核；SinoCode 的 TUI 输入框原本只有 `insert_char` / `delete_char` / 左右移三件事——**没有词移动、没有剪切、没有撤销**，打错一整句只能逐字退格。本轮做的是第一批：**编辑命令内核 + 键位接线**，不含多行缓冲。

- **内核独立成模块**：新增 `crates/sinocode-cli/src/tui_edit.rs`（252 行）——`word_start()`（:79，bash `backward-word`：先吃空白再吃词字符，停在词首和停在词中都回到当前词开头）、`word_end()`（:102）、`insert()`（:178）、`cut()`（:187，返回被切片段并收光标）、`KillRing`（:17，最近一条在前、封顶 32）、`UndoStack`（:47，封顶 128 帧 `(文本, 光标)`）。
  **为什么不塞进 `tui.rs`**：那个文件已经 2,747 行、离 3,000 预警线不远，且这套边界计算需要独立于 UI 的单测（CJK、空白、越界）。
- **字节偏移是硬约束**：`cursor_position` 全程是**字节**下标（`String::insert` / 切片都用它）。`char_indices` 系列helper 保证只在边界上取值；`cut()` 对 `from >= to` 与 `to > len` 直接返回空串，避免切出半个汉字。§9.5 落地时就踩过一次：取回队列消息时用 `chars().count()` 当光标，中文会把光标放到非边界上，下一次敲字当场 panic——已改为 `len()` 并在测试里真的敲一个字把它钉住（`tui.rs` 的 `esc_recalls_a_queued_message_before_leaving_editing`）。
- **键位**（`handle_editing_mode`，`tui.rs:954`；辅助方法 1041-1213）：`Ctrl+←`/`Ctrl+→`（也接受 Alt）按词移动，`Ctrl+W` 删词、`Ctrl+K` 剪到行尾、`Ctrl+U` 剪到行首、`Ctrl+Y` yank、`Ctrl+Z` 撤销；每个改动文本的操作前都 `record_undo()`，剪下来的片段进 kill ring（最新的先贴回）。
- **顺带修掉一个假输入 bug**：未绑定的 `Ctrl+字母` 原本会落到通用 `KeyCode::Char(c)` 分支，把字母本身打进输入框（`Ctrl+A` → 输入里多个 `a`）。现在显式吞掉未绑定的 Ctrl 组合，并且不留撤销帧。

**验证**：`tui_edit::tests` 6 项（词边界含 CJK 与空白、`word_end`/`word_start` 往返、字节边界与越界请求、ring 封顶与最新优先、撤销栈顺序与封顶）；`tui::tests` 新增 5 项（`Ctrl+W`→`Ctrl+Y` 贴回、`Ctrl+K`/`Ctrl+U` 分段进环、`Ctrl+←→` 与裸方向键的区别、`Ctrl+Z` 连续撤销敲字与删除、未绑定 Ctrl 组合不泄漏字母）。全量门：`cargo test --workspace --lib --bins` 3,539 通过 / 0 失败；clippy 仍只剩历史 `pnt_json_cmd`；棘轮 452 文件 / 10 预警（`tui_edit.rs` 尚未纳入统计，因为棘轮走 `git ls-files`，只算已暂存文件）。**没有真机按键回归**：crossterm 的 Ctrl/Alt 修饰键在不同终端（Windows Terminal / conhost / VS Code 终端）投递行为不一致，本轮只覆盖到纯函数与按键分发层。

**下一批（未做）**：多行缓冲（现在 Enter 永远发送，换行只能靠 ``` 围栏；`render_input_box` 的行列换行也只按单行宽度取整，插了 `\n` 光标行号就会错）、粘贴折叠、`@` 文件与 slash 参数模糊补全、`Ctrl+G` 外部编辑器、键位配置化（§9.2 #4）。

### 9.7 实施状态：TUI 路径粒度授权 + 路径白名单持久化闭环（已完成，待 v1.0.505 发布）

§9.4 落地时留下一句「刻意只做三档：GUI 的『按路径加白名单』需要输入框与规则持久化，不属于终端里的最小可用集」。本轮把这句话作废——**不是因为终端需要输入框**，而是因为可放行路径本就不该由用户输入：执行器已经知道是哪个文件被拦，界面只要照它给的写。

顺带挖出一个更值钱的问题：这份持久化一直是**有人写、没人读**。`save_path_allowlist` 在 core 审批分支里被调（`agent/run_loop.rs:1933`，行号按 §9.23 后校准），而 `load_path_allowlist` 在全仓库**零调用**——用户在 GUI 上点过的「允许该路径」，下次启动一条都不生效。

- **判定权归执行器，界面不猜参数**：
  - `executor/impl_core.rs` 把内联的路径参数名数组提成 `ToolExecutor::PATH_ARG_KEYS`（`impl_core.rs:402`，`file_path/path/file/source/destination`），`check_permission` 与新的 `path_grant_target` 共用同一份——两套列表一旦漂移，就会出现「审批框上给了路径按键，但那个参数其实不是本次拒绝的原因」。
  - `check_path_permission` 尾部的受保护文件判定抽成 `protected_path_hit()`（`impl_core.rs:631`，行号按 §9.23 后校准），返回归一化后的绝对路径。**只有这一类拒绝能被白名单解开**：`is_path_allowlisted` 只在这一处被查，沙箱越界（`impl_core.rs:627-655`）与路径遍历（`:605`）都不查白名单。
  - `pub fn path_grant_target(&self, args)`（`executor/approval.rs:256`，行号按 §9.23 后校准）遍历 `PATH_ARG_KEYS`，返回第一个「命中受保护文件且尚未放行」的路径；解不开就返回 `None`。
  - `ToolContext::path_allowlist_snapshot()`（`types.rs:1451`）：`RwLock` 快照 + 锁毒化处理收敛到字段所属处，core 与 TUI 两处落盘不再各抄一遍。
- **落盘/读回单一规则**：新增 `crates/sinocode-core/src/path_allowlist.rs`（138 行）——`file_for`/`load`/`save`，不存在或内容损坏一律 warn + 空表（坏白名单只等于「授权读不回来」，不该阻断启动）。`file_for` 先 `canonicalize` 项目根再拼路径：core 的 `project_root` 是 canonical 过的，TUI 只有 `ToolContext::working_dir`（`--project` 传什么就是什么，可能是 `.`），不归一就会写出两份文件。`AgentLoop` 那两个方法改成薄封装。
- **三处读回接线**：CLI `main.rs:807-809`、GUI `commands/chat.rs:452-454`（都紧跟 `load_trusted_tools()`）、TUI `run_tui()` 开头（`tui.rs:2044-2052`，行号按 §9.23 后校准）。TUI 必须自己加载——`main.rs` 的那套装配属于 AgentLoop，而 TUI 分支在它之前就 `return` 了，两者用的是不同生命周期。
- **TUI 侧**：`TuiApproval::Path` + `[p]` 键（`handle_approval_key`，现为 `tui.rs:775`），**仅当** `path_target.is_some()` 时才算回答（否则按键被吞掉，不给兑现不了的承诺）；审批条多一行「可放行路径」，用户看得见放开的到底是哪个文件（`render_approval_bar`；条高随这一行的有无在 6/7 之间切换——原来固定 6 行 = 2 边框 + 4 内容，直接加一行会把最底下的按键提示裁掉，等于加了个没人看得见的新键）；授权动作 = `allow_path(执行器给的那一条)` + `path_allowlist::save()` + `approve_once`（守卫仍在本次执行后 drop）。落盘失败只 warn，不回滚本次放行（内存已生效，下次启动重新确认即可）。
- **范围刻意收窄**：登记的是那**一个精确文件路径**，不是 `目录/**`——同项目里的另一个受保护文件必须照常拒（测试 `agent_loop_path_grant_unblocks_only_the_named_file` 与 `path_grant_target_names_the_blocked_protected_file` 各钉一半）。工具名只做**本次**放行（守卫在执行后 drop），也不写进 `trusted_tools.json`——路径授权不会顺带把该工具长期放开，这点与 core 的 `ApprovedWithPath` 分支同语义（`run_loop.rs:1911-1917` 明确注释「不把工具名加入 trusted_tools / runtime_overrides」，行号按 §9.11 后校准）。

**验证**：tools 新增 2 项（可放行路径由执行器点名 / 沙箱越界·遍历·普通文件·无路径参数都不给）；core 新增 6 项（`path_allowlist` 往返、空表落盘、缺文件·坏 JSON·错形状都降级为空、相对根与绝对根指向同一文件）；cli 新增 2 项（`[p]` 只在有 target 时算回答、端到端授权后读成功且只落一条精确模式且另一受保护文件仍拒）。全量门：`cargo test --workspace --lib --bins` **3,556** 通过 / 0 失败（§9.6 以来 +17，其中本轮 +10），`cargo test -p sinocode-core --tests` 2,245 通过，`cargo clippy --workspace --all-targets` **零告警**，棘轮 462 文件 / 10 预警无新增（`path_allowlist.rs` 本轮暂未计入——棘轮走 `git ls-files`，只算已跟踪文件）。**体积信号**：`tui.rs` 到 2,969 行，离 3,000 预警线只剩 31 行；下一轮再往 TUI 加功能前应先把 `render_*` 系列拆出去（与 §9.2 #5 的渲染内核统一是同一件事）。

**已知边界**：撤销白名单仍没有 UI 入口（`/permissions` slash 只管工具规则，不管 `path_allowlist.json`），用户要撤销只能手改文件——与本轮之前相同，只是现在改文件真的有效了。GUI 的输入框仍可写 `目录/**` 这类宽模式，TUI 只给精确文件；两者是同一份集合的两种粒度，不是两套规则。**没有真机审批回归**：`[p]` 的可用性由单元测试钉住，终端里的实际按键投递仍未测（同 §9.6 的说明）。

**下一个自然步（未做，登记为 §9.8 候选）**：TUI 的「本会话都允许」目前只活在内存里，退出即忘；接 `~/.sinocode/permissions.json` 持久化（`cli/src/runtime.rs` 已有 `load/save_permission_rules`，路径算在函数内部，测试需要先注入路径变体以免写真实 HOME）才是「始终允许」。

### 9.8 实施状态：TUI「始终允许」落 permissions.json（已完成，待 v1.0.505 发布）

§9.7 末尾登记的那条候选本轮落地。原缺口：TUI 的审批只有「本次」和「本会话」两档，全部活在进程内存里，退出即忘——终端用户没有任何「以后别再问了」的出口；而 GUI/core 那一档（`ApprovedAll`）写的是 `trusted_tools.json` + 沙箱命令规则，TUI 两条都够不着（没有 `AgentLoop`，`create_executor` 也没注入 `sandbox_guard`）。

- **落点由「谁读它」决定，不由「哪里现成」决定**：`~/.sinocode/permissions.json` 是 `create_executor` 装配执行器时读进 `PermissionRules` 的那一份（`cli/src/runtime.rs:109`），也是 `/permissions add` 一直在写的那一份。写 `trusted_tools.json` 对 TUI 就是第二个「有人写、没人读」（§9.7 刚清掉的那个坑）。
- **写入动作收敛成一个**：`save_permission_rules` 的落盘拆出 `save_permission_rules_to(path, rules)`，新增 `add_persistent_allow_rule(path, rules, tool_name)`（`runtime.rs:246`）——就地改内存 allow、去重、落盘，返回是否新增。**路径是参数**不是内部算的：测试绝不能写真实 `~/.sinocode/`（那是用户数据），`/permissions add` 与 `[s]` 则共用同一个函数和同一个 JSON 形状。
- **`[s]` 的可用性同样交给执行器**（本轮最值钱的一条）：新增 `ToolExecutor::allow_rule_can_unblock(tool_name, args)`（`executor/approval.rs:150`，行号按 §9.23 后校准）——把当前规则表克隆一份、追加 `[s]` 真正会写进去的那条（工具名进 allow），再走**同一条**门禁顺序，能过才算「这个键值得亮」。为此把 `check_permission` 的实现体提成 `permission_rejection`（`impl_core.rs:435`；§9.10 起签名多一个 `user_approved` 参数）。**为什么不另写一份判定**：抄一份顺序就会与真实门禁漂移，于是「始终允许」又变成猜——这正是 §9.4 以来反复出现的那类 bug。
- **为什么必须门控**：allow 规则在门禁里排在 `is_dangerous_command`、`check_path_permission`（受保护文件 / 沙箱越界 / 路径遍历）、Plan Mode **之后**，也排在 deny 之后。这些拒绝写进 permissions.json 也照样被拒；不门控就是给用户一个按了不生效的按钮，与 §9.7 里 `[p]` 的假承诺是同一个错误的两个方向。
- **落盘失败不回滚**：内存里的 allow 已经改了，本次照用户的意思执行；只是下次启动还要再问一遍。悄悄收回已经给出去的授权更糟。
- **界面**：`TuiApproval::Always` + `[s]`（`handle_approval_key`，随 `can_persist_allow` 增删），键位标签压短为「始终允许 / 允许该路径」——两个条件键同时出现时整行约 54 字符，再长就会在窄面板里折行、被固定条高裁掉（同 §9.7 的 6/7 行教训）。

**验证**：tools +2（`allow_rule_can_unblock`：ask 规则→可持久化，deny / 危险命令 / 受保护文件→不可；已有 allow 时结论不变且不重复问）；cli `runtime::tests` +3（三张列表往返且自动建父目录、`[s]` 内存与磁盘是同一条且不清空别的列表、写盘失败仍保留已生效的放行）；cli `tui::tests` +1（`[s]` 只在规则真能解开时才算回答，否则按键被吞掉）。全量门：`cargo test --workspace --lib --bins` **3,562** 通过 / 0 失败（§9.7 以来 +6），`cargo test -p sinocode-core --tests` 2,245，`cargo clippy --workspace --all-targets` **零告警**，棘轮 462 文件 / **11 预警**（新增的一条正是 `crates/sinocode-cli/src/tui.rs` 3,069 行，越过 3,000 预警线）。

**已知边界**：
1. **`[a]`（本会话都允许）没有同款闸门**：受保护文件、危险命令这类拒绝里按 `a` 只是把工具名放进 `runtime_overrides`，下一次 `check_permission` 仍先跑安全门 → 还会再问。补法是同一个技巧——把 `permission_rejection` 的 `is_user_approved` 也参数化，再加一个 `session_grant_can_unblock`。记入 §11 P2 候选（尚未开工）。→ **已由 §9.10 兑现**：`permission_rejection` 已参数化，`[y]`/`[a]` 共用 `grant_can_unblock`（两档写入同一类放行，判定合一个比写两个必然相等的谓词诚实），`approve_once` 还补上了命令级临时放行——命令白名单门那时还是 `[a]` 的隐形盲区。
2. **工具名级 allow 是宽授权**：`run_command` 进 allow 等于之后所有非危险命令都不再问。这与 core 的 `ApprovedAll` 同粒度（不是「这一条命令」），界面写的是「始终允许」而没有假装只放开一条。更细的 specifier 形态（`Bash(git status)`，`matches_specifier` 已支持命令 glob）留给带命令展示的宽授权对话框。
3. **命令级持久化不在本轮**：`/permissions add allow Bash(git status)` 与 `config.general.allowed_commands` 仍是命令白名单的入口。
4. **白名单/规则的撤销入口仍在 slash**：审批条上不提供「查看现有规则」；`path_allowlist.json` 依旧没有 UI 撤销（§9.7 同条）。
5. **没有真机审批回归**：`[s]`/`[p]` 的可用性由单元测试钉住，终端按键投递仍未测（同 §9.6）。
6. **`tui.rs` 已过 3,000 行预警**：下一轮再往 TUI 加东西前，必须先把 `render_*` / 审批条拆出去（与 §9.2 #5 渲染内核统一是同一件事）。→ **本轮已兑现**，见 §9.9。

### 9.9 实施状态：TUI 渲染层拆出 `tui/render.rs`（已完成，待 v1.0.505 发布）

§9.7 与 §9.8 两次写下「下一轮往 TUI 加东西前必须先拆」，`tui.rs` 也确实在 §9.8 那轮涨到 3,069 行、越过 3,000 预警线。本轮**只做还债**：把渲染层整块搬出去，不加任何功能。

- **拆的边界是职责，不是行数**：`tui.rs` 留下状态与事件——`App`/`AppEvent`/`TuiApproval`/`PendingApproval`、按键分发、审批回答、follow-up 队列、`run_tui()` 主循环；8 个渲染函数（`ui`/`render_title_bar`/`render_chat_area`/`render_approval_bar`/`render_input_box`/`render_shortcut_bar`/`render_token_panel`/`render_diff_panel`，原 `tui.rs:1414-2087`）整块平移到 `crates/sinocode-cli/src/tui/render.rs`（683 行）。**逐字平移可核对**：`render.rs` 去掉 9 行文件头后剩 674 行，与原区间的 674 行 `diff` 只有两处不同——`ui()` 的文档行补了一句「每帧调这一个入口」，签名从 `fn ui` 变成 `pub(super) fn ui`；其余绘制顺序与文案一码未改。
- **为什么是子模块而不是新 crate**：渲染函数要读 `App` 的私有字段。Rust 里子模块天然看得见父模块的私有项，所以 `tui/render.rs` 一句 `use super::*;` 就够了，**不需要**把 `App` 的字段改成 `pub(crate)`，也不需要造一份视图模型。反过来，父模块看不见子模块的私有项，所以入口 `ui()` 标成 `pub(super)`（`tui/render.rs:32`），其余 7 个函数保持私有——它们只被 `ui()` 调用。若为了「看起来分层」把字段全 `pub`，就等于把「只画不改」变成真耦合点。
- **单向依赖由编译器兜住**：这些函数拿的是 `&App`，不是 `&mut App`；文件头把这条写成约定（渲染层读 `App`、不改它，任何改状态的动作回到 `tui.rs` 的按键与事件处理里）。所以这不是「靠注释维持」的分层。
- **测试没搬**：`tui::tests` 仍留在 `tui.rs`（20 项，含 §9.4–§9.8 累计新增的 19 项）。它们测的是按键→状态→回答的接线，不是像素；把断言绑到渲染函数反而会让下一轮换渲染内核时全部重写。

**验证**：`cargo build -p sinocode-cli` 通过（拆分最容易翻车的就是可见性）；`cargo test --workspace --lib --bins` **3,562 通过 / 0 失败**（与 §9.8 持平——本轮没有行为变更，测试数不该动）；`cargo clippy --workspace --all-targets` **零告警**；棘轮 464 文件 / **10 预警**（`tui.rs` 3,069 → 2,400，预警由 11 回到 10；新文件 `tui/render.rs` 683 行）。本轮真正的意外收获是压测时抓出一个 flaky 测试，根因与产品无关但与进程全局状态有关，单独立为 §10.7。

**已知边界**：
1. **拆的是文件，不是内核**（§9.2 #5 未完成）：每帧仍然无条件重建全部 `Vec<Line>`（构建段已于 §9.14 移入 `tui/chat_doc.rs:54`）、没有组件缓存与脏标记；主循环每轮先 `terminal.draw`（`tui.rs:2149`，行号按 §9.23 后校准）再 `event::poll` 50ms（:2074），也就是说**没有变化也照样整帧重画**，最坏 20 fps 全量重建。Pi 的 `Component::render(width): string[]` + 只重写变化行那一套仍未对标。→ **重建的根因已由 §9.14 兑现**：对话区内容按签名增量重建（内容变化才重建，渲染函数只画现成文档）；「没有变化也照样 draw」仍在（draw 本身是 cell 级 diff，终端 IO 已增量，剩的是 CPU 常量开销），组件级抽象与脏标记扩散到其余渲染区仍未做。
2. **渲染层几乎零单测**：窄终端、CJK 宽度、超长行折行、审批条 6/7 行高度切换这些 §9.2 #6 的场景，现在仍只靠「人工看」——§9.7/§9.8 两次踩到的「按键提示被固定条高裁掉」正是这类没有测试兜着的 bug。→ **§9.12 起有了第一批**：`tui/render_card.rs` 的 4 个纯函数单测（折叠/展开/截断/聚焦）。→ **§9.13 起有 TestBackend 快照**：`tui/render_tests.rs` 渲染真实 `ui()` 管线（CJK 折行/宽字符双列/审批条键控/光标宽度/窄终端），`render.rs` 的其余渲染函数从此有回归兜底；§9.14 再加缓存正确性与聚焦联动 2 项。
3. **`use super::*;` 换来了零改动，代价是依赖不显式**：`render.rs` 能用父模块的全部导入，编译干净，但「这个函数到底靠什么」要回读 `tui.rs` 的 `use` 段。刻意接受这笔交换（搬迁零风险 > 依赖清晰），若下一轮重写渲染内核，应当改成显式导入。→ **§9.14 起新文件已改显式导入**：`tui/chat_doc.rs` 的 use 段列全依赖，不再搭便车；`render.rs` 本体仍是 `use super::*;`（重写内核时一并换）。

**下一个自然步**：`tui/render.rs` 就位后，§9.2 #5 的 Component/ChatDocument 抽象与 #6 的宽度快照测试才有落脚处；工具卡片化（§9.2 #3 未做的那半条）也应当是新增 `tui/render_card.rs` 而不是再往 `tui.rs` 里长。→ **两者均已兑现**：卡片化见 §9.12，内容模型与增量缓存见 §9.14（`tui/chat_doc.rs`），快照见 §9.13。

### 9.10 实施状态：审批条四键可用性全部由执行器回答（已完成，待 v1.0.505 发布）

§9.7/§9.8 给 `[p]`/`[s]` 装了可用性闸门，但 `[y]`（本次允许）与 `[a]`（本会话都允许）仍无条件可按。核实下来有**两条真实的假承诺路径**，都在 `allowed_commands` 启用或安全门拦截时触发：

1. **安全门拦下的调用，按 `y`/`a` 照样失败**：授权短路（`is_user_approved → return None`）在 `permission_rejection` 里排在危险命令、路径安全（`check_path_permission`：受保护文件/沙箱越界/路径遍历）**之后**——批准改变不了这些门。最典型的是受保护文件：执行期的硬落点在 `resolve_path`（`format_helpers.rs:557` 查 `is_path_allowlisted`），`y`/`a` 只写工具名不写路径白名单，按了照样 `PermissionDenied`（这正是 `[p]` 存在的理由，§9.7）。
2. **命令白名单门是 `[y]` 的盲区、也是 `[s]` 的盲区**：`is_command_allowed`（`search_shell.rs:1107`）不参与 `check_permission`，只在执行期 `run_command` 分支被查（前台 `run_command.rs:30`、后台 `impl_core.rs:1334`、超时转后台 `impl_background.rs:34`）。`config.general.allowed_commands` 启用且命令不在白名单时：按 `y` → 旧的 `approve_once` 只写工具名 → 执行期白名单门返回**第二个** `RequiresApproval`——TUI 已经把「用户批准」消费掉了，模型拿到的却还是审批错误，用户看是「按了没用」。`[s]` 写的 allow 规则同样解不开这道门（它不读权限规则）。

**做法**（判定权全部归执行器，前端只消费结论）：

- `permission_rejection` 把 `user_approved` 参数化（`impl_core.rs:435`）：`check_permission` 传当前真实状态，行为不变；可用性谓词传 `true` 试跑「批准之后」的判定顺序，同一份代码回答两件事。
- 新增 `ToolExecutor::grant_can_unblock`（`executor/approval.rs:185`）：**`[y]` 与 `[a]` 共用一个判定**，因为两档写入的是同一类放行（工具名进 `runtime_overrides` + 命令进 `session_allowed_commands`），差别只在生命周期（once 由守卫撤销）。命令白名单门对这两档**不构成**独立拒绝源：批准时整条命令进会话放行集，`is_command_allowed` 对 `session_allowed.contains(command)` 的整条命中直接放行——所以谓词不必模拟它，真正被这道门卡住的是 allow 档，见下一条。
- `allow_rule_can_unblock` 补上命令白名单门（`approval.rs:150` + `command_arg_of:199`，命令工具清单与 `permission_rejection` 开头的门同款：run_command/bash/shell）：命令在 config 白名单外时 `[s]` 也不该亮。
- `approve_once` 增加 `command` 参数、`ApprovalGrant` 扩展命令级临时放行（`approval.rs:27,215`）：批准时把用户确认过的那条命令**原文**（与执行期 `is_command_allowed` 看到的是同一字符串，不 trim）写进 `session_allowed_commands`，drop 时一并撤销；沿用 `added` 语义，命令本就已在会话放行集里时不动它。TUI 的 `TuiApproval::Once` 分支带上 `session_command(tool_name, &args)`（`tui.rs:1729`）。
- TUI 侧：`AppEvent::ApprovalRequired`/`PendingApproval` 增 `can_grant`（`tui.rs:129,169`），`handle_approval_key` 门控 `y`/`a`（`tui.rs:788-789`），审批条只渲染可用的键（`tui/render.rs:279`）——被安全门拦下的调用只剩 `[n]`/`Esc` 拒绝，不再出现按了不生效的按钮。

**判定顺序的既有语义（本轮发现；已于 v1.0.505 第二批收紧）**：运行时授权原本**压过规则 deny**——`permission_rejection` 的 deny 检查在授权短路之后，执行期 `permission_decision` 更是「`runtime_overrides` 命中或 full 模式 → Allow」先于一切规则判定，deny 配置的工具被批准过一次（core 的 `ApprovedAll` 同理）就永久失效。经用户拍板，deny 检查已抬到授权短路**之前**（预检与执行期两处同步，full 模式同样不例外——显式配置的禁止高于信任声明）；`grant_can_unblock` 在 deny 场景随之返回 false（[y]/[a] 不亮），`once_grant_reaches_where_the_short_circuit_reaches` 的断言翻转并新增「批准后/全权模式下仍 Deny」两条契约。

**验证**：tools `+4`（`executor/tests/part3.rs:2821` 谓词四场景：ask 可解/deny 跟随执行期语义/危险命令与沙箱外与受保护文件不可解；`:2869` 白名单外命令 `[s]` 不可用而 `[y]` 可用；`:2897` once 守卫连带写入并撤销命令级放行；`:2930` preexisting 命令授权不被 drop 波及）；cli `tui::tests` `+1`（`:1887` `can_grant=false` 时 `y`/`a` 被吞、`Esc` 拒绝恒可用）。全量门：`cargo test --workspace --lib --bins` **3,567 通过 / 0 失败**（§9.9 以来 +5）；`cargo clippy --workspace --all-targets` **零告警**；`cargo fmt --all --check` 通过；棘轮 464 文件 / 10 预警**无新增**（`tui.rs` 2,400 → 2,471）。

**已知边界**：
1. **「本次允许」的承诺范围是「这个工具 + 这条命令」**：`approve_once` 附带的是那一条命令的临时放行；模型接下来改跑别的命令仍会再问（`[a]` 同样一条命令一条）。与 core 的命令级语义一致，不算假承诺，但审批条文案没有把命令级范围说出来——留给带命令展示的宽授权对话框（§9.8 边界 2 同款）。
2. **deny 优先级**见上：登记一轮后已收紧（deny 高于一切授权，含 full 模式），预检/执行期/可用性谓词三处同步翻转。
3. **`command_arg_of` 与 `permission_rejection` 的命令工具清单是两处字面量**（run_command/bash/shell），靠注释互相锚定；再引入第四个命令工具时必须同步。
4. **没有真机审批回归**：四键的可用性由单元测试钉住，终端里的实际按键投递仍未测（同 §9.6–§9.8）。

### 9.11 实施状态：core AgentLoop 的第二套审批落地并入执行器（已完成，待 v1.0.505 发布）

§9.4 边界 4 登记的那条：core AgentLoop 批准后靠自维护的 `temp_approved_tools: HashSet` + `step_execute` 末尾手工清理，语义等价于执行器的 `approve_once` 守卫但**是第二份实现**。本轮核实下来比报告原先记的还多一处写入点——共**四处**（doom_loop 批准、常规 `Approved`、`ApprovedWithPath` 的空模式回退、`step_decide` 全权模式自动批准 doom_loop），外加 `ApprovedAll` 也写入（靠「remove 除非 trusted」的检查在轮末幸存）。全部并入执行器的授权 API：

- **字段换形**：`temp_approved_tools: HashSet<String>` → `approval_grants: Vec<ApprovalGrant>`（`agent/mod.rs:3357`）。轮末清理（`async_tools/impl_step.rs:965`）从「drain 集合 + 逐个 remove + trusted 检查」收敛为一句 `self.approval_grants.clear()`——drop 守卫即撤销，工具名与命令级临时放行一并干净。
- **`Approved` / doom_loop 批准 / 全权自动批准** → `executor.approve_once(name, cmd)`，守卫存入 `approval_grants`（`run_loop.rs:1696,1904,1926`、`step_decide.rs:289`）。命令级临时放行由同一个守卫承载（§9.10 的机制）。
- **`ApprovedAll`** → `executor.approve_for_session(name, cmd)`（`run_loop.rs:1963` 起）：工具名进放行集**不撤销**，与 trusted 持久化同效，不再绕道 `temp_approved_tools` 靠检查幸存；`trusted_tools` 落盘、`add_persistent_command_rule` 沙箱命令规则这两件 core 特有的持久化保持原样。
- **`ApprovedWithPath`**：正常路径**刻意不插工具名**（范围承诺，v1.0.437 注释），但命令类工具仍要放行被确认的那条命令——执行器为此新增 `approve_command_for_session(command)`（`approval.rs:287`）：只写 `session_allowed_commands`、不动工具名，`approve_for_session` 的命令段收敛为对它的调用。空模式回退（等价 `Approved`）走 `approve_once` 守卫。

**两条等价性论证**（改写时逐条核过）：
1. **`Approved` 的命令级从「会话永驻」收紧为「守卫撤销」在可达路径上等价**：跨轮之后工具名已被轮末清理，下一次同命令先撞上工具级审批门（`permission_decision` 的 Ask）返回审批，根本到不了执行期的命令白名单门——旧语义里「会话级命令放行」在跨轮后是不可达状态。而 trusted 工具（`ApprovedAll` 过）走的是 `approve_for_session`，命令级仍是会话级。唯一的变化是「本次允许」名实相符：批准一次，命令放行一次。
2. **守卫的 `added` 语义比「remove 除非 trusted」更精确**：启动时 `persistence_effort` 会把 trusted_tools 同步进 `runtime_overrides`——原代码轮末 remove 靠 trusted 检查兜住这些名字；守卫对已存在的名字 `added=false`，drop 时根本不碰。两个机制守同一条边界，新机制少一个前提（不依赖 trusted 集合的内容正确）。

**验证**：tools `+1`（`approve_command_for_session_leaves_the_tool_name_alone`：只放命令不动工具名、空白命令无操作）；core 全部测试通过（2,245 量级，无行为回归）；全量门：`cargo test --workspace --lib --bins` **3,568 通过 / 0 失败**（§9.10 以来 +1）；`cargo clippy --workspace --all-targets` **零告警**；fmt 通过；棘轮 464 文件 / 10 预警**无新增**。

**已知边界**：
1. **core 的命令工具清单仍是 `extract_pending_command`（`agent/mod.rs:3984`，run_command/bash）**，与执行器 `command_arg_of` 的三件套（多 shell）不同源——core 的 ToolCall 参数解析路径决定了它只认这两个名字，现状如此，未强行统一。
2. **doom_loop 分支对 `ApprovedWithPath` 也插工具名守卫**（与改写前一致）：doom_loop 的审批语义是「允许继续」而非「放行路径」（路径白名单在 WaitingApproval 分支已写入），工具级放行是既有行为，未收窄。
3. **`approval_grants` 只在 `step_execute` 末尾清理**：若一轮在清理点之前 panic/abort，守卫随 Agent drop 一并撤销——RAII 的兜底语义，与旧方案（HashSet 残留）相比只会更安全。





### 9.12 实施状态：TUI 工具卡片化——按卡聚合 + 选中展开（已完成，待 v1.0.505 发布）

§9.2 #3 未做的那半条本轮落地。原状是「两截」：历史工具结果是 role="tool" 消息全文灰字倾倒（且 `App.messages` 里根本没有 tool 消息——那是发给模型的局部列表），当轮调用则只在对话区末尾一条状态条（完成后连参数都不显示），而且 `send_message` 开头 `tool_calls.clear()`——**上一轮的工具调用在界面上不留任何痕迹**。Pi 的形态是对话流内联卡片：折叠一行摘要、可展开看全部。

- **挂靠模型（本批最关键的一个决策）**：卡片**不进** `App.messages`——那个列表会在 `send_message` 里整个克隆发给模型，显示用的记录混进去就是重复的 tool 消息（API 400 级事故）。卡片记录（`ToolCallStatus`）由 `ToolCallStart` 事件创建时记下 **`msg_index`**（发起它的 assistant 消息在 `App.messages` 里的下标——时序上 `StreamDone`/`InferenceComplete` 先 push 消息、`ToolCallStart` 后到，天然成立），渲染时在 assistant 消息文本之后按 `msg_index` 分组取出。**不用消息里的 `tool_calls[].id` 对齐**：App 侧组装消息与 run_agent_loop 重写调用 id 是两个时刻，id 不同源。
- **会话唯一键**：`run_agent_loop` 在 push 消息前把本轮全部 `ToolCall.id` 统一重写为 `t{iteration}:{idx}`（`tui.rs:1617`）——provider 的 delta id 可能为空串，流式按响应内 index 合成的旧键（`call_{idx}_{name}`）两轮就撞；局部消息的 `tool_call_id` 配对、`ToolCallStart/Result` 事件、卡片表全部同源。`ToolCallResult` 按 `call_id` 精确匹配（旧版按「名字 + 未完成」倒查，连续两次同名调用会把结果串到第一条卡上）。
- **流式增量进预览区**：`StreamToolCallDelta` 原来直接操作 `tool_calls[index]`——它按响应内 index 对位，与全会话卡片表复用必然错位。现在走独立的 `stream_tool_preview` 临时区（对话区末尾渲染「正在生成工具调用」形态），`StreamDone` 时转正合成进 assistant 消息并清空，`StreamError` 丢弃。
- **渲染**：新文件 `tui/render_card.rs`（218 行，§9.9 预留的落脚点）——`card_lines(card, expanded, focused)` 纯函数：进行中单行 `● name(args…) 执行中`；折叠单行 `✓/✗ name (123ms) · 参数摘要`；展开 = 头行 + 参数行 + 结果全文（`RESULT_CLIP` 2,000 字符截尾——主循环每帧全量重建 lines，15MB 级命令输出不能整段进渲染缓冲）。对话区里卡片挂在各自 assistant 消息之下；原 role="tool" 死分支（`App.messages` 从无此 role）与末尾状态条删除。
- **交互（按用户拍板的「按卡选中展开」）**：Normal 模式 `o` 聚焦下一张 / `O` 上一张（循环），聚焦态 `Enter`/`Space` 切换展开、`Esc` 取消聚焦（**不是退出**——聚焦分支拦在退出判断之前）；未聚焦时所有原键位不变（Esc 退出、Enter 进编辑，测试钉住）。Tab 已被右侧面板切换占用，所以用 o/O。聚焦态的快捷键提示条单独换文案——Esc 语义变了不提示，用户会不敢按。
- **顺带修一个预存 bug**：非流式回退路径（流式失败降级）的正文从未进过 `App.messages`——`try_non_stream_inference` 的结果只进 run_agent_loop 的局部列表，`InferenceComplete` 事件空载，界面上正文与工具调用全丢失。现在空轮时按 `non_stream_fallback` 标记带上正文，`InferenceComplete` 补 push（流式路径仍发空载防重复）。

**验证**：`tui::tests` +4（按 call_id 各归各卡、`msg_index` 挂靠含跨轮、`o`/`O` 循环 + Esc 取消聚焦不退出 + Enter/Space 切展开、未聚焦键位不被劫持）；`tui::render_card::tests` +4（**渲染层第一批单测**，§9.9 边界 2 的缺口开始补：进行中单行、折叠不泄漏结果、展开含全文且超长截断、失败徽标与聚焦标）。全量门：`cargo test --workspace --lib --bins` **3,576 通过 / 0 失败**（§9.11 以来 +8）；`cargo clippy --workspace --all-targets` **零告警**；fmt 通过；棘轮见下（`tui.rs` 2,471 → 2,771，新文件 `render_card.rs` 218 行）。

**已知边界**：
1. **聚焦不联动滚动**：聚焦切换不会把卡片滚进可视区（渲染层每帧重建 lines，行号映射无法从 `&App` 写回）；聚焦卡有 `❯` 标记，靠 ↑↓ 手动找。联动要等渲染内核统一（§9.2 #5）给出组件级定位。→ **已由 §9.14 落地**：`ChatDocument.card_rows` 记录卡片首行，`focus_card` 据此把 `scroll_offset` 对准卡片首行（**逻辑行口径**的贴顶联动——`Paragraph` 滚动按 wrap 后物理行走，卡片上方折行时会滚过头；精确口径等折行归属定案，§9.13 边界 1 同源）。
2. **非流式回退时工具卡片缺位**：正文修复了（InferenceComplete 补 push），但该路径的 `ToolCallStart` 时 assistant 消息可能尚未入列（事件时序与流式不同），卡片 `msg_index` 兜底指向下一条位置——正文补 push 之后实际能挂上；极端交错下可能丢卡片（预存显示缺陷的同源问题，见上条顺带修复的说明）。
3. **流式预览不显示参数截断前的原文**：预览区仍复用 100 字符 `args_summary` 截断；展开态才看全文（那是 `ToolCallStart` 的完整参数）。
4. **没有真机渲染回归**：卡片折叠/展开/聚焦的终端实际绘制仍未测（同 §9.6–§9.11）；渲染层单测只覆盖纯函数的文本形态，宽度/CJK 折行场景仍缺（§9.2 #6）。→ **宽度/CJK 场景已由 §9.13 补上**（TestBackend 快照 9 项）；「真机」指真实终端的按键投递与绘制，仍属 §9.6 以来同一登记。

### 9.13 实施状态：宽度/CJK 折行快照测试 + 输入框光标宽度口径（已完成，待发布）

§9.2 #6 的第一块（§9.9/§9.12 两次登记的缺口）。选型上**没有引入 insta/snapshot 等新测试框架**：ratatui 自带 `TestBackend`，把真实 `ui()` 管线渲染到离屏 buffer、逐行取回实际画出的文本做断言——测的是「真渲染」而不是「对折行逻辑的复刻」，§9.7/§9.8 那类「按键提示被固定条高裁掉」的 bug 只有这条路能兜住。

- **载体**：新增 `crates/sinocode-cli/src/tui/render_tests.rs`（347 行，9 项），模块声明追加在 `tui.rs` **末尾**（前文锚点零位移）。用例：CJK 长消息折行不丢字、宽字符占双列（ASCII 对照法）、超长无空格行（160 字符 URL）按宽度硬折不丢字符、审批条 80 列下四键 + 拒绝同一行完整可见、只剩拒绝档时同样完整、展开卡片长结果折行不丢字、命令输出夹 ANSI 转义序列时正文仍可见、输入框光标列按显示宽度、20×14 窄终端全状态渲染不 panic。
- **TestBackend 的两个口径坑（写快照测试的通用教训）**：① buffer 里宽字符占两个 cell——第一个是字符、第二个是**续格空格**，逐 cell 拼出的行文本每个汉字后面都跟着空格，`contains` 匹配必须先挤空白（`squeezed`）；② 拼串的 `unicode-width` 会把续格空格当真空格多算 1 列，「物理列数」要减去宽字符数（`physical_width`），且行尾续格被 trim 会偏松 1 列——所以「CJK 占双列」不用绝对值断言，用同长度 ASCII 文本的对照法钉（CJK ≥ 2×ASCII − 1）。
- **顺带修掉一个真 bug**：`render_input_box` 的光标列按**字符数**当列数算（`chars().count()`），输入 4 个汉字后光标画在 x=5——落进第二个字的中间，中文输入时光标整体左飘。现按 `UnicodeWidthStr::width` 显示宽度算（`tui/render.rs:369`；前缀子串的显示宽度）。依赖 `unicode-width 0.2`——与 ratatui 0.29 内部同版本，Cargo.lock 零新增编译单元。row 的口径（含 `\n` 的多行输入行号错位）是 §9.6 登记的旧账，未在本轮扩大。
- **审批条键行的账目修正（§9.8 的登记要按物理列重算）**：§9.8 写「两个条件键同时出现时整行约 54 字符」——那是**字符数**口径；四键 + 拒绝全开的键行实测 **77 物理列**（汉字按 2 列），加边框 2 列 = 79 列。80 列（终端事实标准下限）完整可见已钉成回归测试；60 列下键行折行、第二行被固定条高裁掉（`[n]/Esc` 提示不可见，但 Esc 恒可用）登记为已知边界——要收口只能压文案或按可用宽度自适应折键行并同步抬条高，属渲染内核统一（§9.2 #5）的范围，本轮不动。
- **ANSI 转义序列的现状被测试钉住**：当前渲染不解析也不剥离 ANSI 码，命令输出里的 `\x1b[31m` 等序列会原样进 buffer（占物理列、可能折行错位），但**正文不丢不炸**——这是「富内容后置」（§9.3）的前提下必须守住的下限，将来做语法高亮时这条测试是改造安全的护城河。

**验证**：`cargo test --bins tui::render_tests` 9 项通过；`cargo test --bins tui::` 38 项通过（含修复前的红——光标用例先按字符数口径失败、修复后转绿，证明它真能抓住这个 bug）；全量门 `cargo test --workspace --lib --bins` **3,633 通过 / 0 失败**（基线 3,596 + 本批 9 + 并发会话 task 线增量）；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` **零告警**（workspace 口径被并发会话 `task/` 在途文件挡住，按 §硬约束以本批文件零告警为准）；`cargo fmt --all --check` 本批文件零 diff；棘轮 472 文件 / 10 预警无新增（`render_tests.rs` 347 行，`#[cfg(test)]` 只进测试编译）。sandbox 在全量并发下出现过一次 6 例串味失败、单跑与复跑全绿——与 §10.7 同类的进程全局状态现象，不属本批改动，未处理。

**已知边界**：
1. **滚动仍按逻辑行数算**：`render_chat_area` 的 `max_scroll = lines.len() - visible_height` 不含 `Wrap` 折行产生的物理行，长中文消息下滚动到底时视觉上「没到底」。修它需要把折行计进行数或改用组件级视口，都是 §9.2 #5 渲染内核统一的范围——§9.12 边界 1 的「聚焦不联动滚动」同因。→ **已由 §9.15 收口**（自管折行：预折的物理行即 `lines`，滚动/行号/视口全部物理行口径；「滚到底可见末行」钉成回归测试）。
2. **`assert_fits` 在 buffer 口径下近乎恒真**：ratatui 按 cell 写入天然不会写出面板之外，宽度断言实际是布局求解的冒烟检查（真正的宽度语义由丢字断言与光标断言承载）。保留它是因为「恒真的断言变红」本身是信号——意味着有人绕过了 widget 层直接写 buffer。
3. **组合 emoji / ZWJ 序列未专项覆盖**：`unicode-width 0.2` 与 ratatui 同源，grapheme 口径一致，但没有钉组合 emoji 的用例；终端对它们的实际渲染宽度本身也因终端而异。
4. **审批条 60 列以下键提示折行被裁**（见上，Esc 恒可用）。
5. **没有真机渲染回归**（同 §9.6–§9.12）：快照测的是 TestBackend 的 buffer 语义，真实终端的字体/双宽字体差异（尤其 CJK 字体的模糊双宽）仍靠人工看。

### 9.14 实施状态：ChatDocument 内容模型 + 增量渲染缓存 + 聚焦滚动联动（已完成，待发布）

§9.2 #5 的第一块。三个登记已久的缺口一次收口：**每帧全量重建**（§9.9 边界 1 的根因）、**聚焦不联动滚动**（§9.12 边界 1）、**渲染层依赖不显式**（§9.9 边界 3 的新文件部分）。

- **ChatDocument 内容模型**（`tui/chat_doc.rs`，269 行）：对话区的行构建（历史消息 + 代码块状态机 + 工具卡片挂靠 + 流式预览 + 思考区 + 流式输出 + 错误行）从 `render_chat_area` 整块平移到 `build(app)` 纯函数，另带 `card_rows`——每张卡片的 `call_id` 到其首行下标的映射，这是滚动联动的地基。**显式导入**（use 段列全依赖），不再 `use super::*;` 搭便车。逻辑零改动，快照测试原样通过即是证明。
- **签名增量缓存**：`App.chat_cache: ChatCache { key: ChatCacheKey, doc }`；`sync_chat_cache()`（`tui.rs:821`）在每帧 `draw` **之前**由主循环调一次（`tui.rs:2149`），签名未变时零成本复用，变了才调 `chat_doc::build` 重建。`ChatCacheKey`（`tui.rs:213`）枚举 `build` 读到的**每一个**状态源：消息（条数 + 总字节 + 末条长度）、卡片与流式预览（摘要 fold——`ToolCallResult` 按 `call_id` 精确匹配会更新**中间**卡片，末条口径不够）、展开集、聚焦卡、思考/输出长度、生成中标志、状态机。缓存归属状态侧，渲染层只读——「只画不改」的分层约定不破。**护栏**：`render_chat_area` 里 `debug_assert_eq!(app.chat_cache.key, app.chat_cache_key())`，将来谁忘了 sync 就画陈旧内容，debug 构建当场炸。
- **增量的真实收益结构（如实记账）**：缓存省掉的是**构建逻辑**（消息遍历、代码块状态机、format! 拼接、卡片过滤）与中间分配；命中路径仍要 `lines.clone()`——ratatui 的 `Paragraph` 不接受 `&[Line]`，`Span::Cow` 的借用边界决定了零拷贝渲染需要自管行类型（`Rc<str>` content 对接 `Cow::Borrowed`），那是后续「自管渲染缓冲」的范围。memcpy 主导的 clone 仍显著便宜于重建（无格式化、无遍历）。→ **零拷贝已由 §9.16 落地**（自管行类型 `Rc<str>` + 借用构造），「增量」二字至此做完。
- **聚焦滚动联动**：`focus_card`（`tui.rs:855`）在设置聚焦后查 `card_rows`，把 `scroll_offset` 对准卡片首行（贴顶语义）；`o`/`O` 键与直调同路径。**口径是逻辑行**：`Paragraph` 的滚动按 wrap 后物理行走，卡片上方内容折行时会滚过头——与 §9.13 边界 1 的滚动计数同源，精确口径等「折行归属」定案（复刻 ratatui 的 word-wrap 或自管折行）。
- **顺带钉住的测试教训**：新测试抓出两个设计问题——①卡片 `msg_index` 越界时**静默不渲染**（折叠态断言 `!contains` 恒真，骗过了第一版测试），改成先断言卡片头行可见再断言结果不泄漏；②`App` 启动即 `InputMode::Editing`，`o` 键在编辑模式下是打字不是聚焦，接线测试必须显式切 Normal。

**验证**：`cargo test --bins tui::` **40 项通过**（render_tests 9→11：缓存正确性——新消息/流式增长/卡片完成/展开态各自触发重建且可见；聚焦联动——直调与 `o` 键接线同一结果）；全量门 `cargo test --workspace --lib --bins` **3,635 通过 / 0 失败**；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` **零告警**；fmt 本批文件零 diff；棘轮 473 文件 / 10 预警无新增（`chat_doc.rs` 269 行、`render.rs` 676→492 行、`tui.rs` 2,776→2,896 行、`render_tests.rs` 438 行）。既有 38 项测试与快照零改动通过——内容模型平移零行为变化的直接证据。

**已知边界**：
1. **签名覆盖面靠纪律维持**：`ChatCacheKey` 漏列一个状态源就是「界面冻结」级 bug。现有防线：`build` 与 key 在同一批改（注释互相锚定）+ debug_assert 只能抓「忘了 sync」抓不抓不到「sync 了但 key 漏字段」。后续若引入组件级抽象，应让每个组件自带签名，编译期对齐。
2. **滚动与联动的逻辑行口径**（§9.13 边界 1 未变）：max_scroll 与 card_rows 都是逻辑行，wrap 折行后两者都会偏离物理视觉——精确修正需要把折行计进行数（复刻 wrap 或自管折行），与「自管渲染缓冲」是同一个决策点。→ **已由 §9.15 收口**（自管折行落地，card_rows 随映射换算到物理行，联动不再滚过头）。
3. **「无变化也 draw」仍在**：主循环每 50ms 仍然无条件 `terminal.draw`（`tui.rs:2149`）；ratatui 的 draw 自带 cell 级 diff（buffer 对比，只 flush 变化 cell），终端 IO 已是增量，剩余是每帧的布局求解与 widget 遍历的 CPU 常量开销。Pi 的 16ms 合并重绘 + 组件脏标记要等组件级抽象。
4. **EditorHost / StatusBar 两层未拆**：输入框（含光标计算）与标题栏/快捷键条/右侧面板仍直接读 `App`；它们的状态变化频率低（输入与状态切换），缓存收益小，等组件抽象一起做。
5. **没有真机渲染回归**（同 §9.6–§9.13）。

### 9.15 实施状态：自管折行——wrap 归属定案，滚动/联动回到物理行口径（已完成，待发布）

§9.2 #5 渲染内核的第二块，也是 §9.14 边界 2 点名的「同一个决策点」：折行归属。折行此前全交 ratatui `Paragraph::Wrap`——wrap 后的物理行数对外部不可见，`max_scroll` 与 `card_rows` 只能按逻辑行计（§9.13 边界 1 的「滚到底没到底」、§9.12 边界 1 的「联动滚过头」都源于此）。本批把折行收进自己手里，行数、行号、视口全部物理行口径，两个登记 bug 随之收口。

- **折行模块**（`tui/wrap.rs`，281 行，纯函数）：`wrap_lines`（`:32`，批量 + 逻辑行→物理起始行映射）/ `wrap_line`（`:46`，单行状态机）。语义自管后的定义：**word wrap**（优先空白断行，断点空白被吃掉、连续空白留行尾、行首不以断点空白开头）+ **CJK 硬折**（无断点机会按显示宽度硬折，宽字符整字挪行不拆半）+ **样式保持**（Span 跨断点两侧各带原样式，`rebuild_line` `:107` 相邻同样式合并）。宽度口径与 ratatui 同源（`unicode-width 0.2`，workspace 直接依赖与 ratatui 0.29 内部同版本），控制/零宽字符宽 0 不构成断点。宽度 0 防御性原样返回。
- **接线四处**：`chat_doc::build(app, width)`（`:50`）产出逻辑行后经 `wrap::wrap_lines` 预折，`card_rows` 随映射换算到物理行；`ChatCacheKey` 增 `width` 字段（`tui.rs:227`）——**resize 触发一次重折**（§9.2 #6「resize 全量重绘」的正确形态：resize 有代价、静止零开销），`sync_chat_cache(width)`（`tui.rs:821`）签名带宽度；折行宽度与布局共用单一来源 `render::chat_area_width`（`render.rs:18`，右侧面板宽提为常量 `SIDE_PANEL_WIDTH:35`，主循环 `tui.rs:2149` 与测试 helper 同口径）；`render_chat_area` 的 `Paragraph` **去掉 Wrap**（`render.rs:208`）——预折行直接渲染，scroll 行号即物理行。
- **性能口径**：折行只在内容签名**或宽度**变化时跑（缓存命中路径零折行）；断行后从断点重扫当前行，每次断行 O(width)，总代价 O(字符数 + 断行数 × width)。缓存命中路径仍是 `lines.clone()`（§9.14 边界如旧——零拷贝需要自管行类型，折行归属落定后这条路径已无语义障碍，纯优化项）。
- **修 bug 的直接验证**（render_tests +2）：①`scrolling_to_bottom_reveals_the_last_line`——长中文消息 + 尾部标记 + 巨大 scroll_offset，渲染后「底部标记」必须可见（修复前：逻辑行口径的 max_scroll 夹不满，底部内容被裁在视口外）；②`focus_scrolls_exactly_to_the_card_physical_row`——卡片上方放会折行的长消息制造「物理行号 < 总行数」的区分度，聚焦后断言 `scroll_offset == card_row` 且卡片头行真在渲染 buffer 里。既有 **11 项快照零改动通过**——CJK 折行不丢字、宽度受限、审批条可见性全部原样成立，自管折行与 ratatui Wrap 在这些不变量上行为等价的直接证据。
- **已知边界**：
  1. **窄终端的宽度偏差**：`chat_area_width` 按名义宽度算（total − 35），Layout 的 cassowary 求解在极窄终端（总宽 < 35）可能把左区挤得比名义值更小——偏差只影响极端窄屏的折行位置（提前折一两列），不丢字、不 panic；快照窄终端测试（20×14 + Token 面板）仍过。
  2. **折行语义与 ratatui Wrap 的非等价面**：断点空白吃掉 vs 保留、连续空白处理——两者在「行尾空白」上有细微差别（ratatui trim:false 的断行空白处理另有规则）。SinoCode 的语义从此**由自己定义并钉在单测里**（word_wrap_breaks_at_whitespace_and_eats_one 等 10 项），不再随 ratatui 版本漂移；这是「归属定案」的本意。
  3. **每行宽度断言的恒真性沿 §9.13 边界 2**（buffer 口径）。
  4. **没有真机渲染回归**（同 §9.6–§9.14）：双宽字体在真实终端的折行位置与 TestBackend 可能有 1 列级差异。

**验证**：`cargo test --bins tui::` **52 项通过**（wrap 单测 10 + 快照 13 含 2 项新验证 + 其余）；全量门 `cargo test --workspace --lib --bins` **3,663 通过 / 0 失败**；clippy 零告警；fmt 零 diff；棘轮 484 文件 / 10 预警无新增（`wrap.rs` 281 行、`chat_doc.rs` 279 行）。

### 9.16 实施状态：自管行类型——渲染零字符串拷贝（已完成，待发布）

§9.2 #5 渲染内核的第三块，§9.14 边界 3 点名的「自管渲染缓冲」地基。折行归属定案（§9.15）后这条路径已无语义障碍：缓存的行从 `Line<'static>`（Span content = Owned String）换成**自管行类型**，渲染期字符串零拷贝。

- **行类型**（`tui/rows.rs`，155 行）：`CachedRow { spans: Vec<CachedSpan> }`、`CachedSpan { style, text: Rc<str> }`——构建期一次性分配（`Rc::from`），缓存命中的每一帧都不再复制文本。`borrow_rows`（`:80`）以 **`Cow::Borrowed`** 借用缓存里的 `Rc<str>` 内容构造 `Vec<Line<'a>>`（'a = `&App` 借用，覆盖 `Paragraph` 渲染期）——生命周期成立的根据：缓存活在 `App` 里、渲染函数拿 `&App`。每帧分配从「Text 1 + 每行 Vec 1 + 每 span String 1」降到「每行 Vec 1」（骨架），千行会话约 4× 改善；`clone_row`（缓存进出、折行 fits 路径）只拷 Rc 计数。选 `Rc` 不选 `Arc`：行构建/渲染都在 TUI 主线程，不为用不到的原子计数付代价。**缓存命中路径的 `.clone()` 从此消失**（`render.rs:208` 的 `borrow_rows(&doc.rows)`）。
- **改造面**：`chat_doc.rs`（291 行）与 `render_card.rs`（226 行，`card_lines` → `card_rows`）的全部行构建点改为 `CachedRow::styled/of/empty`；`wrap.rs` 的输入输出换成 `CachedRow`——**fits 路径直接共享原行（Rc 计数 +1，零拷贝，测试用 `Rc::ptr_eq` 钉住）**，折行产物在 `rebuild_row` 一次性分配（缓存后同样共享）。单测一处 API 设计教训如实登记：`of` 签名定死 `Vec<(Style, String)>` 而不是 `impl Into<String>`——泛型会让整个 vec 元素被迫推断成同一类型，混用 `&str`/`String` 时以第一个元素定锚点而报错。
- **测试**：rows 单测 5 项（构造往返、多 span 借用、**`Cow::Borrowed` 断言**——零拷贝的直接证据、空行、`Rc::ptr_eq` 共享）；wrap 测试增「fits 共享原行」断言；**全部快照与既有测试零改动通过**——借用渲染与 owned 渲染在 buffer 内容上完全等价。`tui::` **57 项**。
- **验证**：全量门 `cargo test --workspace --lib --bins` **3,668 通过 / 0 失败**；clippy 零告警（清理了无生产消费方的构造器 `raw`/`push`——YAGNI，需要时再加）；棘轮 485 文件 / 10 预警无新增。
- **已知边界**：①每帧仍有每行一个 `Vec<Span>` 骨架分配（彻底消除需跳过 `Paragraph` 直接写 buffer——那跨进组件级抽象）；②`Rc<str>` 意味着行文本不可变（缓存命中语义本来如此，无影响）；③没有真机渲染回归（同 §9.6–§9.15）。

### 9.17 实施状态：键位配置化——声明式键位表 + JSON 覆盖 + 冲突检测 + `sinocode hotkeys`（已完成，待发布）

§9.2 #4 落地。此前 TUI 键位是 `handle_normal_mode`/`handle_editing_mode` 里的两段 `match key.code`，改一个键要改代码，底部提示条也无法反映实际绑定；Pi 的形态是 action schema + 默认表 + 平台覆盖 + JSON 校验 + 冲突检测 + `/hotkeys`。本批把「键 → 动作」的判定收成声明式键位表，普通/编辑两个模式共用同一张表。

- **键位表**（`crates/sinocode-cli/src/tui/keymap.rs`，749 行）：`TuiAction`（`:29`）21 个可配置动作——通用 7（`scroll_up`/`scroll_down`/`page_up`/`page_down`/`cycle_panel`/`toggle_plan`/`clear_screen`）、普通 5（`quit`/`enter_edit`/`focus_next_card`/`focus_prev_card`/`toggle_card_expand`）、编辑 9（`send`/`quit_editing`/`word_left`/`word_right`/`delete_word`/`kill_to_end`/`kill_to_start`/`yank`/`undo`）。（§9.18 加 `insert_newline`、§9.22 加 `move_line_up`/`move_line_down`，现 **24** 个：通用 5 / 普通 7 / 编辑 12——`scroll_up`/`scroll_down` 已改判普通态。）`KeyBinding` 支持 `[ctrl+][alt+]` 修饰 + 字符/方向/翻页/enter/tab/space，`parse`/`label` 往返（测试钉住 `ctrl+o`、`alt+left`、`ctrl+alt+enter` 与 `Char` 大小写敏感）；`Keymap::default_map`（`:337`）与改造前硬编码一一对应，`is(key, action)` 是唯一查询点。
- **两模式共用一张表**：`handle_normal_mode`（`tui.rs:899`）与 `handle_editing_mode`（`tui.rs:954`）全部改为按原分支顺序查表分发（「先命中的动作优先」这一既有优先级不变）；Esc 仍是语义锚（聚焦态取消聚焦 / 编辑态先取回排队消息），审批条 `y/a/s/p/n`、字符输入、Backspace、裸 `←/→` 仍是互锁键与编辑器物理层，刻意不进配置表。**默认表零行为变化**：改造前的 57 项 TUI 键位/渲染测试零改动通过（现 `tui::` 65 项，其中 keymap 8 项）。
- **`Quit` 一分为二**：普通模式的 `q`（`quit`）与编辑模式的 `Ctrl+C`（`quit_editing`）不能共用一个动作——`Keymap` 的绑定集是 Action 粒度，都挂在 `Quit` 上会让编辑态敲 `q` 直接退出。拆成两个动作后两边都可配置，默认行为与原 `match` 完全一致。
- **覆盖与冲突**：用户级 `~/.sinocode/keybindings.json` → 项目级 `<project>/.sinocode/keybindings.json`，**动作粒度整表替换**；坏 JSON/未知动作/坏绑定名逐条记诊断且不阻断其余覆盖；`detect_conflicts`（`:510`）按「模式 × 焦点态」分组查重（`ConflictGroup`），被 JSON 覆盖的动作优先登记，后到者移除并告警。默认表因此零冲突，而「把 `quit` 重绑到 `o`」会稳定地让 `quit` 拿走 `o`、移除 `focus_next_card` 的 `o`。
- **加载接线**：`run_tui()` 在 App 构造前用 `Keymap::load(dirs::home_dir(), working_dir)`（`tui.rs:2059`）装配，加载诊断逐条 `tracing::warn!`；`App.keymap` 的默认值在构造函数（`tui.rs:553`），测试直构 `App` 不依赖文件系统。
- **`sinocode hotkeys`**（`commands.rs:1575`，子命令定义 `cli_args.rs:162`、分发 `main.rs:365`）：与 TUI 启动走同一个 `Keymap::load`，打印生效表（按通用/普通/编辑分组）、两个覆盖文件的实际路径与是否加载、解析/冲突诊断、固定键说明。输出即排障入口；Pi 的 `/hotkeys` 先落在 CLI 子命令，TUI 内斜杠命令未做。
- **验证**：`cargo test --workspace --lib --bins` **3,697 通过 / 0 失败**（本批新增 2 项——编辑态 quit 拆分、用户级→项目级加载与路径契约；其余增量为同树并发会话）；`cargo test --bin sinocode "tui::"` 65 项全绿；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` 零告警；本批文件 `rustfmt` 零 diff；棘轮 490 文件 / 10 预警无新增（`tui.rs` 2,888 行、`tui/keymap.rs` 749 行）。手工冒烟：`sinocode hotkeys` 默认表正确；临时项目写入 `{"quit":["o"],"scroll_up":["up","k"],"no_such_action":["x"]}` 后，输出正确显示未知动作诊断、`quit`/`focus_next_card` 的 `o` 冲突及保留结果。
- **已知边界**：①底部提示条（`render_shortcut_bar`，`tui/render.rs:729`）仍写死旧键位文案，重绑后与实际行为不一致——要收口得让它读 keymap，属渲染层联动。→ **已由下方尾注收口**；②没有 TUI 内 `/hotkeys` 斜杠命令，只有 CLI 子命令；③没有平台差异化默认表（Pi 的 platform override），Windows/macOS 终端键位差异未建模；④动作粒度整表替换意味着「给 `scroll_up` 加一个键」必须把原键一起写上（只写 `["k"]` 会失去 `up`），这是为冲突检测确定性刻意做的取舍；⑤没有真机按键投递回归（同 §9.6–§9.16）。

### 9.18 实施状态：多行输入缓冲——换行键 + 行感知 kill + 折行视口渲染（已完成，待发布）

三处旧账一次收口：§9.6 的「含 `\n` 的多行输入行号错位」、§9.9 边界的「Enter 永远发送，换行只能靠 ``` 围栏」、§9.13 的「插了 `\n` 光标行号就会错」。

- **键位**：`TuiAction::InsertNewline`（第 22 个动作，`tui/keymap.rs:46`）默认双绑定 **Alt+Enter + Ctrl+J**（`ctrl+j` 是 LF 的控制键，所有终端都能发，兼容性兜底；Alt+Enter 与 Ctrl+Enter 发送对仗直观）。Enter 仍发送——分发链里 Send 先于 InsertNewline（`tui.rs:957`），默认零行为变化；换行是普通字符插入，undo 帧由 `insert_char` 照常压。
- **光标模型零改动**：字节偏移 + 逐字符移动天然兼容 `\n`（跨行 ←→、Backspace 直接工作）；词移动把 `\n` 当空白跨行（bash 语义的合理延伸）。**kill 语义细化**：`kill_to_end`/`kill_to_start`（`tui.rs:1095,1113`）改行感知——多行下剪到本行 `\n` 之前；光标恰在行尾/行首时剪掉 `\n` 与相邻行拼接（Emacs `kill-line` 语义，连按两次清空当前行）。单行路径行为与旧实现逐字节一致（测试钉住）。
- **渲染**（`tui/render.rs:301-431`）：输入框渲染从 `Paragraph::wrap` 换成**与对话区同一条折行管线**——`input.split('\n')` 得逻辑行，`wrap_rows` 预折（word wrap + CJK 硬折 + 样式保持全部复用），视口贴底（编辑态以光标为准、普通态展示尾部），超出的行从上方滚出、光标永远可见。光标物理行 = 折行映射（逻辑行起始）+ 行内前缀折行数——「行首到光标」的前缀单独走同一条管线：贪婪折行断点只取决于已扫描内容，前缀折行与整行折行在前缀范围内一致。输入框高度自适应（3..8，`input_height`），单行时仍是 3——历史布局零变化。
- **顺带修掉一个真 bug**：光标 y 基准没扣上边框——旧单行实现 `y = 输入框顶 + row` 把光标画在边框行上（§9.13 只钉了 x，y 从未断言过所以一直没暴露）；多行起 y = 上边框之内 + 视口内行，多行快照把 y 钉死。
- **验证**：新增 7 测（换行键默认表与 Send 优先级、行尾/行首剪 `\n` 拼接、行内 kill 不跨行、`input_height` 增长与封顶、双行渲染 + 光标落第二行行尾、CJK 长行折行 + 光标贴尾、溢出滚动 + 光标可见）；`tui::` **76 项**全绿（既有 69 项零改动通过——单行默认零行为变化的证明）；全量门 `cargo test --workspace --lib --bins` **3,708 通过 / 0 失败**；clippy 零告警；fmt 全仓零 diff；棘轮 491 文件 / 11 预警（`tui.rs` 3,128 行的预警系并发任务图线推过线 + 本批 kill 语义新增，属 §9.9 遗留的拆分债，见 §13.7）。
- **已知边界**：①~~↑↓ 仍是滚动不移行（编辑态 ↑↓ 是 Both 动作 ScrollUp/Down），多行内纵向移动靠 ←→ 越过 `\n`，行间跳转留待后续~~——已由 §9.22 收口（编辑态 ↑↓ 改归 `move_line_up`/`move_line_down`，首/末行回退滚动）；②~~粘贴多行文本未走 bracketed paste~~——已由 §9.19 bracketed paste 收口（折叠占位符已由 §9.23 收口）；③输入框视口无滚动条/行数提示，超 8 行时上方内容静默滚出；④undo 粒度是整次插入（含换行），无词级撤销分组。

### 9.20 实施状态：diff 卡片化——写文件类工具的结果在卡片内联着色 diff（已完成，待发布）

§9.2 #3 的另一半（§9.12 已做参数/结果卡片）。此前变更 diff 只进右侧「Diff 预览」面板（且是「最近一次工具的输出」全局口径，多轮编辑后早已对不上号）；Pi 的形态是 diff 按 toolCallId 聚合、对话流内联可见。本批把 diff 挂上卡片：

- **数据**（`ToolCallStatus`，`tui.rs:621,624`）：新增 `file_path: Option<String>`（卡片创建时从 `ToolCallStart.args` 提取，写文件类工具才有，`extract_file_path` `:289`）与 `diff: Vec<DiffLine>`（`ToolCallResult` 时解析，`:2713`）。写文件类工具白名单 `write_file`/`edit_file`——其他工具结果里即使有 `+`/`-` 开头的行也不解析（`read_file` 读到代码注释不会误读成 diff）。结果文本是 `--- 变更 diff ---` 段（`write_edit.rs` 的 `generate_edit_diff_with_stats` 产物，§9.26 后 `write_file` 同样产出），行格式 `{:>6}- `/`{:>6}+ `（右对齐行号 + 符号）——解析跳过行号再判符号（不能按首字符：trim 后首字符仍是数字），红删绿增、段头青、上下文白。
- **渲染**（`render_card.rs`）：展开体在参数/结果后加 `diff:` 段（目标文件入头行），着色渲染、上限 `DIFF_CLIP:24` 行 + 截断提示（防大 diff 撑爆每帧重建的渲染缓冲）；折叠态不渲染。与 §9.16 的零拷贝行管线无缝——diff 行走同一 `CachedRow` 缓冲。
- **缓存签名**：`card_signature` 增 diff 总长一维（`ChatCacheKey.cards` 六元组→七元组）——diff 内容变化才触发对话区重建，命中路径零成本。
- **右侧面板**：保持现状（仍显示最近一次工具的原始输出，旧消费方零改动）；「聚焦卡片 → 右侧面板切到该次调用的 diff」联动登记为后续。
- **验证**：新增 5 测（`edit_file` 结果挂 diff 且行类型/目标文件正确、非写文件类工具不解析、无 diff 段的 `write_file` 不误报、展开卡渲染 diff 段且折叠态不渲染、超长 diff 截断 + 提示）；`tui::` **83 项**全绿（既有 78 项零改动）；全量门 `cargo test --workspace --lib --bins` **3,715 通过 / 0 失败**；clippy 零告警；fmt 零 diff；棘轮 492 文件 / 10 预警（`tui/tests.rs` 已计入，无新增预警）。
- **已知边界**：①~~右侧「Diff 预览」面板仍是全局口径~~——卡片→面板联动已由 §9.21 收口（聚焦卡片优先显示该卡 diff、无 diff 段明确告知不回显）；②diff 段文本是行内单 span（未做词级高亮）；③`write_file` 整文件覆盖不产生 `--- 变更 diff ---` 段（只有 `edit_file` 产出 diff），覆盖类变更仍是「已写入 N 字节」文本卡；④没有真机渲染回归（同 §9.6–§9.19）。

### 9.21 实施状态：diff 面板联动——面板内容跟随聚焦卡片（已完成，待发布）

§9.20 边界①收口。此前右侧「Diff 预览」面板是全局「最近一次工具输出」口径——用户按 `o` 聚焦一张卡片看它的 diff，面板上却还是别的调用的 diff，界面在撒谎。本批改面板语义：

- **联动规则**（`render_diff_panel`，`tui/render.rs:872`）：有聚焦卡片且有 diff 段 → 面板显示该卡的 diff（标题 `Diff · <目标文件>`）；无聚焦卡片 → 回落全局面板（§9.12 旧行为，旧消费方零改动）；聚焦卡片存在但无 diff 段（非写文件类工具 / `write_file` 覆盖）→ 明确告知「聚焦卡片无变更 diff」，**不**回显全局面板的别人的 diff（否则仍是假承诺）。聚焦卡片消失（`focused_card` 为 None）同样回落全局。
- **不做的事**：聚焦卡片不自动切面板（Tab 循环仍是手动切，避免「聚焦即偷切面板」的突兀感）；面板与卡片内联 diff 段不合并展示（各自口径清晰）。
- **验证**：新增 3 测（聚焦卡 diff 优先且标题带文件、无聚焦回落全局、聚焦无 diff 时明确告知且不回显）；`tui::` **86 项**全绿（既有 83 项零改动）；全量门 `cargo test --workspace --lib --bins` **3,718 通过 / 0 失败**；clippy 零告警；fmt 零 diff；棘轮 492 文件 / 10 预警无新增。
- **已知边界**：①diff 段无词级高亮（整行单色，§9.20 边界②同源）；②面板宽度固定 35 列，宽 diff 折行；③没有真机渲染回归（同 §9.6–§9.20）。


### 9.19 实施状态：bracketed paste 多行粘贴 + tui.rs 测试区拆分（已完成，待发布）

**粘贴**（§9.9 登记的「粘贴折叠」第一批，与 §9.18 多行缓冲同管线的功能半条）：此前粘贴多行文本时每个 `\n` 都是 Enter——逐行发送是灾难（用户贴一段日志等于连发 N 条消息）。`TerminalGuard` 开启 **bracketed paste**（`tui.rs:2007`，Drop 关闭 `:2015`），终端把整段粘贴合成一个 `Event::Paste`，事件循环新增分支（`tui.rs:2134`）→ `App::handle_paste`（`tui.rs:1167`）：

- 门控与按键一致：审批挂起与普通模式一律吞掉（不经由 `handle_key_event` 的 Paste 事件也必须守同一道闸，审批键吞键的既有语义不外泄）；
- 规范化：CRLF → LF、剥一个尾换行（剪贴板惯例；纯 `\r` 行尾留原样——罕见且剥错比保留更糟）；
- **单帧插入**：一次粘贴一次撤销（§9.18 的整串 undo 语义直接受益）；
- 与 §9.18 视口渲染零接缝：粘贴长文本自动折行、贴底滚动、光标可见。

**测试区拆分**（体积债收口）：`tui.rs` 越过 3,000 预警线（并发任务图线 + §9.18 多行新增共同推过），单元测试模块整块平移到 `crates/sinocode-cli/src/tui/tests.rs`（1,166 行，**零内容改动**），`tui.rs` 回到 **2,037 行**的状态/事件/审批本体——§9.9 登记的「下一轮再往 TUI 加东西前先拆」至此兑现；棘轮回到 10 预警。渲染快照本就在 `tui/render_tests.rs`。

- **验证**：新增 2 测（多行粘贴单帧插入 + CRLF/尾换行规范化与撤销、审批/普通模式吞掉）；`tui::` **78 项**全绿（既有 76 项零改动）；全量门 `cargo test --workspace --lib --bins` **3,710 通过 / 0 失败**；clippy 零告警；fmt 零 diff；棘轮 491 文件 / 10 预警。
- **已知边界**：①~~折叠未做~~——已由 §9.23 收口（缓冲内私用区标记 + 只追加块表 + 显示投影，发送时展开为原文）；②`\r` 单换行（Classic Mac 剪贴板）不规范化；③粘贴不含 bracketed paste 协议支持的老终端回退为逐键输入（行为同旧），无法兼容修复。

**尾注收口（提示条联动，边界 ①，已完成）**：`render_shortcut_bar`（`tui/render.rs:729`）改为双路径——默认键位下三段文案**逐字节保留历史硬编码**（快照测试把三段常量钉死，零视觉变化）；提示条涉及的动作被 JSON 重绑或因冲突被摘除绑定时（判定 `Keymap::any_binding_differs`，`tui/keymap.rs:455`——覆盖与冲突摘除**都算**，只看 overridden 集合会漏掉冲突裁决从非覆盖动作上摘键的情况），才改由键位表重排：无绑定的动作整段省略；普通态退出键空缺时报语义锚 Esc（编辑态的 Esc 是取回/退普通，**不是**退出，不能拿它冒充退出键）；多键动作全量列出（`Enter/Ctrl+Enter/Ctrl+S:发送`）；编辑组共用修饰前缀时只写一次（`Ctrl+W/K/U/Y/Z`）；带修饰键的字符按 `Ctrl+S` 惯例大写，裸字符保持大小写原样（o 与 O 是不同绑定）。新增 4 测（三态默认文案钉死、重绑重排、冲突摘除后不再写成对提示、send 整表替换后不再写 Enter）；`tui::` 69 项；全量门 `cargo test --workspace --lib --bins` **3,701 通过 / 0 失败**；clippy 零告警；棘轮 491 文件 / 11 预警——新增预警是 `tui.rs` 被并发任务图线推到 3,039 行，本批文件（`render.rs` 798、`keymap.rs` 761）无新增。

### 9.22 实施状态：↑↓ 移行——编辑态光标在缓冲内上下走，首/末行回退滚动（已完成，待发布）

§9.18 边界①收口。此前编辑态 ↑↓ 归 Both 动作 `ScrollUp/ScrollDown`，多行缓冲里的纵向移动只能靠 ←→ 越过 `\n`——§9.19 的 bracketed paste 让「一段日志」成为常态输入形态，却看不见也摸不着。本批把编辑态 ↑↓ 改归移行，滚动留在它原本还能起作用的地方。

- **内核**（`tui_edit::move_line`，`tui_edit.rs:129`）：纯函数——按 `\n` 定出当前逻辑行，取「行首到光标」的**显示宽度**作目标列，在邻行里落到累计宽度不超过该列的最远字符边界（`pos_at_col`，`tui_edit.rs:176`）。用显示宽度而非字符下标，否则中英混排每按一次 ↑ 就横向漂一格；宽字符不能拆半，落点自然收在目标列左侧。已在首/末行返回 `None`，由调用方决定回退。
- **回退不吞能力**（`App::move_line_or_scroll`，`tui.rs:1048`）：`None`（没有邻行）时沿用旧 ↑↓ 语义滚动对话，并保留 §9.5 的「生成中不滚」守卫（流式跟随会吃掉手动滚动）；移行本身不受 `is_generating` 影响——改的是自己的草稿，不是视图。**单行输入下 ↑↓ 逐字节保持旧行为**：既有 90 项 `tui::` 测试零改动通过即其证明。
- **键位**（`TuiAction::MoveLineUp`/`MoveLineDown`，`tui/keymap.rs:47,48`；动作总数 22 → **24**，分组变成通用 5 / 普通 7 / 编辑 12）：默认绑定 `up`/`down`，归 Editing 组；`scroll_up`/`scroll_down` 的模式由 Both 改判 Normal（`modes`，`tui/keymap.rs:93`）——同一物理键在两种模式各归一个动作，冲突检测按模式分组天然隔开，默认表仍零冲突（`mode_isolation_means_no_false_conflict` 现钉住 ↑ 同时命中 `scroll_up` 与 `move_line_up`）。编辑态滚动由仍是 Both 的 `page_up`/`page_down` 承担。分发链里 MoveLine 取代原 ScrollUp/ScrollDown 分支、位置与顺序不变（`tui.rs:989-992`）；顺带清掉一处旧隐患：编辑态分发曾查 `ScrollUp`，用户给 `scroll_up` 加上裸 `k` 后打字会被当成滚动键（现在 `k` 只可能是字符输入）。
- **提示条如实**（`tui/render.rs:442`）：编辑态默认文案新增 `↑↓:移行` 段——三段历史常量自 §9.17 尾注以来首次改动（快照测试同步把新文案钉死）；重绑后走同一条重排路径，原 `scroll_seg` 泛化成 `dense_pair_seg`（`tui/render.rs:518`），滚动与移行共用「两键都是单字形则密排 `↑↓`，否则 `/` 分隔」这一条规则。
- **验证**：新增 7 测（`tui_edit::` 3——逻辑行往返不漂移、显示宽度对齐含宽字符、首末行/空输入返回 `None`；`tui::tests` 3——多行 ↑↓ 移行且不动 `scroll_offset`、首/末行回退滚动 + 生成中守卫 + 生成中仍可移行、PgUp/PgDn 在编辑态仍滚动；`tui::render_tests` 1——`move_line_up` 重绑后移行段改 `/` 分隔）；`tui::` **90 项**、`tui_edit::` **9 项**全绿（既有项零改动）；全量门 `cargo test --workspace --lib --bins` **3,725 通过 / 0 失败**；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` 零告警；`cargo fmt --all -- --check` 零 diff；棘轮 492 文件 / 10 预警无新增（`tui.rs` 2,133、`tui/keymap.rs` 796、`tui/render.rs` 913、`tui_edit.rs` 350）。
- **已知边界**：①移行按**逻辑行**，不按折行后的物理行——一条长行折成 3 行时 ↑↓ 不在折行行间走（落回滚动）；按物理行需要 `App` 拿到输入区内宽（目前只有渲染层知道布局），与 §9.2 #5 的 EditorHost 组件层同源；②目标列每次以当前行实测宽度为准，没有 Emacs `next-line` 的「记忆列」粘性：连续 ↓ 穿过比目标列短的行再回长行，停在短行能给的最后一列而不是原列；③首/末行的回退滚动挂在 `move_line_*` 自身，不能单独关掉；把 `move_line_up` 重绑到别的键后，编辑态 ↑ 就彻底无事可做（普通态 `scroll_up` 不受影响，编辑态滚动仍有 PgUp/PgDn）；④没有真机按键投递回归（同 §9.6–§9.21）。

- **附带锚点全量重校**：本批用符号 grep 把 §9 与 §13.7 引用的 `tui*` 与审批链锚点逐条实测过一遍（`tui.rs` 因测试区拆分整体位移 +105 左右、`executor/approval.rs` +13、`executor/impl_core.rs` 与 `agent/run_loop.rs`、`agent/mod.rs` 各有位移），顺带发现并改掉两处只有 §13.7 未跟上正文的旧账：`GLOBAL_POLICY` 采样链删除后的证据行仍指向不存在的 `perf.rs:208/229/243`（现改指 `perf.rs:71` 与文件头决策 `perf.rs:7-17`）、GUI 路径白名单读回点仍写 `commands/chat.rs:396-398`（现 452-454）。

### 9.23 实施状态：粘贴折叠——大段粘贴折成 `[粘贴 N 行]` 占位符，发送时展开（已完成，待发布）

§9.19 边界①收口。bracketed paste 只解决了「一次粘贴不再连发 N 条消息」，贴进来的整段日志仍原样铺满输入框：60 行粘贴把输入区顶到 8 行上限，想在中途改一个字像在日志里游泳。Pi 的形态是把大段粘贴折成 `[Pasted N lines]`，本批把输入模型补上这一块。

- **内核**（`tui_edit`）：折叠不是把内容搬到缓冲之外，而是在 `App.input` 里写一个**私用区哨兵标记** `\u{E000}<id>\u{E001}`；阈值是 ≥3 行或 ≥800 字节（`tui_edit.rs:207-208`）。`PasteStore`（`tui_edit.rs:221`）是**只追加**的块表：`fold`（`:234`）登记原文并返回标记，`expand`（`:254`）在发送时换回原文，`project`（`:273`）给出「标记 → `[粘贴 N 行]` / `[粘贴 N 字符]`」的显示投影 + 字节映射 + 标签区间（`Projection`，`:307`）。只追加是有意的：undo 帧与 kill ring 里的片段都可能还引用旧标记，回收会让它们指向错块。
- **光标与编辑按整段处理**：渲染、光标列、移行全部走投影，标记在界面与移动语义里始终是**一个单元**——`step_left`/`step_right`（`tui_edit.rs:353,361`）整段跨越，Backspace（`App::delete_char`，`tui.rs:1186`）删整段，词移动与删词在落点先 `snap_out_of_marker`（`tui.rs:1066-1079`）避免把光标塞进标记内部，`move_line`（`tui_edit.rs:129`）按占位符的**标签宽度**对齐列（`pos_at_col`，`:176`）。缓冲里的真实字节从未被替身改写，只有「看见什么、移动多远」走投影。
- **发送即展开**：`send_message`（`tui.rs:591`）先 `pasted.expand`（`:593`）把标记换回原文，再判空/入队/进历史——模型与对话记录看到的都是原文，折叠纯属界面层。空粘贴不折；含哨兵字符的文本不折（防止伪造出指向已有块的标记）。
- **渲染**（`tui/render.rs:307`）：`input_logical_rows` 逐逻辑行做投影，普通文本与标签拆成两段分别着色（青色 + DIM），标记字节不会泄漏到屏幕；`input_cursor_phys`（`:355`）对光标前缀做同一投影，光标列因此按标签的**显示宽度**算（续用 §9.13 的 `unicode_width` 口径）。输入框高度自然回落——60 行粘贴只占一行。
- **验证**：新增 9 测——`tui_edit::` 4（折叠往返与行/字符标签、投影映射回原文偏移、光标跨标记、移行按标签宽度对齐）；`tui::tests` 3（大段粘贴折叠、占位符整段编辑/删除、发送时展开为原文）；`tui::render_tests` 2（60 行粘贴输入框仍 3 行高、占位符后光标列 = 前缀宽 + 标签宽）；`tui::` **95 项**、`tui_edit::` **13 项**全绿（既有项零改动）；全量门 `cargo test --workspace --lib --bins` **3,739 通过 / 0 失败**；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` 零告警；`cargo fmt --all -- --check` 零 diff；棘轮 492 文件 / 10 预警无新增（`tui.rs` 2,186、`tui_edit.rs` 722、`tui/render.rs` 937、`tui/tests.rs` 1,396、`tui/render_tests.rs` 817）。
- **已知边界**：①阈值（3 行 / 800 字节）是静态经验值，没有按终端高度自适应；②占位符在缓冲里是可见字节，手打同形 PUA 序列可以伪造标记（`should_fold` 拒绝折叠含哨兵的文本，但拦不住手输），极端情况下发送会把伪造 id 展开成别的块——单用户本机输入面，不做过度防御；③没有「展开预览占位符原文」的交互，只能发送后看到、或删掉重贴；④块表只追加不回收，长会话反复粘贴会累积内存（量级与输入历史同阶）；⑤没有真机按键投递回归（同 §9.6–§9.22）。
- **锚点重校**：本批在 `tui.rs` 内插入折叠接线（+53 行）、`tui_edit.rs` 新增内核段（+372 行）、`tui/render.rs` 的输入渲染改走投影，§9 与 §13.7 里 `tui*` 引用已按符号 grep 逐条重测；顺带修掉 §8 两处旧账（`config.rs:1838` → `config.rs:1857-1860`、`wrap_key_pool:2306` → `wrap_key_pool:2361`）。

---

### 9.24 实施状态：视口/滚动对标 Pi——跟随底部 + 鼠标 + 翻页/首尾（已完成，待发布）

用户报告「有限界面显示无限内容：不自动上滚、鼠标拖不动滚不动」。对照 Pi `packages/tui` 的 `ScrollView`/`tui-alt-screen` 逐项核对后确认三个根因，本轮一次性收口，并把后续差距整理成专项计划（[docs/tui-pi-improvement-plan.md](tui-pi-improvement-plan.md)，P1–P5 路线）：

- **根因 1（最致命）**：流式事件每个 token 都把 `scroll_offset = 0`——注释写「自动滚动到底部」，但 `scroll_offset` 是**距文档顶部**的偏移（`Paragraph::scroll` 口径），等于把视口钉回**顶部**：输出越多用户越看不到最新内容。修复：拆成「`scroll_offset`（顶部偏移，仅手动滚动）+ `follow_bottom`（跟随态）」双口径——跟随态渲染期直接取 `max_scroll`（Pi `ScrollView.follow:"end"` 同语义）；应用事件改写内容**之前**先 `adopt_bottom_if_at_bottom`（按用户看到的上一帧判断是否停在底部，停着才恢复跟随），用户上滚过则新输出绝不拖走视图，滚回底部自动恢复跟随。
- **根因 2**：`run_tui` 只分发 `Event::Key`/`Event::Paste`，`Event::Mouse` 被丢弃；`TerminalGuard` 从未开启鼠标捕获——滚轮/拖拽事件根本到不了应用。修复：`EnableMouseCapture/DisableMouseCapture`（含 panic hook 恢复），滚轮每格 3 行、左键拖拽按行差滚动（Pi 的滚动条拖拽/选区/滚轮加速登记 P2）。
- **根因 3**：翻页固定 10 行、编辑态生成中「↑↓ 回退滚动」被 `is_generating` 守卫禁用。修复：PgUp/PgDn = 视口高 − 4 行上下文（Pi `PAGE_SCROLL_OVERLAP = 4`），新增 `HalfPageUp/Down`（Ctrl+U/D）、`ScrollToTop/Bottom`（Home/End，Normal）四个可配置动作（`BindingCode` 补 Home/End），编辑态 ↑↓ 回退滚动在生成中同样生效。
- **可见性（Pi 的 auto scrollbar + Jump to latest）**：内容溢出时对话区右缘画 `Scrollbar` 滑块（位置 = 当前偏移，`ScrollbarState::viewport_content_length` 对齐视口）；脱离跟随时右下角出现「↓ <key>:最新」跳转提示（文案取 keymap 主绑定，重绑后跟随）。`render::ui` 现返回对话区可见行数，主循环回灌 `App.chat_viewport`——键鼠滚动与渲染共用同一 `max_scroll` 口径（此前只有渲染层知道视口高度）。

**验证**：`cargo test -p sinocode-cli` **201 通过 / 0 失败**（本轮 +6：视口步长/翻页/Home/End/半页、滚轮跟随恢复、拖拽、流式不抢滚动位置、自动跟随显示最新输出、提示与滚动条出现/消失；既有 `up_down_fall_back…`、`scrolling_to_bottom_reveals…`、`focus_scrolls_exactly…` 等滚动测试全部保持通过）。clippy 无新增告警（上游 `sinocode-models` 一条历史 `unnecessary_map_or` 与 `tests.rs` 一条历史 `push_str` 字面量与本轮无关）。

**已知边界**（登记至专项计划 P2/P5）：滚动条覆盖最右列文本（Pi auto 模式同）；跳转提示覆盖对话区最后一行右下角；鼠标捕获后终端原生选择需按住 Shift（应用级选区 P2）；滚轮每格固定 3 行（速度加速 P2）；鼠标事件真机投递未回归（同 §9.6 以来登记）。**下一步**按 [tui-pi-improvement-plan.md](tui-pi-improvement-plan.md) P2（输入历史/补全/外部编辑器/应用选区/滚动条拖拽/`/hotkeys`）推进。

### 9.25 实施状态：P2 第一批——输入历史 + TUI `/hotkeys` + 滚轮加速（已完成，待发布）

- **输入历史**（Pi `editor-component.ts` History 约定）：`App.history/history_index/history_draft`（封顶 100、相邻去重，仅真正发出的消息入史）；编辑态 ↑↓ 回退顺序改为「翻历史 → 滚动对话」，首行 ↑ / 末行 ↓ 触发，浏览时草稿完整暂存、↓ 到尽头还原（字节边界落光标）。
- **TUI `/hotkeys`**（别名 `/keys`）：按模式列出生效键位；分组文本抽成 `Keymap::summary_text()`，CLI `sinocode hotkeys` 同源复用。
- **滚轮速度加速**：新模块 `tui/wheel.rs` 移植 Pi `wheel-scroll.ts` 判定（孤立一格 1 行、快滚最多 6 行/格、burst<5ms 同格不加速、gesture>200ms 重置、小数进位；macOS 本地不二次加速），`handle_mouse_event` 接入。

**验证**：`cargo test -p sinocode-cli` **210 通过 / 0 失败**（本轮 +9）；clippy 无新增告警；fmt 通过。**边界**：历史仅存内存；多行草稿首/末行 ↑↓ 也翻历史（shell 同款、草稿可还原）；滚轮只有 auto 模式（行数配置待议）。其余 P2 项（模糊补全、外部编辑器、应用级选区、滚动条拖拽）在 [tui-pi-improvement-plan.md](tui-pi-improvement-plan.md) 登记待做。

### 9.26 实施状态：变更 diff 默认可见——Claude Code 式内联 diff（TUI + REPL）（已完成，待发布）

用户报告「TUI 和 REPL 模式下的文件代码修改要像 Claude Code 的 TUI 那样，把代码改动直接显示出来」。§9.20/§9.21 只让 diff **展开卡后**可见（REPL 更是完全没有改动后的 diff），与截图里的默认可见形态还差一档。本批把 diff 抬到默认可见，并把「生成/解析」的格式约定收成单一来源。

- **共享格式契约**（新模块 `sinocode-tools/src/diff_view.rs`，236 行）：`CHANGE_DIFF_MARKER`/`CHANGE_STATS_PREFIX`、`ChangeKind`、`ChangeLine`、`format_change_stats`/`parse_change_stats`、`parse_target_path`、`strip_change_diff_section`、`parse_change_diff_section`。此前 TUI 在 `ToolCallResult` 事件分支里内联解析 diff 段、REPL 干脆没有，两边各猜一次格式；现在生成侧（`write_edit.rs`）与两个消费端共用同一份常量与解析器（`tui.rs:305` 的 `extract_change_diff` 只做 `ChangeKind` → `DiffLineType` 的映射）。格式仍是**文本约定**而非结构化字段——`AppEvent::ToolCallResult` 没有 metadata 通道，而结果文本本来就要进模型历史，一份文本两用。注：右侧面板的 `try_parse_diff`（`tui.rs:2943`）解析的是**标准 unified diff**（`+++`/`@@`），与变更 diff 段是两套输入，不共用。
- **生成侧**（`executor/write_edit.rs`）：①`generate_edit_diff_with_stats`（`:640`）单遍 `TextDiff` 同时产出展示文本与真实增删数——此前「生成 diff」与「统计」各跑一次全文 diff，大文件双倍开销；计数跑完整个 diff（不因 `max_changes` 截断提前 break），展示行仍受预算限制。②`write_file` 也产 diff（`:65-86`）：写入前读旧内容（`DIFF_PREVIOUS_CONTENT_LIMIT` 4 MiB 上限，读失败按空内容处理 → 纯新增），覆盖类变更不再是「已写入 N 字节」的黑箱。③结果文本在 diff 段前加 `变更统计: 新增 N 行, 删除 M 行`——**截断后行数不等于真实改动量**，界面只能读这一行。
- **顺带修掉一个真 bug**（`similar` 的 `line.as_str()` 自带行尾）：旧模板再补一个 `\n`，每行 diff 后面多一个空行——结果文本体积翻倍（白烧模型 token），界面上是一行改动隔一行空白。新测试 `test_generate_edit_diff_with_stats_counts_beyond_truncation` 先以 `left: 8, right: 4` 暴露它，修法是 `trim_end_matches(['\r','\n'])`。
- **TUI**（`tui.rs` + `tui/render_card.rs`）：`ToolCallStatus.diff_stats: Option<(usize, usize)>`（`:629`）；`extract_change_diff`（`:305`）/`extract_change_stats`（`:329`，统计行缺失时按已解析 diff 行数回退，兼容旧会话历史）；会话恢复路径从 `result_full` 同样解析。渲染 `push_change_diff`（`render_card.rs:204`）在**折叠态也画**（`DIFF_CLIP:24` 行预算），展开态放开到全量（`max_lines` 参数区分，只有真截断时才出提示）；展开体同时用 `strip_change_diff_section` 剥掉原文 diff 段并滤掉重复的统计行——**同一份信息不会画两遍**。头行 `⏺ Update(path)`/`Write(path)`、统计行 `⎿ 新增 N 行, 删除 M 行`（绿/红加粗），行体 `{:>5}` 右对齐行号 + 符号 + 内容，绿/红底色条等宽（`DIFF_BAR_MAX_WIDTH:100` 封顶，CJK 折行后仍对齐——复用 §9.16 的零拷贝行管线，`wrap.rs` 会跨折行保持样式）。
- **缓存签名**（`card_signature`，`tui.rs:353`，九元组）：新增 diff 行号总和与增删统计两维。统计对用**滚动混合**而不是 `a * K + r` 累加——后者会让「新增 1, 删除 0」与「新增 0, 删除 K」撞成同一签名，diff 变了却不重建。
- **REPL**（`diff_preview.rs` + `repl/run.rs:947`）：`render_applied_change_diff(tool_name, result)` 在工具执行成功分支直接画出改动（同一套头行/统计行/色条，`BAR_MAX_WIDTH:100`），画了 diff 就不再重复打首行；此前 REPL 只在审批前显示 diff，执行后看不到结果。测试用 `strip_ansi_for_width`（CSI 专用剥离器）先剥色再断言文案——统计数字各自着色，连续子串断言会失效。
- **配色约束**：全仓无 `Color::Indexed`（已核），色条只用 16 色标准调色板（`fg(Black).bg(Green)` / `fg(White).bg(Red)`）。
- **验证**：新增 12 测——`diff_view` 4（统计往返、带行号解析且保留缩进、遇到下一分节即止并标记尾注、无段返回空）、`write_edit` 2（统计不受截断影响、无变化/单行变更口径）、`tui::tests` 2（结果挂 diff 与统计、旧结果按行数回退）、`tui::render_card` 2（折叠默认可见 + 色条等宽、长 diff 折叠截断 vs 展开全量）、`diff_preview` 6（edit/write 两形态、非写文件类跳过、无段返回 None、色条等宽、ANSI 剥离器）。`tui::` **110 项**、`tui::render_card` **10 项**、`diff_preview` **15 项**、`tui_edit::` 13 项全绿；全量门 `cargo test --workspace --lib --bins` **4,084 通过 / 0 失败**；`cargo clippy --workspace --all-targets` 本批文件零告警（余下均为在途历史告警：`session_store/mod.rs` 4、`task/consume.rs` 7、`task/view.rs` 6 等）；`cargo fmt --all -- --check` 零 diff。
- **已知边界**：①diff 段是整行单色（无词级高亮，§9.20 边界②同源）；②只覆盖 `write_file`/`edit_file`，其它工具（含 `run_command` 里脚本自己改的文件）不产生 diff 段；③超过 `DIFF_PREVIOUS_CONTENT_LIMIT`（4 MiB）的旧文件按空内容算，覆盖时会显示为纯新增；④REPL 的色条宽度按 `BAR_MAX_WIDTH` 封顶，超宽终端不铺满；⑤没有真机渲染回归（同 §9.6–§9.25）。

### 9.27 实施状态：补全候选下拉 + `@` 附件触发——Pi autocomplete SelectList 形态（已完成，待发布）

§11 遗留的「`@`/slash 模糊补全」收口。Pi 的 Tab 补全是**看得见的下拉列表**（SelectList：label + 描述列 + `(n/total)` 滚动指示 + 实时过滤），本项目 v1.0.529 落地的 Tab 补全只能盲循环——用户不知道有哪些候选、`@` 前缀完全不触发。本批对齐 Pi 交互形态：

- **候选池三路**（`tui/complete.rs`）：①斜杠命令（`slash_candidates`，`complete.rs:151`）——候选池直接换 `sinocode_core::slash_catalog::COMMANDS` 单一事实源（旧实现经 `commands::all_names` 绕一圈），右列描述与 `/help` 同源；②`@` 附件（`at_candidates`，`complete.rs:177`）——从工作目录**递归**收集相对路径（深度 ≤8、候选 ≤100、遍历节点 ≤4000 封顶），跳过 `.git`/`node_modules`/`target`/`dist`/`.venv`/`__pycache__`/`.sinocode` 等黑名单（对标 Pi `fd` 默认排除 `.git` 的形态；本仓无 `fd`/`ignore` 依赖，用自写 DFS），query 对**相对路径整体**做子序列匹配（`@src/ma` 命中 `src/main.rs`，对齐 Pi `resolveScopedFuzzyQuery`）；③裸 token 单层路径补全保持 v1.0.529 行为（`token_candidates` 按 `@` 前缀分流，`complete.rs:265`）。
- **触发与按键**（`tui.rs`）：Tab 打开/循环（`try_complete`，`tui.rs:1755`，应用当前候选并前进——保留旧循环肌肉记忆）；输入 `@` 于 token 起始处自动开菜单（`insert_char`，`tui.rs:2742`；token 中间的 `@`——邮箱——不触发）；菜单打开期间 ↑↓ 移动高亮（不改输入）、Enter 应用（斜杠 token 应用后**放行给发送**——Pi fall-through 语义，与手敲完整命令回车一致）、Esc 关闭、可打印字符与退格**实时过滤**（`refresh_completion`，`tui.rs:1793`）、←→/Home/End 及其余按键关闭菜单后照常分发（`handle_completion_key`，`tui.rs:1816`；拦截点在 `handle_key_event` 编辑分发之前，`tui.rs:2028`）。菜单打开期间 ↑↓ 归候选导航，多行草稿移行先按 Esc——与 Pi 一致。
- **渲染**（`render.rs` `render_completion_menu`，`render.rs:1563`）：画在输入框上方的对话区底部（`ui()` 里晚于快捷键条 = 覆盖聊天行，先 `Clear` 再画），最多 5 行、超出滚动窗口对准选中项，选中行反色 + 行尾 `(n/total)` 指示，无边框省 2 行给候选本身。
- **验证**：`complete.rs` 新增 3 测（`@` 递归命中 + 路径整体子序列 + 黑名单跳过、`token_candidates` 分流、斜杠候选带描述）；`tui::tests` 新增 5 测（`@` 打开 + 实时过滤 + 筛空关闭文本保留、↑↓ 移高亮不改输入、Enter 应用非斜杠候选、Enter 斜杠 fall-through 发送（`/h`→Tab→`/help`→Enter 输入清空）、Esc 关闭保留文本）；`tui::render_tests` 新增 3 测（候选 + `(1/2)` 指示进 buffer、滚动窗口对准选中项 `(7/8)`、无会话不画）。既有 2 测按新语义更新（`/rewi` 单候选即弃、`all_names` 直引 slash_catalog）。`tui::` **258 项**、`tui_edit::` **14 项**全绿。
- **已知边界**：①斜杠**参数**补全未做（Pi `getArgumentCompletions` 需要 per-command 参数提供者，留待有真实命令集需求时再议）；②`@` 递归搜索不读 `.gitignore`（黑名单形态，Pi 走 fd 天然遵守）——大仓库靠 4000 节点封顶兜底；③菜单打开期间 ↑↓ 被候选导航占用（Esc 释放），多行草稿 + `@` 同屏时移行要先关菜单（Pi 同款取舍）；④鼠标点选候选未做（Pi SelectList 支持，本仓输入框鼠标命中已有基建，候选行命中待接）；⑤`@` 候选不显示描述列（路径即 label，Pi 的「basename+全路径」两列在相对路径口径下冗余）。

### 9.28 实施状态：TUI 审批条 specifier 级细授权——`[c]` 只放开这一条命令（已完成，待发布）

§11 遗留的「specifier 级细授权」收口（§9.8 登记的「更细的 specifier 形态留给带命令展示的宽授权对话框」）。此前 TUI 的「始终允许 `[s]`」只能写**工具名级**规则（`run_command`——等于之后所有非危险命令不再问），命令级规则只能用户手敲 `/permissions add allow Bash(git status)`。而规则引擎的 `matches_specifier` 命令 glob 早就支持（`sinocode-tools/src/types.rs:977-1128`）——差的只是界面这一档：

- **决策通道**：`TuiApproval` 新增 `AlwaysCommand(String)`（`tui.rs:213`，载荷是命令原文——决策经 oneshot 通道回后台循环，命令文本必须随决策走）。可用性门与 `[s]` **同一档**（`can_persist_allow`）：specifier 规则同在 allow 列表、同一位次，allow 解不开的拒绝（危险命令/沙箱外/受保护文件/deny）`Tool(command)` 同样解不开——亮出来就是假承诺（与 `[s]`/`[p]`/`[y]` 的诚实性约束同一条尺子）。非命令工具 `command_target=None` 不亮——对它们 `[c]` 与 `[s]` 同义，不多占一个键。
- **规则写入**（`tui.rs:3956`）：`Tool(command)` 规则经 `runtime::add_persistent_allow_rule` 落 `permissions.json`——该函数参数从 `tool_name` 泛化为 `rule`（`runtime.rs:203`），工具名与 specifier 形态走同一条落盘路径。精确命令匹配（无通配），想放宽用 `/permissions add allow` 手写 glob。本次调用仍按会话级放行（规则下一次 `permission_decision` 才生效，与 `[s]` 同款降级语义）。
- **审批条展示**（`render.rs`）：键行只放短标签 `[c] 仅这条命令`（`render.rs:643`），授权范围（`Tool(command)` 规则原文）**单独成行**「命令级授权: …」（`approval_bar_content`，`render.rs:499`）——亮键必须亮范围（与 `[p]` 亮可放行路径同理），但长文本进键行会把 `[n]/Esc` 挤下屏。键行折行改**段级原子**换行（`approval_keys_lines`）：键元 `[n]/Esc` 不许在词元中间拆到两行（窄终端下用户看到的是「[n」「]/Esc」两个残片），单段超行宽才段内断开。
- **沙箱门不受影响**：沙箱分支的持久化走 `approval_rules.json`（`[s]` 分支），`command_target=None` 不亮 `[c]`——两份持久化各管各的门。
- **验证**：`tui::tests` 新增 1 测 5 断言（亮键回决策且载荷携带命令原文、`can_persist_allow=false` 吞键、非命令工具吞键、`[s]` 不受影响）；`tui::render_tests` 新增 2 测（`[c]` + 「命令级授权」行可见、无 command_target 不亮）；既有 2 测按五键口径更新（「四键同一行」→「键元完整可见」——折行改段原子后窄终端断言依然成立）。`tui::` 258 项全绿；`runtime::` 既有 `add_persistent_allow_rule` 测（临时路径落盘）零改动通过。
- **已知边界**：①精确匹配（无 `*`）——`git status --short` 与 `git status` 是两条规则，放宽靠手写 glob（Claude Code `Bash(git status:*)` 前缀形态未做，避免「一条按键放开一族命令」的隐式宽授权）；②GUI 的审批面未加同款档位（GUI 有自己的授权对话框，待 GUI 侧对齐）；③`[c]` 写的是 `run_command(cmd)`，`bash`/`shell` 别名工具各写各的规则名——`matches_specifier` 按工具名分发，别名不互通（与 `[s]` 既有口径一致）。

### 9.29 实施状态：外部编辑器收口——展开粘贴标记 + 编辑器命令带参 + 读回归一（已完成，待发布）

§11 遗留的「Ctrl+G 外部编辑器」本体在 v1.0.529 已落地，本批收口三个实测缺口（对齐 Pi `external-editor.ts` 与其 51313540a 修复）：

- **展开粘贴标记**（`open_external_editor`，`tui.rs:1913`）：写入临时文件前先 `pasted.expand(&self.input)`——缓冲里的 `[粘贴 N 行]` 占位符是私用区标记（§9.23），直接落盘用户在编辑器里看到的是乱码字符。展开成原文交给编辑器，读回后即普通文本（占位符不再复原，与 Pi `setText` 清空 pastes Map 同语义；Pi 51313540a「preserve pasted text during editor restoration」同款）。
- **编辑器命令带参**：`$VISUAL`/`$EDITOR` 按空白切分程序名与参数（`code -w` 此前整串当程序名必然「找不到命令」；Pi 同款切分，带引号路径同不支持——边界如实沿用）。
- **读回归一**（`tui_edit::normalize_editor_readback`）：①剥 UTF-8 BOM（Windows 记事本「UTF-8 with BOM」档会写，不剥则发给模型的是带 BOM 文本）；②CRLF / 孤立 CR 统一成 LF（记事本等编辑器可能落 CRLF，缓冲里残留 CR 渲染成乱码控制符）；③剥**一个**尾换行（编辑器惯例：文件以换行结尾是格式要求，不算用户输入——两个尾换行=用户真的输了一个空行）。Pi `stripBom(...).replace(/\n$/, "")` 同款三步。
- **验证**：`tui_edit` 新增 1 测（BOM+CRLF+尾换行、孤立 CR、无尾换行原样、只剥一个尾换行、空文件 7 断言）。启动/挂起/读回失败路径不 spawn 真编辑器，维持既有行为（退出码非 0 草稿保持不变）。
- **已知边界**：①没有真机编辑器往返回归（notepad/vim 交互无法离屏测）；②`VISUAL`/`EDITOR` 之外的配置键（Pi `settings.externalEditor` 显式覆盖）未做——环境变量已是事实标准；③占位符展开后若编辑器里删掉了大段内容，PasteStore 里的原文条目残留到会话结束（nonce 标签无用户可见影响，无重编号需求——Pi 的块表回收/重编号是为了 `[paste #N]` 序号连续，本项目标签不显示序号）。

### 9.30 实施状态：路径白名单撤销入口——`/permissions paths`（REPL + TUI 共用）（已完成，待发布）

§11 遗留的「白名单撤销 UI」收口（§9.7 登记的「撤销白名单的 UI 入口尚未做」）。`[p]` 授权写进的是 `<项目>/.sinocode/path_allowlist.json`（`path_allowlist::save`），此前只有授权没有撤销——Pi 的 `/trust`「选择即撤销」语义在本项目没有对应物（权限**规则**有 `/permissions remove`，路径白名单没有）：

- **执行器侧**（`sinocode-tools/src/types.rs:1523`）：`ToolContext::unallow_path(pattern)`——与 `allow_path` 同一把归一化尺子（反斜杠→斜杠、去尾分隔符、小写）做**语义匹配**移除：用户敲 `e:/proj/src` 与 `[p]` 授权时存的 `E:/proj/src` 字面不同，按字面比较会「撤不掉」。落盘由调用方负责（与 `allow_path` 分工一致）。
- **斜杠命令**（`slash/handlers.rs:222`）：`/permissions paths` 列表（快照 + 撤销提示）、`/permissions paths remove <模式>` 撤销 + 就地快照落盘；写盘失败不回滚内存移除（与 `[p]` 授权的降级语义同源——只是下次启动旧条目回来）。REPL 与 TUI 共用同一处理器（TUI 斜杠命令层 `handle_tui_slash` → 同一注册表）。
- **验证**：`sinocode-tools` 新增 1 测（归一化语义匹配撤销：盘符大小写/分隔符风格/尾分隔符、重复撤销 false、空白模式拒绝）。
- **已知边界**：①GUI 的路径白名单页未接同款撤销（GUI 有自己的安全页，待 GUI 侧对齐）；②`paths remove` 只按精确归一化匹配，不支持一次撤多条（glob 语义的条目要整个写出来）。

### 9.31 实施状态：模型错误穿 source 链——连接错误带出最深原因（已完成，待发布）

对标 Pi 4c992154d「keep the underlying cause in connection error messages」。reqwest 的顶层 Display 只有「error sending request for url (…)」，真正可诊断的 `connect ECONNREFUSED 127.0.0.1:8080` / DNS 失败 / 超时藏在 hyper 的 source 链底——此前 `HttpError` 的 thiserror Display 只拼 `{0}`，用户与模型看到的错误等于什么都不说：

- **修法**（`sinocode-models/src/error.rs:89`）：`HttpError` 的 Display 改走 `format_error_chain`——沿 `std::error::Error::source` 下探最多 5 层（`ERROR_CHAIN_DEPTH`，`error.rs:82`，与 Pi 同款上限），取链底消息拼「（原因: …）」；链底与顶层同文或无更深层时不重复拼。一处改动覆盖全部展示点（run_loop 的 `format!("{}", e)`、REPL、GUI 经同一 Display）。
- **验证**：`sinocode-models` 新增 1 测 3 断言（自造两层错误链：链底 ECONNREFUSED 进文案且顶层在前、无 source 不拼、链底同文不重复）。
- **已知边界**：①只接了 `HttpError` 变体——`ApiError(String)`/`TimeoutError(String)` 等由 provider 层构造的字符串错误，其底层原因在构造点就已丢失（要穿链需在各 provider 的构造点统一换用链式格式化，涉及面大留待后续）；②5 层之外的链继续丢（Pi 同款取舍——极深链通常是重复包装）。

### 9.32 实施状态：search_files 恰达上限不再误报截断（已完成，待发布）

对标 Pi #11747 同源细节（「恰达 limit 不再显示截断提示」）。`execute_grep_fallback` 的旧口径 `truncated = count >= MAX_RESULTS`（5000）在**恰好**收集满时也提示「results may be truncated」——模型读到提示会再花一轮「继续搜索」，用户以为结果不完整，实际一条不缺：

- **修法**（`sinocode-tools/src/executor/list_grep.rs:540,583,595,605`）：三处收集断点从 `>= MAX` 改 `> MAX`（多收集 1 条才能区分「恰好满」与「还有更多」）；汇总处 `truncated = len > MAX`，真超限才 `truncate(MAX)` 并提示确定性措辞「`5000+ matches (limit 5000, 已截断)`」——`+` 号与「已截断」都是定谳信息，不再有「may be」的模糊话术。
- **验证**：`sinocode-tools` 新增 2 测（恰好 5000 行命中→「5000 matches:」且无截断提示；5001 行→「5000+ matches」+「已截断」）。主路径（内置 ripgrep）无上限提示语，不受影响。
- **已知边界**：①超限时多读 1 个文件/多扫 1 行（探测成本，5000 条量级可忽略）；②`execute_grep_with_ripgrep` 主路径对 rg 输出无行数上限提示（rg 自身 `--max-count` 语义，另议）；③`execute_list_sessions` 的 limit 语义不在本批（历史列表 UI 层，无截断提示）。

### 9.33 实施状态：代码块语法高亮——TUI + REPL 共用轻量 tokenizer（已完成，待发布）

对标 Pi 语法高亮管线（`packages/coding-agent/src/utils/syntax-highlight.ts`，highlight.js 22 eager 语言 + `0f21a3319` 块级缓存）。SinoCode 此前 TUI 代码块整块单色（`chat_doc.rs` 的 `t.code` 黄）、REPL 整块压暗（`formatter.rs` 的 `\x1b[90m`）——模型输出代码的可读性是 TUI 对标批次里**最大的用户可见差距**（Pi 2026-10-24→11-04 的 34 个 TUI 提交里高亮相关占 2 个，说明这条线还在投入）：

- **不引 syntect/highlight.js**：依赖重、编译慢。新模块 `crates/sinocode-cli/src/syntax_highlight.rs`（约 900 行含测试）自写**单遍状态机 tokenizer**：一行进 → token 序列出（`Tok`：Plain/Keyword/Const/String/Comment/Number/Fn/Type/Punct），跨行状态（块注释嵌套、Python 三引号）由调用方携带。**硬约束：token 拼接与原文逐字符相等**（只切边界不改内容，`roundtrip_on_tricky_lines` 等测试钉住）。
- **语言表**：Rust/JS/TS/Python/Go/Java/C/C++/C#/JSON/TOML/YAML/Shell/SQL/HTML/CSS/Ruby 17 种 + Generic 兜底（fence 别名归一化 `lang_from_fence`：`rs`/`c++`/`py3`/`shell-session`…）。Generic 只做注释/字符串/数字/常量的保守着色，大写词不冒充类型。语义启发式：关键字表（每语言 ~40 高频词）→ 整型后缀类型（`u32`/`f64`）→ 全大写宏常量 → 大写开头 Type → 跟 `(` Fn；rust 原始串 `r#"..."#`（含嵌 `#` 层数）、生命周期 `'a` 不误判字符串、SQL 关键字大小写不敏感、HTML 标签名。
- **TUI 接线**（`tui/chat_doc.rs` `emit_code_block`）：代码块整块缓冲到围栏闭合后按语言高亮（流式半程未闭合也输出）；行前缀 `│ ` 独立 span，token 走 `Theme::code_token_style`（`tui/theme.rs` 新增 7 个语义色字段 `code_plain/keyword/string/comment/number/fn/type`，明暗两套）。
- **REPL 接线**（`formatter.rs` `paint_code`）：逐行流式高亮（`HlState` 挂在 formatter 上跨行延续），token → ANSI（keyword 品红加粗/string 绿/comment 灰/number 青/fn 蓝加粗/type 青加粗）；plain（管道）路径保持无转义干净输出。
- **验证**：`syntax_highlight::tests` 17 项（roundtrip/嵌套块注释/三引号/原始串/生命周期/SQL 大小写/HTML 标签/数字后缀）；`formatter::tests` 新增 2 项（TTY 路径有 ANSI 且与 plain 路径纯文本逐字一致、代码块内 `<!-- -->` 是字面内容）；`tui::tests` 新增 1 项（`markdown_code_block_is_syntax_highlighted`：文本与旧渲染逐字一致 + keyword/comment/number 三色断言）。`cargo test -p sinocode-cli --bins` 428 通过 / 0 失败；clippy 仅剩历史 6 条（棘轮下降）。
- **已知边界**：无增量缓存（Pi 有 RenderedBlock 块级缓存）——TUI 侧靠 ChatDocument 签名缓存兜底（内容不变不重建），流式期间每 token 重建整文档时代价 O(代码字符数)，实测代码块占比小可接受；块级 memo 留作 P4 深化项。语言集偏保守（dart/nix/groovy 等 Pi 新注册的语言未收，Generic 兜底仍着色字符串/注释）。

### 9.34 实施状态：HTML 注释隐藏——TUI + REPL（已完成，待发布）

对标 Pi `54280c4ff`（markdown 渲染隐藏 HTML 注释，inline + block）。模型输出里 `<!-- ... -->` 是给下游（或自己）的批注，此前两个前端都原样打印：

- **共享实现**（`syntax_highlight.rs` 的 `strip_html_comments_in_line`）：行内成对注释删除后相邻空白合并为单空格；未闭合的 `<!--` 截断本行并置跨行状态（REPL 逐行流式与 TUI 逐行文档构建共用同一函数与同一状态机）。
- **TUI**（`chat_doc.rs`）：只在代码块外剥离（代码块内的注释是字面内容）；整行注释（或注释后只剩空白）不渲染。
- **REPL**（`formatter.rs`）：`in_html_comment` 状态挂在 formatter 上；被吞掉的注释行不产生空行（feed 的空行逻辑不受影响）。
- **验证**：`syntax_highlight::tests::html_comment_stripping_inline_and_multiline` 7 断言（行内/跨行/行首缩进/同行开-关-再开）；`tui::tests::markdown_hides_html_comments`（跨行注释隐藏 + 代码块内保留）；`formatter::tests::html_comments_hidden_inline_and_across_lines`。
- **已知边界**：表格行内的注释不剥（表格检测在剥离之后读原始行——注释混进表格是异常输入，保持保守）。

### 9.35 实施状态：wrap 在 CJK 闭合标点后新增断点——bare URL 不再硬折（已完成，待发布）

对标 Pi `fa1685152`（bare URL tokenizer 在 CJK 标点处停）。SinoCode 的自管折行（§9.15）此前断点**只有空白**——「URL。谢谢」里的 URL+句号构成一个长词，URL 放不下时从中间硬折：

- **修法**（`tui/wrap.rs`）：`break_at` 从 `Option<usize>` 升级为 `Option<(usize, bool)>`（断点下标 + 断点字符是否吃掉）。空白断点照旧（吃掉）；新增 **CJK 全角闭合标点断点**（`。，、；：！？…—～·）】》」』〉»`）——断在标点之后，标点留行尾（行首禁则），顺带改善所有中文文本的折行位置。
- **验证**：`tui::wrap` 新增 3 测（`bare_url_breaks_after_cjk_punct_not_mid_token`：URL 本体放得下时在句号后断；`cjk_sentence_breaks_after_punct_kinsoku`：无空白中文句句号不落行首；`later_punct_opportunity_wins_over_earlier_space`：多机会取最后）；既有 12 项 wrap 测试零改动通过（空白语义不变）。
- **已知边界**：URL 本体超宽时仍硬折（与 Pi 同——tokenizer 断点只让「URL+标点」解耦，救不了单 URL 超宽）；开括号/开引号的行尾禁则不做（Pi 也未做，收益低）；ASCII 标点不设断点（否则 URL/路径会被从中间断开）。

### 9.36 实施状态：键位 SHIFT 维度 + Shift+Enter 换行 + kitty keyboard protocol（已完成，待发布）

对标 Pi `86dc686cf`（Apple Terminal/Windows 上物理 Shift 按住时 ESC+CR 重写为 Shift+Enter）与 `terminal.ts` 的 kitty 协议协商（flags 1|2|4）。SinoCode 键位表此前**无 SHIFT 维度**（`KeyBinding` 只有 ctrl/alt），Shift+Enter 物理上投进来的也被当裸 Enter → 发送——多行输入只能靠 Alt+Enter/Ctrl+J：

- **keymap**（`tui/keymap.rs`）：`KeyBinding` 新增 `shift` 字段；`parse`/`label` 接受与显示 `shift+` 前缀；`matches` 的 SHIFT 匹配语义**只对非字符键精确**——字符键的 SHIFT 是打大写的物理副产品（`N` 就是 Shift+n），精确匹配会让全部大写别名失灵，故字符键忽略 SHIFT（测试钉住：`Shift+N` 仍命中 `SearchPrev`，`Shift+Up` 不再命中普通态 `ScrollUp`）。`InsertNewline` 默认表新增 `shift+enter`。
- **终端协议**（`tui.rs` `TerminalGuard`）：`PushKeyboardEnhancementFlags(DISAMBIGUATE_ESCAPE_CODES)`——只推这一个 flag（不开 event types/release，避免事件洪水），支持的终端（Windows Terminal ≥1.22 / WezTerm / Alacritty / kitty / ghostty）从此能把 Shift+Enter 与 Enter 区分开；不支持的终端忽略该序列投递裸 Enter（→ Send），**行为不变**，故该默认绑定天然无副作用。panic hook 与 `Drop` 同步 `PopKeyboardEnhancementFlags`。
- **验证**：`tui::keymap` 新增 3 测（`shift_enter_is_newline_and_plain_enter_still_sends`、`shift_is_ignored_for_char_keys_and_exact_for_special_keys`、`shift_enter_parses_from_json_and_labels`——含 JSON 覆盖可写 `shift+enter`、组合顺序无关、`/hotkeys` 展示）。既有 10 项键位测试零改动通过（「默认零行为变化」约定对非 Shift 键成立）。
- **已知边界**：①Shift+Enter 是否生效取决于终端（不支持 kitty 协议的终端仍发送）——`/hotkeys` 如实列出 `shift+enter`，文档需注明终端要求；②Pi 的 `native-modifiers`（ESC+CR + 物理 Shift 重写）是针对 crossterm 之外自研输入栈的补救，SinoCode 走 kitty flag 直达，无需等价物；③Windows Terminal 1.22 以下/ conhost 无效果（无害）。

### 9.37 实施状态：标题栏 git 分支 + /find 命中计数（已完成，待发布）

两个小而美的状态可见性项，对齐 Pi 的信息密度口径：

- **标题栏 git 分支**（对标 Pi `footer.ts` 的 git branch 与 `7391dbb0f`「header 显示模型范围」同思路——状态信息进固定信息条）：`App.git_branch`，启动时从 `.git/HEAD` 读一次（**不派生 git 进程**），支持 worktree 的 `.git` 文件指向（相对/绝对 `gitdir:`），detached HEAD 显示短哈希，非 git 目录不显示。标题栏追加 `⎇ <分支>`（暗色，与项目名同段）。测试 `detect_git_branch_reads_head_and_worktree` 四形态。
- **/find 命中计数**（对标 Pi `alt-screen-search.ts` 的 `i/N` 指示）：`/find <词>` 入口在快捷栏闪现「找到 N 处「词」 · n/N 跳转」，`n`/`N` 跳转时刷新「第 i / N 处」——此前只有行高亮与跳转，用户不知道总共几处、循环到哪了。复用 §维护批次（2026-10-30）的 `status_flash` 瞬时反馈（任意按键清除，不进对话历史）。测试 `find_reports_match_count_in_flash`。
- **验证**：`cargo test -p sinocode-cli --bins` 428 通过 / 0 失败；clippy 新增为零。
- **已知边界**：分支只在启动时读（会话中 checkout 不刷新——TUI 内无 git 操作入口，成本/收益不匹配）；`⎇`（U+2387）在个别 CJK 歧义宽度终端可能占 2 列，标题栏为固定信息条，不影响折行。

### 9.38 实施状态：TUI 接 LLM 语义压缩——P1 引擎差距的第一块（已完成，待发布）

§11/计划文档登记的 P1「TUI 手写循环无 hooks / 无 failover / 压缩只有确定性档」经本轮三路探查**重新分诊**：

- **口径纠正**：「REPL 免费获得 hooks/router」不成立——探针核实 REPL 也**没**调 `set_router` / `set_hook_manager`（`repl/setup.rs` 只 `AgentLoop::new`），只有 GUI 接了。故 REPL 不能当薄接线模板。
- **可薄接线的只有 LLM 压缩**：`ContextManager::compact_conversation_direct(messages, provider, directives)`（`sinocode-core/src/context/mod.rs:3085`）是**无 `AgentLoop` 状态的 pub async 关联函数**，CLI `/compact` 与 GUI 已在用；`finalize_llm_compaction` 是私有方法、`step_compact` 需要完整 AgentLoop 状态，两条都是死路。
- **实施**（`tui.rs:4179-4210`）：`run_agent_loop` 新增 `llm_compaction_enabled: bool` 参数（生产路径 true，8 处 `ScriptedProvider` 测试调用点显式 false——脚本只编排主回合响应，第二次 provider 调用会吃响应）。触发点先调 `compact_conversation_direct`，`Ok(Some(_))` 视为 LLM 压缩成功；`Ok(None)`/`Err(_)` **静默回退**原确定性 `compact()`；压缩尘埃落定后再按 `before → messages` 算 `compacted_away_prefix`（尾部逐字比对口径不变）、发 `MessagesArchived` / `MessagesSynced`，最后照旧 `enforce_context_ceiling`。压缩是优化不是正确性前提——失败绝不打断回合。
- **验证**：`tui::tests::llm_compaction_flag_is_threaded_to_loop`（关闭门控时脚本响应序列不被吃掉）；8 处既有端到端测试零改动通过；`cargo test -p sinocode-cli --bins` 444 通过 / 0 失败。
- **明确不做（登记为引擎归一的一部分）**：①**Hooks**——Observer-only 半接线会误导（项目 hooks 多为 `UserPromptSubmit`/`PreToolUse`/`PrepareRequest` 的 Gate 型 deny/modify，核心 `apply_*_patch` 私有），完整接线 = 行为分叉 150+ 行；②**Failover/熔断**——单 `Arc<dyn ModelProvider>` 贯穿 `App`/`run_agent_loop`/两个 inference helper/`api_model_name`/`main.rs:746`，`route_and_chat_stream` 是不同返回形态，需重写调度层而非局部插入。正确解法是 TUI 委托 `AgentLoop`（本次范围外，单独立项）。
- **已知边界**：LLM 压缩是回合内的第二次 provider 调用（UI 只看到一次停顿）；`compact_conversation_direct` 用 builder 重建消息会丢 `tool_calls` 结构（与 CLI `/compact` 同口径，触发点在迭代顶部、上一轮工具结果已配对）。

### 9.39 实施状态：终端程序状态 OSC 9;4 / 7501（已完成，待发布）

对标 Pi `program-status-reporter.ts`（agent 事件 → OSC 7501 的 idle/working/blocked/done/error）与 `terminal.ts`（OSC 9;4 indeterminate 进度 + 1s keepalive）。SinoCode 此前只有 OSC52 剪贴板（`copy_to_clipboard`）：

- **纯映射**（`tui.rs` `osc_sequences_for`）：`AppStatus` → (状态名, OSC 9;4, OSC 7501)。Idle=9;4;0;0+state=idle；Generating/ToolCalling=9;4;3;0+state=working；AwaitingApproval=9;4;4;0+state=blocked；Error=9;4;2;0+state=error。OSC 9;4 用 BEL 终止、7501 用 ST（`ESC \`，Ghostty 规范）。
- **单点 emit**（主循环 `dirty` 分支、`terminal.draw` **之前**）：`App.last_osc_state` 按**映射名**去重（Generating↔ToolCalling 同为 working，工具密集轮次不重复写）；10 处 status 变更点一处不漏（含 ghost-panic 恢复、审批决策、挂起恢复），零 `AppEvent` 改动。
- **清理**：`TerminalGuard::Drop`、panic hook、`suspend_terminal` 均在 `LeaveAlternateScreen` **之前**清 9;4/7501（崩溃不留卡住的进度环）；外部编辑器 `resume_terminal` 后置 `last_osc_state = None` 强制重发。
- **安全**：与 OSC52 同款——零宽终端消费序列，只在 draw 闭包**之外**写（raw stdout 写进 draw 会 desync ratatui 差分缓冲）；不支持的终端忽略未知 OSC，无能力探测成本；headless/rpc 路径不构造 `TerminalGuard`，零序列泄漏。
- **验证**：`osc_sequences_map_and_dedupe`（字节串精确 + working 去重语义）；`cargo test -p sinocode-cli --bins` 444 通过。

### 9.40 实施状态：/find 交互式搜索 overlay（已完成，待发布）

§9.37 的计数是 `status_flash` 闪现（任意按键清除）。对标 Pi `alt-screen-search.ts`（常驻 i/N + 自带查询输入）升级为真正的 overlay：

- **状态**（`tui.rs` `SearchOverlay { query, cursor }` + `App.search_overlay`）：`/find` **无参**打开（有参保留 `run_search` 即时搜索兼容）；复用 `search_query/search_matches/search_current` 作结果态，故 `render.rs:372-386` 的整行高亮与 Normal 态 n/N 导航零改动。
- **交互**：逐字 `recompute_search_overlay()`（`chat_doc.search_rows` 线性扫缓存物理行）实时重算 + 跳首处；查询词可含字母 n/N（**跳转改用 ↑↓ / Ctrl+n/N**，避开语义冲突——这是与 Pi 按钮式交互的等价取舍）；Backspace/←→ 按字节边界移动；Enter 关闭保留高亮、Esc/Ctrl+C 全清；其余按键吞掉。
- **护栏**：`handle_paste` 灌进查询缓冲、`handle_mouse_event` 直接 return（滚轮/拖拽不抢背景定位）——既有 picker 只拦键盘，这是文本输入模态必须补的洞。
- **渲染**（`render.rs` `render_search_overlay`）：对话区底部居中的 3 行浮动框（`Clear` + `Block`），`/ {query}▌  i/N  · ↑↓ · Ctrl+n/N · Enter · Esc`；0 命中时计数标红。
- **验证**：`find_overlay_live_recompute_and_keys`（逐字重算/字母 n 可输入/↑↓ 循环/Enter 保留/Esc 清除）、`find_overlay_captures_paste_and_blocks_mouse`、`render_tests::search_overlay_renders_counter_and_query`。

### 9.41 实施状态：全屏会话树浏览器（P2 第一刀，已完成，待发布）

对标 Pi `tree-selector.ts`（全屏树 + type-to-search + 光标保持）。此前 `/tree` 往对话里塞大段文本树、`/sessions` 无搜索：

- **新模块** `tui/session_tree.rs`（纯逻辑，约 380 行含测试）：`flatten_tree` 按 `parent_session_id` 构树（悬空父节点升级为根、`visited` 防环、根/子均按 `updated_at` 降序、连接符 `├─`/`└─`）；`SessionTreeBrowser` 提供 type-to-search（title/id/model，大小写不敏感）、**过滤后按选中 id 恢复光标**（Pi 同款 UX）、折叠/展开、上下移动。
- **接线**：`/tree` 无参 → `tokio::spawn` 读 `SessionStore::list()` → `AppEvent::SessionTreeReady` → 全屏浏览器（当前会话画 ● 且初始光标落其上）；`/tree --text` 保留旧文本树。`handle_session_tree_key` 在 picker 之前拦截；Enter 复用 `spawn_load_session_into`（与 `/resume` 同路径）；paste 进搜索串、鼠标被吞。
- **渲染**（`render.rs` `render_session_tree`）：整屏 `Clear` + `Block`，顶部搜索行（查询词 + N 个会话）、中部树形行（缩进 + 展开箭头 + 短 ID + 消息数 + 标题，当前会话反色/绿标）、底部键位提示；视口按 cursor 现算（渲染层只读）。
- **刻意不做**（登记后置）：消息正文搜索（`SessionMetadata` 无正文，需 N 次 `store.load` 建索引）、fork-at-message、分支 rename/delete、预览面板——Pi 的 `tree-selector.ts` 1,439 行，本批只取「浏览 + 搜索 + 树形」基本盘。
- **验证**：`session_tree::tests` 8 项（排序/缩进、悬空父、防环、折叠、type-to-search 光标保持、元数据匹配、move_cursor 夹取、当前会话初始光标）；`tui::tests` 2 项（事件打开→过滤→选中→Esc、paste/鼠标护栏）；`render_tests::session_tree_renders_fullscreen_with_search_line`。`cargo test -p sinocode-cli --bins` 444 通过 / 0 失败。

### 9.42 实施状态：引擎归一 B0–B3（GUI / REPL / Server 收编，已完成，待发布）

§9.38 与「第三批复查结论」把 P1 登记为「TUI 委托 `AgentLoop` 的架构级改造、单独立项」。本批按用户决策**先做 B0–B3**（GUI/REPL/Server 归一），**B4/B5（TUI + headless 手写循环收口）明确后置**。目标态：hooks（Gate deny/modify）与 ModelRouter failover 不再分前端生效。

- **B0 · core 唯一装配口**（`sinocode-core/src/agent/builder.rs`）：新增 `EngineSpec`（`builder.rs:46`，`config`/`provider`/`executor`/`router`/`hook_manager` 必填，其余 20+ setter 收敛为可选字段），`build_engine()`（`builder.rs:208`）在 `AgentLoop::new` 之后**无条件第一步**注入 router + hook_manager——把「漏接 setter 就静默零 hooks」变成构造不变量。`fork_router()`（`builder.rs:279`）收编 GUI 原手抄的 ~40 行路由复制（`ModelRouter::clone` 已廉价共享 provider Arc / 目录缓存）。`apply_prepare_request_gate()`（`builder.rs:291`）抽出 Gate deny/modify 判定供三个直连入口共用，不抄第二份。新增 `gated_lightweight_chat` / `gated_lightweight_chat_stream` / `gated_direct_chat`（`builder.rs:336/355/379`）分别给「一次性文本/流式/绑定 provider 探针」补 Gate + failover。
- **B0 · 事件与审批扩展**（`agent/mod.rs`）：新增 `AgentStreamEvent::ToolCallDelta`（`:992`，流式工具参数增量，保留 TUI 预览能力——用户决策 3 选「后者」）、`MessagesSynced`（`:1096`，权威历史回灌），均带 `#[serde(default)]` 且 `should_persist()` 剔除（`:1327-1328`，不撑大会话 JSON）；`AgentLoopConfig.emit_tool_call_delta` / `emit_messages_synced`（`:1881/1888`）默认 false，不给既有 GUI/REPL/evals 消费者造成高频噪声。`ApprovalDecision` 增 `ApprovedCommand` / `ApprovedSession`（`:1533/1539`，对标 TUI 6 路审批的 `[c]`/`[a]`），`run_loop.rs:2144/2164` 补齐落盘/会话级放行语义。
- **B0 · `run_turn(&mut self)`**（`agent/run_loop.rs:313`）：把 `run_inner` 从消费 `self` 改为 `&mut self`、9 处 `mem::take(messages)` 改成 `clone()`，于是长生命周期宿主（REPL）可跑**完整 FSM**（全 hooks + router + 审批 + 压缩）而不必每轮重建引擎；`run()` 保留消费式签名给 GUI/evals，二者共用同一任务图/事件收口。这是避免「每轮重建 30 个 setter」的关键取舍。
- **B1 · GUI**（`gui/src-tauri/src/commands/chat.rs`）：`send_message` 的路由块收编为 `fork_router`（`:490`），hook manager 注入（`:599`）后加 `debug_assert!(has_hook_manager())` 自检。`gated_gui_chat`（`:1911`）把 `optimize_prompt` / legacy `chat` / `inline_completion` / `inline_edit` / `/recap` 一次性推理**全部纳入 Gate 管控**（用户决策 2「纳入」）；`health_check` 走 `gated_direct_chat`（`:2033`，保持「只探测这个 provider」、不做 failover 的运维探针语义）；配置页连通性探测与空闲态 `/compact` 登记为显式边界（前者是未保存的临时 provider 流式首块探测，后者属压缩引擎、需给 `ContextManager` 注入 HookManager，留 B4/B5）。`e2e_test.rs` 补 `set_hook_manager`。
- **B2 · REPL**：`repl/setup.rs:267` / `controls.rs`（重建）/ `status.rs:516`（batch）/ `main.rs`（--resume 重建）四处 `AgentLoop::new` 全改 `build_engine`；`process_user_message_inner` 从 `run_single` 切到 `run_turn`（`repl/run.rs:369`），**删除手写降级循环 `process_via_simple_loop`**（~198 行）与「失败降级到无 hooks 循环」的路径——失败时明确报错并放回同一引擎，杜绝 Gate 静默旁路。`/review` `/simplify` `/recap` 一次性推理改走 `gated_lightweight_chat_stream` / `gated_lightweight_chat`（`run.rs:1070/1110`、`status.rs:118`）。
- **B3 · Server**（`sinocode-server/src/handlers/chat.rs`）：删除手写「非流式 `provider.chat` + 工具执行」循环（约 300 行）及其 3 个专用 helper（压缩/工具清单/孤立 tool_call 修补）与对应测试，改委托 `build_engine` + `run_turn`（`:164/:240`），新增有状态 `SseAdapter`（`:423`）把 `AgentStreamEvent` 翻译成既有 SSE 协议——记 `ToolCallStarted` 的 call_id、把成对的 `ToolCallFinished`/`ToolExecuted` 去重成一条 `ToolResult`（前端契约不变）；审批事件一律回 `Rejected`（Server 无交互 UI），断连由 `CancellationToken` 统一取消，错误路径补一条空 `Done` 保持「每轮恰好一条 Done」。Server 因此白拿 token 级流式、全套 hooks、failover 与 core 压缩管线。
- **验证**：`cargo fmt --all --check` 干净；`cargo clippy --workspace --all-targets` 零 error、本批新增文件零告警（仅历史告警）；`cargo test --workspace --lib --bins` 全绿（CLI 444 / core 2379 / GUI 69 / tools 381 / models 256 / plugins 92 / server 39 含 7 项 adapter 新测 / sandbox 664 / evals 3 / watchdog 3，0 失败；core builder 25 项含 `run_turn` 可复用与 Gate deny 回归）；体积棘轮 650 文件 / 0 超限（`agent/mod.rs` 3,211→3,281，`tui.rs` 未动）。
- **已知边界 / 刻意后置**：①**B4 TUI 归一**——`tui.rs:4072` 的 669 行手写循环仍在，需 `tui/engine_adapter.rs` 做 `AgentStreamEvent → AppEvent` 映射、`install_messages_mirror` 权威历史回灌、6 路审批桥接、`queue_soft_interrupt` 替代 follow_ups、`CancellationToken` 替代 `JoinHandle::abort()`；`tui/tests.rs` 9 处 `run_agent_loop` 调用点与审批/沙箱门测试族需重写。②**B5 headless** ——`headless.rs:186` 第三套手写循环 + GUI 空闲态 `/compact` 的压缩引擎 hook 注入。③`ToolCallDelta` / `MessagesSynced` 目前仅 B0 定义 + GUI/REPL/Server 穷尽匹配兼容，尚无生产消费者（等 B4 的 TUI adapter 开启两个 config 开关）。④TUI 工具表仍用 `registry().all()`（暴露 hidden 工具）等既有差异随 B4 一并收口。**→ 以上 ①③④ 已由 §9.43 收口，仅 ②（B5）仍后置。**

### 9.43 实施状态：引擎归一 B4——TUI 委托 AgentLoop（已完成，待发布）

§9.42 登记的 P1 最后一套手写循环（`tui.rs` 的 `run_agent_loop`）本批收口。用户决策「先做 B0–B3，B4 后续再做」中的 B4 落地，B5（headless）仍后置。

- **core 增量事件** `AgentStreamEvent::ToolCallResult`（`agent/mod.rs:1042`）：补「call_id + 结果正文」这一对——`ToolCallFinished` 只有成功/失败/耗时，`ToolExecuted` 无 call_id 且只在异步路径发，TUI 结果卡片（按 id 匹配 + diff 解析）两者都不能用。在 `impl_finalize.rs:103/198`（正常成功/失败）、`impl_step.rs` 的 `pending_rejected_ids` 拒绝反馈与沙箱 Hard 硬拒三条路径发出，`should_persist()` 剔除（`mod.rs:1349`），GUI `events.rs:161` 补穷尽匹配 arm。
- **唯一适配层** `tui/engine_adapter.rs`（约 970 行，含 8 项单测）：`EngineTurnConfig`（`:45`）→ `build_engine`（强制 router+hook_manager，`emit_tool_call_delta`/`emit_messages_synced`/`with_messages_mirror` 全开）→ `run_turn`（`:382`）+ 事件泵。`handle_event`（`:200`）把 30 种 core 事件翻译成既有 `AppEvent`；**App / AppEvent / `handle_app_event` / 全部 render 层零改动**——这是把风险压在一个翻译层而非全 TUI 重写的关键。
- **审批桥接**（`:83` `map_approval`）：core `ApprovalRequired`/`PermissionRequired` → TUI 6 路审批条 → `ApprovalDecision`（含 B0 的 `ApprovedCommand`/`ApprovedSession`）；`tokio::select!` 并发等用户作答，避免 `WaitingApproval` 永久阻塞；泵退出时未答审批按拒绝收口。`permission_rules.ask` 由 `executor.check_permission` 生效（core 单一判定，不再有 TUI 自己那份 `gate_auto_bypass`）。
- **终止/取消**：core 的 `Done` 之后外层 `run_turn` 才发 `MessagesSynced`，故泵改用主任务 oneshot + 200ms 排空超时界定终点（见 `Done` 仍 `return false`）；`JoinHandle::abort()`（`tui.rs:1324`）换成 `CancellationToken.cancel()`，core 在推理/工具/审批等待点优雅退出并发 `TaskOutcome::aborted`；排队插话由 `follow_ups` drain 改走 `queue_soft_interrupt`（`session_id` 必填）。
- **压缩归档**（`:146` `archived_prefix`）：core 只给 `CompactionPerformed.source` 截断快照，适配层用 `MessagesSynced` 的 last_history 与新历史尾部逐字比对算被裁前缀，发 `MessagesArchived` 供上滚展示（旧 `compacted_away_prefix` 同口径，纯函数保留给回归用例）。
- **装配**：`main.rs:756/771` 不再把 router 折成单 provider，完整 `router.clone()` + `plugin_runtime.hook_manager().clone()` 传入 `run_tui`；删 `build_tui_system_prompt`（core `set_project_root` + PromptBuilder 同源）、删 TUI 自己的 `output_callback`（core `build_engine` 统一装，发 `CommandOutput`）、删 `cache_key` 字段。`App::new` 建最小 router 供单测；模型名仍由 `api_model_name` 剥限定前缀后交给 router（`tui.rs` 现 4,800 行，5,529→4,800 净 -729）。
- **删除**：`run_agent_loop`（669 行）+ `try_non_stream_inference` + `session_command`、`tui/subagent.rs`（改由 `SubagentManager::with_router` 让 core 派发）。`tui/tests.rs` 9 处循环测试经 `engine_adapter::run_agent_loop`（`:600`，同 16 参签名的 cfg(test) 兼容层）驱动**真实 core 引擎**，断言随 core 语义更新（审批先于 ToolCallStart、拒绝反馈统一文案、沙箱 Ask 的 can_grant 由 `PermissionGrant` 判定等）；新增 7 项适配层单测（6 路审批映射、归档前缀、`ToolCallResult`/审批事件映射）。纯函数 `gate_auto_bypass`/`api_model_name`/`try_stream_inference`/`compacted_away_prefix` 保留给回归用例并标 `allow(dead_code)`。
- **验证**：`cargo fmt --all --check` 干净；`cargo clippy --workspace --all-targets` 零 error、本批新增文件零告警；`cargo test --workspace --lib --bins` 全绿（CLI 448 含 8 项 adapter 新测 / core 2379 / GUI 69 / server 39 / tools 381 / models 256 / plugins 92 / sandbox 664 / evals 3 / watchdog 3，0 失败）；体积棘轮 650 文件 / 0 超限（`tui.rs` 4,800 行）。
- **仅剩边界（B5）**：`headless.rs:186` 第三套手写循环；GUI 空闲态 `/compact` 的压缩引擎 hook 注入（需给 `ContextManager` 传 HookManager）。四前端（GUI/REPL/Server/TUI）至此共用同一条 `run_turn` FSM，`performance-analysis.md` §10 的「四前端不共用同一条循环」对这四端全部失效。**→ 已由 §9.44 全部收口。**

### 9.44 实施状态：引擎归一 B5 + B0–B5 全量回头复查（已完成，待发布）

用户「开始 B5，完成后把 B0–B5 全部回头检查一遍」后，本批先收口最后两处缺口，再对三次提交（`e28e8ab8`/`cd7492a5` + B5 工作树）做逐 hunk 评审 + 三路并行缺陷审计，修复 15 处缺陷。完整清单见 `CHANGELOG.md` [1.0.566]。

- **B5a · GUI 空闲态 /compact hooks**：`context.rs` 抽 `fire_compact_hook`（`:174`），空闲分支在 `compact_conversation_direct` 前发 `PreCompact`（Gate，`deny` 干净终止）、成功压缩后发 `PostCompact`（Observer）；`HookContext` 带 `session_id`。core `step_compact_with` 同步补 Gate 判定（此前只 `execute_hooks` 丢弃结果）、deny 时跳过压缩并推进 `CompactionComplete` 状态迁移（否则卡死 Compacting）、`PostCompact` 上下文补 `session_id`。新增 3 项 GUI 单测 + 1 项 core 单测。
- **B5b · headless / rpc 归一**：`headless.rs` 删手写循环（984→733 行），改 `build_engine` + `run_turn`；新增 `headless_adapter.rs`（事件泵 + `AgentStreamEvent → HeadlessEvent` 翻译）。**保持** `run_turn` 6 参签名、`HeadlessEvent` 5 变体 wire 契约、`TurnState` 跨轮语义不变——`main.rs` 的 `-p` 与 `rpc_mode.rs` 持久会话零改动。`AgentCore` 补 `provider`/`hook_manager`/`plugin_runtime`/`session_id` 四个构造不变量，删 effort 派生死字段；rpc 测试改用 `wait_turn`（等响应而非固定 sleep）并放宽为语义断言。新增 4 项 adapter 单测。
- **全量复查 P0（每轮都错）**：① TUI `submit_message` / Server `chat.rs` 重复 user 消息（core `run_turn` 自推一次，宿主又塞一次）→ 只传已存历史 + 落盘前 `clean_conversation_history`；② `run_turn` 复用实例 `state.iteration` 等 FSM 护栏跨轮泄漏（累计到 max_iterations 后新回合首轮即报废）→ core `run_inner` 加每轮定向重置；③ core 注入的 system/`fewshot` 层污染 `App.messages`/落盘/跨轮历史 → 四处统一过滤，首轮伪归档改为仅 `CompactionPerformed` 后归档。
- **全量复查 P1**：④ rpc/headless 共享取消令牌被 abort 永久毒化 → 每轮 `clone_shared_with_fresh_token()`；⑤ 事件泵把 `Error`/`Done` 当终止（core 可恢复）→ 只认 `done_rx`；⑥ 审批条死键（`ApprovalRequired` 无 grants 全禁批准键）+ 二次审批覆盖 oneshot → 默认值 + 覆盖前按拒绝收口；⑦ Server 并发批次 `call_id` 错配、TUI 异步工具卡片转圈 → `ToolCallResult` 精确配对 + FIFO 兜底；⑧ 取消后 `JoinHandle::abort()` 硬杀 → detach 让 core 优雅收尾。
- **全量复查 P2**：⑨ Gate deny 谓词改 `!results_should_proceed()`；⑩ `override_model` 联动 `router.user_override`；⑪ `health_check` 回退为不过 Gate 的运维探针；⑫ REPL 错误路径同步引擎历史；⑬ REPL `/agent` 按标记而非位置删注入 system；⑭ PreCompact Gate 语义 + `session_id`；⑮ 死赋值/语义变化登记（Suggest→plan_mode 仍执行只读工具、`gated_lightweight_chat_stream` 的 hook model 覆盖低危边界）。
- **验证**：`cargo fmt --all --check` 干净；`cargo clippy --workspace --all-targets` 零 error、新增文件零告警；`cargo test --workspace --lib --bins` **连续两次全绿**（CLI 453 / core 2380 / GUI 72 / server 41 / tools 381 / models 256 / plugins 92 / sandbox 664 / evals 3 / watchdog 3，0 失败；`tools::tool_result_store::test_complete_batch_caps_result` 首轮为既有共享全局态 flaky，单独重跑与次轮全量均通过）；体积棘轮 650 文件 / 0 超限。
- **结论**：五条执行路径（GUI/REPL/TUI/Server/headless）+ rpc 至此**全部**共用 `build_engine` + `run_turn`；`performance-analysis.md` §10 的「四前端不共用同一条循环」彻底失效，生效矩阵不再需要逐前端核查。Observer-only 半接线全程未做（都走完整 FSM）。

### 9.45 实施状态：TUI 旧版 Windows 控制台启动崩溃修复（已完成，待发布）

v1.0.566 发布后用户报告：TUI 启动、按可信沙箱提示输入 `Y` 后程序异常退出，报
`Keyboard progressive enhancement not implemented for the legacy Windows API.`

- **根因（本机最小复现）**：`cd680dee`（v1.0.565 Pi 第二/三批「Shift+Enter + kitty
  `DISAMBIGUATE_ESCAPE_CODES`」）把 `PushKeyboardEnhancementFlags` /
  `PopKeyboardEnhancementFlags` 放进 `TerminalGuard::init()` 的 `execute!(...)?`。
  crossterm 0.28 在 Windows 上对这两个命令把 `is_ansi_code_supported()` 硬编码为
  `false`、`execute_winapi()` 无条件返回 `ErrorKind::Unsupported`。旧版 conhost /
  未启用 VT 且 `TERM` 缺失的 GitBash 下，这条**可选增强**让 `init()` 返回 `Err` →
  `run_tui` 退出。缺陷与引擎归一无关，是跨版本遗留。
- **修复**：`tui.rs` 抽 `KBD_PUSH_ANSI`(`\x1b[>1u`) / `KBD_POP_ANSI`(`\x1b[<1u`)
  （与 crossterm `write_ansi` 字节一致）+ `write_keyboard_ansi` best-effort 内核；
  `init` / `resume_terminal` / `suspend_terminal` / `Drop` / panic hook **五处**把
  keyboard flag 从 `execute!?` 拆出单独写，失败只记 debug 不抛错；备屏/粘贴/鼠标/
  raw 模式等必需命令仍走 `execute!?`、顺序不变。现代终端照常区分 Shift+Enter，
  老终端忽略未知序列。
- **复现证据**：临时 `cargo run --example terminal_probe`——修复前
  `init() full execute! => Err("...legacy Windows API.")`；修复后必需命令序列
  `Ok`、两个 flag 命令 `[FAIL] Unsupported`（证明必须绕开），probe 已删除不入库。
- **回归测试**：`tui/tests.rs` 3 项（`FailingWriter` 钉住 `Unsupported` 被吞、
  ANSI 字节对齐、成功写入序列）。`cargo test -p sinocode-cli --bin sinocode`
  456 通过（+3），全 workspace 全绿；fmt 干净、clippy 零 error、棘轮 652 文件 0 超限。
- **已知边界**：`EnableBracketedPaste` 在更老的 Windows（无 VT 支持）同样会返回
  `Unsupported`，但本机 `TERM` 已设、ANSI 可用，本次未复现；若将来遇到，按同一
  best-effort 模式把该命令也拆出即可（不影响本次修复的正确性）。

---

## 10. 工程化：CI、评测、发布与供应链

### 10.1 CI 门禁形同虚设（P0）

`.github/workflows/ci.yml`：

```yaml
on:
  push:
    branches: [main, develop]
    tags: ["v*"]
  pull_request:
    branches: [main]
```

- 仓库日常分支是 `master`，推送**不触发**；
- PR 只监听 `main`，而本仓库没有 `main`；
- 只有打 `v*` tag 才跑完整 CI。

**结论**：CI 实际是「发布时检查一次」，日常提交与合并没有任何自动质量门。**修法**：把 `master` 加入 push/PR 触发器（或把主分支改名为 `main`），并把 fmt/clippy/test 设为必需检查。

**实施状态（已完成，待 v1.0.505 发布）**：`ci.yml` 的 push 分支加入 `master`、PR 分支加入 `master`（保留 `develop`），并补 `workflow_dispatch` 供手动跑 `evals-live`。开启 fmt 门禁后发现仓库有 9 个文件不符合 rustfmt，已执行 `cargo fmt --all`（纯空白/导入顺序变更）使 `cargo fmt --all -- --check` 全绿。注意：分支保护里的「必需检查」仍需在 GitHub 仓库设置中勾选，脚本层面无法代劳。

### 10.2 评测系统仍处于原型阶段（P1）

- 只有 2 个离线用例：`fs-create-then-read` 与 `fs-tool-failure-recovery`（`crates/sinocode-evals/src/tasks.rs:11-15`）。
- 跑批在第一个用例失败时整体中止：`outcomes.push(run_case(case).await?);`（`runner.rs:133-136`）。
- 0 个单元测试（`grep #[test] crates/sinocode-evals/src` 零命中）。
- 已有 `ScriptedProvider`，基础设施不差，缺的是用例覆盖与失败隔离。

**修法（2–3 天）**：先扩到 10–20 个确定性用例，覆盖压缩、截断、编辑失败恢复、审批拒绝、子代理汇总；把 `?` 改成记录失败并继续；输出 JSON 报告供 CI 比对。

**实施状态（已完成，待 v1.0.505 发布）**：

- 离线用例从 2 个扩到 12 个（`crates/sinocode-evals/src/tasks.rs`）：创建后读取、工具失败后恢复、`edit_file` 单编辑、`edit_file` 批量 `edits[]`（一次调用两处替换）、搜索后编辑、递归列目录、嵌套创建、编辑不存在文件后转 `write_file`、未知工具被拒绝、纯问答（0 工具调用）、2500 行大文件分页读取、覆盖已有文件。全部走真实 `AgentLoop` + 真实文件工具 + 临时目录，不依赖网络。
- 失败隔离：`run_suite` 改为逐例 `run_case_isolated`——单例返回 `Err` 或 panic 都转成该例的 `harness_error` 结果（带 `error` 与失败 check），其余用例继续跑；`run_offline` 跑完整套后以退出码 1 表示有失败。
- `sinocode-evals` 新增 5 个 harness 测试：12 例全绿且指标核对、transcript 重放指标一致、失败用例被报告而非 panic、scripted 轮次耗尽报错清晰、坏用例（路径含 NUL）被隔离且其余 2 例通过。
- 顺带修掉一个真实产品缺陷：Goal Gate 的 `find_original_user_request` 原先扫描消息历史首条 user 消息，会把注入的 few-shot 示例当成用户请求，导致纯问答任务被规则 7 判为「需要工具」而反复续写；现改为取权威 `task_goal`，并补回归测试 `test_find_original_user_request_ignores_injected_fewshot`。
- 未做：压缩 / 截断 / 审批拒绝 / 子代理汇总类用例（需要更复杂的脚本化 provider 事件），JSON 报告的 CI 基线比对也还未接入。

### 10.3 发布脚本（P0/P1）

`scripts/publish.ps1` 的事实：

- `Inv-Git add -A`（`:278`），可能把未预期的文件带进发布提交；
- 不跑 `cargo test` / `clippy` / `fmt`（全脚本无这些命令）；
- 默认删除历史上所有 release，只保留当前（`:527-562`），除非 `-NoPrune`；
- 版本同步与 Gitee 上传有重试，这部分是可靠的。

**修法**：发布前强制执行 `cargo test --workspace`、`cargo clippy --workspace -- -D warnings`、`cargo fmt --check`、前端 `vitest` 与 `tsc`；用精确路径 add（或要求干净工作树）；默认保留历史 release，删除需显式 `-Prune`；产物加 checksum。

**实施状态（已完成，待 v1.0.505 发布）**：发布前执行 `cargo clippy --workspace --all-targets`（出现 error 即中止）与 `cargo test --workspace --lib --bins`；暂存改为精确路径（`Inv-Git add -- @stagePaths`，疑似密钥文件直接中止），不再 `git add -A`；历史 release 默认全部保留，删除需显式 `-PruneHistory`（`-NoPrune` 成为兼容别名）。前端 `vitest`/`tsc` 与产物 checksum 尚未并入预检。

### 10.4 前端门禁

`gui/package.json` 有 `dev/build/test/test:e2e`，但无独立 `lint`；`build` 内含 `tsc`，因此类型检查只在构建时发生。**建议**：加 `lint` 与 `typecheck` 脚本，并在 CI 中运行。

### 10.5 供应链

Pi 有 `check-*` 脚本（钉住依赖、运行时依赖、TS import、入口图、浏览器 smoke、install-lock）。SinoCode 的 CI 有 `cargo audit`，但 CI 不在 `master` 跑；依赖版本策略与锁文件校验没有专门脚本。**建议**：把 `cargo audit`、`cargo deny`（或等价）加入日常门禁；前端加 `npm audit`/锁文件校验。

### 10.6 已有的优势

- 6,000 行文件体积棘轮：`scripts/check-file-sizes.ps1:36`、`scripts/file-size-baseline.json`。
- 原子写与 `.bak` 恢复、会话索引、SSE 断点续传，这些工程质量高于 Pi。
- 不要把「Pi 有的脚本」当成清单照抄；先补 SinoCode 真正缺的门禁。

### 10.7 实施状态：进程全局性能档位导致的测试 flaky（已完成，待 v1.0.505 发布）

**尾注收口（v1.0.505 第二批，已完成）**：本节顺带发现的「自动降档不可达」已按建议口径处理——**删除采样链而不是接定时器**。`perf.rs` 从 671 行收敛到 140 行：`update_profile`/`sample_system`/`PerfPolicy`（含 `recommend_tier`/防抖动）/`SystemProfile`/负载与内存采样（含 Windows FFI `GlobalMemoryStatusEx`）全部移除——它们在真实进程里零调用点，没有任何入口驱动；`set_tier`/`current_tier`/`PerformanceTier`（消费方：GUI 刷新率、子代理并发、日志量）原样保留，全局档位简化为 `OnceLock<Mutex<PerformanceTier>>`。`impl_execute.rs`「档位由定时器（perf::update_profile）驱动变化」的误导注释改为如实描述（档位是显式设置的进程全局；每批重算保留是因为成本极低且免缓存失效问题）。理由（写在 `perf.rs` 文件头）：SinoCode 的并发瓶颈场景已有显式档位入口，自动降档会引入「用户/测试设置的档位被进程悄悄改掉」的不可预期性；将来若需要，档位机制仍在，接一个采样定时器即可。perf 模块测试同步收敛（tier 四方法 + 全局往返），删掉采样/策略的 9 个测试。第二次 flaky（v1.0.505 发布预检）也一并收口：`test_perf_tier_shrinks_concurrency_at_batch_start` 原本用**裸** `set_tier`，并行测试进程里兄弟测试在它的断言窗口内把档位恢复成 Full，Critical 断言随机失败——`TierGuard` 现在持一把进程级互斥（`subagent/tests/part2.rs:512` 的 `PERF_TIER_TEST_LOCK`），碰档位、做分档断言的用例一律经它排队进入（:536、:782、:1082），`set_tier` 不再有裸调用。

拆完 TUI 渲染层后跑全量门禁，`crates/sinocode-core/src/subagent/tests/part2.rs` 的 `test_parallel_batch_does_not_double_report_progress` 偶发失败：断言收到 `total == 1`（期望 2）。**单跑 3 次全过**，`subagent::` 组 10 次压测复现 1 次——典型的状态串味，不是竞态。

- **根因**：性能档位是进程全局的——`perf::GLOBAL_POLICY`（删除前的 `crates/sinocode-core/src/perf.rs:208`，`OnceLock<Mutex<PerfPolicy>>`；本节尾注记录的收口已把它简化成 `GLOBAL_TIER`（现 `perf.rs:71`）），`current_tier()`（旧 :215）与 `set_tier()`（旧 :235）读写的是同一份。`cargo test` 默认多线程共享同一测试进程，而兄弟测试 `test_perf_tier_shrinks_concurrency_at_batch_start`（`subagent/tests/part2.rs:532`）会把档位依次设成 Reduced、**Critical**，只在函数**末尾**恢复 Full。只要它在恢复前返回 `Err`/panic（或断言中途失败），Critical 就留给同进程的其他测试。此时 `refresh_concurrency_from_perf_tier()`（`subagent/impl_core.rs:206`，**每批开头都读**，见 `impl_execute.rs:326`）把并发压到 1，`execute_parallel_inner` 于是走 v1.0.434 的自动分批，把这个 2 任务批次合法地拆成 1+1 两批——进度事件的 `total` 变成**批内口径 1**。产品行为是对的，错的是断言把「一个批次」当成了不变量。
- **判定归属**：这是测试互相踩全局状态，不是产品 bug。所以既没改产品代码，也没用重试/`sleep`/`--test-threads=1` 掩盖——后者只会把下一次同类串味藏得更深。
- **修法一：RAII 独占全局状态**（`subagent/tests/part2.rs:507-523`）。测试内加 `TierGuard`，`Drop` 时恢复 Full，panic 路径同样恢复；用到档位的用例一律经守卫排队（:536、:782、:1082）。同类的全局状态以后应当照这个模子加守卫，而不是在测试末尾手写恢复。
- **修法二：把断言改成不依赖分批的不变量**（:1102-1139）。本轮这条测试真正要防的是「同一个子代理报两次进度」（worker 内部 `execute` 会发 1/1，worker 再带回调就重复计数），所以钉的是：**事件恰好 2 条**、**每个子代理名字下恰好 1 条完成事件**、**`completed` 落在 `1..=total` 内且各条 `total` 自洽**；只有当所有事件的 `total` 都等于 2（即没被拆开）时，才进一步校验 `completed` 恰为 1 和 2 各一次。**为什么不是直接删掉 `total == 2`**：那等于把「双报」这个回归信号也删了；改成按子代理计数后，信号强度不变，但对合法分批免疫。
- **顺带挖出一个真缺口（登记为 §11 P2 候选，本轮未改）**：`perf::update_profile()`（删除前的 `perf.rs:229`）与 `perf::sample_system()`（旧 :243）**全仓库零生产调用点**（两者连同 `PerfPolicy` 已按本节尾注删除），`set_tier()` 也只有测试在调（`PerfPolicy::default()` 的档位是 `Full`，:130-139）。也就是说 `impl_execute.rs:322` 注释里写的「性能档位由定时器（`perf::update_profile`）驱动变化」并不存在——**按本机负载自动降档这条链路是休眠的**，`refresh_concurrency_from_perf_tier()` 在生产里实际只有推理超时熔断那一半（v1.0.434）会生效。要么把采样定时器接上（watchdog 或子代理批次入口），要么删掉这段注释和这条不可达分支；两者都涉及功能取舍，单独确认后再动。

**验证**：`subagent::` 组 10 次压测 0 失败；`cargo test -p sinocode-core --lib` 连续 3 次全量 0 失败（2,168 通过）；全量门 `cargo test --workspace --lib --bins` **3,562 通过 / 0 失败**；`cargo clippy --workspace --all-targets` **零告警**。测试总数不变——本轮只让既有断言稳定，没有新增覆盖面。

**已知边界**：只排查了 `perf` 这一处全局（`set_tier` 的调用点全在测试里，已核实）。同进程共享的可变状态还有别的（例如各 `OnceLock`/`lazy_static` 配置缓存），**未逐一排查**；若后续再出现「单跑过、全量挂」，先按这条路径查：找出测试里写了哪个进程全局、有没有守卫、断言是否把全局态当不变量。

---

## 11. 优先级路线图

### P0：1–3 天，先止血

| 项 | 改动点 | 验收 |
|---|---|---|
| 接通信任门禁（**已完成，待 v1.0.505 发布**） | `PluginRuntime::new/reload`、配置加载、MCP 加载 | 未信任工作区只加载全局资源；项目 hooks/扩展不执行 |
| 改默认信任策略（**已完成，待 v1.0.505 发布**） | `workspace_trust.rs:83-105` | git 仓库不再自动信任；首次打开为 `Unconfirmed` |
| 配置深合并 + 来源标注（**已完成，待 v1.0.505 发布**） | `config.rs:664` | 项目配置不能静默覆盖 `base_url/default_provider`；`/config` 显示来源 |
| CI 触发器修正（**已完成，待 v1.0.505 发布**） | `.github/workflows/ci.yml:10-15` | `master` push/PR 跑 fmt/clippy/test |
| 发布预检（**已完成，待 v1.0.505 发布**） | `scripts/publish.ps1` | 无测试通过不得发布；不再默认删历史 release |

### P1：1–3 周，修地基

| 项 | 改动点 | 预估 |
|---|---|---|
| 会话 v2 阶段 A（JSONL 镜像，**已完成，待 v1.0.505 发布**） | `session_store` | 1–2 周 |
| 统一 CLI/GUI 工具后处理（**已完成，待 v1.0.505 发布**） | `run_single.rs` / `tool_execution.rs` | 3–5 天 |
| 压缩条目化 + 保留 tool 配对（**已完成，待 v1.0.505 发布**） | `context/mod.rs`、会话条目 | 3–5 天 |
| per-model 元数据表（**已完成，待 v1.0.505 发布**） | `sinocode-models` | 3–5 天 |
| 统一成本数据源（**已完成，待 v1.0.505 发布**） | `agent/mod.rs`、`pricing.rs` | 1–3 天 |
| thinking signature 回放 + ReasoningEffort 接线（**已完成，待 v1.0.505 发布**） | provider 请求构造 | 3–5 天 |
| OAuth refresh + 文件锁（**已完成，待 v1.0.505 发布**） | `sinocode-models/src/auth.rs` | 1–2 天 |
| evals 扩到 10–20 例 + 失败隔离（**已完成，待 v1.0.505 发布**） | `sinocode-evals` | 2–3 天 |

### P2：2–4 周，补体验与生态

- `edit_file` 批量多编辑 + NFKC 模糊层 + 结构化 patch（**已完成，待 v1.0.505 发布**，见 §5.2 实施状态）
- 文件锁 realpath 归一（**已完成，待 v1.0.505 发布**，见 §5.3 实施状态）
- 命令输出落盘 + 分页取回（**已完成，待 v1.0.505 发布**，见 §5.4 实施状态；附带修复 §5.4.1 的 Windows 非流式管道死锁）
- `safe_compaction_cutoff` 双实现合并（**已完成，待 v1.0.505 发布**，见 §4.6 实施状态）
- 扩展资源解析层（优先级 + 冲突诊断）（**已完成，待 v1.0.505 发布**，见 §7.3 实施状态及尾注收口：extensions 与 settings.json hooks 已接线——统一注册入口去重 + 扩展按 id 过解析层 + `plugin list` 展示冲突）
- Marketplace 可复现安装（ref/SHA/回滚）（**已完成，待 v1.0.505 发布**，见 §7.4 实施状态及尾注收口：依赖解析递归补装 + GUI 来源展示与回滚入口已接线；npm 源仍后置）
- Hook 结构化协议（**已完成，含 `PreToolUse` 的 `updatedInput` 端到端接线，待 v1.0.505 发布**，见 §7.7 实施状态及尾注收口：补齐 PostCompact/PermissionRequest/PermissionDenied 三个有触发点的生态事件，第二套 core 死引擎已删除）
- TUI 审批补全（**已完成，待 v1.0.505 发布**，见 §9.4 实施状态；工具卡片化已由 §9.12 完成，diff 卡片化已由 §9.20 完成，卡片→面板联动已由 §9.21 完成）
- TUI 路径粒度授权 + 路径白名单持久化闭环（**已完成，待 v1.0.505 发布**，见 §9.7 实施状态；撤销入口已由 §9.30 收口——`/permissions paths remove`，归一化语义匹配，REPL/TUI 共用）
- TUI「始终允许」落 `permissions.json`（**已完成，待 v1.0.505 发布**，见 §9.8 实施状态；specifier 级细授权已由 §9.28 收口——审批条 `[c]` 写 `Tool(command)` 规则，授权范围单独成行）
- TUI 审批条四键可用性全部由执行器回答（**已完成，待 v1.0.505 发布**，见 §9.10 实施状态；「运行时授权压过规则 deny」的既有语义已于第二批收紧：deny 高于一切授权，含 full 模式）
- core AgentLoop 第二套审批落地并入执行器（**已完成，待 v1.0.505 发布**，见 §9.11 实施状态：四处写入点 + 轮末清理全部改走 `approve_once`/`approve_for_session`/`approve_command_for_session` 守卫，`temp_approved_tools` 字段删除）
- TUI 工具卡片化（**已完成，待 v1.0.505 发布**，见 §9.12 实施状态：按卡聚合 + 折叠/聚焦/展开，渲染层首批单测落在 `tui/render_card.rs`）
- TUI diff 卡片化（**已完成，待发布**，见 §9.20 实施状态：写文件类工具结果内联着色 diff、写文件类白名单防误读、diff 入缓存签名）
- TUI diff 面板联动（**已完成，待发布**，见 §9.21 实施状态：面板内容跟随聚焦卡片，无聚焦回落全局面板、聚焦无 diff 段明确告知不撒谎）
- 变更 diff 默认可见（Claude Code 式内联 diff，TUI + REPL）（**已完成，待发布**，见 §9.26 实施状态：`diff_view.rs` 统一格式契约、`write_file` 也产 diff、真实增删统计不受截断影响、折叠态默认画 diff、REPL 执行后直接画改动；词级高亮与真机回归未做）
- TUI 渲染层拆出 `tui/render.rs`（**已完成，待 v1.0.505 发布**，见 §9.9 实施状态；§9.2 #6 的宽度/折行快照测试已由 §9.13 落地第一块；§9.2 #5 的第一块——ChatDocument 内容模型 + 签名增量缓存 + 聚焦滚动联动——已由 §9.14 落地，自管行类型（零拷贝渲染）与折行归属（物理行口径）分别由 §9.16/§9.15 落地；EditorHost/StatusBar 组件层未做）
- 性能档位自动降档链路（**已按「删除不可达采样链」收口**，见 §10.7 尾注收口：`update_profile`/`sample_system`/`PerfPolicy`/采样 FFI 全部移除，档位机制 `set_tier`/`current_tier` 保留；将来需要时再接定时器）
- TUI 流式期间输入可用 + follow-up 队列（**已完成，待 v1.0.505 发布**，见 §9.5 实施状态；steer 注入运行中循环、默认 REPL 非阻塞输入尚未做）
- TUI 编辑器第一批（词移动 + kill-ring + undo）（**已完成，待 v1.0.505 发布**，见 §9.6 实施状态）
- TUI 多行输入缓冲（**已完成，待发布**，见 §9.18：换行键 InsertNewline（Alt+Enter/Ctrl+J）+ 行感知 kill（Emacs 语义）+ 与对话区同管线的折行视口渲染 + 输入框高度自适应；粘贴折叠已由 §9.23 收口（`[粘贴 N 行]` 占位符 + 发送时展开）；↑↓ 移行已由 §9.22 收口；`@`/slash 模糊补全已由 §9.27 收口（候选下拉 + 实时过滤 + `@` 递归附件搜索）、Ctrl+G 外部编辑器已由 §9.29 收口（展开粘贴标记 + 读回归一））
- TUI 粘贴折叠（**已完成，待发布**，见 §9.23：≥3 行或 ≥800 字节的粘贴折成 `[粘贴 N 行]` 占位符，光标/退格/词移动/移行按整段走，发送时展开为原文；阈值自适应、占位符预览、块表回收未做）
- TUI 键位配置化（**已完成，待发布**，见 §9.17：普通/编辑两模式共用声明式键位表 + 用户级/项目级 JSON 覆盖 + 冲突检测 + `sinocode hotkeys`；提示条联动已由 §9.17 尾注收口；TUI 内 `/hotkeys`、平台默认表未做）
- TUI 编辑态 ↑↓ 移行（**已完成，待发布**，见 §9.22：`tui_edit::move_line` 按逻辑行移动、显示宽度对齐列，首/末行回退滚动保住旧能力，`move_line_up`/`move_line_down` 进键位表、编辑态滚动归 PgUp/PgDn，提示条新增 `↑↓:移行` 段；按折行物理行移行与「记忆列」粘性留待 EditorHost 组件层 §9.2 #5）
- TUI 补全候选下拉 + `@` 附件触发（**已完成，待发布**，见 §9.27：Pi autocomplete SelectList 形态——Tab 循环保留、`@` 递归搜索（黑名单 + 三重封顶）、↑↓ 高亮 / Enter 应用 / 实时过滤 / 斜杠 fall-through；斜杠参数补全与鼠标点选未做）
- TUI 审批条 specifier 级细授权（**已完成，待发布**，见 §9.28：`[c]` 写 `Tool(command)` 规则落 permissions.json，可用性与 `[s]` 同门（allow 解不开的 specifier 同样解不开），授权范围单独成行；精确匹配、GUI 未对齐）
- 外部编辑器收口（**已完成，待发布**，见 §9.29：展开粘贴标记进编辑器、`$VISUAL` 带参切分、读回剥 BOM + CRLF 归一 + 单尾换行）
- 路径白名单撤销入口（**已完成，待发布**，见 §9.30：`/permissions paths` 列表 + remove，`unallow_path` 归一化语义匹配，REPL/TUI 共用）
- 模型错误穿 source 链（**已完成，待发布**，见 §9.31：`HttpError` Display 沿链下探 5 层带出 `connect ECONNREFUSED …`；字符串变体的构造点穿链留待后续）
- search_files 恰达上限不再误报截断（**已完成，待发布**，见 §9.32：多探测 1 条定谳，超限改确定性「`5000+ matches (limit 5000, 已截断)`」）

### P2 补漏（2026-10-26 复查新增 → 本批已收口）

- OAuth 令牌获取/刷新接进请求路径：**已修**——`ensure_valid_with`（`sinocode-models/src/auth.rs:527`）与 `ensure_valid`（`:485`）共用跨进程锁内双检骨架 `acquire_under_lock`（`:550`）；文心 `get_access_token` 改走管理器（`provider/wenxin.rs:57`，管理器调用点 `:73`），不再裸 `load`/`save`
- `context_snapshot` 的 CLI/TUI 读写：**已修**——共享快照槽 + 引擎重建搬运（`repl/controls.rs:88-90`）、退出与 `/save`/`/export` 落盘（`interactive.rs:344`、`slash/session.rs:31,112`）、`--resume` 恢复（`main.rs:714-716`）；TUI 无 ContextManager 无压缩，其会话文件保持 `None` 属正确（不是缺口）
- GUI 审批对齐执行器：**已修**——`permissions.json` 经共享加载器进执行器（`sinocode-tools/src/permission_io.rs:72`、`gui/src-tauri/src/state.rs:314`）、按钮按 `grant_can_unblock`/`path_grant_target` 门控（`gui/src/components/chat/permission.tsx:50,81,85`）、路径放行改用 `PATH_ARG_KEYS` 而非前端猜 key（`sinocode-tools/src/executor/approval.rs:256`）
- 任务图生产侧补齐：**已修**——阶段推进发 `StateChanged`（`agent/tool_execution.rs:225`）、run 入口发 `Checkpoint`（`agent/run_loop.rs:315`）、用户取消发 `AbortRequested`（`agent/run_loop.rs:335`）、会话重开发 `Restarted`（`task/sink.rs:262`）；`plan_restart`（`task/restart.rs:65`）接进 `TaskEventHost::open`（`task/sink.rs:189`，调用点 `:220`），不再只测试可达
- 危险命令的单一口径：**已修**——`dangerous_command_reason`（`sinocode-tools/src/executor/search_shell.rs:504`）为唯一判定入口，预检（`impl_core.rs:452`）与执行层（`impl_core.rs:1334`、`run_command.rs:21`、`impl_background.rs:29`、`impl_mcp_undo.rs:474`）同源同一句理由

### P2 补漏收口实施状态（2026-10-26 批次）

| 项 | 改动点 | 验收 | 提交 |
|---|---|---|---|
| OAuth 令牌获取进生产请求路径 | `sinocode-models/src/auth.rs`（`acquire_under_lock` 双检骨架）、`provider/wenxin.rs`（管理器接管） | 多进程冷启动只换一份令牌；缺凭据仍映射 `MissingApiKey` | `9e8ac160` |
| `context_snapshot` 接进 CLI 会话读写 | `sinocode-cli/src/repl/controls.rs`、`main.rs`、`interactive.rs`、`slash/session.rs` | `--resume` 后压缩摘要 / 分层摘要树 / 压缩次数可恢复 | `a7103240` |
| GUI 审批对齐执行器 | `sinocode-tools/src/permission_io.rs`（共享加载器）、`gui/src-tauri/src/state.rs`、`events.rs`、`gui/src/components/chat/permission.tsx` | 执行器判「授权解不开」时按钮禁用；路径放行走 `PATH_ARG_KEYS` | `df9d9428` |
| 任务图生产侧补齐事件 + `plan_restart` 接线 | `crates/sinocode-core/src/agent/tool_execution.rs`、`run_loop.rs`、`task/sink.rs` | 任务面板显示真实阶段；重开会话记一次重启；命中 `abandon_on_restart` 的任务落终态 | `c098a7d6`、`e6cb4c50` |
| 危险命令判定收敛为单一口径 | `sinocode-tools/src/executor/search_shell.rs`（唯一入口）+ 5 处调用点 | 预检理由与执行拦截理由逐字相同（回归测试钉住） | `2965a716` |

### P3：季度级

- 会话 v2 阶段 B/C（树 + leaf + 迁移）
- TUI 渲染内核统一 + 富内容 + 主题
- 进程内扩展 SDK（Rust/WASM typed hook + tool）→ **已落地**（§7.8 M1–M3 全做）：M1 Rust trait 内核（Extension 20 事件 typed + ToolHandler 槽 + HookManager 第三源，拒绝语义共用 §7.7 单一谓词）；M2 WASM 沙箱（wasmtime 50 Component/WIT feature `extension-wasm` 默认关，epoch 限时 + trap fail-closed + WasiCtx 空配置）；M3 分发（plugin.json extension 段 + 信任门/feature 门装配 + `plugin list` 展示）；CI feature 组合构建已由 `features` job 收口（§7.8 尾注收口）。待需求牵引：WASM 工具注册面、Rust trait 工具装配（`ext_<id>_` 前缀）、宿主能力面扩张（当前仅 log）
- 模型协议 compat 配置化
- MCP OAuth（若确认有真实用户需求）

### 复查结论（2026-10-26，v1.0.506 发布前）

**方法**：三路并行核查（P0+P1、P2 非 TUI、TUI/GUI + 任务图），判定只认一条尺子——**生产路径有没有调用点**，不是「函数存在且单测绿」。本仓库反复出现「写的人有、读的人没接」，所以每个「已完成」都反查一次读回侧。

**属实的部分**：
- **P0 五条全部接线**——信任门禁在 `PluginRuntime::new/reload`（`runtime.rs:242-287`、`:331-379`）、compat 层（`compat.rs:390,420,1393,1470,1572`）、配置加载（`config.rs:730-740`）三处都过，五个真入口（`main.rs:585`、`headless.rs:164`、`provider_factory.rs:52`、`sinocode-server/src/main.rs:161,381`）都传判定；默认策略 `trust_git_repos=false`（`workspace_trust.rs:116-122`）、无记录落 `Unconfirmed`（`:243`）；CI 监听 `master`；发布预检「测试失败禁止发布」+ 删历史需显式 `-PruneHistory`。
- **P1 六项成立**——会话 JSONL 双写（`session_store/mod.rs:478,556`）且 `session verify`/`load_from_mirror` 读回（`commands.rs:1101-1187`）；CLI/GUI 工具后处理共用四步（`impl_finalize.rs:26` ← `impl_step.rs:559,803`，CLI `tool_execution.rs:1913-1948`）；per-model 目录被 router/pricing/core 三处消费；成本单一来源（`agent/mod.rs:1388-1398` 全权交给 `pricing::resolve_cost`）；thinking signature 捕获→存储→回放（`step_infer.rs:527` → `provider/anthropic.rs:472-477`）与 ReasoningEffort 全线接线；evals 12 例 + 单例失败隔离。
- **P2 非 TUI 九项逐条有生产调用点**（§5.2 批量 `edit_file` + NFKC、§5.3 `lock_key` realpath 归一、§5.4 输出落盘分页 + Windows 死锁修复、§4.6 `safe_compaction_cutoff` 只剩一份、§7.3 解析层含 `plugin list` 冲突段、§7.4 可复现安装 + GUI 回滚、§7.7 `updatedInput` 端到端 + 死引擎已删、§10.7 采样链删除无悬挂调用、§7.5 缺的那四分之一是 `<available_skills>` 注入且正文已写明刻意未做）。唯一要补的口径：`generate_unified_patch` 的结果只进 `ToolExecutionResult.metadata`，全仓库无人读回——正文用词是「供 UI/审计/回滚消费」，现状是**只写不读**。
- **TUI §9 全线在真事件循环里**：审批三问门控（`tui.rs:1687-1700`）+ 挂起点在 `execute` 之前、follow-up 队列（`:601`/`:697`/`:708`）、编辑器四批（分发 `:954-1035`、`tui_edit.rs`、bracketed paste `:1981`+`:2160`、发送展开 `:593`）、卡片与 diff（`:1363`/`:1386`/`:1406`）、键位配置化（`keymap.rs` 24 动作 + `sinocode hotkeys`）、增量渲染（唯一 draw 点 `:2123` 前面必有 `sync_chat_cache`，`debug_assert` 护栏在 `render.rs:184-191`）；`tui::` 95 + `tui_edit::` 13 全绿。

**五处口径超出（本批已收口）**：复查当时实测确认的五条——OAuth 刷新零生产调用、`context_snapshot` 只接 GUI、GUI 审批未读 `permissions.json` 也未做按键门控、任务图只发首尾两拍且 `plan_restart` 未接线、危险命令双口径——已在本批逐条修完（改动点、验收与提交见「P2 补漏收口实施状态」），复测仍是同一条尺子：生产路径有没有调用点。

**另两处正文滞后（方向相反：代码已做、正文没跟）**：§9.2 #5 曾写「自管行类型（零拷贝渲染）未做」，实际 §9.16 已落地（本轮已就地改掉）；§11 P3 仍列「模型协议 compat 配置化」，实际已随 v1.0.505 的 §8.7 落地。

**判定**：「对标规划已全部落地」**现在成立**。P0 全部、P1 六项、P2 非 TUI 与 TUI §9 全部，加上本批复查挖出的五处「写了没接线 / 只接一半」，均已落到生产路径。剩下未做的是报告自己声明刻意后置的项（TUI 内 `/hotkeys` 与平台默认表、steer 注入运行中循环、REPL 非阻塞输入、EditorHost/StatusBar 组件层、会话 v2 阶段 B/C、真机按键/绘制投递回归）——这些是明确后置，不是缺口。原清单里的 `@`/slash 模糊补全、Ctrl+G 外部编辑器、白名单撤销 UI、specifier 级细授权已分别由 §9.27/§9.29/§9.30/§9.28 落地（2026-11-07 批次，同批另含 §9.31 错误穿链与 §9.32 截断提示定谳）。

---

## 12. 明确不建议做的事

1. **不要照搬 Pi 的「无权限系统」**。Pi 靠容器化，SinoCode 的权限/审计/沙箱是资产。
2. **不要照搬 Pi 的简单压缩触发**。SinoCode 的 4 层确定性天花板、FileManifest、幂等标记更强。
3. **不要照搬 `appendFileSync`**。同步阻塞写会拖慢 async 执行器；用异步队列。
4. **不要一次性重写会话存储**。先镜像、再树、再切读路径；每一步都可回滚。
5. **不要追 TS/jiti 扩展运行时**。先把事件契约、信任、优先级、包可复现性做好。
6. **不要为了「对齐 Pi」而删除 SinoCode 的诊断能力**（edit 的 stale/nearest、read 的 PAGING、tool_result_store、审批 diff）。
7. **不要把 tag 触发的 CI 当成「已有 CI」**。日常门禁是另一件事。

---

## 13. 附录：证据索引

### 13.1 主循环 / 工具执行

| 结论 | 证据 |
|---|---|
| CLI 走 `run_single` | `crates/sinocode-cli/src/repl/run.rs:279` |
| `run_single` 调用 `process_tool_calls` | `crates/sinocode-core/src/agent/run_single.rs:732` |
| `process_tool_calls` Phase 3 内联后处理 | `crates/sinocode-core/src/agent/tool_execution.rs:1609,1864-2119` |
| GUI 走 `run()` | `gui/src-tauri/src/commands/chat.rs:897` |
| `run()` 走 `finalize_tool_call` | `crates/sinocode-core/src/agent/async_tools/impl_step.rs:559,803` |
| `finalize_tool_call` 统一串/并行 | `crates/sinocode-core/src/agent/async_tools/impl_finalize.rs:8-43` |
| 回归测试 | `crates/sinocode-core/src/agent/tests/part1.rs:968-1094` |
| 状态机直接赋值 | `crates/sinocode-core/src/agent/state_machine.rs:195-204`；`run_loop.rs:756/816/888` |

### 13.2 会话

| 结论 | 证据 |
|---|---|
| 全量序列化覆写 | `crates/sinocode-core/src/session_store/mod.rs:472-495` |
| 原子写 | `crates/sinocode-core/src/session_store/mod.rs:596` |
| 会话膨胀与压缩存量 | `crates/sinocode-core/src/session_store/mod.rs:513-520` |
| 快照克隆全部消息、上限 50 | `crates/sinocode-core/src/session.rs:515-544` |
| 分支复制全部消息 | `crates/sinocode-core/src/session.rs:700` |
| Pi 仅追加 + 惰性持久化 | `session-manager.ts:1172-1196` |
| Pi leaf/branch | `session-manager.ts:1191-1196,1579-1625` |
| Pi compaction 条目 | `session-manager.ts:91-104,1261-1285` |
| Pi 上下文重建 | `session-manager.ts:476-560,1485` |
| CLI `context_snapshot` 恒为 `None` | **已修**（§11 P2 补漏收口）：共享槽 + 引擎重建搬运（`crates/sinocode-cli/src/repl/controls.rs:88-90`）、退出与 `/save`/`/export` 落盘（`interactive.rs:344`、`slash/session.rs:31,112`）、`--resume` 恢复（`main.rs:714-716`）；core 侧 API `agent/construct.rs:541,549`、`agent/memory_accessors.rs:493,710`；回归测试 `agent/tests/part2.rs:4976` |

### 13.3 压缩

| 结论 | 证据 |
|---|---|
| 4 层管线 | `context/mod.rs:1611,1632` |
| 确定性摘要 | `context/mod.rs:1075` |
| 强制天花板 | `context/mod.rs:866` |
| 摘要长度上限 | `context/mod.rs:159,163` |
| 工具输出硬上限 | `context/compaction.rs:71` |
| 压缩请求复用缓存前缀 | `agent/async_tools/impl_step.rs:1954-1998` |
| 保留段 tool→user 降级 | `context/mod.rs:2975-2999` |
| 主路径使用降级结果 | `agent/async_tools/impl_step.rs:2007-2011` |
| ~~`safe_compaction_cutoff` 双实现~~ | **已合并**（v1.0.505）唯一实现 `compaction_safety.rs:50` `safe_compaction_cutoff_with_policy`；`context/compaction.rs:612` 固定 Abort；`impl_step.rs:1127` 显式 KeepOriginal |
| Pi cut 点与 split-turn | `compaction/compaction.ts:431-501` |
| Pi 摘要拒绝不完整 | `compaction/compaction.ts:584-596` |
| Pi systemMessage 重放 | `session-manager.ts:1261-1285` |

### 13.4 工具

| 结论 | 证据 |
|---|---|
| Sino edit 匹配阶梯 | **已扩为四级** `write_edit.rs:462` `find_edit_matches`（精确/LF-CRLF/NFKC/整行空白） |
| Sino stale/nearest/similar | `write_edit.rs:146,548,111` |
| Sino diff | `write_edit.rs:640` `generate_edit_diff_with_stats`（展示文本 + 真实增删数同遍产出）；格式契约 `diff_view.rs:20-122`（生成侧与 TUI/REPL 解析共用的单一来源，§9.26） |
| Pi 批量编辑 | `packages/coding-agent/src/core/tools/edit.ts` 多编辑分支 |
| Sino 批量 `edits[]` | **已补**（v1.0.505）`write_edit.rs:352` 解析、`:213` 重叠校验、单次原子写；`registry/mod.rs` schema + 7 条指南 |
| Sino NFKC 模糊层 | **已补**（v1.0.505）`write_edit.rs:1221` 归一化、`:1188` 回映射命中区间 |
| Pi NFKC 模糊 | `edit-diff.ts:28-37` |
| Pi 未改动行保字节 | `edit-diff.ts:130-140,182-200` |
| Sino 结构化 patch | **已补**（v1.0.505）`write_edit.rs:553` → 仅写 `metadata.patch`/`changed_lines`/`first_changed_line`，不进模型正文 |
| 批量形态熔断回归 | **已修**（v1.0.505）`failure_guard.rs` `anchor_edit_signature` 顶层锚点缺失时收集 `edits[]`；测试 `agent/tests/part2.rs` `test_anchor_edit_signature_covers_batched_edit_file` |
| Sino 路径锁键 | **已改**（v1.0.505）`file_mutation_queue.rs:139` `lock_key`（realpath 优先 / 词法兜底 / `\\?\` 剥离 `:150` / Windows 大小写折叠 `:165`） |
| Sino 锁键去重防自死锁 | **已修**（v1.0.505）`executor/impl_cache.rs:210-224` 按锁键而非原始字符串去重，基准取 `context.working_dir` |
| Pi realpath 锁 | `file-mutation-queue.ts:17-22` |
| ~~Sino 命令输出内存上限~~ | **已替换**（v1.0.505）`append_capped`（原 `run_command.rs:289-294`）删除；改为 `STDOUT_HEAD_BUDGET/TAIL/SPILL_AT` `run_command.rs:298-303` + `OutputSpool` |
| Sino 输出落盘 + 分页取回 | **已补**（v1.0.505）`executor/output_spool.rs`（头+滚动尾+全量落盘+关键行兜留+目录有界清理）；接线的两处 `push_line` 在 `run_command.rs:435,461` |
| Sino 非流式管道死锁 | **已修**（v1.0.505）`process_tree.rs:412` 起读线程先于 `WaitForSingleObject`；`drain_capped` `:324` 带 32MB 驻留上限；测试 `test_run_command_non_streaming_large_output_does_not_deadlock` |
| Pi 有界输出 + 临时文件 | `output-accumulator.ts` |
| Sino tool result store | `crates/sinocode-tools/src/tool_result_store.rs` |

### 13.5 安全 / 扩展

| 结论 | 证据 |
|---|---|
| 信任管理器零调用 | `crates/sinocode-core/src/workspace_trust.rs`；`lib.rs:310-313` 仅导出 |
| 默认自动信任 | `workspace_trust.rs:83-105` |
| 项目 hooks 自动加载 | `crates/sinocode-plugins/src/runtime.rs:124-134`；`hooks/mod.rs:466-483` |
| 项目扩展自动加载 | `crates/sinocode-plugins/src/extensions.rs:20-25`；`runtime.rs:134` |
| 项目配置整体替代 | `crates/sinocode-core/src/config.rs:664` |
| Pi 两阶段信任 | `project-trust.ts:47-97`；`package-manager.ts:532-538`；`resource-loader.ts:1248-1274` |
| Pi 扩展 API | `packages/coding-agent/src/extensions/types.ts:1596-1922` |
| Sino Hook 事件 | `crates/sinocode-plugins/src/hooks/mod.rs:45-98` |
| Sino Hook 文本判定 | `crates/sinocode-plugins/src/runtime.rs:279-302` |
| Marketplace 安装 | `crates/sinocode-plugins/src/marketplace.rs:1076-1176` |
| Skills 按需加载 | `crates/sinocode-plugins/src/runtime.rs:740-769` |
| plugin.json dependencies 零消费 | **已接线**（§7.4 尾注收口）：`dependency.rs`（约束五形态 + 递归补装 + 循环截断 + 缺依赖不阻断），入口 `install_skill_with_dependencies`（`dependency.rs:177`）；GUI 来源/回滚：`PluginInfo.source_detail` + `rollback_plugin`（`gui plugins.rs:346`） |
| core 第二套 Hook 引擎（hooks.rs） | **已删除**（§7.7 尾注收口，用户确认）：934 行死引擎 + lib.rs 再导出移除，零外部调用方 |
| perf 自动降档不可达 | **已收口**（§10.7 尾注收口）：采样链删除（`update_profile`/`sample_system`/`PerfPolicy`/FFI），档位机制保留，误导注释修正 |
| 运行时授权压过 deny | **已收紧**（§9.10）：deny 抬到授权短路之前（预检 + 执行期 + full 模式三处同步），`grant_can_unblock` 随之翻转 |
| settings.json hooks 双执行 | **已修复**（§7.3 尾注收口）：`Hook::identity_key`（`hooks/mod.rs:238`）+ `register` 查重（`:659`）；同名扩展死数据**已修复**：`extensions.rs:348` 过 `resolve_sourced`；冲突报告**已可见**：`runtime.rs:269` + `plugin list`（`commands.rs:601`） |
| 进程内扩展执行模型缺失 | **已落地**（§7.8 M1–M3）：Rust trait（一等）+ WASM Component/feature（第三方沙箱，epoch 限时 + trap fail-closed + WasiCtx 空配置），typed hook 20 事件对齐、`ToolRegistry` handler 槽；plugin.json extension 段 + 信任门/feature 门装配（`wasm_manifest.rs` + `runtime.rs:166-186,287`）；Pi 细节对照修正两点（tool 路径 fail-closed、executeTool 走管线列 M2+） |
| 自动化控制面缺失 | **已落地 M1**（§7.9）：`--mode rpc` JSONL（持久会话 + id 关联 + 事件流，prompt/abort/get_state/get_messages）；headless 重构出 `AgentCore`/`run_turn` 共享同一份循环（不养第二份）；steer/队列/切模型 M2+ |
| GUI 审批未读 `permissions.json` | **已修**（§11 P2 补漏收口）：共享加载器 `sinocode-tools/src/permission_io.rs:72` → `gui/src-tauri/src/state.rs:314`；按钮门控按执行器判定 `grant_can_unblock`/`path_grant_target`（`gui/src/components/chat/permission.tsx:50,81,85`），路径放行走 `PATH_ARG_KEYS`（`sinocode-tools/src/executor/approval.rs:256`） |
| 危险命令预检与执行两套口径 | **已修**（§11 P2 补漏收口）：唯一入口 `dangerous_command_reason`（`sinocode-tools/src/executor/search_shell.rs:504`），预检（`impl_core.rs:452`）与执行层（`impl_core.rs:1334`、`run_command.rs:21`、`impl_background.rs:29`、`impl_mcp_undo.rs:474`）同源；回归测试 `executor/tests/part1.rs:2686` 钉住「预检理由 == 拦截理由」 |

### 13.6 模型

| 结论 | 证据 |
|---|---|
| ProviderConfig 无 per-model 元数据 | **已补** `crates/sinocode-models/src/model_catalog.rs`（v1.0.505） |
| 上下文窗口硬编码 | **已改** `router.rs` 查 `model_catalog`（v1.0.505） |
| OAuth 无刷新/锁 | **已补** `AuthTokenStore` 跨进程锁 + `OAuthTokenManager::ensure_valid` 双检刷新（v1.0.505）；**已接线**（§11 P2 补漏收口）：`ensure_valid_with`（`auth.rs:527`）与 `ensure_valid`（`:485`）共用 `acquire_under_lock`（`:550`），文心 `get_access_token` 走管理器（`provider/wenxin.rs:19,73`） |
| OpenAI 不发 reasoning_effort | **已接线** `openai.rs` 按门禁写入请求体（v1.0.505） |
| 签名回放缺失 | **已补** `ChatMessage.thinking_signature` + Anthropic `convert_messages` 回放（v1.0.505） |
| structured_output 无调用 | `structured_output` 仅 lib 导出；`reasoning_effort` 已由 `effective_reasoning_effort()` 接入请求构造 |
| 价格双轨 | **已统一** `pricing::resolve_cost`（静态目录 → models.dev，v1.0.505） |
| 容错强项 | `transport.rs:248-418`；`failover.rs:163-371`；`provider_health.rs:96-285` |

### 13.7 TUI / 工程

| 结论 | 证据 |
|---|---|
| TUI 每帧重建全部历史 | **已收口**（§9.14）：内容构建抽到 `tui/chat_doc.rs:54`（`build` 纯函数 + `ChatDocument`），`App::sync_chat_cache`（`tui.rs:821`）按签名增量重建，渲染函数只画现成文档；「无变化也 draw」仍在（ratatui draw 自带 cell 级 diff，终端 IO 已增量）；渲染零字符串拷贝见 §9.16 |
| 渲染层依赖不显式（`use super::*;`） | **新文件已改**（§9.14）：`tui/chat_doc.rs` 显式导入；`render.rs` 本体待内核重写时一并换 |
| TUI 无审批分支 | 原核实 `grep -i approval tui.rs` 零命中；**已修复**（§9.4）：`tui.rs:107`（`AppEvent::ApprovalRequired`）+ `tui.rs:1748`（循环内等待与放行分支）+ `tui/render.rs:219`（审批条） + `crates/sinocode-tools/src/executor/approval.rs` |
| TUI 审批条 `[y]`/`[a]` 是假承诺 | **已修复**（§9.10）：`grant_can_unblock`（`approval.rs:185`）+ `permission_rejection` 参数化（`impl_core.rs:435`）+ `approve_once` 临时命令放行（`approval.rs:215`）+ 按键门控（`tui.rs:788-789`）+ 审批条键控（`tui/render.rs:279`）；顺带钉住「运行时授权压过 deny」既有语义 |
| TUI 宽度/CJK 折行快照缺失 | **已补**（§9.13）：`tui/render_tests.rs` 9 项 TestBackend 快照渲染真实 `ui()` 管线（CJK 折行不丢字、宽字符双列、审批条 80 列键控、ANSI 正文可见、窄终端冒烟） |
| 输入框光标按字符数当列数（中文输入光标左飘） | **已修**（§9.13）：`tui/render.rs:369` 改按 `unicode_width` 显示宽度计算（依赖与 ratatui 0.29 同版本，零新编译单元） |
| TUI 工具结果不留痕、无卡片 | **已修复**（§9.12）：卡片挂靠 `msg_index`（`tui.rs:1363`）+ 会话唯一键重写（`tui.rs:1617`）+ `tui/render_card.rs` 纯函数渲染 + `o`/`O` 聚焦展开（`tui.rs:855`）；流式增量走 `stream_tool_preview` 预览区；顺带修复非流式回退正文丢失 |
| core AgentLoop 第二套审批落地 | **已并入**（§9.11）：`temp_approved_tools: HashSet` → `approval_grants: Vec<ApprovalGrant>`（`agent/mod.rs:3357`），四处写入点改走执行器授权 API（`run_loop.rs:1694,1696,1904,1926`、`step_decide.rs:289`），轮末清理收敛为 `grants.clear()`（`async_tools/impl_step.rs:965`）；新增 `approve_command_for_session`（`approval.rs:287`） |
| TUI 生成期间 Enter 被吞 | **已修复**（§9.5）：`tui.rs:353,588,591,697,708,954,2118` + `tui/render.rs:378` |
| TUI 输入框只有插字/退格/左右移 | **已修复第一批**（§9.6）：`crates/sinocode-cli/src/tui_edit.rs` + `tui.rs:954-1213` 区段 |
| TUI 输入框不能换行（多行只能靠围栏） | **已修复**（§9.18）：`InsertNewline` 键位（`tui/keymap.rs:46`）+ 行感知 kill（`tui.rs:1095,1113`）+ 折行视口渲染与高度自适应（`tui/render.rs:301-431`）；光标 y 基准没扣上边框的旧账顺带修掉（§9.13 只钉 x，y 从未断言） |
| TUI 编辑态 ↑↓ 只滚动不移行（多行缓冲无法纵向移动光标） | **已修复**（§9.22）：`tui_edit::move_line`（`tui_edit.rs:129`，按逻辑行移动、显示宽度对齐列）+ `App::move_line_or_scroll`（`tui.rs:1048`，首/末行回退滚动并保留「生成中不滚」守卫）+ `move_line_up`/`move_line_down` 键位（`tui/keymap.rs:47,48`，`scroll_up`/`scroll_down` 改判普通态） |
| TUI 大段粘贴占满输入框（Pi 的 `[Pasted N lines]` 折叠） | **已收口**（§9.23）：缓冲内私用区标记 + 只追加 `PasteStore`（`tui_edit.rs:221`）+ 显示投影（`project` `:273`）+ 发送时 `expand`（`tui.rs:593`）；光标/退格/词移动/移行按整段处理，渲染单独着色不泄漏标记 |
| TUI 变更 diff 只进侧面板、对话流不可见 | **已修复**（§9.20）：`ToolCallStatus.diff` 挂卡片（`tui.rs:305`）+ `render_card.rs` 展开体内联着色 diff；写文件类白名单防 `read_file` 结果误读；**默认可见**由 §9.26 收口（折叠态也画 + 真实增删统计 + REPL 同步） |
| TUI 键位硬编码 | **已配置化**（§9.17）：`tui/keymap.rs` 声明式键位表（现 24 动作）+ 用户级/项目级 JSON 覆盖 + 模式×焦点态冲突检测 + `sinocode hotkeys`；默认表与改造前硬编码一一对应，既有键位测试零改动；提示条已联动（重绑后重排、默认文案逐字节不变，§9.17 尾注） |
| `tui.rs` 越过 3,000 行体积预警 | **已拆两轮**（§9.9）：渲染层移到 `crates/sinocode-cli/src/tui/render.rs`（683 行），`tui.rs` 3,069 → 2,400；第二轮回升 3,128 后单元测试平移到 `crates/sinocode-cli/src/tui/tests.rs`（§9.19），`tui.rs` → 2,037（§9.22 后 2,133，仍在预警线内），棘轮 10 预警 |
| 子代理进度测试偶发失败 | **已修**（§10.7）：`subagent/tests/part2.rs:507-523` 的 `TierGuard` + 不依赖分批的断言（:1102-1139）；根因是进程全局档位（当时是 `perf::GLOBAL_POLICY`，采样链删除后为 `perf::GLOBAL_TIER`，`perf.rs:71`）被兄弟测试改写 |
| 性能档位自动降档 | **已收口**（§10.7 尾注）：`update_profile`/`sample_system`/`PerfPolicy` 零生产调用点，按「删除采样链而不是补定时器」处理，决策与理由记在 `perf.rs:7-17` 文件头；`impl_execute.rs:322`「档位由定时器驱动」的误导注释已改为如实描述 |
| 默认 REPL 阻塞 | `crates/sinocode-cli/src/interactive.rs:228-250` |
| CI 分支不匹配 | **已修正**：push/PR 均监听 `master`（v1.0.505）；「必需检查」仍需仓库设置 |
| evals 仅 2 例 | **已扩到 12 例**（`tasks.rs`，v1.0.505） |
| evals 失败即中止 | **已隔离**：单例错误/panic 转 `harness_error` 后继续（`runner.rs`，v1.0.505） |
| 发布脚本 add -A / 删历史 | **已修正**：精确路径暂存 + 默认保留历史（v1.0.505） |
| 体积棘轮 | `scripts/check-file-sizes.ps1:36` |
| 任务图只发首尾两拍、`plan_restart` 未接线 | **已修**（§11 P2 补漏收口）：阶段推进发 `StateChanged`（`crates/sinocode-core/src/agent/tool_execution.rs:225`，阶段名映射 `:241`）、run 入口发 `Checkpoint`（`agent/run_loop.rs:315`）、用户取消发 `AbortRequested`（`agent/run_loop.rs:335`）、会话重开发 `Restarted`（`task/sink.rs:262`）；`plan_restart`（`task/restart.rs:65`）接进 `TaskEventHost::open`（`task/sink.rs:189`，调用点 `:220`），重启恢复推导结果落盘（`task/sink.rs:292` `persist_restart_line`） |
| `@`/slash 模糊补全只有盲循环、`@` 不触发 | **已收口**（§9.27）：候选下拉 `render_completion_menu`（`crates/sinocode-cli/src/tui/render.rs:1546`，反色选中 + `(n/total)` 指示）、`@` 递归附件搜索 `at_candidates`（`tui/complete.rs:177`，黑名单 + 深度/候选/节点三重封顶）、实时过滤 `refresh_completion`（`tui.rs:1793`）、斜杠 fall-through `apply_selected_candidate`（`tui.rs:1879`）、`@` 触发在 `insert_char`（`tui.rs:2742`） |
| 审批条无 specifier 级授权 | **已收口**（§9.28）：`TuiApproval::AlwaysCommand(String)`（`tui.rs:213`）、亮键门控 `[c]`（`tui.rs:2080`）、规则写入 `Tool(command)`（`tui.rs:3956` → `runtime.rs:203` 泛化为任意规则串）、授权范围单独成行（`render.rs:499`）、键行折行改段级原子（`render.rs` `approval_keys_lines`） |
| 外部编辑器写原始缓冲（占位符泄漏进编辑器）、`$VISUAL` 不带参、读回无归一 | **已收口**（§9.29）：写前 `pasted.expand`（`tui.rs:1913`）、程序/参数空白切分、读回 `tui_edit::normalize_editor_readback`（BOM + CRLF + 单尾换行） |
| 路径白名单只有授权没有撤销 | **已收口**（§9.30）：`ToolContext::unallow_path` 归一化语义匹配（`sinocode-tools/src/types.rs:1523`）、`/permissions paths` 列表 + remove（`slash/handlers.rs:222`） |
| 连接错误不带原因（reqwest 顶层 Display 只说 error sending request） | **已收口**（§9.31）：`HttpError` Display 走 `format_error_chain` 沿 source 链下探 5 层（`sinocode-models/src/error.rs:89`，`ERROR_CHAIN_DEPTH:82`） |
| 恰达结果上限误报「may be truncated」 | **已收口**（§9.32）：fallback 三处断点改 `> MAX` 多探测 1 条（`sinocode-tools/src/executor/list_grep.rs:540,583,595`），超限改确定性「`5000+ matches (limit 5000, 已截断)`」 |
| 代码块无语法高亮（TUI 整块单色、REPL 整块压暗） | **已收口**（§9.33）：`syntax_highlight.rs` 轻量 tokenizer（17 语言 + Generic，roundtrip 保真钉死）+ `tui/chat_doc.rs` `emit_code_block` + `Theme::code_token_style` 七色 + `formatter.rs` `paint_code` ANSI |
| HTML 注释原样渲染 | **已收口**（§9.34）：`strip_html_comments_in_line`（跨行状态机，代码块内保留）接进 `chat_doc.rs` 与 `formatter.rs`，对齐 Pi `54280c4ff` |
| 自管折行无 CJK 标点断点（URL+句号硬折） | **已收口**（§9.35）：`tui/wrap.rs` `is_cjk_break_punct` + `break_at` 升级 `(下标, 是否吃掉)`，标点留行尾（行首禁则），对齐 Pi `fa1685152` |
| 键位无 SHIFT 维度（Shift+Enter 不可绑定） | **已收口**（§9.36）：`KeyBinding.shift` + `shift+enter` 默认绑 `InsertNewline` + `TerminalGuard` 推 kitty `DISAMBIGUATE_ESCAPE_CODES`（panic hook/Drop 同步 Pop），对齐 Pi `86dc686cf` |
| 标题栏无 git 分支；/find 无命中计数 | **已收口**（§9.37）：`detect_git_branch`（.git/HEAD + worktree，零进程派生）进标题栏；`/find`/`n`/`N` 走 `status_flash` 报「找到 N 处/第 i / N 处」 |
| TUI 压缩只有确定性档（无 LLM 语义摘要） | **已收口**（§9.38）：`compact_conversation_direct`（core 无状态 pub async 入口）薄接线 + 确定性 `compact()` 兜底 + `enforce_context_ceiling`；门控保护 ScriptedProvider 测试。Hooks / failover 明确重分类为「引擎归一」而非薄接线 |
| 无终端程序状态（OSC 9;4 / 7501） | **已收口**（§9.39）：`osc_sequences_for` 纯映射 + 主循环 dirty 分支单点 emit（映射名去重）+ Drop/panic/suspend 清理，draw 闭包之外写 |
| /find 只有闪现计数、无交互式输入 | **已收口**（§9.40）：`SearchOverlay` 文本输入模态（逐字实时重算 + 常驻 i/N + ↑↓/Ctrl+n/N 跳转 + paste/mouse 护栏），`/find` 无参打开 |
| /tree 是文本树、/sessions 无搜索 | **已收口第一刀**（§9.41）：`tui/session_tree.rs` 全屏浏览器（树形扁平化 + type-to-search + id 级光标保持 + 折叠），`SessionTreeReady` 事件接线；消息正文搜索/fork-at-message 后置 |
| 四前端引擎分裂（hooks/failover 仅 GUI） | **已收口 B0–B5 全部五条路径**（§9.42/§9.43/§9.44）：core `build_engine` 唯一装配口强制注入 router+hook_manager、`run_turn` 可复用完整 FSM；GUI/REPL/Server/TUI/headless（含 rpc）全部删手写循环委托引擎，各经一层事件适配保持自身 wire 契约；GUI 空闲态 /compact 补 Pre/PostCompact Gate。B5 后 `performance-analysis.md` §10 生效矩阵彻底失效 |
| TUI 手写循环天花板（无 hooks/failover） | **已收口**（§9.43）：删 `run_agent_loop` 669 行 + `tui/subagent.rs`，`main.rs` 传完整 router/HookManager；`ToolCallResult` 事件补结果正文、6 路审批→`ApprovalDecision` 回灌、`CancellationToken` 替代 abort；`tui.rs` 5,529→4,800 行 |
| headless / rpc 第三套手写循环 + 空闲态 /compact 无 hooks | **已收口**（§9.44）：`headless.rs` 删循环改 `build_engine`+`run_turn` + `headless_adapter.rs` 事件泵（6 参签名/wire/TurnState 不变）；GUI 空闲态 /compact 与 core `step_compact_with` 补 PreCompact Gate / PostCompact Observer；`headless.rs` 984→733 行 |
| B0–B5 全量回头复查（重复 user 消息 / FSM 状态泄漏 / 注入层污染 / 取消令牌毒化 等） | **已修复 15 处**（§9.44，逐条见 `CHANGELOG.md` [1.0.566]）：P0 重复 user 消息（TUI+Server）、`iteration` 跨轮泄漏、system/fewshot 污染；P1 取消令牌毒化、事件泵提前终止、审批死键/覆盖、call_id 错配、取消硬杀；P2 Gate 谓词、`override_model`、health_check 探针、REPL 历史分叉、PreCompact Gate 等。均补回归测试，连续两次全量测试全绿 |
| TUI 旧版 Windows 控制台启动崩溃（输入 Y 后退出，legacy Windows API 报错） | **已修复**（§9.45）：crossterm 0.28 的 `Push/PopKeyboardEnhancementFlags` 在 Windows `execute_winapi()` 恒返回 `Unsupported`；`TerminalGuard::init()` 用 `execute!(...)?` 让它拖垮启动。改 `KBD_PUSH_ANSI`/`KBD_POP_ANSI` 原生序列 + `write_keyboard_ansi` best-effort，五处站点全部拆出必需 `execute!?`。本机 probe 复现/验证，3 项回归测试，CLI 456 通过 |

---

## 14. 复现与验证命令

```bash
# 基线
git -C D:/develop/sinocode log -1 --oneline
git -C D:/develop/pi rev-parse --short HEAD

# 双管线
grep -n "run_single\|process_tool_calls" crates/sinocode-core/src/agent/run_single.rs
grep -n "finalize_tool_call" crates/sinocode-core/src/agent/async_tools/impl_step.rs

# 信任真空
grep -rn "WorkspaceTrustManager" --include=*.rs crates gui/src-tauri/src

# 项目 hooks 自动加载
sed -n '108,145p' crates/sinocode-plugins/src/runtime.rs

# 压缩保留段降级
sed -n '2975,2999p' crates/sinocode-core/src/context/mod.rs

# CI 触发
sed -n '10,16p' .github/workflows/ci.yml

# 发布脚本
grep -n "Inv-Git add -A\|NoPrune" scripts/publish.ps1
```

---

**报告结束**。本报告只做分析与建议，未修改任何源码；所有行号以 2026-10-24 工作树与 Pi `36be9c612` 为准。

### 第三批复查结论（2026-11-09，TUI 后续路线）

**方法**：三路并行探查（P1 引擎接线、P2 会话树、P3 /find + OSC）逐项核实生产调用点与真实 API 签名，再按「能否薄接线（<~80 行、无签名手术）」分诊，不凭报告措辞动手。

**口径纠正（重要）**：上一批登记的 P1「TUI 无 hooks/failover/LLM 压缩，REPL/GUI 免费获得」经探针核实**不成立**——REPL 也**没有**调 `set_router`/`set_hook_manager`（`repl/setup.rs:234-259` 只 `AgentLoop::new`），只有 GUI 接了；core 的 `circuit_breaker` 是工具失败冷却而非 provider failover。故不能拿 REPL 当薄接线模板。

**本批落地**（§9.38–§9.41）：①**LLM 压缩薄接线**（`compact_conversation_direct` 无状态入口 + 确定性兜底 + ScriptedProvider 门控）；②**终端程序状态 OSC 9;4 / 7501**（纯映射 + 主循环单点 emit + 清理）；③**/find 交互式 overlay**（逐字实时重算 + 常驻 i/N + paste/mouse 护栏）；④**全屏会话树浏览器第一刀**（树形扁平化 + type-to-search + id 级光标保持）。`cargo test -p sinocode-cli --bins` **444 通过 / 0 失败**；全 workspace `--lib --bins` 全绿（cli 444 / core 2373+69+664 / tools 381 / models 256 / plugins 92 / sandbox 37 / evals 3）；fmt 干净；clippy 新增为零（仅剩历史 6 条）；体积棘轮 648 文件通过。

**明确重分类 / 后置**：
- **P1 引擎归一（单独立项，非薄接线）**：Hooks 的完整语义（Gate 型 deny/modify + 私有 `apply_*_patch`）与 failover（`ModelRouter` 需重写两个 inference helper 与模型解析链）都要求 TUI 委托 `sinocode_core::agent::AgentLoop`，不是局部插入。Observer-only 半接线会造出「项目 hooks 在 TUI 生效」的假象——刻意不做。
- **P2 会话树余项**：消息正文搜索/预览（N 次 `store.load` 建索引）、fork-at-message、rename/delete、分支摘要。
- **P3 余项**：`state=done` 短闪 + 能力探测、/find 子串级高亮与查询历史、EditorHost/StatusBar 组件层、REPL 非阻塞输入、会话 v2 B/C、真机投递矩阵。

### 引擎归一批次结论（2026-11-09，B0–B3）

**用户决策**：①先做 B0–B3，B4（TUI）/B5（headless）后续再做；②GUI 一次性调用全部纳入 Gate 管控；③保留 TUI 流式工具参数预览（新增 `ToolCallDelta` 事件而非接受降级）。完整实施状态见 §9.42。

**落地**：B0 core `EngineSpec`/`build_engine`/`fork_router` + `run_turn(&mut self)` + 事件/审批扩展 + 三个 gated 直连入口；B1 GUI 路由收编 + 一次性调用纳入 Gate（`gated_gui_chat`） + 探针 `gated_direct_chat` + e2e 补 hooks；B2 REPL 四处构造改 `build_engine`、`run_single`→`run_turn`、删 `process_via_simple_loop`、review/recap 走 gated；B3 Server 删手写循环、改 `build_engine`+`run_turn`+有状态 `SseAdapter` SSE 适配。

**P1 状态更新**：原先「TUI 委托 AgentLoop」的单项已拆为可分批的引擎归一；GUI/REPL/Server 三端**已收口**，TUI（B4）与 headless（B5）仍待做——这两端是「手写循环天花板」的最后残根。Observer-only 半接线依旧刻意不做（三端都走完整 `run_turn` FSM，不存在假象）。

### 引擎归一 B4 结论（2026-11-09，TUI 收口）

用户「先提交 B0–B3，然后继续 B4」后，B4 已实施：TUI 删除 669 行 `run_agent_loop` 与 `tui/subagent.rs`，改由 `tui/engine_adapter.rs`（约 970 行，含 8 项单测）委托 `build_engine` + `run_turn`；core 新增 `ToolCallResult` 事件补工具结果正文；`main.rs` 传完整 router + HookManager；审批 6 路映射、`CancellationToken` 取消、`queue_soft_interrupt` 插话、`MessagesSynced` 权威历史回灌与压缩归档全部落到适配层。四前端至此共用同一条 `run_turn` FSM。

**仅剩 B5**：`headless.rs:186` 的独立手写循环 + GUI 空闲态 `/compact` 的压缩引擎 hook 注入。完整实施状态见 §9.43 与 `CHANGELOG.md` [1.0.567]。

### 引擎归一 B5 + 全量复查结论（2026-11-09，收口 + 发版前）

用户「开始 B5，完成后把 B0–B5 再全部回头检查一遍，确保没有 bug，然后发布」后：B5 收口 headless/rpc 委托与 GUI 空闲态 /compact hooks（§9.44）；随后对 `e28e8ab8`（B0–B3）、`cd7492a5`（B4）与 B5 工作树做逐 hunk 评审 + 三路并行缺陷审计，**修复 15 处缺陷**（P0：TUI/Server 每轮重复 user 消息、`run_turn` 复用实例 FSM 护栏跨轮泄漏、core 注入层污染会话历史；P1：取消令牌毒化、事件泵提前终止、审批死键/覆盖、call_id 错配、取消硬杀；P2：Gate 谓词、`override_model` 联动、health_check 探针、REPL 历史分叉、PreCompact Gate 等）。全部补回归测试，`cargo test --workspace --lib --bins` 连续两次全绿、fmt/clippy/棘轮全过。

**判定**：五条执行路径 + rpc 至此全部共用 `build_engine` + `run_turn`；「四前端不共用同一条循环」彻底失效。三批 CHANGELOG 章节合并为单一 `[1.0.566]` 发版段。完整清单见 §9.44 与 `CHANGELOG.md` [1.0.566]。

### TUI 旧版 Windows 启动崩溃热修（2026-11-10，v1.0.567）

v1.0.566 发布后用户报告 TUI 启动按 `Y` 后异常退出（`Keyboard progressive enhancement not implemented for the legacy Windows API.`）。本机 probe 复现确认：crossterm 0.28 的 `Push/PopKeyboardEnhancementFlags` 在 Windows `execute_winapi()` 恒返回 `Unsupported`，`TerminalGuard::init()` 的 `execute!(...)?` 让可选增强拖垮启动（缺陷源自 v1.0.565 的 Shift+Enter kitty 协议协商，与引擎归一无关）。修复：原生 ANSI 序列 + best-effort 写入，五处站点拆出必需 `execute!?`；3 项回归测试、CLI 456 通过、全 workspace 全绿。详见 §9.45 与 `CHANGELOG.md` [1.0.567]。

### 第四批：对照 pi 找差距并执行（2026-11-12，§9.49–§9.52）

**方法**：先读本项目既有三份对标文档（`pi-gap-analysis-2026-10.md`、本报告、
`tui-pi-improvement-plan.md`）确认已落地项，避免重复提议；再三路并行核查
（pi 侧 2026-10-20→HEAD 增量 / 本项目工程门禁现状 / 会话与 MCP 能力现状），
判定仍只认一条尺子——**生产路径有没有调用点**。用户选定四档全做 + 完整质量门。

**最重要发现：上一轮对标引入的回归（§9.49）**。§9-6「MCP 工具名注册期去歧义」
落地时只验证了「重名会加后缀」，没验证「加了后缀还能调用」，也没覆盖刷新路径：

- 已展开服务器每次刷新，整批工具逐个命中重名分支 → 每个工具多一个
  `mcp__srv__tool__{hash}` 幽灵副本（红测试实测输出已留档 CHANGELOG）。
- 执行器按 `splitn(3,"__")` 取 `parts[2]`，把 `tool__{hash}` 当远端工具名发出去 →
  远端无此工具，调用必失败；后缀哈希只用注册名做输入，真冲突时两个工具还会撞同一后缀。
- 该特性此前**零测试**。修法：`Tool.mcp_remote_name` 成为远端调用唯一权威，
  身份判定改为「注册名 + 远端名」，两条注册路径统一走一处判定。

**教训（与 §2「移植未接线」同源，但方向相反）**：这次不是「写了没接线」，而是
**「接线了但没验证下游能不能用」**。去重发生在注册侧，路由发生在执行侧，两侧对
「工具名」的契约不一致。凡是改标识符编码的特性，必须同时钉住**解码侧**的测试。

**其余三档**：
- §9.50 参数 coerce（对标 Pi `schema/src/coerce.ts`）：补齐类型容错，含一条安全护栏
  ——路径类参数不做单值→数组包装，否则审批/沙箱的 `as_str` 提取看不到目标。
- §9.51 跨会话检索接线：`session_search.rs` 从「只有清理钩子」到三端可用
  （CLI `session search` / TUI `/recall` / GUI `search_sessions` 并集语义召回）。
  嵌入是本地 TF-IDF+哈希，索引是进程内内存态——这两条边界写进模块头部，不夸大成
  「持久化 RAG」。真实数据冒烟：索引 95 个会话 / 5631 条消息，命中相关。
- §9.52 工程门禁：前端 typecheck（含测试文件）+ vitest 进 CI 与发布预检、`npm ci`、
  产物 SHA256、体积棘轮接线、evals JSON 落盘。接上 typecheck 后暴露 42 个存量类型错
  （含 2 处**产品类型比实现窄**、1 处事件名拼错导致断言从未命中），本轮全部修掉。

**本轮明确不做（如实登记，非遗漏）**：
- Pi `codemode`：本项目 `script` 沙箱已是等价能力，不重复造。**（此条登记口径有误，
  见下方第五批审计：能力确实早已落地，但「等价」只成立于机制层面，审批链/store 语义
  有真差距，且当时未做落地质量核查。）**
- Pi `durable` suspendable work（signals / parked tools / gates）：依赖 Chord 事件溯源
  存储与 Durable Object 休眠底座，Rust CLI 无此底座，照搬是范畴错误。
- Pi 自建 `pi-schema`：那是 JS/CSP/TypeBox 依赖问题，本项目用 `jsonschema` crate 即可，
  只借它的 coerce 规则集与错误文本形态。
- Pi prompt cache warming（idle 档 + 经济性阈值）：真实差距，但会主动花 token 续缓存，
  属产品与成本决策，需用户确认后再立项。
- Pi Anthropic message threads（服务端续话只发增量）、`additional_tools` 增量声明保缓存：
  真实差距，涉及 provider 协议层，单独立项。
- MCP OAuth：Pi 已抽成共享包（OAuth 11 文件 2172 行，两半式 sign-in + CIMD）。
  本项目仍缺，维持「先确认真实用户需求」的挂起判定（`docs/mcp-oauth-assessment.md`）。
- `cargo deny`/`--locked`、前端 eslint、evals JSON 的 CI 基线自动比对。
- 会话按消息分叉（fork-at-message）、`Session::branch()` 分支摘要接线（仍只有测试在调）。

**本轮顺带发现（两项已于同批 §9.53 修掉，第三项是本批自己引入的）**：
- `gui/src/utils/sessionExport.ts` 用 `Object.keys(item.tool_args)` 判空后
  `JSON.stringify`。`tool_args` 为 JSON 字符串时（运行时早已支持该形态，本轮把类型
  放宽后在类型系统里也可见），`Object.keys("...")` 返回字符下标数组 → 判空通过 →
  `JSON.stringify` 把字符串**二次编码**，导出的 Markdown/HTML 里工具参数变成一行
  转义串而非格式化对象。**已修**：导出 `chatTransformers.ts` 的 `toolArgsObject`，
  导出路径新增 `formatToolArgs` 复用（与卡片渲染同一口径），+5 测试。
- 路径审批提取只认字符串（`PATH_ARG_KEYS` + `as_str`），**数组形态的路径参数从来
  不被检查**——这是本轮 coerce 护栏绕开的存量缺口，不是本轮引入。**已修**：新增唯一
  提取器 `ToolExecutor::path_arg_values`（两形态都认），四个提取点全部改走它
  （`permission_rejection` 的路径安全循环与沙箱外循环、`approval.rs::path_grant_target`、
  core `hooks_sandbox.rs::build_operation_request`），+4 测试。详见 §9.53。
- **跨会话索引无容量上限（§9.51 自己引入）**：落盘钩子对每个被保存的会话都建索引，
  长驻进程只增不减；启动期一次性维护（§9.48 标题回填、超大历史压缩）走同一个
  `save_data` 入口，批量绕过 `DEFAULT_WARM_SESSIONS = 100` 的预热门槛。**已修**：
  `MAX_INDEXED_SESSIONS = 150` + 按写入顺序淘汰，+3 测试（其中一项当场抓出实现的
  重复计数 bug）。详见 §9.53。

**验证**：见 `CHANGELOG.md` [1.0.570] 验证段（全 workspace 测试全绿、clippy 新增为零、
前端 typecheck 42→0、vitest 463 通过、体积棘轮 653 文件 0 超限、evals 12 例全绿）。

---

### 第五批：`script`（Pi codemode 等价能力）落地质量审计（2026-11-12）

**缘起**：第四批把 Pi `codemode` 登记为「明确不做——本项目 `script` 沙箱已是等价能力」。
用户指出该能力**早已实现**、只是后来失去跟踪，要求认真核查当时做得如何。本节是只读
审计（未改代码），尺子仍是「生产路径有没有调用点」，并额外追问**接线之后语义对不对**
——这正是 §9.49 幽灵工具事故的教训方向。

**一句话结论**：**已真实接线、可用，但不是 production-quality**。核心机制（两阶段/
多趟求值、双额度、总预算、递归防护、store 提交语义）都有生产调用路径且实现正确；
但**审批链在脚本内是断的**、**子代理白名单在并发下失效**、**store 是全局单文件而非
会话级**。三条都可举证，不是后置项。

> **处置状态（2026-11-12 同批）**：S1 / S2 / S3 **已修**，见 `CHANGELOG.md` §9.54。
> S1 先补红测试实证（修复前实测把文件写了出来）再修；S2 另查出一处活的功能缺陷
> （`None` 分支不可达 → General 子代理的脚本被误收窄成「只能用黑板」）；
> S3 只做到**项目级**隔离，**会话级仍未实现**（需把会话身份带进执行器）。
>
> **S4–S8 亦已修**（同日后续批次，见 `CHANGELOG.md` §9.55）：S4 把总 deadline 注入
> `ScriptTools`，`grep_lines` 逐行自查并回报 `timed_out`（做了变异测试确认用例真红）；
> S5 补上 headless（含 rpc）与 server 两处入口；S6 删掉 `full_path` 死字段并把截断
> 文案改成如实描述；S7 新增跨趟累计额度 `max_total_operations`；S8 更正文档矛盾并
> 删除 3 个零调用者函数。**仍未修**的是下面「与 pi 的实质差距」四项（声明生成、
> Did-you-mean 守卫、store 写回会话事件流、嵌套走完整 agent 管线）。
> 下文保留审计当时的原始描述与锚点，作为缺陷记录；已修项的锚点可能已位移。

#### 已交付且接线（写入侧 → 消费侧）

| 能力 | 写入侧 | 消费侧（关键） |
|---|---|---|
| 注册 | `registry/mod.rs:1486` `register(build_tool().with_deferred())` | `impl_core.rs` 的 `take_deferred` 按名自动装载 |
| 模型可见 | `registry/mod.rs` 的 `deferred_tools_section` | `agent/mcp_tools.rs` → Tier1；`agent/construct.rs` 并入 available_tools |
| dispatch | `executor/format_helpers.rs:352` `"script" => host::execute_script` | 五前端全经 `build_engine`（GUI/REPL/TUI/headless/server） |
| Pi 式双额度 | `impl_core.rs:859` `execute_for_script` → `SCRIPT_FULL_RESULT.scope(true, …)` | `executor/mod.rs:165` 读该标记；`read_file.rs` 真读 |
| 同一执行入口 | `host.rs:645/688` | `execute_inner` 内 Plan Mode / deny / 路径沙箱 / 命令白名单全走 |
| Doom Loop 豁免 | `host.rs:634` `in_script_batch_scope` | `impl_core.rs:1012` `!is_user_approved && !in_script_batch()` |
| 递归双防护 | `host.rs:182-196`（task-local，构造 future 前判定）+ 白名单 | 同处即消费 |
| 总时间预算 | `host.rs:221` deadline | `run_pass(window)`、`run_pending_calls` 各调用点 |
| 资源上限 | `engine.rs:156` `set_max_operations` + `on_progress` | 每次 `ScriptEngine::new` 生效 |
| store 仅成功提交 | `host.rs:332-347`（排在所有失败 return 之后） | `store.rs:217` `commit` 先试算再落地；原子写；损坏降级 |
| 持久化接线 | — | CLI `runtime.rs:134`、GUI `state.rs:358`、headless `headless.rs:616`（rpc 复用）、server `main.rs:234`（S5 已补齐；并行子代理入口故意不接） |

测试实测 **123 个通过 / 0 失败**（`cargo test -p sinocode-tools --lib -- script::`）：
host 54 / bridge 24 / store 23 / engine 22。`host_tests.rs` 有真跑
`ex.execute("script", …)` 并断言成功的端到端用例，不是「字段填了就算」。

#### 真实缺陷（按严重度，逐条读码核实）

**S1 审批链在脚本内断裂（`README.md:17/69`、`docs/plan-script-tool.md:137`（§4.4）
声称「与模型直调完全相同的权限/审批链」不成立）——已修，§9.54**

审批是**前端在 execute 之前**做的：`step_decide.rs:1266-1271` 按权限模式阈值
（`approval_threshold`）决定是否发 `ApprovalRequired`。执行器内对 `Ask` 只能返回错误
（`impl_core.rs:1182-1192`），而 `host.rs:654-658 / 694-696` 把该 `Err` **吞成字符串**
塞进脚本结果。双向后果：

- `run_command`（High → `types.rs:280` `requires_approval = true`）在默认模式下脚本内
  **必然失败**，且错误文案谎称「子代理/后台路径」——真实原因是脚本内没有审批通道。
- `write_file`/`edit_file`（Medium → `requires_approval = false`）在 `strict` 或
  `auto_approve_low_risk = false`（阈值收紧到 Medium）下，直调要审批、**脚本内不审批
  直接执行**：执行器 `approval.rs:114-123` 只看 `requires_approval`，不看前端阈值，
  于是返回 Allow。这是**真实审批绕过**，不是「失败」。
- **零覆盖**：`host_tests.rs:88` 的 `ctx()` 恒 `skip_approval: true`，所有 host 用例都
  跑在「审批已关」的世界里，S1 不可能被现有测试发现。
- pi 对照：`extensions/codemode` 的嵌套调用走 `ctx.executeTool`，审批/hook 全在。

**S2 `caller_tool_allowlist` 只写不清 + 并行共享 Arc——已修，§9.54**

`subagent/impl_loop.rs:948-969` 在执行 `script` 前把本子代理白名单写进共享
`ToolContext`；**全仓无任何复位点**（其余出现处都是 `Default::default()` 初始化）。
`impl_execute.rs:557` 并行 worker 是 `Arc` 克隆（注释明写「共享同一个 executor」）。
于是只读子代理的 `Some(list)` 可被兄弟代理的 `None` 覆盖 → v1.0.437 的隔离在并发下
失效；反之主代理后续 `script` 会被残留白名单静默收窄。

**修复时另查出一处活的功能缺陷（审计当时未发现）**：旧代码判空判的是**追加黑板
工具之后**的 `effective`（恒非空），`None` 分支永远不可达。于是 `allowed_tools: None`
的 **General 子代理**（`impl_status.rs:139`「通用子代理，可以读取文件、修改代码、
执行命令」）其脚本被收窄成「只能用 `blackboard_read`/`blackboard_write`」——与注释
声称的「None 意为不限制」正好相反。这是 S2 的镜像：一边隔离失效，一边过度收窄。

**S3 store 是全局单文件，不是会话级——部分已修（项目级），§9.54**

`store.rs:55/123` → `~/.sinocode/script_store.json`，无 session/project 维度；GUI 只有
一个 `AppState.executor`。`README.md:81-83` 与 `docs/plan-script-tool.md:49/144`（§4.5）
承诺「会话级 + 分支隔离」，实际跨会话跨项目共享，多进程 `commit` 整表覆盖互相清空。
pi 把 `storeWrites` 交回调用方写会话事件流。

**S4 看门狗只停等待、不停线程——已修，§9.55**

`host.rs:485` 超时后 `JoinHandle` 被 drop，`spawn_blocking` 任务与内层 16MiB 线程
（`host.rs:446-481`）继续跑。`host.rs:484` 注释「避免占死 blocking 线程」与事实不符
（错误文案「已中止等待」倒是如实）。放大因素：`grep_lines` 的 `scan_lines_blocking`
（`write_edit.rs:925-984`）**只有 `max_lines` 上限、无时间预算**，宿主 IO 期间
`on_progress` 不触发 → 可远超总预算，反复超时则线程堆积。

> **修法**：线程无法强杀，故让宿主侧长耗时操作**自己看表**。新增
> `ScriptTools::with_deadline`，宿主把整次调用的 deadline 传进去；`grep_lines`
> 的扫描回调逐行 `expired()` 自查，超时即 `return false` 提前退出，并在返回 map
> 里新增 `timed_out`（与行数上限导致的 `stopped_early` 分开报，否则模型会把部分
> 统计当总数）。`host.rs:484` 的注释改为如实说明「只放弃等待」。
> **验证**：用**已过期**的 deadline 构造确定性用例（不依赖机器快慢），并做变异
> 测试——把 `expired()` 改成恒 `false`，用例确实变红。

**S5 持久化只接了 2/5 入口——已修，§9.55**

headless 自建 executor、server、`rpc_mode`、`provider_factory` 均未调
`enable_script_store_persistence`（全仓只有 `runtime.rs:134` 与 `state.rs:356`）→
这些入口纯内存，`README.md:83`「进程重启后仍可继续」不成立。

> **修复时更正（审计当时的入口清单有误）**：逐个核对后，`rpc_mode.rs:447` 与
> `server/main.rs:659` 都在 `#[cfg(test)]` 里，是**测试夹具不是应用入口**；
> rpc 的真实入口是 `AgentCore::assemble`（`headless.rs`），与 headless 共用
> executor 构造。`provider_factory` 只服务 `subagent_worker`（短命并行 worker）。
> 故真正未接线的应用入口是 **headless（含 rpc）与 server 两处**，不是「3/5 未接」。
>
> **修法**：这两处补调 `enable_script_store_persistence()`。`provider_factory` /
> `subagent_worker` **故意不接**——多个并行 worker 共享同一项目文件会整表写回互相
> 清空，比纯内存更糟。测试夹具同样不接（会污染开发者真实 store）。

**S6 「超限落盘回路径」从未实现，且给模型假承诺——已修，§9.55**

`engine.rs:122/133` 的 `full_path` 全仓只有 `None` 赋值（`bridge.rs:960/978`，
`engine_tests.rs:246` 还钉住了 `is_none()`）；`engine.rs:333` 的截断文案却输出
「完整内容可用 read_tool_result 读取」，而 agent 存进 store 的就是已截断的 `content`
→ 读回来还是同一份截断文本。

> **修法**：删掉两个 `full_path` 字段与两处 `None` 赋值、去掉那条 `is_none()` 断言；
> 文案改为「省略 N 字节；超出输出预算，中间内容已丢弃」；`finalize_output` 的文档
> 写明与 pi 的差异（pi 落盘、本实现不落盘）；工具描述补一句「请在脚本内先聚合再输出」。
> 保留 `MARKER_OVERHEAD = 32` 不动——调大会让小额度场景退化成纯截断，
> 破坏既有 head/tail 用例（`max_output_bytes: 200` 要求首尾都保留）。

**S7 资源预算每趟重置——已修，§9.55**

`host.rs:452` 每趟新建 Engine，`max_operations = 1_000_000`（`engine.rs:89`）是**每趟**
额度，`MAX_PASSES = READ_ALL_MAX_PAGES + 1 = 33`（`host.rs:97`、`bridge.rs:647`）→
最坏 3300 万操作，只有总时间兜底。

> **修法**：`ScriptLimits` 新增 `max_total_operations`（默认 800 万 = 8 趟量）与
> `ops_used: Arc<AtomicU64>`。`Clone` 共享计数器，宿主每趟 `limits.clone()` 即自动
> 累计；`on_progress` 用 `last.swap(ops)` 求增量（rhai 每趟从 0 重计数，故
> `ops < prev` 时增量取 `ops`），超总量返回新 token，映射成
> `ScriptError::OperationLimit(总量)`。顺带把 `Timeout(0)` / `OperationLimit(0)`
> 这两个「上限 0」的误导文案改成真实上限。
> **验证**：自校准用例——先实测单趟用量，再把总预算设成「1.5 趟」，
> 第一趟必过、第二趟必挂；若额度仍是每趟独立，第二趟不会被拦。

**S8 文档/代码矛盾 + 零调用者 API（低）——已修，§9.55**

`engine.rs:12` 仍写「编译期错误」（求值期才失败）；`bridge.rs` 模块头仍写 `tools.call`。
死 API：`engine.rs` 的 `into_engine`/`eval`/`validate`/`duration_ms`、`bridge.rs` 的
`bridge_error`。

> **修复时更正（死 API 清单有误）**：`eval` 有 **12 处**测试调用、`validate` 有
> **2 处**（`engine_tests.rs`），它们是测试专用入口，删掉等于削掉沙箱封闭性与
> 资源上限的覆盖。真正零调用者的只有 `into_engine` / `duration_ms` / `bridge_error`
> 三个，已删除（含 `script/mod.rs` 对 `duration_ms` 的再导出）。
> 另更正：`tools.call` → `tools.invoke`（含一条**模型可见**的错误文案）、
> `tools.read_lines` → `tools.grep_lines`（该 API 从未存在）。

#### 与 pi codemode 的实质差距（与语言无关，Rust 同样该做）

1. 嵌套调用走完整 agent 管线（S1）。
2. store 写回会话事件流（S3）。
3. **声明生成**：pi `declarations.ts` 从 JSON Schema 渲染类型化签名 + 样例；SinoCode
   只有一段手写 `code_desc`，脚本作者不知道各工具参数名/返回形状——这是 args 写错的主因。
4. **「Did you mean」守卫**：pi `prelude-source.ts` 有近似名建议；SinoCode `host.rs:574`
   只回「不可用（不存在，或未对模型公开）」，而 executor 侧本就有
   `format_tool_suggestion`（`args_truncate.rs:1135`，`impl_core.rs:1153/1346` 与
   `step_decide.rs:1023` 都在用）却没在脚本路径复用。

**架构差异，不算缺陷**：结构化返回（pi `structuredContent` vs SinoCode 一律 `String`）
——Rust 侧 `ToolExecutionResult` 无该字段。**不重要**：ToolExposure
（`direct`/`deferred`/`model-only`）——SinoCode 的 `deferred` + `hidden_from_llm` +
硬禁自递归已覆盖同等语义。QuickJS/worker/remote、`image()`、`models.*`、grammar 采样
属 JS 架构或产品范围外。

#### 明确后置项（文档已记录，非缺陷）

- `read_all` 对 ≫1MiB 文件丢中间内容：已用 `clipped` 显式暴露并指引 `grep_lines`。
- 性能断言删除、改确定性顺序验证。
- 裸 `text(...)` 不支持，理由已固化在 `bridge.rs`。
- **漏项**：`docs/plan-script-tool.md:109`（§4.2）列的 `ALL_TOOLS()` 未实现——脚本
  无法自省可用工具（该条当时未标为后置，全仓零实现）。

#### 审计未核实（不写成结论）

- S2 的并发覆盖只做了静态路径确认（共享 Arc + 无复位点），**未运行时复现**。
- 真实模型端到端调用成功率与 token 收益**无实测数据**。
- 未逐行核对 host 全部 54 个用例的断言强度；`docs/plan-script-tool.md` 自述曾有 3 个
  「无效测试」，是否还有同类残留未做变异验证。
- S1 的「绕过」在审计当时是读码推断（`requires_approval` 与前端阈值两套判据）；
  **修复时已按 §9.49 的教训先补红测试实证**——`skip_approval: false` + `strict` +
  已批准 script，修复前实测输出 `success: true` 且文件真被写出（证据留档 §9.54）。

#### 教训

第四批把「等价能力已存在」当成「无需再看」，是**登记口径**的错误：能力存在 ≠ 语义
等价 ≠ 落地质量合格。凡对标结论写「已有等价能力，不做」，必须附**当时的质量核查
证据**（尤其是审批/隔离这类安全语义），否则就是把一个未审计的模块当成已完成的结论
写进报告——用户失去跟踪的正是这一段。
