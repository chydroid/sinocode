# 重复推理治理：Pi / DSH / ZCode 对照与本项目落地

日期：2026-12-05
触发：会话 `session_202612051139187270000` 中模型连续 16 轮只读探索、同一套
路由设计重复推导 6 次以上，累计约 14.2 万字符推理。

## 1. 对标结论

### Pi（`D:\develop\pi`）

- agent loop 只有 `beforeToolCall` / `afterToolCall` 钩子与 steering / followUp 队列。
- **没有**重复调用计数、停滞检测或预算提示；重复治理完全交给宿主/用户。
- 结论：无可移植的自动守卫。刻意保持最小内核，不为了对齐而增加机制。

### ZCode（`D:\develop\sinocode-ref\ZCode`）

关键文件：

- `apps/zcode-cli/docs/design/v2/loop/model-anomaly-fallbacks.md`
- `apps/zcode-cli/packages/core/src/runtime/helpers/model-anomaly.ts`
- `apps/zcode-cli/packages/core/src/runtime/methods/turn-tool-warnings.ts`

设计要点：

1. **不设全局工具调用硬上限**（避免把长任务误杀）。
2. 按 `toolName + stableJson(input)` 连续计数，默认阈值 3，**只在首次跨过阈值**
   注入一条 `<system-reminder>`。
3. 事件分类 `repeated_tool_call`，提示要求：使用已有结果、换一个明确不同的下一步、
   说明阻碍或询问用户。
4. `maxBudgetWarningsPerTurn`（默认 3）封顶，防止提示本身变成上下文噪音。
5. 新用户输入 / 新 turn 重置 streak；advisory **不禁用工具、不结束 turn**。

### DSH（`D:\develop\sinocode-ref\deepseek-harness`）

关键文件：`packages/guard/repeat-tool-reminder`（可组合插件）。

- 阈值梯度 `[3,5,8]`，跨过最高阈值后静默。
- 每个阈值给一条可执行提醒，措辞与 ZCode 同源。
- 另有 `todo-reminder`：按固定步长把未完成任务清单重新投影给模型，直接减少
  「每轮重新推导计划」。

## 2. 本项目已有能力（不重复立项）

| 能力 | 位置 | 与对标的关系 |
|---|---|---|
| 执行器 `check_doom_loop` | `sinocode-tools/src/executor/` | 比三者为强：输出指纹变化、主动轮询间隔、后台日志轮询三重进展豁免，合法轮询不会被误杀 |
| 只读 churn 检测 | `agent/step_decide.rs` `find_readonly_churn` | ZCode/DSH/Pi 均无；不同 offset 聚合到同一目标，专门治「换参数重读」 |
| 低产出分阶段收敛 | `agent/heuristics.rs` `build_low_output_nudge` / `low_output_nudge_checkpoint` | ZCode/DSH 仅按调用次数，不看「无实质产出」 |
| 纯思考停摆守卫 | `agent/run_loop.rs` + `heuristics.rs` | 2026-12-05 前一轮修复：进展感知 + 4..12 静默递进提醒 |

## 3. 本次补齐的两个真实缺口

### 3.1 重复调用缺少模型可见信号

现象：

- `full` 权限模式下 Agent 层 doom_loop 直接 `recent_tool_signatures.clear()` 后继续，
  模型完全不知道自己在原样重复。
- 普通权限下执行器第 3 次相同调用即拒绝并进入 `WaitingApproval`，用户只看到审批框，
  模型看不到「请换下一步或收尾」的要求。
- Agent 层 `step_decide` 的 doom 检查通常还没看到 3 条签名，执行器就已经拒绝。

落地：

- `heuristics.rs::build_repeat_tool_reminder`：三档递进提示
  （① 用已有结果进入下一步 / 换目标 / 换参数，② 停止原样重试并执行未完成步骤，
  ③ 只允许「换明确不同的操作」或「输出结论与阻碍」）。
- `step_decide.rs::emit_repeat_tool_advisory`：注入 system 消息 + 发 Warning 事件；
  `MAX_REPEAT_TOOL_ADVISORIES = 3` 封顶；`run_turn` 开始归零
  （对齐 ZCode「新用户输入重置 streak」）。
- 两个生产调用点：
  1. `step_decide.rs:516` —— `full` 权限自动批准分支（该路径不会进入 WaitingApproval）。
  2. `run_loop.rs:2106` —— `pending_doom_loop` 的 WaitingApproval 分支，在等待用户
     审批**之前**注入，覆盖执行器先拒绝的真实主路径。
- 原有权限、审批、硬停逻辑不变；advisory 不结束 turn、不禁用工具。

### 3.2 收敛提示缺少计划锚点

`run_loop.rs:1588` 在低产出收敛提示尾部追加
`build_task_plan_anchor`（`heuristics.rs:2000`）：若 `todo_write` 已有清单，附上
前 12 项的真实状态（`[x]/[>]/[ ]`），要求「直接按未完成项执行，不要重新规划」。
对标 DSH `todo-reminder`，但只在已经进入低产出收敛时附加，避免每轮注入改变
Tier1 前缀、影响 prompt cache。

