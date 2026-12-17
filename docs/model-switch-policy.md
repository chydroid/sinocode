# 模型切换与停滞守卫策略（用户规则 2026-12-17）

## 1. 自动切换模型：只允许两类原因

| # | 原因 | 判定入口 |
|---|---|---|
| ① | 原模型无法提供服务：认证失败 / HTTP 429 限流 / 连通性故障（无法连接、连接重置、DNS、网关 5xx、请求超时）/ 所选模型不存在或未开通 | `run_loop.rs` Inferring 失败分支：`is_auth_error` / `ToolErrorClass::RateLimited` / `is_model_connectivity_error` / `is_model_unavailable_error` → `try_model_recovery` |
| ② | 连续 **64** 次迭代无实质产出（仅思考 / 重复相同工具调用 / 空响应） | `run_loop.rs` 的 `consecutive_no_content_iterations >= max_consecutive_no_content_iterations` → `try_model_recovery` |

另有一处"卡死/连接不上"兜底（属于 ① 的同类，不是"没有产出"）：

- `no_content_wall_clock_timeout_secs`（默认 600s）：自上次产出正文或工具**确实**
  成功推进起，既无正文也无任何有效工具产出 → 判为卡死黑洞，先切备用模型，
  无备用模型则止损。

其余"暂时没有产出"的信号（低产出空转、首写停滞、纯思考）一律**不换模型**。

## 2. 停滞守卫的升级节奏：提醒 → 强制行动 → 止损

用户规则（2026-12-17 第二轮）：多轮空转本身已经有提醒，继续下去要的是
**强制采取行动**，而不是早早终止任务；"空转"只认**无效地反复**，有推进的
思考不算空转。因此所有进度类守卫统一按 1× / 2× / 4× 升级：

| 守卫 | 1× 提醒 | 2×（默认阈值） | 4× 止损 |
|---|---|---|---|
| 连续低产出（只读空转、正文过短） | 一半阈值注入收敛提示（默认第 8 轮） | 默认 16 轮：`build_low_output_nudge` stage 1+「必须落地行动」+ 一条灰色 System 提示 | 默认 64 轮：硬停 |
| 「首次写操作」停滞墙钟 | 默认 600s：注入提示 | 1200s：强指令「本轮必须落最小改动」+ 灰色 System 提示 | 2400s：止损 |
| 纯思考无推进 | 第 4 轮起静默递进提醒（4..12） | 第 13 轮起：`think_only_hard_directive`「必须落地一个动作」+ 灰色 System 提示 | 连续复述 40 轮：止损 |

配套改动：

- **空转判定加严**（`heuristics::reasoning_has_new_content`）：本轮推理若带来
  新内容（未复述更早的推理），即使全是只读工具、正文很短，也按推进处理并归零；
  只有 8-gram/字符分布高度重合的**复述**才继续计数。
- **纯思考不再因"以行动意图收尾"计数**：`Let me dispatch / I need to ...` 这类
  新推理算推进；只有真正重复的方案才累计（`think_only_repeat_streak`）。
- **删除单次推理无正文超时**（原 `no_content_timeout_secs`，180s）：单轮时长已由
  流式层 `stream_idle_timeout_secs` / `thinking_only_timeout_secs` 兜底，
  run 级再叠一层只会误杀慢而正确的推理。

## 3. 参考：DSH 的做法（`D:\develop\sinocode-ref\deepseek-harness`）

- `packages/guard/repeat-tool-reminder`：对**完全相同参数**的重复工具调用，在第
  3/5/8 次注入提醒（先温和、后详细），只"observe-and-enrich，never veto"，
  不终止任务、不切换模型。
- `packages/guard/timeout-policy`：只给工具设 deadline，超时返回结构化错误，
  不杀整个任务。
- `packages/core/agent-loop`：主循环里没有"N 轮无进展就终止"的守卫。

结论：DSH 把"打转"交给**提醒**，把"卡死"交给**工具超时/取消**。本项目的
四层进度守卫据此收敛为"提醒 + 强制行动"，止损阈值统一抬到 4 倍量级，只在
真正反复（相同工具签名 / 复述推理 / 无任何新信息）时才触发。

## 4. 阈值与配置迁移

- `max_consecutive_no_content_iterations`：默认 **8 → 64**。GUI/CLI 保存配置会
  把整份结构写回，磁盘上留下显式 8 会覆盖新默认，因此
  `AgentLoopConfig::migrate_legacy_no_content_threshold` 在加载时把**恰好等于 8**
  的值迁到 64（只改内存、不回写文件）。显式改成 20 等其它值保持不动。
- `max_low_output_iterations`：仍默认 16（提醒/强制行动阈值），止损阈值 =
  4 × 16 = 64（`heuristics::low_output_stop_threshold`）。
- `no_mutation_stall_secs`：仍默认 600s，2× 强制行动、4× 止损。
- `no_content_timeout_secs`：字段已删除（旧配置里残留的键会被忽略）。

## 5. 回归契约

| 测试 | 证明 |
|---|---|
| `agent::tests::part1::no_content_iteration_threshold_defaults_to_64_and_migrates_legacy_8` | 默认 64；历史 8 被迁移；显式值不被改写 |
| `agent::tests::part1::low_output_threshold_only_directs_and_continues` | 达到提醒阈值只强制行动，任务继续 |
| `agent::tests::part1::low_output_hard_stop_no_longer_switches_model` | 4 倍阈值硬停也不切模型、不发"自动切换"警告 |
| `agent::tests::part1::reasoning_has_new_content_distinguishes_progress_from_repetition` | 新推理算推进，逐字复述才算空转 |
| `agent::tests::part1::test_mutation_stall_action_escalates` | 1× 提示 / 2× 强指令 / 4× 止损 |
| `agent::tests::part3::think_only_reminders_escalate_silently_then_directive_and_stop_at_fortieth` | 4..12 静默提醒，13 轮强指令，40 轮止损 |
| `agent::tests::part3::think_only_paraphrased_new_plan_counts_as_progress` | 改写措辞的新计划算推进，不再 13 轮打断 |
| `agent::tests::part3::think_only_directive_then_stop_at_fortieth_without_switching_model` | 有备选模型也不切换，只按 40 轮止损 |
| `agent::tests::part1::test_model_recovery_walks_configured_chain_and_stops_after_three_rounds` | 顺序链推进与轮次上限不变（切换机制本身未动） |

## 6. 总超时（2026-12-17 同批调整）

- `agent_timeout_secs` 默认由 8 小时提高到 **48 小时**（172800s）；语义仍是
  「产出感知滚动窗口」——只要期间有正文或工具在有效执行就重置基准，48 小时
  是「连续 48 小时毫无动静」的最后兜底，不是硬墙钟。
- 历史默认（3600s / 28800s）在配置加载时迁到 172800s（仅内存）。
- 单条 `run_command` 的执行/空闲上限仍是 8 小时（`command_idle_timeout_secs`）。
- GUI 外层兜底墙钟改为 `agent_timeout_secs + 1h`（原先硬编码 24 小时，会把
  48 小时的总超时提前砍掉）。

## 7. 未改动项

- 提供商级回退链 / 冷却（`sinocode-models` 路由器）：属于"原模型无法提供服务"，保持原状。
- 顺序链语义（切完链上每个模型、回卷最多 3 轮、假备选跳过）：未动。
- 手动换模型（用户显式选择）：未动。
- 工具级超时（`command_idle_timeout_secs` / 流式 idle）：未动。
