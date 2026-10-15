# P0 实施计划：消除工具执行串/并行双路径（`step_execute`）

> **本文件是自包含的**：一个全新的会话只读本文件即可开工，无需任何前置上下文。
> 状态：待执行 | 基线：SinoCode v1.0.416（`f0a4b60`）| 风险等级：**高**

---

## ⚠️ 重要：本计划已修订过一次，请先读这一段

**初版把靶点搞错了**：初版说问题在 `process_tool_calls`，并把它列为"最小切口"。
**这是错的**，实施阶段逐行核实后已推翻：

- `process_tool_calls`（`:20288-20845`，558 行）**已经是目标形态**——
  Phase 2 只有 22 行纯调度分叉（两个分支都只往 `results_by_idx` 填），
  Phase 3 是单一共享后处理管线。**此处无可重构的结构性重复。**
- 真正的双路径重复在 **`step_execute`**（`:15918-17581`，**1,663 行**），分叉点 `:16171`。

初版还漏报了规模：并行路径遗漏类修复注释**不是 4 处而是 9 处**。

**所以：不要动 `process_tool_calls`。靶子是 `step_execute`。**

---

## 0. 一句话目标

把 `step_execute` 里「串行执行」与「并行执行」两份**手工同步的重复代码**，
先**补齐两侧缺失的能力**（零重构），再考虑合并结构。

---

## 1. 为什么必须做（已核实的证据）

### 1.1 九处「并行路径遗漏」类修复，同一根因

| 位置 | 注释 |
|---|---|
| `:16441` / `:16462` / `:16665` | Bug H1：并行工具路径遗漏 **E2 计数**（同一处重复修 3 次） |
| `:16557` / `:16705` | Bug H2：并行工具路径遗漏 **E3 审计**（修 2 次） |
| `:16600` / `:16740` | Bug H1：并行工具路径遗漏 **E2 limit 检查**（修 2 次） |
| `:16581` | BUG-032：并发工具路径遗漏 **file_activity 记录** |
| `:16589` | BUG-002：并发工具路径遗漏 **软中断注入** |

**每次都补上了，根因未变**；且并行分支**内部**也在自我复制（E2 计数被修 3 次）。

### 1.2 约 6 项能力只存在于一侧

在 `step_execute` 内各**仅出现 1 次**，即只有串行侧有，**并发侧缺失**：

- `create_checkpoint` —— checkpoint 创建
- `publish_tool_started` / `publish_tool_completed` —— 事件发布
- `task_mutation_observed` —— 任务变更观测
- `maybe_spawn_background_watch` —— 后台 watch
- `is_anchor_reread_tool` —— 锚点重读

（`parallelism_budget` 两侧都有，共 6 处。）

**⚠️ 这 6 项的缺失是"静默的"**：不报错，只是并发轮次下这些能力压根没运行。
这是本次改造的**主要收益来源**，也应是第一步。

---

## 2. 执行策略：**先补漏，后重构**（重要）

初版计划直接要求重构，**这是错的优先级**。理由：

- **补漏是纯增量**：把缺失的调用加到并发侧，不动现有结构。风险低、可逐项验证。
- **重构是纯结构变更**：1,663 行、双层嵌套 `} else {`，一旦行为漂移极难归因。
- 补漏完成后，剩余差异可能已大幅缩小，届时再评估是否值得重构。

**所以本计划分两阶段，Phase A 是本轮的必做项，Phase B 需另行决策。**

### Phase A — 补齐不对称（本轮做）

对 §1.2 列出的每一项，逐一判断：

1. 该能力在并发侧**是否应该**执行？
   - **应该** → 在并发侧补上调用点
   - **不应该**（例如 checkpoint 只在串行语义下有意义）→ 在代码里加注释说明**为什么**并发侧不需要，避免下一个维护者又"补"一遍
2. 每补一项，跑一次全量测试比对基线。
3. 补齐后**新增回归测试**：构造一个"并发轮次下该能力生效"的用例。

> ⚠️ **对 `create_checkpoint` 格外谨慎**：新增 checkpoint 会改变落盘行为，
> 可能影响崩溃恢复语义。动手前先读 `checkpoint.rs` 确认它是否幂等、
> 在并发场景下重复创建是否有副作用。**若语义不清，跳过它并在报告中说明**。

### Phase B — 结构合并（本轮不做，需另行决策）

把两侧的公共后处理收拢成共享管线，对齐 Pi 的三个原语 + 两个薄调度器。
**只有在 Phase A 完成、且实测确认剩余重复仍值得处理时才启动。**

---

## 3. Pi 的参考设计（`E:\develop\sinocode-ref\pi`）

`packages/agent/src/agent-loop.ts`：
- `prepareToolCall`（`:707`）—— 守卫（`beforeToolCall` 等副作用只跑一次）
- `executePreparedToolCall`（`:820`）—— 执行
- `finalizeExecutedToolCall`（`:853`）—— 后处理（结果整形、事件、记账）
- `executeToolCallsSequential`（`:530`）/ `executeToolCallsParallel`（`:586`）
  ——两个薄调度器，**差异只剩"怎么调度"**

