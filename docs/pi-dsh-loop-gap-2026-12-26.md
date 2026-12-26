# 主循环对标分析（Pi / DSH → SinoCode，2026-12-26）

> 基于 2026-12-26 源码快照。Pi：`D:\develop\pi\packages\agent\src\agent-loop.ts`（主循环）；
> DSH：`D:\develop\sinocode-ref\deepseek-harness\packages\core\agent-loop\src\`（agent.ts / inbox.ts）
> 与 `packages\core\session\src\repair.ts`。本文只记录**本轮核实过的差异**：
> 两个真实缺陷已修复（v1.0.691），其余候选逐项排除并给出依据，防止重复立项。
> 压缩能力的对标文档已按 2026-12-05 决策移出仓库（本地 `docs/compaction-benchmark-pi-dsh.md` 保留备查，不入库）。

## 一、已修复缺陷 1：PrepareRequest Gate 在路由主路径整体旁路（对照 Pi）

### 双侧证据

- Pi：`agent-loop.ts:228-250` 每次推理前调用 `config.prepareRequest`，可改写
  `context` / `model` / `thinkingLevel`，随后 `streamAssistantResponse` 使用改写后的
  配置。钩子对**所有**推理路径生效，不区分直连/路由。
- SinoCode（修复前）：`PrepareRequest` Gate（`agent/hooks_sandbox.rs:125`
  `prepare_request_decision`）只在两处触发——直连分支 `step_infer_with_provider`
  与子代理单轮 `run_single.rs:396`。**GUI/TUI 生产路径装有 router，走的是
  `step_infer` 路由分支**，该分支从不调用此钩子：装了 PrepareRequest 的插件在
  主路径上拒绝/改写 model/temperature/max_tokens/system/注入 additional_context
  全部静默旁路。
- 加重因素：`route_and_chat`（`sinocode-models/src/router.rs:1600`）与
  `route_and_chat_stream`（`router.rs:2020`）会用路由结果**覆盖 `request.model`**，
  即便补上钩子，模型改写也会被路由覆盖掉，必须走定向链路。

### 修复（生产接线）

| 接线点 | 位置 |
|---|---|
| 路由分支 Gate（Denied → `CoreError::HookGateDenied`，上层 `run_loop.rs:1343` 干净收尾） | `agent/step_infer.rs:452` |
| Proceed 应用改写 + 本轮动态上下文（只进本轮请求副本，不落历史） | `agent/step_infer.rs:460` |
| 模型改写检测（对比路由选定模型），改写时走定向链路 | `agent/step_infer.rs:472-478`、`:519-520`（流式）、`:543-544`（非流式回退） |
| 定向流式 `try_model_stream_inference`（`router.chat_stream_for_model`，观测方法名 `chat_stream_for_model`） | `agent/stream_inference.rs:349` |
| 定向非流式 `try_model_non_stream_inference`（`router.chat_for_model`） | `agent/stream_inference.rs:408` |
| 共享非流式解析 `parse_non_stream_response`（从 `try_route_non_stream_inference` 提取，语义不变） | `agent/stream_inference.rs:455` |

定向链路与子代理同链路（显式 `provider/` 前缀解析 + 认领候选 + 冷却/兜底，
`router.rs:381` / `:544`）；**不动 `router.user_override` / 粘性路由**——那是用户
会话级选择，PrepareRequest 的契约是请求级。

### 回归与契约

- `agent/tests/part2.rs`：`test_prepare_request_gate_denies_router_branch`、
  `test_prepare_request_gate_patch_reaches_router_request`（temperature/max_tokens/
  system/additional_context 送达 wire 且历史不混入钩子片段）、
  `test_prepare_request_model_override_reaches_provider_via_router`（改写模型送达
  provider，`router.user_override` 保持 None）。
- `scripts/check-wiring.ps1`：`prepare-request-router-gate`（needle
  `self.prepare_request_decision()`，minHits=3）、`prepare-request-model-directed`
  （needle `try_model_stream_inference`，minHits=2）。
- 观测钩子（ProviderRequest/Response）在定向链路同样成对触发，方法名可区分路由/定向。

## 二、已修复缺陷 2：不可恢复结果的占位引导盲目重试（对照 DSH）

### 双侧证据

- DSH：`repair.ts:32-36` `CLOSER_TEXT.interrupted` 区分两种事实——
  `notStarted`（TOOL_NOT_STARTED：未开始执行，可直接重试）与
  `started`（TOOL_OUTCOME_UNKNOWN：已记录开始但结果未持久化，**结果未知**，
  "retry only if read-only or idempotent; if side effects, first verify external
  state or ask the user. Do not retry blindly"）。
- SinoCode（修复前）：`agent/step_infer.rs` `repair_unpaired_tool_calls` 第 3 步
  占位文案是「若任务需要，请用相同或更完整的参数重新调用」——对**可能已执行
  但结果未落盘**的副作用工具（写入/删除/发送/执行命令）引导盲目重试，会造成
  双重副作用。SinoCode 无 call-start 持久记录，无法区分 notStarted/started，
  统一按保守口径（结果未知）是唯一安全选择。

### 修复（生产接线）

| 改动 | 位置 |
|---|---|
| 占位改为「结果未知」保守口径：只读/幂等可直接重试；副作用先核实外部状态或询问用户，切勿盲目重试；保留 `read_tool_result` 取回指引 | `agent/step_infer.rs:264` |
| 恢复通道从 `get_result`（仅内存）改为 `read_result`（内存 miss 回读落盘 spill，`tool_result_store.rs:170`）：超单条上限的大结果只落盘不进内存，旧通道会把可无损取回的真实结果误换成占位 | `agent/step_infer.rs:247` |

约束：占位前缀 `[工具调用结果缺失` 是低产出守卫的识别锚点
（`agent/heuristics.rs:2255` `tool_result_is_informative`），**必须保留**，已保留。

### 回归

- `agent/tests/part1.rs`：`test_repair_placeholder_warns_against_blind_retry`
  （前缀锚点 + 结果未知 + 只读/幂等例外 + 副作用禁盲目重试 + read_tool_result
  指引 + 不被守卫当有效信息）、`test_repair_restores_oversize_result_from_spill`
  （超大结果内存 miss 时从落盘副本完整恢复，不走占位）。

## 三、已排除项（等价或有意设计，勿重复立项）

| 候选 | 结论 | 依据 |
|---|---|---|
| DSH inbox claim / returnClaims / restoreInterrupted（`agent-loop/src/inbox.ts:73-106`） | 等价：软中断 in-flight 结算 + 崩溃恢复 | `soft_interrupt.rs:261` `settle_taken`（acked 移除 / requeue 回队）、`:382` `restore_persisted_soft_interrupts`；持久化快照 = 队列 ∪ in-flight（`:74-80`） |
| DSH `AssistantStreamAttempt.interruptedBlocks`（`agent.ts:516`，中断保留已产出块） | 等价：`collect_stream` 取消/中断分支 break 不丢弃已收集 content | `agent/stream_inference.rs:526` 起的取消分支 |
| Pi `stopReason === "length"` 时整批 fail 截断工具调用（`agent-loop.ts:275-281`） | 等价：截断 finish_reason 丢弃无效工具调用 + 截断留痕/自动续写 | `agent/step_infer.rs:1437` `is_truncated_finish_reason` 一线（v1.0.511 事故记录） |
| Pi `declareToolChanges`（工具增删向模型声明，`agent-loop.ts:220`） | 有意不做：Tier1 前缀字节稳定保 prompt cache（AGENTS.md §6）；MCP 连接成功已有系统提示 | `agent/tool_execution.rs:1650`；`<deferred_tools>` 静态索引同决策 |
| Pi `finishTurn` 在 error/aborted 轮也调用（`agent-loop.ts:261`） | 次要候选，暂不立项：错误轮无 toolResults、快照仅含失败消息，现有错误收尾（Warning+Done+Idle）已覆盖用户可见语义；要接需先定义错误轮 PrepareNextTurn 的输入契约 | `run_loop.rs:1343` 一线 |
| max-tokens sticky / wakeRequested / runMaintenance / request 变更日志 | 无对应缺口：无 turn 终态分类需求 / 软中断轮次边界已对齐 / cache_tracker 已有 | 前轮核实结论，见 CHANGELOG 对标记录 |
| 崩溃后小结果不可恢复（store 小结果不落盘） | 有意设计：小结果重取成本低，全部落盘让每次工具调用多一次写（`tool_result_store.rs:206` 注释）；占位文案修复后模型有安全的重试决策依据 | `store_result` 只对 ≥8KB 淘汰条目与 >1MB 条目落盘 |

## 四、验证

v1.0.691 发版前按 AGENTS.md §2 完整序列执行（靶向 → core 全量 → workspace 全量
+ clippy 双 feature + mcp_conformance + check-wiring + metadata --locked + gui
typecheck/vitest/e2e + preflight 含 WSL Linux clippy），结果见 CHANGELOG
`[1.0.691]` 段。
