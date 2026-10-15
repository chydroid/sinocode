# 实施方案：真异步 tool result（后台工具结果回填）

> 目标：让主流程**不再被最慢的工具/子代理阻塞**，并且**谁先完成谁的结果先进入模型上下文**。
> 状态：**已实施**（Phase 0~4 全部落地，见 v1.0.446 CHANGELOG）。
> v1.0.447 又对其做了逐行复查并修掉 6 处问题（放弃/完成竞态、收尾覆盖面、
> 重入语义、事件通道丢包等），**设计不变、实现以 v1.0.447 为准**。
> 本文保留作为设计说明。

---

## 一、问题现状（为什么现在不行）

1. **整批阻塞**：`run_subagents_parallel` 在 `execute_subagents_parallel_tool`
   （`agent.rs:20821`）里 `await execute_parallel_with_router(...)` 直到**全部**子代理结束
   才返回。2026-10-08 会话实测 `duration_ms = 299908`（主流程冻结 5 分钟，期间 UI 只有
   `SubagentProgress` 事件、模型侧什么都拿不到）。
2. **结果到不了模型**：上一版把每份结论写进了 `tool_result_store`（键=子代理 UUID），
   靠模型主动 `read_tool_result` 取回；模型常常不知道去取，结论白白浪费。
   单项结论完成得再早，也要等整批结束才开始被消费。
3. **后台命令的结果彻底丢失**（既有缺陷）：`run_command` 转入后台后只有 GUI
   `Warning` 事件；**注册表里已无任何可供模型查询后台输出的工具**
   （v1.0.439 移除了 `check_command` / `list_background_commands`），
   模型对后台命令的成败一无所知。

## 二、协议约束与破解思路

OpenAI 兼容协议下：

- 一次 `tool_call` 的结果只能是**一条** `role=tool` 消息；
- assistant 发出 `tool_calls` 后，**每个 id 都必须有对应 tool 消息**，否则 API 400。

所以「边跑边往模型里塞多条结果」不可行，但**消息内容是我们可以就地改写的**：

> **占位 + 回填**：工具先返回「已转入后台」的占位 tool_result，主循环立刻继续
> （模型可以去做别的事）；后台任务完成时，AgentLoop **把同一条 tool_result 的内容
> 就地替换成真实结果**，并刷新用户 runs 的活动时间戳 + 注入一条极短提醒。
> 下一次请求自然带上完整结果。

这样在**不触碰 provider 协议**的前提下，得到「结果一好就进上下文」的效果。

## 三、总体架构

```
模型 tool_call ──► 工具执行 ──► ToolExecutionResult{ async_pending: Some(..) }
                                    │  content = 占位说明
                                    ▼
                     finalize_tool_call: push tool_result(占位)
                                        发 ToolExecuted(占位)
                                        暂不发 ToolCallFinished（卡片保持运行中）
                                    ▼
                     AgentLoop.async_tools 登记 oneshot::Receiver
                                    │
                     主循环 │       │ 轮询（每次迭代顶部，try_recv，非阻塞）
                            ▼       ▼
                       模型继续干活   后台任务完成
                                    ▼
            messages 中该 tool_call_id 的 tool_result 内容就地替换
            + 写 tool_result_store + 发 ToolCallFinished/ToolExecuted(真实结果)
            + token 回流 + 注入一条提醒到下一轮 prompt
                                    ▼
            到 Responding 收尾时仍有未完成 → 有界等待（到 deadline 为止），
            有结果则注入提醒并回到 BuildingPrompt 继续，绝不静默丢弃
```

## 四、分阶段实施

### Phase 0 — 类型基础设施（`sinocode-tools`）

`crates/sinocode-tools/src/types.rs`

- 新增 `AsyncPending { task_id, label, max_wait_secs }`，`Debug/Clone/Serialize/Deserialize`；
- `ToolExecutionResult` 增加字段
  `#[serde(default, skip_serializing_if = "Option::is_none")] pub async_pending: Option<AsyncPending>`；
- 同步 4~5 处构造点（当前全仓 literal 构造仅 5 处，代价极小）；
- 增加 builder `with_async_pending(...)`。

### Phase 1 — AgentLoop 异步登记表（`sinocode-core` 新文件 `async_tool.rs`）

```rust
pub struct AsyncToolOutcome { success, content, error, elapsed_ms, input_tokens, output_tokens }
pub struct AsyncToolTask { call_id, tool_name, label, started_at, deadline, rx: oneshot::Receiver<..> }
```