关键手法：**并行路径的 prepare 也是串行前置的**（`:604`），
所以有副作用的钩子只跑一次；finalize 无论串行并行都走同一份，所以审计/记账不可能漏。

---

## 4. Step 0：建立基线（**必做，不可跳过**）

```bash
cd /e/develop/sinocode
CARGO_INCREMENTAL=0 cargo test -p sinocode-core -p sinocode-tools --no-fail-fast
```

**v1.0.416 已知既有失败（不是你引入的）**：
- `agent::tests::test_p01_prepare_request_passing_gate`
- doctest 5 项：`context_reference.rs:155` / `log_redact.rs:27` / `util.rs:15` / `agent.rs:87` / `types.rs:759`
  （实测报 `Os code 231`，属 rustc spawn 环境问题）
- `executor::tests::test_run_command_background`：全量并行下时序敏感，**单独运行通过**

**把这份基线记下来**，后续每一步都与它比对。出现上述之外的失败 = 你引入的回归。

> ⚠️ **必须加 `CARGO_INCREMENTAL=0`**。否则本机会遇增量缓存锁文件 `拒绝访问 (os error 5)`
> → 对象文件残缺 → 链接期数百个 `LNK2019`。这**与代码正确性无关**（`cargo check` 能过）。
> `ci.yml:22` 已有此约定。
>
> ⚠️ 编译/测试很慢（core 全量测试约 2-3 分钟，加编译常超 5 分钟）。
> **必须用 `run_in_background: true` 跑长命令并等通知**，短 foreground 超时会被 SIGTERM。

---

## 5. 护栏（**违反即视为工作失败**）

| 禁止 | 原因 |
|---|---|
| **不得改动 `process_tool_calls`** | 它已是目标形态，改它是纯粹的风险 |
| 不得改动压缩/上下文管理代码（`context.rs`、`compaction_*.rs`、`oversized_compaction.rs`、`token_counter.rs`） | 该区域**事故驱动**调优而来（注释密布"22 连压实测"），静默变化可能几个月后才暴露 |
| 不得改动 `run()`（1,458 行） | 一次只动一个方法，否则无法归因 |
| 不得做 Phase B 的结构合并（除非明确指示） | 高风险，须先完成 Phase A 并评估 |
| 不得全仓 `cargo fmt` | 项目铁律：只格式化改动文件 |
| 不得全仓搜改 `self.messages` 相关逻辑 | 跨轮次状态污染类 bug 极难定位 |
| 不得跳过 Step 0 建立基线 | 否则无法区分「既有失败」与「本次引入」 |

---

## 6. 验收标准

1. §1.2 的 6 项能力：要么在并发侧补齐，要么有注释说明为何不需要。**不接受沉默。**
2. 9 处「并行路径遗漏」的历史修复逻辑**全部收拢到单一实现**（消除并行分支内部的自我复制）。
3. 结果仍按**原始索引顺序**写入 `self.messages`（`tool_call` 与 `tool_result` 严格一一对应，防 API 400）。
4. `ToolCallStarted` / `ToolCallFinished` 事件配对完整（既有测试
   `test_run_tool_call_invalid_json_pairs_finished`、`test_process_tool_calls_pairs_finished_for_exec` 必须仍通过）。
5. **每补一项都要有覆盖它的回归测试**（尤其并发轮次下的生效验证）。
6. 全量测试与基线**逐条比对无新增失败**；`CARGO_INCREMENTAL=0 cargo clippy -p sinocode-core --all-targets` 零警告。
7. 版本号按项目铁律递增，并跑 `pwsh scripts/sync-version.ps1`（从 Bash 调 `pwsh` 会被安全策略拦，须用 PowerShell 工具）。
8. 更新 `CHANGELOG.md` 顶部新版本段。

---

## 7. 回滚

每项补漏单独提交。出问题：

```bash
git log --oneline -5
git revert <sha>
```

基线是 `v1.0.416`（`f0a4b60`），随时可回。

---

## 8. 参考资料

- 差距分析报告（完整证据链 + 本次修正记录）：`docs/pi-gap-analysis-2026-10.md` §3.2 / §3.5
- Pi 参考源码：`E:\develop\cnoder-ref\pi\packages\agent\src\agent-loop.ts`（`:530-660`, `:707`, `:820`, `:853`）
- 9 处历史 bug 注释现场：`crates/sinocode-core/src/agent.rs` `:16441` `:16462` `:16557` `:16581` `:16589` `:16600` `:16665` `:16705` `:16740`
- 6 项单侧能力：`create_checkpoint` / `publish_tool_started` / `publish_tool_completed` / `task_mutation_observed` / `maybe_spawn_background_watch` / `is_anchor_reread_tool`

