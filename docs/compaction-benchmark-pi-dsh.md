# 上下文压缩能力对标分析（Pi / DSH / SinoCode）

> 基于 2026-12-01 源码快照。Pi：`D:\develop\pi\packages\coding-agent\src\core\compaction\`，DSH：`D:\develop\sinocode-ref\deepseek-harness\packages\compaction\`。

## 一、Pi 的做法（`compaction.ts` + `utils.ts`）

### 1. 单一事实源：`usage` 锚点 + 尾部增量估算
- `estimateContextTokens` 不重新扫描历史，而是取「最近一次 assistant 的真实 `usage`」作锚点，加上其后消息的词法增量。`estimateProjectedContextTokens` 进一步在 `context_edit` / `compaction` 事件之后丢弃锚点，防止过期的 usage 被误用。
- 优势：O(尾部) 估算，零词法开销，且永远不超过真实 usage；SinoCode 已用 `ContextTokenAnchor` 对齐，无差距。

### 2. 切点选择：`findCutPoint`
- 从最新消息倒走，累计 `estimateTokens`，达到 `keepRecentTokens`（默认 20000）即切；
- 切点必须在「turn-start 边界」（user 消息），避免在 tool_result 中间切；
- 切点可以**分裂一个 turn**：切在 turn 中间时，前缀的 assistant 消息（带 tool_calls）单独生成一份「Turn Prefix Summary」，拼接到主摘要里，避免 tool_call 与 tool_result 分离后 LLM 丢失上下文。
- 这是 Pi 与 SinoCode 最大的结构差异：SinoCode 的 `auto_compact` 保留「最近 N 条」，但 N 是条数，不是 token 预算；Pi 按 token 预算倒走，天然适应不同工具调用密度。

### 3. 摘要生成：迭代式 UPDATE，不重述
- 首次压缩用 `SUMMARIZATION_PROMPT`，后续压缩用 `UPDATE_SUMMARIZATION_PROMPT`（把旧摘要作为 `<previous-summary>` 喂入）；
- 关键规则：「PRESERVE all existing information… If something is no longer relevant, you may remove it」——摘要**只增不减**地合并，但允许移除过时项，避免 16:33-16:55 那种 12 层嵌套摘要递归膨胀。
- `serializeConversation` 把工具结果截断到 2000 字符、省略 thinking block，防止摘要请求本身超窗。

### 4. 摘要调用：前缀缓存对齐
- `buildSummarizationContext` 把摘要请求伪装成「独立 system + 一条 user 消息」，user 消息里是 `<conversation>…</conversation>` + 指令，**不携带原会话的 system prompt / tools**，因此摘要请求的 KV cache 是冷启动（但摘要本身短、单次，成本可接受）。
- `cacheRetention: "none"` 显式声明摘要调用不写缓存。
- SinoCode 已对齐：`compact_with_llm` 携带 `compact_tools` + 锁定工具快照，命中主请求前缀。

### 5. 摘要后保留：`finalize_llm_compaction`
- 保留「system + 摘要 + 最近 N 条原始消息（tool_call/tool_result 配对完整）」，`compacted_keep` 字段存原始消息，`compacted_messages()` 直接还原，**不重序列化**；
- 摘要后调用 `enforce_context_ceiling` 做 5 级确定性兜底（工具结果 3000→1000→300 字符、剥自产摘要、其余消息 1500 字、从最旧丢弃、终极 300 字兜底），保证压缩后水位 ≤ 阈值 60%。

### 6. 防死循环
- Pi **不做**冷却/熔断。它靠「摘要后水位必降」的结构性保证（保留段 token 预算 + 摘要 6K 字符封顶 + ceiling 兜底）自然避免再次触发。`shouldCompact` 是简单 `contextTokens > contextWindow - reserveTokens`。

### 7. 文件清单追踪
- `extractFileOpsFromMessage` 从 tool_call 参数提取 `read/write/edit` 文件路径，跨压缩累积（`prevCompaction.details`），摘要末尾追加 `<read-files>` / `<modified-files>` 清单。模型压缩后能快速回忆「我之前动过哪些文件」。

---

## 二、DSH 的做法（`dsh-compaction-basic` + `dsh-compaction-tool-result-pruner`）

### 1. 核心设计哲学：「单一测量服务 + 日志记录事务 + 前缀缓存复用」
- 所有决策（何时压、压哪段、压完够不够）都通过 `ctx.tokenMeter` 这一**单例**完成，避免多份估算打架。
- 压缩是**日志记录的事务**：`compaction/start` → 摘要 → `compaction/summary` → `user/message`（替换段）→ `compaction/end`。任何一步失败都有明确的失败类（`busy` / `cancelled` / `changed` / `summary` / `commit` / `persistence`），手动压缩失败可分类上报。
- 摘要调用**字节级复用**最后一次路由请求的 system prompt + tools + 消息前缀（`buildSummarizationInput` 直接取 surface node 0 的 system 消息 + 选区的消息），只有「压缩指令」是新增内容，KV cache 命中率接近 100%。

### 2. 触发策略：三个独立入口
- **pressure**（`agent/pre-step`）：每步开始用 `ctx.tokenMeter.measure(session, header)` 测水位，超 `thresholdTokens`（`floor(min(W × 0.8, W − O − headroom))`，headroom 默认 65536）才压。先跑 `toolResultPruner.pruneSession`（零 LLM），压完仍超阈值才发 LLM 摘要。
- **context-overflow**（`agent/request-error`）：provider 确认 `CONTEXT_WINDOW_EXCEEDED` 后绕过正常阈值，做一次「最大化平衡段」压缩后重试，最多 `maxOverflowRetries` 次（默认 1）。
- **model switch**（`agent/pre-step` 检测 `switchedHeader`）：目标模型窗口比当前路由小时，用「新目标模型的阈值 + 旧路由的摘要模型」先压历史，避免直接 400。

### 3. 保留策略：`selectCompactableRange`
- 从最新消息倒走，累计 `node.tokens` 到 `retainTokens`（默认 `W − O` 的 16%）即切；
- 切点必须满足 `toolPairingBalancedBefore`（增量 O(1) 平衡状态机，缓存到 `WeakMap<Session, BalanceCache>`），**永远不在 tool_call 与 tool_result 之间切**；
- 切点可以跨多个 turn（不像 Pi 限制在 turn-start 边界），只要工具配对平衡即可。这是 Pi 与 DSH 的关键差异。

### 4. 摘要生成：`summarizeWithLlm`
- 用 `ctx.llm.stream()` 直接发一次 LLM 请求，**不经过 agent loop**（避免递归压缩）；
- 摘要 prompt 是**冻结常量** `COMPACTION_INSTRUCTION`，8 段固定结构（Primary Request / Key Concepts / Files & Code / Errors & Fixes / Pending Jobs / Current Work / Next Step / Critical Context），每段必须写「(none)」不得省略；
- 关键规则：「If the conversation already contains a `<compacted-summary>` block, it is a PRIOR checkpoint. Do not copy it forward verbatim: preserve still-true facts, drop stale ones, and merge newer information into a single consolidated summary」——显式禁止把旧摘要原样转发，只合并，避免递归膨胀。
- 摘要输出只取文本 block，`llmStreamCall: true` 标记 + `rawOutput` 完整 provider 输出都记录在 `compaction/summary` 事件里，可审计。

### 5. 收缩校验
- `framedSummaryTokenCount >= shadowedRouteTokenCount` 即拒绝（摘要必须比被替换的段小，否则白压）。这是 DSH 独有的「shrink validation」——SinoCode 没有等价物。

### 6. 工具结果预修剪：`ToolResultPruner`
- 独立服务，在 LLM 摘要前先做**零 LLM 的 head/middle/tail 裁剪**：默认阈值 8192 字符，保留头 4096 + 尾 1024 + 中间 marker；
- 每次裁剪都写 `compaction/prune` shadow-price 事件，记录「被裁掉的节点」的 heuristic token 数，纯消费者可据此算真实节省；
- 裁剪后若水位已低于阈值，**完全跳过 LLM 摘要**——这是 SinoCode 没有的「省 LLM 调用」路径。

### 7. 模型策略：`modelPolicies`
- 按 `provider/model` 精确覆盖阈值、保留、headroom、摘要模型；
- 例：`{ provider: local, model: small-context, thresholdRatio: 0.7, headroomTokens: 4096, maxTokens: 4096, retainTokens: 2048 }`——小窗口模型单独一档，避免全局 65K headroom 直接吃掉窗口。

### 8. 摘要路由
- 默认「最近一条 assistant 消息的来源模型」做摘要，不配置 `summarizationProvider` 时自动跟随；
- 显式配置的 `summarizationProvider` 优先；
- 摘要模型可以是**比主模型窗口更小**的模型（只要能装下被压的段 + 指令），进一步省钱。

---

## 三、SinoCode 现状（2026-12-01 源码）

### 已有能力
1. **锚点估算**：`ContextTokenAnchor`（真实 usage + 尾部增量），已对齐 Pi `estimateContextTokens`。
2. **4 层管线**：工具结果预算截断 → 历史消息 snip 裁剪 → 微压缩 → LLM 摘要（`compact_pipeline_with_estimate`）。
3. **LLM 摘要**：`compact_with_llm` 携带工具 schema 做前缀缓存对齐，`COMPACTION_SUMMARY_MAX_TOKENS = 6000` + `COMPACTION_SUMMARY_MAX_CHARS = 6000` 双封顶。
4. **确定性天花板**：`enforce_context_ceiling` 5 级递进（工具结果 3000→1000→300、剥自产摘要、其余 1500 字、从最旧丢弃、终极 300 字），保证压缩后水位 ≤ 阈值 60%。
5. **冷却闸门 + 无效熔断**：`tokens_at_last_compaction` + `llm_compaction_disabled`，`COMPACTION_COOLDOWN_DELTA_RATIO = 20%`（距上次压缩新增 < 20% 不再 LLM 压），`COMPACTION_INEFFECTIVE_RATIO = 70%`（压缩后水位仍 ≥ 70% 永久熔断 LLM 压缩）。
6. **上下文超限重试**：`MAX_CONTEXT_LIMIT_RETRIES = 5`，`is_context_limit_error` 识别 provider 错误后自动 `CompactionNeeded` 重试。
7. **`generate_summary` 防递归**（v1.0.617 修复）：跳过 `user_injected` / `memory` / `fewshot`，剥离 `<retrieved_context>`，真实用户输入截断到 600 字符。

### 与 Pi / DSH 的差距

| 能力 | Pi | DSH | SinoCode |
|---|---|---|---|
| 摘要后水位必降的结构性保证 | 保留段 token 预算 | shrink validation | 有 ceiling，但摘要本身可能 ≥ 被替换段（无 shrink validation） |
| 摘要禁止原样转发旧摘要 | UPDATE prompt 规则 | 显式 `<compacted-summary>` 指令 | 依赖摘要模型自觉（已加 `cap_serialized_text` + `strip_self_summary_blocks`，但**无显式「合并而非转发」指令**） |
| 切点 tool-pairing 平衡 | 限定在 turn-start | 增量 O(1) 平衡状态机 | 用 `safe_compaction_cutoff_with_policy` 回退修复，**但不在每轮热路径做 O(1) 检查** |
| 工具结果预修剪（零 LLM） | 无（靠 4 层） | 独立 `ToolResultPruner` 服务，裁剪后跳过 LLM | 4 层管线第 1 层做，但**裁剪后仍可能触发 LLM 摘要**（无「裁剪够就跳过 LLM」的短路） |
| 模型切换时按目标窗口预压 | 无 | `agent/pre-step` 检测 `switchedHeader` | **缺失**（模型切换时直接用旧水位，目标窗口更小时会 400） |
| 摘要路由（可用更小模型摘要） | 无 | `summarizationProvider` 跟随最近 assistant | **缺失**（摘要用主模型） |
| 按 provider/model 独立策略 | 无 | `modelPolicies` 表 | **缺失**（全局单一 `compaction_threshold`） |
| 摘要事件可审计 | 日志 | `compaction/start/summary/end` 三事件 + `llmStreamCall` 标记 | 有 `CompactionPerformed` 事件，但**不记录 `rawOutput` / `usage` / `llmStreamCall`** |
| 摘要请求字节级前缀缓存 | 冷启动（不携带原 system） | 字节级复用最后路由请求 | 已对齐（C3） |
| 摘要 8 段固定结构 + 「(none)」占位 | 6 段 | 8 段 | 自由 LLM 摘要（结构不固定，可能丢段） |

---

## 四、SinoCode 可提升优化方向（按优先级）

### P0（直接消除已知事故）

1. **摘要 shrink validation**（对标 DSH `region.ts:423-428`）
   - 现状：`compact_with_llm` 摘要 6K 字符封顶，但**被替换的历史段可能只有 2K**（摘要反而更大），水位不降反升。
   - 方案：摘要后估算 `framed_summary_tokens`，若 ≥ 被替换段 `shadowed_route_tokens`，拒绝摘要、走 `enforce_context_ceiling` 兜底。
   - 收益：结构性消除「压了反而更大」的根因，比现有 ceiling 更早介入。

2. **摘要请求显式「合并而非转发」指令**（对标 DSH `COMPACTION_INSTRUCTION` 末条）
   - 现状：`compact_with_llm` 摘要 prompt 没有「if a prior `<compacted-summary>` block is present, merge it, do not copy forward」的显式规则。
   - 方案：在 `build_compaction_prompt` 里追加该指令（`COMPACTION_INSTRUCTION` 里已有 8 段固定结构，可一并引入）。
   - 收益：即使摘要模型不听话，prompt 层面也明确禁止递归膨胀。

3. **工具结果预修剪短路 LLM 摘要**（对标 DSH `toolResultPruner` 路径）
   - 现状：4 层管线第 1 层截断工具结果后，第 4 层仍可能触发 LLM 摘要（`llm_compacted` 判定只看 token 水位，不区分「截断是否已足够」）。
   - 方案：`compact_pipeline_with_estimate` 里，第 1/2/3 层裁剪后若水位已 ≤ `POST_COMPACTION_TARGET_RATIO × threshold`（60%），直接跳过第 4 层 LLM 摘要，省一次 LLM 调用。
   - 收益：长工具调用会话（子代理 2M token 结果）省摘要调用成本。

### P1（能力补齐）

4. **模型切换预压**（对标 DSH `agent/pre-step` 的 `switchedHeader` 检测）
   - 现状：用户 `/model` 切到窗口更小的模型时，SinoCode 直接用旧水位推理，目标窗口更小时立刻 400。
   - 方案：在 `run_single.rs` / `run_loop.rs` 的模型选择处检测「目标窗口 < 当前水位 + headroom」，先按目标模型阈值做一次 `compact_conversation_direct`，成功后才切换。
   - 收益：避免用户切模型时直接报错。

5. **摘要路由到更小模型**（对标 DSH `summarizationProvider` 跟随）
   - 现状：`compact_with_llm` 用 `self.model_name()`（主模型）摘要。
   - 方案：新增配置 `compaction.model`（provider/model），默认跟随「最近一条 assistant 消息的来源模型」；摘要调用时用它。
   - 收益：摘要可用窗口小但便宜的模型，省成本。

6. **按 provider/model 独立压缩策略**（对标 DSH `modelPolicies`）
   - 现状：全局单一 `compaction_threshold` + `context_window_override`。
   - 方案：在 `AgentLoopConfig` 加 `compaction_model_policies: Vec<ModelCompactionPolicy>`，`resolve_target_policy` 按当前路由精确匹配；匹配不到用全局默认。
   - 收益：小窗口模型（如 32K）单独一档，避免全局 65K headroom 直接吃掉窗口。

### P2（工程加固）

7. **摘要事件可审计**（对标 DSH `compaction/summary` 事件）
   - 现状：`CompactionPerformed` 事件不含 `usage` / `rawOutput` / `llmStreamCall`。
   - 方案：扩展 `CompactionEvent` 加 `usage: Option<Usage>`、`raw_summary_chars: usize`、`is_llm_stream: bool`。
   - 收益：事故复盘时能看摘要请求的真实输入输出。

8. **摘要固定结构 + 「(none)」占位**（对标 Pi `SUMMARIZATION_PROMPT` 6 段 / DSH `COMPACTION_INSTRUCTION` 8 段）
   - 现状：SinoCode 摘要 prompt 是自由 LLM 摘要（「请总结以上对话」），不强制结构。
   - 方案：改成固定结构（SinoCode 采用 6 段顶层：Goal / Constraints & Preferences / Progress(Done/In Progress/Blocked) / Key Decisions / Next Steps / Critical Context，语义覆盖 DSH 8 段；Pi 6 段同构）。
   - 收益：摘要质量稳定，模型不会丢段；与「合并而非转发」指令配合更好。

9. **`toolPairingBalancedBefore/After` 增量 O(1)**（对标 DSH `tool-pairing.ts`）
   - 现状：`safe_compaction_cutoff_with_policy` 每次全量扫描找悬空 tool_result 再回退。
   - 方案：把 tool_call / tool_result 配对状态做成增量 O(1) 缓存（`WeakMap<session, BalanceCache>`），切点选择时 O(1) 查表。
   - 收益：长会话（200+ 条消息）切点选择从 O(n) 降到 O(1)。

### P3（体验优化）

10. **手动 `/compact` 的 idle-session 维护窗口**（对标 DSH `compactNow` 的 `runMaintenance`）
    - 现状：`/compact` 在 agent 运行中会排队到下一步执行，没有显式「idle 维护」语义。
    - 方案：`compactNow` 在 agent idle 时走 `runMaintenance` 任务（不与 driver turn 竞争），运行中则返回 busy。
    - 收益：手动压缩行为更可预测。

---

## 五、实施建议（v1.0.618 已落地）

按 P0 → P1 → P2 顺序落地，全部完成（P2.9 / P3 留作后续优化）：

- **PR1（P0）✅ 已落地**：
  1. **shrink validation**（`context/mod.rs::compact_with_llm`）：摘要 token ≥ 被替换段 token 时拒绝 LLM 摘要、回退规则式压缩，结构性消除「压了反而更大」。
  2. **「合并而非转发」显式指令**（`build_compaction_prompt`）：增量摘要 prompt 加 `MERGE, DO NOT FORWARD VERBATIM` 规则 + 显式禁止 `<compaction count>` 嵌套，防 12 层递归膨胀。
  3. **裁剪短路 LLM**（`compact_pipeline_with_estimate`）：前 3 层裁剪已把水位压到 `POST_COMPACTION_TARGET_RATIO × threshold`（60%）以下时，跳过第 4 层 LLM 摘要，省 LLM 调用。

- **PR2（P1）✅ 已落地**：
  4. **模型切换预压**（`construct.rs::notify_model_switch` → `precompact_for_model_switch`）：模型切到窗口更小的目标时，先用当前 provider 做 `compact_conversation_direct`，避免直接 400；失败降级为推理阶段 `is_context_limit_error` 兜底。
  5. **摘要路由**（`context/mod.rs::resolve_summarization_target` + `agent/mod.rs::compaction_summarization_model` 配置）：摘要可路由到更小更便宜的模型，优先级「显式配置 > 最近 assistant 来源 > 当前模型」。
  6. **按 provider/model 独立策略表**（`agent/mod.rs::ModelCompactionPolicy` + `compaction_model_policies` 配置 + `resolve_model_compaction_policy`）：精确覆盖阈值/保留/headroom/摘要 max_tokens；加载期校验（重复键 / 非法 ratio / 零值）。

- **PR3（P2）✅ 已落地**：
  7. **摘要事件可审计**（`compaction_event.rs::CompactionEvent` 加 `usage` / `is_llm_stream` / `summarization_model` 字段 + `CompactionUsage` 快照）：旧事件反序列化兼容（`serde(default)` 缺省走 None）。
  8. **摘要 6 段固定结构 + 「合并而非转发」**（`build_compaction_prompt` 已含 6 段顶层结构：Goal / Constraints & Preferences / Progress(Done/In Progress/Blocked) / Key Decisions / Next Steps / Critical Context + 显式 MERGE 指令，测试 `test_compaction_prompt_has_fixed_structure_and_merge_rule` 锁定不回退。注：DSH 用 8 段不同命名（Primary Request / Key Concepts / Files & Code / Errors & Fixes / Pending Jobs / Current Work / Next Step / Critical Context）；SinoCode 的 6 段结构语义等价（Progress 段三子段覆盖 DSH 的 Pending Jobs + Current Work + Errors & Fixes）。）

- **P2.9 ✅ 已落地**（`snip_compact_if_needed` 切点调整）：
  9. **tool-pairing O(1) 平衡表**：旧实现对每个 tool_result 从切点向前全量回溯找配对 assistant(tool_calls)，最坏 O(k²)；新实现先 O(n) 扫一遍建「tool_call_id → 最早 assistant 下标」映射，切点调整 O(1) 查表。语义与旧实现一致：切点落在 tool_result 时回退到该 tool_result 配对的**最早** assistant 下标（覆盖并行工具调用组）；孤立 tool_result（无配对）不回退，由 `normalize_compact_tail_pairing` 兜底降级。测试 `test_snip_cut_point_rolls_back_to_earliest_tool_use` + `test_snip_cut_point_orphan_tool_no_rollback` 锁定语义不变。

- **P3 ✅ 已落地**（idle-session stable-id 保留）：
  - `/compact` 的 idle-session 路径此前已具备 busy/idle 双路径（运行中入队 `ManualCompact` 软中断 / 空闲直接 `compact_conversation_direct`），语义等价于 DSH `compactNow`。本轮将 `carry_over_message_ids` 下沉到 `compact_conversation_direct` 内部，使**所有调用方**（GUI `/compact` 空闲路径、CLI `/compact`、`precompact_for_model_switch`）自动继承未改动尾部消息的 stable id，消除 `/rewind`、导出、checkpoint 指向错误历史条目的隐患。`precompact_for_model_switch` 中原有单独调用已删除（避免重复）。

回归测试（10 个新增，`context::tests`）：
- P0：`test_compact_with_llm_shrink_validation_rejects_oversized_summary`、`test_pipeline_short_circuits_llm_when_trim_reaches_target`
- P1：`test_resolve_summarization_target_precedence`、`test_resolve_model_compaction_policy_exact_match`、`test_precompact_for_model_switch_preserves_stable_ids_via_carry_over`
- P2：`test_compaction_event_audit_fields_roundtrip`、`test_compaction_event_usage_from_model_usage`、`test_compaction_prompt_has_fixed_structure_and_merge_rule`
- P2.9：`test_snip_cut_point_rolls_back_to_earliest_tool_use`、`test_snip_cut_point_orphan_tool_no_rollback`

验证：`cargo test -p sinocode-core --lib` 2622 项全绿、`cargo clippy -p sinocode-core --all-targets -- -D warnings` 零告警、`rustfmt --check` 通过、`check-wiring.ps1` 145 条契约 0 失败 / 0 新增零引用模块。

### 复查修复（v1.0.619）

复查时发现两处实现缺陷并修复：

- **P1.4 stable-id 丢失**：`precompact_for_model_switch` 调 `compact_conversation_direct` 后经 `prompt_message_to_chat` 重建消息，会丢 `id`/`tool_calls`/`tool_call_id`，违反 P3 稳定 id 迁移约定（`/rewind`、导出、checkpoint 全部会指向错误历史条目）。修复：v1.0.619 起 `carry_over_message_ids` 已下沉到 `compact_conversation_direct` 内部，所有调用方（GUI `/compact` 空闲路径、CLI `/compact`、`precompact_for_model_switch`）自动继承 stable id，无需各自单独处理。回归测试 `test_precompact_for_model_switch_preserves_stable_ids_via_carry_over`。
- **P1.5 用量记账错模型**：摘要路由到 `summarization_model` 后，`account_aux_usage` 仍记到 `compact_model` 账上（路由到更小模型时用量被记到主模型，成本统计失真）。修复：按实际摘要模型 `summarization_model` 记账。

## 六、结论

SinoCode 已有「锚点估算 + 4 层管线 + 确定性天花板 + 冷却闸门 + 无效熔断 + 上下文超限重试 + 防递归摘要 + shrink validation + 模型切换预压 + 摘要路由 + 独立策略表 + 事件审计 + 固定结构 + O(1) 配对 + stable-id 保留」，**事故类问题（16:33-16:55 连压）已修复，DSH 全部核心机制已对齐**。

剩余结构性差异（非缺失，是设计取舍）：
- SinoCode 摘要 prompt 是 **6 段固定结构**（Goal / Constraints & Preferences / Progress(Done/In Progress/Blocked) / Key Decisions / Next Steps / Critical Context），DSH 是 **8 段不同命名**（Primary Request / Key Concepts / Files & Code / Errors & Fixes / Pending Jobs / Current Work / Next Step / Critical Context）。两者语义等价，SinoCode 的 Progress 段三子段覆盖了 DSH 的 Pending Jobs + Current Work + Errors & Fixes。
- SinoCode 的 `enforce_context_ceiling` 5 级兜底比 DSH 的 shrink validation 更激进，适合弱模型场景；DSH 的 shrink validation 是单一阈值检查，SinoCode 两者都有。
- SinoCode 有「冷却闸门 + 无效熔断」双兜底（Pi 和 DSH 都没有），弱模型反复失败时不再烧 LLM。
