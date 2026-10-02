# P0 重构实施计划：消除 `process_tool_calls` 串行/并行双路径

> **本文件是自包含的**：一个全新的会话只读本文件即可开工，无需任何前置上下文。
> 状态：待执行 | 基线：CnCoder v1.0.416（`f0a4b60`）| 风险等级：**中高**

---

## 0. 一句话目标

把 `process_tool_calls` 里「串行执行」与「并行执行」两份**手工同步的重复代码**，重构成
「**一条共享后处理管线 + 两种调度策略**」，从此消除「在串行路径加了检查、忘记加到并行路径」这一整类缺陷。

---

## 1. 为什么必须做（实证，不是推测）

代码里已经留下 **4 个同一根因的 bug 修复痕迹**，每一条都是「串行路径有、并行路径漏」：

| 位置 | 注释原文 |
|---|---|
| `agent.rs:16512` | 「并行工具路径遗漏 E3 审计。注入工具 token 统计（**与串行路径 7586 行一致**）」 |
| `agent.rs:16535` | 「并发工具路径遗漏 file_activity 记录（**与串行路径 9251 对称**）」 |
| `agent.rs:16544` | 「并发工具路径遗漏软中断注入（**与串行路径 9257 对称**）」 |
| `agent.rs:16550` | 「并行工具路径遗漏 E2 limit 检查（**与串行路径 7592 行一致**）」 |

**每次都补上了，但根因（两份手工同步的代码）从未消除。** 第 5、6 个同类 bug 必然还会出现，
且症状是「静默的功能缺失」——不报错，只是某项审计/统计/保护悄悄不生效。

### 量级背景

- `agent.rs` 共 28,343 行，单个 `impl AgentLoop` 块 **19,092 行**（`:3338`–`:22429`），占 67%
- 块内 263 个方法；`AgentLoop` 74 个字段；`match` 语句 163 处
- `process_tool_calls` 约 564 行，内部有 `Phase 1/2/3` 三段式结构 + 守卫 + 并行调度 + 结果归位 + 全套审计 hook
- 最大方法 `step_execute` 1,663 行、`run` 1,458 行、`step_decide` 1,281 行

**结论**：`process_tool_calls` 已经大到「不重读全文就无法安全修改」的程度，而它内部恰好藏着
一个会反复产生同类缺陷的结构性重复。这是收益/风险比最好的一个切口。

---

## 2. Pi 的参考设计（`E:\develop\cncoder-ref\pi`）

Pi 把「执行工具调用」拆成**三个共享原语 + 两个薄调度器**，总长约 130 行
（`packages/agent/src/agent-loop.ts:530-660`）：

```
prepareToolCall              (:707)  —— 守卫（beforeToolCall 等副作用只发生一次）
executePreparedToolCall      (:820)  —— 执行
finalizeExecutedToolCall     (:853)  —— 后处理（结果整形、事件、记账）

executeToolCallsSequential   (:530)  —— 薄封装：for 循环，依次 prepare→execute→finalize
executeToolCallsParallel     (:586)  —— 薄封装：prepare 串行前置 → Promise.all 并发 → 按索引序 finalize
```

**关键设计点**：`prepare` 在并行路径里也是**串行前置**的（`:604`），所以 `beforeToolCall`
这类有副作用的钩子只跑一次；`finalize` 无论串行并行都走同一份，所以审计/记账不可能漏。
两个调度器的差异**被压缩到只剩「怎么调度」这一个维度**。

并发结果顺序由 `Promise.all`（`:646`）按数组索引顺序产出保证。

---

## 3. 改造步骤（依赖序，每步独立可提交）

### Step 1 — 建立基线（**必做，不可跳过**）

```bash
cd /e/develop/cncoder
CARGO_INCREMENTAL=0 cargo test -p cncoder-core -p cncoder-tools --no-fail-fast
```

**已知既有失败（v1.0.416 基线，不是你引入的）**：
- `agent::tests::test_p01_prepare_request_passing_gate`
- doctest 5 项：`context_reference.rs:155` / `log_redact.rs:27` / `util.rs:15` / `agent.rs:87` / `types.rs:759`
- `executor::tests::test_run_command_background`：全量并行下时序敏感，**单独运行通过**

**把这份基线记下来**。后续每一步都要与它比对，出现新失败即视为回归。

