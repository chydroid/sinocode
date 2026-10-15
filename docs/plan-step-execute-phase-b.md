# Phase B 实施计划：消除 `step_execute` 内串/并行双路径的后处理重复

> **本文件是自包含的**：全新会话只读本文件即可开工，无需任何前置上下文。
> 状态：待执行 | 基线：SinoCode v1.0.421（`8192ec3`）| 风险等级：**高**

---

## 0. 前置：Phase A 已完成什么（**必读，不要重做**）

v1.0.417 已完成 Phase A（补漏），落地如下：

- **已补**：`publish_tool_started` / `publish_tool_completed` 并发侧缺失 →
  已在 `filtered_concurrent` 构造后与并发 Ok 分支各补一处。
- **已判定不可达并留注释**（4 项）：`create_checkpoint` / `task_mutation_observed` /
  `is_anchor_reread_tool`（触发条件都是写工具，而注册表中真实存在的写工具均
  `parallelizable(false)`）、`maybe_spawn_background_watch`（唯一写入点是 executor
  对 `run_command` 的 `ConvertedToBackground` 分支，`run_command` 亦 `parallelizable(false)`）。
  注释里已写明**升级条件**：若将来把写工具或 `run_command` 标记为可并发，必须同时补这 4 项。

**所以本轮 Phase B 的目标不是"补漏"，而是"消除结构性重复"——让未来新增检查只需写一处。**

---

## 1. 目标

把 `step_execute` 内「串行执行」与「并行执行」两份手工同步的**后处理逻辑**，
合并为**一条共享实现 + 两个只负责调度的薄分支**，对齐 Pi 的
「共享原语 + 薄调度器」形态。

**判定标准**：任一工具调用完成后要做的每件事（记账、审计、事件、记录、限流判定……）
在代码里**只有一处实现**。

---

## 2. 已核实的事实（行号基于 v1.0.421，动手前请复核）

| 项 | 值 |
|---|---|
| `agent.rs` 总行数 | 28,785 |
| `step_execute` 范围 | `:15918` – `:17650`，共 **1,733 行** |
| 串/并行分叉点 | `:16207`（`registry.is_parallelizable(&tc.function.name)`） |
| 历史"并行路径遗漏"修复注释 | 9 处，集中在 `:16493` ~ `:16810` |

9 处修复的分布（同一件事被修多次 = 结构性重复的证据）：

| 行号 | 内容 |
|---|---|
| `:16493` / `:16514` / `:16735` | Bug H1：并行路径遗漏 **E2 计数**（修了 **3 次**） |
| `:16627` / `:16775` | Bug H2：并行路径遗漏 **E3 审计**（修了 **2 次**） |
| `:16651` | BUG-032：并行路径遗漏 **file_activity 记录** |
| `:16659` | BUG-002：并行路径遗漏 **软中断注入** |
| `:16670` / `:16810` | Bug H1：并行路径遗漏 **E2 limit 检查**（修了 **2 次**） |

**同一类问题被修 3 次，说明"补一处漏另一处"这个循环没有尽头。**

### Step 1（你必须先做）：实测当前不对称清单

**不要假设两侧已经一样**。Phase A 只补了 2 项事件发布，历史注释里提到的那几类
是否真的对称、还有没有注释没提到的差异，**必须逐项实测**。

做法：
1. 通读 `:16207` 分叉点到两条分支结束的代码
2. 列出「串行侧做了、并行侧没做」和「并行侧做了、串行侧没做」的所有项
3. 每项标注：行号、作用、缺失时的后果（静默失效 / 报错 / 仅影响 UI）
4. 若某项**本应**两侧都有 → 列入本轮合并范围
   若某项**本应**只有一侧 → 加注释说明为什么（Phase A 已示范这种做法，照此办理）

**把这份清单写进你的最终报告**，它是本轮最有价值的产出之一。

---

## 3. Pi 的参考设计（只读借鉴）

`E:\develop\sinocode-ref\pi\packages\agent\src\agent-loop.ts`：