## 4. 回归契约

| 测试 | 证明的接线 |
|---|---|
| `test_repeat_tool_advisory_reaches_model_in_full_permission_mode` | `step_decide` full 分支：13 次相同调用，模型可见 3 条提示且配额封顶 |
| `test_repeat_tool_advisory_reaches_model_on_executor_doom_path` | `run_loop` WaitingApproval 分支：保留执行器阈值 3，第 3 次拒绝后预置批准，仍必须先注入提示 |
| `test_low_output_nudge_includes_task_plan_anchor` | `run_loop` 低产出注入携带 `todo_write` 清单 |
| `test_reasoning_volume_since_progress_stops_at_progress` | 推理量累计在写文件 / `todo_write` / 可见正文 / 用户消息处清零 |
| `test_reasoning_volume_advisory_reaches_model` | 4 个只读工具轮各 ~9k 推理后，模型只收到 1 条推理量提示 |
| `test_build_repeat_tool_reminder_escalates` / `test_build_task_plan_anchor_renders_statuses` | 纯函数单测 |
| `test_goal_gate_blocks_plan_only_stop_without_mutation` | 规则 3.7：无成功写操作 + 方案式收尾首次拦截、第二次放行 |
| `test_goal_gate_allows_plan_only_stop_boundaries` | 已成功改文件 / 结尾征询用户意见时不拦 |
| `test_plan_only_stop_helpers` | 写意图与方案短语的纯函数口径 |

验证结果（2026-12-05）：

```text
cargo clippy -p sinocode-core --all-targets -- -D warnings 零告警
cargo test -p sinocode-core --lib                          2679 passed, 0 failed
pwsh ./scripts/check-wiring.ps1                            156 条契约, 0 失败
cargo metadata --locked --format-version 1                 通过
```

（`cargo check --workspace --all-targets` 在本轮改动前已通过；本轮只改
`sinocode-core` 私有函数与测试，无公开 API 变化，按分层验证跑靶向 clippy + 全量
core lib。）

## 5. 二次复盘：核心成本在工具轮的跨轮重推导

### 5.1 上一轮修复仍不够

上一轮把「本轮不要修改文件」的矛盾文案去掉，并补了重复调用的 advisory，但复盘
`session_202612051139187270000` 的全部 998 条事件后，真正的成本大头没有变化：

| 指标 | 数值 |
|---|---|
| 内部推理总量 | 145,293 字符 |
| 可见正文 | 1,921 字符（约 76:1） |
| 首次写文件之前 | 29 个工具轮 / 111,814 字符推理（77%） |
| msg45–71 连续 7 个只读工具轮 | 85,602 字符（59%），反复重推同一套路由设计 |
| 其中 4 个零正文轮 | 17,171 completion tokens，占全会话 50,993 的 33.7% |
| prompt tokens | 11,811 → 121,554，合计 4,110,707（cache read 3,812,800） |

为什么三个已有守卫都没拦住：

- **纯思考守卫**要求 `tool_calls` 为空；这次 145,293 字符推理全在带工具调用的轮次。
- **重复调用守卫**按 `toolName + 参数` 判同；模型每轮换一个文件或区间读取，
  签名各不相同，但在高层反复推导同一方案。
- **低产出守卫**按轮数给固定文案，不知道模型已经累计输出了多少推理；模型收到
  「16 轮无产出」时仍可以继续小步读文件，因为定量压力只落在轮数上。

### 5.2 新增：只读工具轮累计推理量守卫

- `heuristics.rs:1816 reasoning_volume_since_progress`：从尾部向前累计
  「带工具、无可见正文」的 assistant 推理字符与轮数；遇到以下任一即停：
  用户消息、`MUTATING_TOOL_NAMES`、`todo_write`、可见正文。
- 阈值：`REASONING_VOLUME_ADVISORY_CHARS = 32_000` 字符且
  ≥ `REASONING_VOLUME_MIN_ROUNDS = 4` 轮。单轮过度分析交给纯思考守卫，
  跨轮重复交给本守卫。
- `step_decide.rs:487`：只读 churn 未触发、非 plan mode、本 run 未提示过时，
  注入一次 system 提示并发送用户可见 Warning。`run_loop.rs:597` 每个 run 归零。
- 提示要求：停止重新论证已排除的选项；立即 `todo_write` 记录 1–3 步并开始写文件，
  或直接输出最终结论与阻碍。**不结束 turn、不禁用工具、不改权限与硬停**。

阈值为什么取 32k 而不是更低：

- 该会话 msg45 之后累计 30.2k；阈值 ≤30k 会在 11:54 stage-0 收敛提示的同一轮再
  注入一条，两条系统提示叠加会诱发新的指令权衡。
- 32k 在 msg50 之后触发，正好位于 16k 与 23.5k 两个大轮之前，能截断最大的重复段。
- 注入系统消息本身会打断一次 prompt cache（11:54 那轮 51,856 prompt 仅 29,952
  命中缓存），所以必须按 run 封顶一次，不能每轮刷。