> ⚠️ **必须加 `CARGO_INCREMENTAL=0`**。否则本机会遇到增量缓存锁文件 `拒绝访问 (os error 5)`
> → 对象文件残缺 → 链接期数百个 `LNK2019`。这**与代码正确性无关**（`cargo check` 能过），
> 但会让人误判成代码错误。`ci.yml:22` 已有此约定。

### Step 2 — 抽出共享后处理管线

在 `process_tool_calls` 内部把「执行结果 → 记账/事件/消息」这段提取成一个函数，例如：

```rust
// 单一实现，串行与并行共用
fn finalize_tool_result(&mut self, idx: usize, item: &Pending, result: (Result<...>, u64)) { ... }
```

把目前散落在并行分支与串行分支里**重复的**逻辑全部收拢于此，至少包括这 4 类
（对应 §1 的 4 个历史 bug）：

1. 工具 token 统计（E3 审计）
2. `record_file_activity`（file_activity 记录）
3. 软中断注入
4. E2 limit 检查

> 动手前请**逐条核对**这 4 类逻辑当前在两个分支里是否真的都有。有的可能已经不对称，
> 顺手补齐（这本身就是本次改造的额外收益）。

### Step 3 — 两个薄调度器

```rust
// 只读轮：并发执行，按原始索引归位
// 非只读轮：顺序执行
```

保持现有判定口径不变：仅当 `exec_batch.len() >= 2 && all_readonly` 才并发
（`agent.rs:20415` 附近）。**不要顺手放宽并行范围**——那是另一个话题，会显著放大风险。

### Step 4 — 验证与提交

```bash
CARGO_INCREMENTAL=0 cargo test -p cncoder-core --lib      # 与基线比对
CARGO_INCREMENTAL=0 cargo clippy -p cncoder-core --all-targets   # 零警告
```

提交信息里请写明「本次统一了串行/并行路径」并列出统一了哪几类逻辑。

---

## 4. 护栏（**违反即视为工作失败**）

| 禁止 | 原因 |
|---|---|
| 不得改动压缩/上下文管理相关代码（`context.rs`、`compaction_*.rs`、`oversized_compaction.rs`、`token_counter.rs`） | 该区域是**事故驱动**调优出来的（注释里密布「22 连压实测」等），静默行为变化可能几个月后才暴露 |
| 不得放宽并行判定口径（`all_readonly` / `>= 2`） | 会引入新的写冲突面，属另一个议题 |
| 不得顺手重构 `step_execute`（1,663 行）或 `run`（1,458 行） | 一次只动一个方法，否则无法归因 |
| 不得做全仓 `cargo fmt` | 项目铁律：只格式化改动文件 |
| 不得全仓搜改 `self.messages` 相关逻辑 | 跨轮次状态污染类 bug 极难定位 |
| 不得跳过 Step 1 建立基线 | 否则无法区分「既有失败」与「本次引入」 |

---

## 5. 验收标准

1. `process_tool_calls` 内**不再存在**「串行一份、并行一份」的重复后处理逻辑
2. 4 类逻辑（token 统计 / file_activity / 软中断 / E2 limit）**只有一处实现**
3. 结果仍按**原始索引顺序**写入 `self.messages`（`tool_call` 与 `tool_result` 严格一一对应，防 API 400）
4. `ToolCallStarted` / `ToolCallFinished` 事件配对完整（既有测试 `test_run_tool_call_invalid_json_pairs_finished`、
   `test_process_tool_calls_pairs_finished_for_exec` 必须仍通过）
5. 全量测试与基线**逐条比对无新增失败**；clippy 零警告
6. 版本号按项目铁律递增，并跑 `pwsh scripts/sync-version.ps1`（从 Bash 调 `pwsh` 会被安全策略拦，须用 PowerShell 工具）

---

## 6. 回滚

每一步单独提交。若某步引入回归：

```bash
git log --oneline -5      # 找到出问题的那次提交
git revert <sha>          # 或 git reset --hard <上一个好 sha>
```

基线是 `v1.0.416`（`f0a4b60`），随时可回到这里。

---

## 7. 参考资料

- 差距分析报告（含该问题的完整证据链）：`docs/pi-gap-analysis-2026-10.md` §3
- Pi 参考源码：`E:\develop\cncoder-ref\pi\packages\agent\src\agent-loop.ts`（`:530-660`, `:707`, `:820`, `:853`）
- 4 个历史 bug 的注释现场：`crates/cncoder-core/src/agent.rs` `:16512` / `:16535` / `:16544` / `:16550`