```
prepareToolCall            (:707)  守卫；有副作用的钩子只跑一次
executePreparedToolCall    (:820)  执行
finalizeExecutedToolCall   (:853)  后处理：结果整形 / 事件 / 记账

executeToolCallsSequential (:530)  薄封装：for 循环
executeToolCallsParallel   (:586)  薄封装：prepare 串行前置 → 并发执行 → 按索引序 finalize
```

关键手法：
- **并行路径的 prepare 也是串行前置的**（`:604`），所以 `beforeToolCall` 这类有副作用的
  钩子只执行一次
- **finalize 无论串行并行都走同一份**，所以记账/审计不可能漏
- 两个调度器的差异**被压缩到只剩"怎么调度"**
- 并发结果顺序由 `Promise.all`（`:646`）按数组索引顺序产出保证

**本项目的对应关系**：`process_tool_calls` 已经是这个形态（Phase 0 核实过：
Phase 2 仅 22 行纯调度、Phase 3 是单一共享管线）——**可以拿它当本项目的内部范例**。
`step_execute` 要改成的就是这个样子。

---

## 4. 实施步骤

### Step 1 — 建立基线（**必做，不可跳过**）

```bash
cd /e/develop/sinocode
CARGO_INCREMENTAL=0 cargo test -p sinocode-core --lib
```

**v1.0.421 已知基线**：`1919 passed; 1 failed`，
唯一失败为 `agent::tests::test_p01_prepare_request_passing_gate`（**v1.0.415 起即存在，
非你引入**）。`sinocode-tools` 另有 `executor::tests::test_run_command_background`
（全量并行下时序敏感、单独跑通过）。

**把这个基线记进报告**，后续每一步都与它比对。出现上述之外的失败 = 你引入的回归。

> ⚠️ **必须加 `CARGO_INCREMENTAL=0`**（`ci.yml:22` 有此约定）。否则本机会遇增量缓存锁文件
> `拒绝访问 (os error 5)` → 对象文件残缺 → 链接期数百个 `LNK2019`，
> **与代码正确性无关**（`cargo check` 能过），但极易误判。
>
> ⚠️ 编译/测试很慢（core 全量约 80 秒 + 编译常超 5 分钟）。
> **必须用 `run_in_background: true` 跑长命令并等通知**，短 foreground 超时会被 SIGTERM。
>
> 注：doctest 失败（`Os { code: 231, "所有的管道范例都在使用中" }`）是 Windows 句柄耗尽，
> 纯环境问题，条数随负载波动，**不要试图去修**。

### Step 2 — 提交实测不对称清单（见 §2 Step 1）

先出清单，再动代码。

### Step 3 — 抽取共享后处理

把两条分支里重复的后处理收拢为一个方法，例如：

```rust
/// 工具调用完成后的统一后处理：事件 / 记账 / 审计 / 记录 / 限流判定
/// 串行与并行共用此实现——新增检查只需改这一处。
async fn finalize_tool_call(&mut self, idx: usize, /* …最小必要参数… */) { … }
```

要求：
- 参数保持最小——只传两侧都需要的、或从索引可取到的
- 方法内**不得**再按"串行/并行"分支
- 迁移时逐项对照 Step 2 的清单，每迁一项跑一次全量测试

### Step 4 — 两个分支瘦身为纯调度

分支内只保留"怎么执行"，其余全部委托给 Step 3 的方法。

### Step 5 — 验证与提交

```bash
CARGO_INCREMENTAL=0 cargo test -p sinocode-core --lib
CARGO_INCREMENTAL=0 cargo clippy -p sinocode-core --all-targets
```

---

## 5. 护栏（**违反即视为工作失败**）