### 5.3 边界

- 守卫依赖 assistant 消息的 `reasoning_content`；provider 未回传推理文本时
  （例如部分非推理模型）不会触发，此时仍有低产出与 churn 守卫兜底。
- 只读工具的分类沿用 `is_readonly_tool`；新增写工具时必须同步
  `MUTATING_TOOL_NAMES`，否则会把写操作误算作「只读轮」。
- 仍然只做 advisory：真正的终止权在低产出硬停、执行器 doom loop 与用户手里。

## 6. 三次复盘：13:18 会话停在方案上，Goal Gate 补确定性兜底

### 6.1 现象与证据

会话 `session_202612051312264290001`（13:18:47 开始，任务：会话标题改由后端统一生成）：

| 指标 | 数值 |
|---|---|
| 首轮迭代 / 工具调用 | 16 轮 / 29 次（全部只读） |
| 首轮输入 / 输出 tokens | 549,271 / 8,630 |
| 第 16 次推理 | 9,045 字符推理 + 1,579 字符正文，无工具调用 |
| 收尾形态 | 「## 结论（基于已读代码，未改动文件）」…「决定 **立即修改**（下一步执行）」 |
| 全会话 prompt / completion | 4,461,621（cache read 4,118,528）/ 58,467 |
| 用户补发 | 13:22:23「好的，按计划落实」，13:32:20 才完成 |

该轮 `reasoning_content` 原文：“the system reminder says this round: don't modify
files — first explain conclusion and decision, next round act.” 与 §2 的 stage-0
矛盾文案同源——运行的是旧构建，上一轮修复还没生效。

### 6.2 为什么既有规则全部放行

- **规则 7**：已调用过工具，不适用。
- **规则 7.6**（调过工具但缺规范总结）：正文带标题与列表，
  `looks_structured_summary` 为 true，直接通过。
- **规则 7.8**（todo 未清零）：本轮没用 `todo_write`，通过。
- 低产出/推理量/重复调用三条守卫都只是 advisory，不阻止 `Final` 收尾。

核心缺口：没有任何规则回看「**用户要写、本轮没写、正文却说下一步再写**」这三个
信号同时成立。

### 6.3 规则 3.7：确定性执行兜底

在 `goal_gate_heuristic_check` 的规则 3.6 之后、规则 4 之前新增：

```text
!config.plan_mode
&& !task_mutation_observed
&& !plan_only_stop_blocked
&& 正文不含 ? / ？
&& goal_has_write_intent(effective_task_goal)
&& looks_like_plan_only_stop(content)
  → NeedsMoreWork（只拦一次）
```

- `task_mutation_observed`：本轮是否有 `MUTATING_TOOL_NAMES` 成功落盘。
  `impl_finalize.rs:620` 置位，`run_loop.rs:675` 每轮归零，是现成的确定性信号。
- `goal_has_write_intent`：只认修改/实现/添加/移除/删除/重构/修复/更新/改造/
  替换/落地/落实/编写/创建/写入等落盘动词；**有意不复用** `request_needs_tools`
  （后者含检查/分析/测试，会把分析型任务误拦）。
- `looks_like_plan_only_stop`：命中「未改动文件 / 未修改任何文件 / 仅给出方案 /
  下一步执行 / 准备开始修改 / 先交付结论」等短语。
- 问号 = 在征求用户意见，属正常停点，放行（与规则 6/6b 一致）。
- 提示要求：立即 `edit_file`/`write_file` 落地并验证；若确实无需改动，必须在
  最终答复中说明读过哪些文件、为什么现有实现已满足要求。
- `plan_only_stop_blocked` 每 run 只拦一次：模型坚持不改并给出理由时，第二次
  同样形态放行，避免把「拒绝执行」变成新的续写死循环。

### 6.4 边界

- 只补确定性兜底，不改权限、审批、硬停；提示不结束 turn，`NeedsMoreWork` 仍走
  原有的续写路径。
- 如果用户目标本身是只读（分析/检查/解释），规则不触发。
- 如果本轮已成功改过文件，规则不触发——方案式措辞可能只是补充说明。
- 命中后模型若继续只读，仍由低产出硬停、推理量 advisory 与反应上限兜底。

## 7. 取舍与未采用项

- **不采用 Pi**：其最小内核没有可移植的重复治理，增加守卫会偏离其设计。
- **不采用全局硬上限**：ZCode 明确反对；本项目已有执行器 doom 与低产出硬停，
  再加全局调用数上限会误杀发布/编译等待类长任务。
- **不每轮重投影 todo**：只在低产出收敛时附加，避免上下文噪音与 prompt cache 失效。
- **不自动结束 turn**：advisory 只提示；结束权仍由现有权限/硬停/用户决定。
- 已知边界：完全相同签名的重复依赖 `normalize_tool_identity`；只读 churn 依赖
  `is_readonly_tool` 分类。两者都有独立回归，但都不是语义级「同一意图」检测。