- `AsyncToolTask::try_collect()`：`try_recv`，未完成返回 `None`。
- `AgentLoop` 新字段：`async_tools: Vec<AsyncToolTask>`、`async_nudges: Vec<String>`。
- `AgentLoop::register_async_tool(...)`：内部 `tokio::spawn` 包装任意 `Future<Output = AsyncToolOutcome>`。
- `AgentLoop::poll_async_tools()`（非阻塞，每次迭代顶部调用）：
  完成则替换 `messages` 里 `tool_call_id` 对应 tool_result 内容、写 `tool_result_store`、
  发事件、回流 token，并把一行提醒塞进 `async_nudges`。
- `AgentLoop::wait_async_tools_at_settlement()`（收尾专用，`select!` + 最近 deadline 兜底）：
  超时任务统一回填「异步任务超时未完成」。
- `AgentLoopConfig` 增加 `async_tool_max_wait_secs`（默认 600，作为 deadline 上限）。

### Phase 2 — 主循环装配（不改任何既有工具的语义）

1. `finalize_tool_call`（唯一收口点，串行/并发共用）：识别 `async_pending` →
   占位阶段只 `push tool_result` + `ToolExecuted`，**不发** `ToolCallFinished`、
   不计成败/不触发连续失败计数、不跑 PostToolUse（这些挪到完成时）。
2. 主循环迭代顶部调用 `poll_async_tools()`，并刷新 `last_activity_instant`
   （后台任务在跑不算「卡死」）。
3. `step_build_prompt` 开头消费 `async_nudges`，合成一条短 user 消息注入。
4. `Responding` 状态（FinalResponse 之前）：`async_tools` 非空 →
   `wait_async_tools_at_settlement()`；有新结果则注入提醒、`transition_to(BuildingPrompt)`、`continue`。
   达到 `max_iterations` 或 deadline 到期则照常收尾，并把未完成任务回填超时说明。

### Phase 3 — 落地到 `run_subagents_parallel`

- 把「构造 configs → `execute_parallel_with_router` → 聚合文本」抽为不持有 `&self` 的
  自由 async 函数 `collect_subagents_batch(manager, router, configs, descriptions, cancel) -> BatchOutcome`
  （含 `[SUBAGENT_BATCH]` marker、逐任务 token 明细，沿用现有文案）。
- 原调用点改为：立即返回带 `async_pending` 的占位结果 +
  `register_async_tool(...)` 挂上 batch future。
- 占位文案必须明确告知模型：结果会自动回填、**不要重复派发同一批**。

### Phase 3b — 渐进进度回填（落地用户要求二「谁先完成谁先反馈」）

- 复用已存在的 `SubagentProgress` 回调链路，在 `event_tx` 之外旁路一条
  `UnboundedSender<BatchItem>` 到 AgentLoop；
- 每完成一个子代理就把该 tool_result 内容刷新为「已完成 k/N + 各自首行结论 +
  可取回 UUID 索引」，模型下一次推理即可见；
- 完整结论仍按 `tool_result_store` 键可取（已有 `read_tool_result` 别名修复）。

### Phase 4 — 后台 `run_command` 结果交付（补既有缺陷）

沿用同一套机制：命令转后台时把该次调用登记为异步任务，任务体即现有的后台看护轮询，
进程结束时用「退出码 + 输出尾部」回填该次调用的 tool_result。

## 五、测试策略（每阶段都要做「有效性验证」）

| 阶段 | 测试 | 有效性验证方式 |
|---|---|---|
| Phase 0 | `AsyncPending` 序列化往返、`with_async_pending` 不影响既有字段 | 去掉 serde default 后精确失败 |
| Phase 1 | `register_async_tool` + `poll_async_tools` 正确改写 messages | 退回「不改写」实现后精确失败 |
| Phase 2 | 收尾等待：有后台任务时 Responding 不提前结束 | 去掉等待分支后精确失败 |
| Phase 3 | `run_subagents_parallel` 立即返回且 `async_pending.is_some()` | 退回 `await` 版本后 duration 回到 5 分钟级 |
| Phase 3b | 每完成一个子代理，tool_result 内容 `已完成 k/N` 递增 | 去掉旁路回调后停在 `0/N` |

全部走**免网络**单元/集成测试（参考现有 `agent.rs` tests 模块的 mock provider 用法）。

## 六、风险与边界

- **上下文一致性**：就地改写历史 tool_result 会让模型看到「上一轮的占位」变成结果，
  这是回填语义的有意设计；占位文案需自解释。
- **会话持久化**：占位内容若被持久化而进程随后退出，重开会话时会看到「后台执行中」。
  缓解：占位文本写明「进程退出则结果丢失」。
- **不可并行工具**：首版只对显式标记 `async_pending` 的工具生效（子代理批、后台命令），
  其它工具语义零变化。
- **Windows 构建**：本机不得并行跑多个 cargo 进程，构建/测试串行执行。