| 禁止 | 原因 |
|---|---|
| 禁改 `process_tool_calls` | 已是目标形态（Phase 2 仅 22 行调度 + Phase 3 单一共享管线），改它是纯风险 |
| 禁改压缩/上下文管理代码（`context.rs`、`compaction_*.rs`、`oversized_compaction.rs`、`token_counter.rs`） | **事故驱动**调优区（注释密布"22 连压实测"），静默变化可能几个月后才暴露 |
| 禁改 `run()`（1,458 行） | 一次只动一个方法，否则无法归因 |
| **禁改变并行判定口径**（`is_parallelizable`） | 会引入新的写冲突面，属独立议题 |
| **禁放宽/收紧 `parallelizable` 标记** | 同上；且会让 Phase A 注释里写明的"升级条件"失效 |
| 禁把 Phase A 判定为"不可达"的 4 项硬塞进并发侧 | 它们的触发条件是 `parallelizable(false)` 的工具，并发侧根本走不到；硬塞会写无人可达的分支 |
| 禁全仓 `cargo fmt` | 项目铁律：只格式化改动文件 |
| 禁全仓搜改 `self.messages` 相关逻辑 | 跨轮次状态污染类 bug 极难定位 |
| 禁跳过 Step 1 建立基线 | 否则无法区分「既有失败」与「本次引入」 |

---

## 6. 验收标准

1. Step 2 的不对称清单**每一项**都有明确处置（合并 / 加注释说明为何只需一侧）
2. 工具调用完成后的每项检查在代码里**只有一处实现**
3. `step_execute` 行数**显著下降**（报告重构前后行数对比）
4. 结果仍按**原始索引顺序**写入 `self.messages`（`tool_call` 与 `tool_result` 严格
   一一对应，防 API 400）
5. 事件配对完整：既有测试 `test_run_tool_call_invalid_json_pairs_finished`、
   `test_process_tool_calls_pairs_finished_for_exec`、
   `test_concurrent_turn_publishes_tool_started_and_completed`、
   `test_write_tools_are_never_parallelizable` 必须仍通过
6. 全量测试与基线**逐条比对无新增失败**；`clippy --all-targets` 零警告
7. 新增/更新回归测试，锁定"两类路径产出一致"这一属性
8. 版本号按铁律递增（1.0.421 → 1.0.422），跑 `pwsh scripts/sync-version.ps1`
   （**从 Bash 调 `pwsh` 会被安全策略拦，必须用 PowerShell 工具**）
9. 更新 `CHANGELOG.md` 顶部新版本段

---

## 7. 回滚

每步单独提交：

```bash
git log --oneline -6
git revert <sha>
```

基线是 v1.0.421（`8192ec3`），随时可回。

---

## 8. 参考资料

- 差距分析报告（完整证据链 + 三处已修正的认知）：`docs/pi-gap-analysis-2026-10.md` §3.2 / §3.5
- Pi 参考源码：`E:\develop\sinocode-ref\pi\packages\agent\src\agent-loop.ts`（`:530-660`, `:707`, `:820`, `:853`）
- **本项目内部范例**：`process_tool_calls`（已达成目标形态，参考它的 Phase 1/2/3 分层）
- 9 处历史修复注释现场：`crates/sinocode-core/src/agent.rs`
  `:16493` `:16514` `:16627` `:16651` `:16659` `:16670` `:16735` `:16775` `:16810`
- Phase A 的注释示范（"为何不可达 + 升级条件"的写法）：搜索 `并发侧不可达` 或 `升级条件`

---

## 9. 重要提醒：本项目此前三次「判断失误」的教训

同一会话内，前三轮对标工作中出现了三次同类错误——**看到"不一致/不整齐"就当成缺陷，
没先问"它在这里是否正确"**：

1. 误判 `suggested_keep_recent` 是高价值缺口 → 实际已被 `enforce_context_ceiling` 兜底
2. 误判 `log_entry` 顺序是数据正确性问题 → 实际该审计日志**生产代码从不回读**
3. 误判 `truncate_at` "方向相反"是缺陷 → 实际**流式场景下保留尾部才是正确设计**

**所以本轮请务必**：每发现一处"两边不一样"，先判断它**在该场景下是否正确**，
再决定是"合并"还是"加注释说明差异是设计"。不要为了消除差异而消除掉正确行为。
