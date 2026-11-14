# Task Graph 会话—任务映射：专项规划

> 状态：**已实施（M0–M5 完成；M5 主循环接线 + 宿主落盘 + 订阅增量流 + CLI/TUI/GUI 消费入口已做；阻塞变化回调（等价 Pi `subscribeBlocked`）未做；对外不宣称「完整任务图调度可用」**）
> 立项日期：2026-10-25
> 最近更新：2026-10-26（M3 图投影/watch、M4 调度与阻塞原因、M5 重启恢复 + 主循环接线/宿主落盘 + 订阅增量流 + CLI `/task-graph` / TUI 面板 / GUI `TaskGraphPanel` 消费入口）
> 对应差距项：`docs/pi-gap-analysis-2026-10.md` §9-7（P4，此前标记「立项挂起」）
> Pi 参考实现：`D:\develop\pi\packages\durable\src\harness\task-graph.ts`、`scheduler.ts`、`../types.ts`
>
> **2026-11-14 补记**：本文写作时引用的 `swarm.rs` 孤岛模块，经全仓核实为零生产引用后
> 已删除（`lib.rs` 的 `pub mod` 声明一并移除），并在 `AGENTS.md` §1 加了零引用棘轮防复发。
> 下文所有 `swarm.rs` 引用都是**当时的核实证据**，不再指向现存文件；「不得复用为
> task graph 底座」的结论仍然成立。

---

## 0. 一句话结论

SinoCode **没有** task graph 的可用实现，也**没有**专项规划文件；现有代码只有一组未接线的协议骨架（`TaskGraphNodeSpec` + 4 个 `Comm*Graph` 变体）和一个自述为「孤岛模块」的 `swarm.rs`。
本文件是该能力的**唯一规划来源**，按 M0–M5 六个阶段推进，每阶段独立可交付、可验收、可回滚。

---

## 1. 核实记录：是否已有人做/已有人规划

### 1.1 代码现状（逐条核实，非推测）

| 位置 | 实际内容 | 是否可用 |
|---|---|---|
| `crates/sinocode-core/src/protocol.rs:782` | `TaskGraphNodeSpec { id, content, kind, depends_on, priority }` | 仅数据结构，无执行语义 |
| `crates/sinocode-core/src/protocol.rs:287-308` | `CommSeedGraph` / `CommExpandNode` / `CommCompleteNode` / `CommInjectGap` | 仅协议枚举 |
| `crates/sinocode-core/src/protocol.rs:457-460` | 上述变体只在 `id()` 里被取出消息 ID | **无任何处理端**，收到即无响应 |
| `crates/sinocode-core/src/swarm.rs:18-26` | 文件头自述「已实现但未接入业务路径（孤岛模块）」，明确「接入前不应在 UI 或文档中宣称支持多智能体协调」 | 基础设施储备，未启用 |
| `crates/sinocode-core/src/session_store/mod.rs:296` | `SessionStore`，会话持久化为 JSONL（`SessionJsonlHeader` / `SessionJsonlMessage` / `SessionJsonlMeta`，1592/1607/1618） | 有会话存储，但**无「会话内多对话」实体** |
| 全仓 `conversation` 检索 | 仅表示「消息历史 / 上下文文本」（如 `conversation_history_json`、`serialize_conversation_*`、`ConversationExporter`） | **无 `ConversationId` 概念** |

结论：协议层留了名字，执行层、持久层、调度层、视图层**全部缺失**。不存在「做到一半」的实现，也不存在需要复用的私有分支。

### 1.2 文档现状

- `docs/pi-gap-analysis-2026-10.md:461`：把 task graph 归入「定期调度」差距，指向 Pi 的 `durable/harness/task-graph.ts`。
- `docs/pi-gap-analysis-2026-10.md:511`：P4 标记「⏳ 立项挂起」，理由为「须先定会话-任务映射模型，再切 hook 入口」。
- `docs/` 下其余 8 个 `plan-*.md`：均与本项无关（双路径执行、script 工具、异步结果、MCP OAuth 评估等）。

结论：**只有一句「挂起」，没有规划**。本文件即为补上该空白。

---

## 2. Pi 参考实现解剖

### 2.1 三层实体（这是整个设计的基石）

Pi 的模型不是「一个会话跑一个 agent」，而是**三个正交实体**：

```
Session（会话，持久化边界，提供 commit 流）
  └── Task（任务，可恢复的执行单元，有 checkpoint / 状态机 / 归属）
        └── Conversation（对话，可被任务独占或与根会话共享）
```

- `TaskId`、`ConversationId` 均为带品牌（branded）的强类型 ID，`ROOT_CONVERSATION_ID = 1` 是保留值。
- 一个 Task **必须**声明 owner（`TaskOptions.ownership` 必填，源码注释：「a task always names its owner」）。
- 一个 Task 可以**拥有多个** Conversation（`TaskGraphNode.conversations: readonly ConversationId[]`，按 ID 排序）。
- Conversation 有两种归属：**task-owned**（随任务生命周期）与 **conversation-owned**（由 Session commit 创建，`background` 标记的任务不参与普通 idle 等待与级联中止）。

### 2.2 任务状态机（`task-graph.ts:18-29`）

```ts
type TaskGraphState =
  | { status: "pending" | "running"; phase: string }
  | { status: "waiting"; phase: string; on: TaskId[]; policy: JoinPolicy }
  | { status: "sleeping"; phase: string; until: number }   // Harness 时钟
  | { status: "completing"; outcome: TaskOutcome["status"] };
```

`LIVE_STATUSES = [pending, running, waiting, sleeping, completing]`（`:72`）。
注意 `completing` 的语义：任务已产出终态 outcome，但其名下的普通子任务尚未排空——**终态与「真正结束」分离**，这是防止级联中止误杀的关键。

`JoinPolicy = "failFast" | "allSettled"`：等待多个任务时的聚合策略。

### 2.3 图节点（`task-graph.ts:31-47`）

```ts
type TaskGraphNode = {
  id: TaskId;
  kind: string;
  conversationId: ConversationId;   // 主对话
  owner?: TaskId;                   // 缺省 = conversation-owned
  background: boolean;
  abortRequested: boolean;
  state: TaskGraphState;
  blocked?: "missing_task" | "task_too_old" | "migration_failed" | "restart_limit";
  conversations: ConversationId[];  // 该任务拥有的全部对话
};
```

图本身极简：`TaskGraph = { tasks: Record<string, TaskGraphNode> }`（`:50-53`）。

### 2.4 视图机制（`task-graph.ts:79-105`）——最值得抄的一点

`TaskGraphView` 不是轮询出来的，而是：

1. **首次观察时**在 Session 的线性化点上构建（`readOnLine`），**最后一个观察者离开时**卸载；
2. 之后**只由 Session 的 commit publication 驱动增量推进**（`observeCommits` → `advance`）；
3. commit 是持久化的，因此**视图天然跨重启一致**，不需要额外快照；
4. `blocked` 原因由调度器注入（`TaskGraphBlocking`），并订阅调度器变化做局部刷新，避免为「阻塞原因变化」写一条 commit。

这是「**持久提交流是唯一真相源，视图只是投影**」的典型实现。SinoCode 若自建一套内存态任务表，必然在重启/崩溃后与磁盘不一致——本规划明确禁止该路线。

### 2.5 调度语义

- `RunnableTaskRecord` 只包含 `pending | running | waiting | sleeping`；`completing` 不参与调度。
- `BlockedReason` 四种：定义缺失（`missing_task`）、版本过旧（`task_too_old`）、迁移失败（`migration_failed`）、重启次数超限（`restart_limit`）。
- `sleeping.until` 使用 Harness 时钟，且**中止标记不等待睡眠任务**（源码注释：「An abort mark does not wait for it」）。

---

## 3. 差距清单

| # | 能力 | Pi | SinoCode | 缺口性质 |
|---|---|---|---|---|
| G1 | `ConversationId` 实体与根对话保留值 | ✅ | ❌ | 数据模型缺失 |
| G2 | 持久化 Task 记录（checkpoint/状态/outcome） | ✅ | ❌ | 数据模型缺失 |
| G3 | Task↔Conversation 归属关系（owner / background / 多对话） | ✅ | ❌ | 映射模型缺失 |
| G4 | 任务状态机（含 `completing` 分离、`waiting.on`+`JoinPolicy`、`sleeping.until`） | ✅ | ❌ | 执行层缺失 |
| G5 | commit 驱动的图投影与实时 watch | ✅ | ❌ | 视图层缺失 |
| G6 | 阻塞原因推导与订阅 | ✅ | ❌ | 调度层缺失 |
| G7 | 重启语义（`abandonOnRestart`、`restart_limit`、崩溃恢复） | ✅ | ❌ | 恢复层缺失 |
| G8 | DAG 协议命令的服务端处理 | 概念相近 | ⚠️ 仅枚举 | 接线缺失 |

`G8` 是最容易被误判为「已做」的一项：协议变体存在，但**没有任何 handler**，属于死协议面。M0 阶段应决定其去留，不允许长期悬空。

> **实施状态（2026-10-26）**：G1–G7 库层与双侧界面接线均已落地（见 §6 M1–M5 状态说明）：
> `task/{types,state,graph,view,sched,restart,ids,sink,consume}.rs` 覆盖 G1–G7；
> 生产侧（TUI `run_agent_loop` / GUI `AppState`）与消费侧（TUI 侧面板 / GUI `TaskGraphPanel`）
> 均已完成接线。G8（DAG 协议命令 handler）仍为死协议面，未接。

---

## 4. 核心设计：会话—任务映射模型

### 4.1 SinoCode 的适配原则

Pi 的 Session 是「持久提交流 + 线性化点」的重型设施，SinoCode 的 `SessionStore` 是「JSONL 追加 + 元数据」的轻量设施。**不照搬 commit 模型**，但必须保留其不变式：

> **任务状态只能通过一次原子持久化写入变更；任何内存视图都是该写入序列的纯函数投影。**

在 SinoCode 中，这个「原子写入」对应 **JSONL 单行追加 + fsync**（现有 `SessionJsonlMessage` 机制）。因此：

- 新增 `task` 类型的 JSONL 行（与 message 行同流、单调序号），作为任务状态变更的唯一载体；
- 内存中的 `TaskGraph` 由**回放该流**得到，启动时重建，运行中增量追加；
- 禁止任何「只改内存、稍后批量落盘」的路径。

### 4.2 三层实体在 SinoCode 的落地形态

```
Session（= 现有 SessionStore 的一个会话目录）
  └── Task（新增：持久化任务记录，含 owner / checkpoint / state / outcome）
        └── Conversation（新增：会话内的命名对话；ROOT 固定 id = "root"）
```

- **根对话保留值**：`ROOT_CONVERSATION_ID = "root"`。现有「单会话单历史」等价于「Session 只含 root 对话」，因此**向后兼容**：老会话加载时自动视为只有 root 对话，无需迁移。
- **归属不变量**（照抄 Pi，不允许例外）：
  1. 每个 Task 必须有一个 owner：要么是父 `TaskId`，要么是 `ConversationId`（conversation-owned）。
  2. 每个 Conversation 最多被一个 Task 拥有；`root` 对话**永不被拥有**。
  3. `background = true` 的任务不参与 idle 等待、不随会话中止级联。
  4. 任务终态（outcome 已写）≠ 结束：名下仍有存活子任务时状态为 `completing`。

### 4.3 映射索引

单一真相源是任务记录流；内存中维护三个派生索引（全部可从流重建）：

| 索引 | 键 → 值 | 用途 |
|---|---|---|
| `by_id` | `TaskId → TaskRecord` | 主查询 |
| `by_conversation` | `ConversationId → BTreeSet<TaskId>` | 「这个对话下有哪些任务」 |
| `children` | `TaskId → BTreeSet<TaskId>` | 级联中止、`completing` 判定、`ownedTasks()` |

`by_conversation` 是用户所问「会话任务映射」的直接答案：**会话 → 对话 → 任务**两级映射，而非会话直连任务。原因：一个会话可能并行推进多条工作线（如「修 bug」与「写文档」），共享同一个 Session 但对话隔离；若压成会话直连任务，就退化为 Pi 明确避免的「一会话一 agent」模型。

### 4.4 为什么不直接复用 `swarm.rs`

| 维度 | `swarm.rs` | task graph 所需 |
|---|---|---|
| 生命周期 | 进程内内存态（`OnceLock<Mutex<HashMap>>`） | 必须持久化、跨重启恢复 |
| 状态 | `Spawned/Ready/Running/Paused/...` | 需要 `waiting.on` + `sleeping.until` + `completing` |
| 归属 | 无 | 强制 owner 不变式 |
| 通信 | tokio broadcast 通道 | 与本能力正交（任务可无通信） |
| 接线状态 | 自述孤岛，零业务调用 | 必须接入主循环 |

当时的结论是「`swarm.rs` 可保留为多智能体通信储备，但**不得**作为 task graph 底座」；该文件现已删除（见文首补记），不复用为底座的结论仍成立。两者共享的只有 `SubagentConfig` 一类配置结构。

---

## 5. 数据模型提案（Rust 草案）

> 命名与现有代码风格一致（`snake_case` 字段、`serde` 默认跳过空值）。落地时以实际类型为准，本段是契约草案而非最终代码。

```rust
/// 会话内对话 ID。`root` 为保留值，永不被任务拥有。
pub struct ConversationId(String);
pub const ROOT_CONVERSATION_ID: &str = "root";

/// 任务归属：二选一，构造时强制。
pub enum TaskOwnership {
    /// 由父任务创建
    Task(TaskId),
    /// 由对话创建（会话提交产生）
    Conversation(ConversationId),
}

/// 任务状态机。与 Pi 一一对应。
pub enum TaskState {
    Pending { phase: String },
    Running { phase: String },
    Waiting { phase: String, on: Vec<TaskId>, policy: JoinPolicy },
    Sleeping { phase: String, until_ms: u64 },
    /// outcome 已写，但名下普通子任务未排空
    Completing { outcome_status: OutcomeStatus },
    Terminal(TaskOutcome),
}

pub enum JoinPolicy { FailFast, AllSettled }

pub struct TaskRecord {
    pub id: TaskId,
    pub kind: String,
    pub ownership: TaskOwnership,
    /// 主对话
    pub conversation_id: ConversationId,
    /// 该任务拥有的全部对话（含主对话），按 ID 排序
    pub conversations: Vec<ConversationId>,
    pub background: bool,
    pub abandon_on_restart: bool,
    pub abort_requested: bool,
    pub abort_reason: Option<String>,
    pub restarts: u32,
    pub checkpoint: serde_json::Value,
    pub state: TaskState,
}

/// JSONL 中新增的行类型（与既有 message 行同流、单调 seq）
pub struct TaskEventLine {
    pub seq: u64,
    pub ts: i64,
    pub task_id: TaskId,
    pub event: TaskEvent, // Created | StateChanged | Outcome | Aborted
}
```

**持久化格式**：沿用 `session_store` 的 JSONL 机制，新增 `type: "task_event"` 行。老文件无此类行 → 空任务图，零迁移成本。

---

## 6. 分层实施计划

每阶段独立可交付、可验收；**任阶段验收不通过不得进入下一阶段**。

### M0 — 契约收敛与死协议清理（0.5 天）

**做什么**
1. 决定 `CommSeedGraph` / `CommExpandNode` / `CommCompleteNode` / `CommInjectGap` 的去留：
   - 若保留 → 明确其归属模块并在 `protocol.rs` 加注释「未接线，M3 前不得对外宣称可用」；
   - 若删除 → 一并删掉 `TaskGraphNodeSpec`，避免两套模型并存。
2. ~~在 `swarm.rs:18` 的孤岛声明旁补一行指向本文件，防止后人误当底座复用。~~
   **已作废**（文件已删除）。替代做法：防「移植不接线」的规则写入 `AGENTS.md` §1，
   由 `scripts/check-wiring.ps1` 的零引用棘轮在 CI 强制检查。

**验收**：`cargo check` 通过；`rg "CommSeedGraph"` 结果中不再出现「无处理端但对外可见」的歧义；文档引用链闭合。

**为什么先做**：两套并存的 DAG 模型（`TaskGraphNodeSpec` 的 `depends_on` 与本文的 `waiting.on`）是后续所有混乱的源头，必须先消灭歧义。

### M1 — ConversationId 与任务记录持久化（1.5 天）

**做什么**
1. 新增 `ConversationId` 与 `ROOT_CONVERSATION_ID`，落在 `sinocode-core`（建议新模块 `task/ids.rs`）。
2. 新增 `TaskRecord` / `TaskState` / `TaskOwnership` / `JoinPolicy` / `TaskOutcome` 类型（`task/types.rs`）。
3. `session_store` 增加 `task_event` 行写入与读取（追加 + fsync，复用现有 JSONL writer）。
4. 会话加载时回放出 `TaskGraph`（纯函数 `replay(events) -> TaskGraph`）。

**验收**
- 单测：`replay` 对空流、单任务、多任务、非法事件（seq 乱序/重复）均给出确定结果；
- 单测：老会话文件（无 task 行）加载后任务图为空且不报错；
- 崩溃注入：写入中途断电（模拟截断的末行）能被识别并跳过，不污染图。

### M2 — 状态机与归属不变式（2 天）

**做什么**
1. 实现状态迁移：`Pending → Running → {Waiting, Sleeping, Terminal}`、`Terminal → Completing → Terminal(settled)`。
2. 强制不变式（违反即返回错误，不静默修正）：
   - owner 必填；`root` 不可被拥有；
   - 同一 Conversation 不可被两个 Task 拥有；
   - `Completing` 期间不接受新的 checkpoint 变更。
3. 实现 `JoinPolicy`：`FailFast` 在任一依赖失败时立即中止兄弟任务；`AllSettled` 等全部终态。

**验收**
- 每条不变式一个反例单测（必须报错）；
- `JoinPolicy` 两种策略在「1 成功 + 1 失败」矩阵下的行为符合定义；
- `Completing` 判定：终态已写但子任务存活 → 状态为 `Completing`，子任务排空后转 `Terminal`。

### M3 — 图投影与 watch（1.5 天）

**做什么**
1. `TaskGraphView`：首次观察时从回放结果构建，之后由 `task_event` 追加驱动增量更新。
2. 暴露只读查询：`by_id`、`by_conversation`、`children`。
3. 提供订阅接口（`watch() -> 增量流`），供 TUI / GUI / CLI 消费。

**验收**
- 投影等价性测试：随机生成事件序列，增量投影结果 == 全量回放结果（属性测试，≥1000 次）；
- 观察者全部离开后视图卸载，无内存泄漏（用引用计数断言）。

> **实施状态（2026-10-25）**：第 1、2 条与两条验收标准**已完成** ——
> `task/view.rs`（`TaskGraphWatch`：回放构建 + `advance` 增量推进，与 `replay` 同 seq 判据；
> `get` / `tasks_in_conversation` / `children_of` 只读查询；`Arc` 引用计数卸载），
> `task/tests_projection.rs` 含 ≥1000 次随机等价性测试与卸载断言。
> 第 3 条「订阅接口（增量流）」**已完成（增量流部分）** ——
> `TaskGraphWatch::subscribe()` 返回 `tokio::sync::watch::Receiver<TaskGraphSnapshot>`，
> `advance` / `try_advance` 成功分支 `send_replace` 推新快照；初始值 = 当前快照；
> 视图卸载后 `Receiver::changed()` 报 `Err(Closed)`。`TaskConsumeView::subscribe()`
> 转发同一通道，`consume_view_subscribe_forwards_snapshots` 单测覆盖。
> **阻塞变化回调（等价 Pi `subscribeBlocked`）未做**：`Scheduler` 的阻塞原因
> 仍是无状态纯函数（M4 约束，不写 `task_event`），未挂回调通道；当前消费方式
> 为 pull（`TaskConsumeView` 每次现算），与 §4.1「不提前造抽象」一致。

### M4 — 调度与阻塞原因（2 天）

**做什么**
1. 可运行判定：`Pending | Running | Waiting | Sleeping` 才参与调度，`Completing` 不参与。
2. `BlockedReason`：`MissingTask` / `TaskTooOld` / `MigrationFailed` / `RestartLimit`，与 Pi 同名同义。
3. `sleeping.until` 使用统一时钟注入（禁止直接 `SystemTime::now()`，便于测试）。

**验收**
- 睡眠任务被中止标记唤醒时**不等待**，立即响应；
- 阻塞原因变化不写 `task_event`（仅触发订阅回调），验证不产生无谓持久化。

> **实施状态（2026-10-25）**：三条「做什么」与第一条验收**已完成** ——
> `task/sched.rs`（`Scheduler<C: Clock>`：`is_runnable` 判定委托 `TaskState`；
> `MissingTask` / `RestartLimit` 推导；`Clock` trait + `SystemClock` / `ManualClock`，
> 本模块内零 `SystemTime::now()` 调用；`should_wake` / `sleep_remaining_ms` 对被中止标记的
> 睡眠任务立即返回，不等待）。
> 第二条验收以 `blocked_reason_changes_do_not_write_task_events` 覆盖：调度器无写入通道。
> **`TaskTooOld` / `MigrationFailed` 仅有原因码、无触发路径**（本项不做迁移逻辑），
> 与规划原文一致，不算缺口。
> 订阅回调联动（等价 Pi `subscribeBlocked`）**决定不实现**：本项目阻塞原因是
> `Scheduler::evaluate` 的纯函数派生值，消费侧（TUI 面板每帧 pull、GUI `get_task_graph`
> 每次全量重算）每次都能拿到最新结果。Pi 需要回调，是因为其图节点把 `blocked`
> **物化**进 mount，并在 registry 变化（不受 commit 驱动的注册/注销）时增量重算；
> 本项目没有「registry 独立于事件流变化」的场景，回调属多余抽象（与 §7「不提前造抽象」一致）。

### M5 — 重启恢复与对外暴露（2 天）

**做什么**
1. 启动时回放 + 重建图；对 `abandon_on_restart` 的任务标记中止，并级联到其普通子任务。
2. 重启次数超限 → `RestartLimit` 阻塞。
3. 在主循环轮次边界接入：任务状态变更点（不扩张 `agent/mod.rs`，走既有 hook 位）。
4. 文档与 CHANGELOG 同步；差距报告 §9-7 状态从「挂起」改为「已实施（M0–M5）」。

**验收**
- 端到端：创建任务 → 中途 kill → 重启 → 图状态与磁盘一致，未完成任务按策略恢复或中止；
- `cargo test` 全绿 + clippy `-D warnings` 清零；
- 报告与 CHANGELOG 无事实滞后。

> **实施状态（2026-10-25）**：第 1、2 条**已完成**（库层）——
> `task/restart.rs`：`plan_restart()` 是纯函数，只读图、只**产出**待追加事件（不直接改图、不落盘），
> 保障「图 = 事件流投影」在重启路径上同样成立；`abandon_on_restart` 级联到全部后代、
> 已中止任务不重复写 `AbortRequested`、`restarts > limit` 只阻塞不擅自中止。
> 第一条验收由 `test_restart_recovery_matches_disk`（session_store 层，落盘→丢弃内存→
> 重新加载→推导→再落盘→再回放）覆盖。
> 第 3 条**主循环接线已完成（A1+A2，提交 efe56056 及之前）**：
> - 触发点：`agent/run_loop.rs` 三处事件边界 —— run 入口发 `Created`、
>   正常收尾发 `Completed`、错误分支发 `Failed`（`task/sink.rs` 的
>   `emit_task_event`，seq 由宿主原子分配，失败时告警不阻塞主流程）；
> - 宿主落盘：`task/sink.rs` 的 `TaskEventHost`（引用计数 watch +
>   `SessionStore::append_task_event`）；CLI 侧 `repl/run.rs` 的
>   `attach_task_event_sink` 装配（`--no-save` 跳过；引擎重建仅重挂 sink；
>   新会话先落空会话文件；失败仅告警）。
> 因此第 3 条接线与落盘目标已达成。**消费侧施工（已完成）**：
> - `task/consume.rs`：`TaskConsumeView`（`summary` 状态分布 / `lines` 每任务派生阻塞原因 /
>   `render` 文本渲染），只读、无状态派生，阻塞原因由 M4 `Scheduler` 现算、
>   不写任何 `task_event`；`TaskEventHost::consumption()` 暴露入口
>   （等价 Pi `watchTaskGraph` 的消费端）；5 个单测（空图、状态分布、
>   `MissingTask` 派生、`RestartLimit` 派生、渲染确定性）；
> - CLI 消费入口 `/task-graph`（slash 分支 + `/help` 列表与详情 + Tab 补全），
>   REPL 会话内直接可用；未装配（`--no-save`）时提示降级文案。
> 增量流推送（`subscribe()`）已随消费侧
> 施工落地（见上），不重复计入。
>
> **TUI / GUI 双侧接线（2026-10-26 完成）**：
> - **TUI 生产侧**：`run_agent_loop` 增 `task_sink` + `task_id` 两参数，四个事件边界发事件——
>   run 入口 `Created`、正常收尾 `Outcome(completed)`、迭代上限/推理失败 `Outcome(failed)`、
>   用户中止 `Outcome(aborted)`（后两条由 `App` 用同一 task id 兜底补发，否则面板永久
>   残留 `Running` 僵尸任务）；`abort_inference_task` 真正 abort 后补发 `aborted`。
> - **TUI 消费侧**：`TaskEventHost::consumption()` 装配 `TaskConsumeView` + `watch` 接收端；
>   事件循环每轮 `task_rx.has_changed()` 拉取，`render_task_graph_panel` 每帧现算渲染；
>   侧面板快捷键循环 `Token → Diff → TaskGraph → Hidden` 可打开面板。
> - **GUI 消费侧**：`get_task_graph` command 已注册（`lib.rs` invoke handler），优先走长期持有
>   的 `TaskEventHost`（增量 watch）、未创建时回退 `SessionStore` 全量回放；前端
>   `TaskGraphPanel` 监听 `agent-event` 防抖 500ms 刷新 + 10s 轮询兜底。
> - **落盘路径 bug 修复**：`append_task_event` 持会话写锁时又调 `save_data` 再次获取
>   同一个 tokio `Mutex`（不可重入）→ 死锁，事件此前从未推进到视图；已拆出「假定已持锁」
>   的内部实现修正（提交 6115a6ac）。
>
> 口径更新：事件已在 TUI/GUI 两条生产路径触发并随会话落盘，两侧面板均能实时反映；
> 任务图粒度为主任务级（每次 run 一个 `agent-run` 主任务，无 per-conversation 子任务），
> 故仍不宣称「完整任务图调度可用」。

**总工期估算**：约 9.5 人日（不含评审与返工）。

---

## 7. 风险与明确不做的事

| 风险 | 缓解 |
|---|---|
| 把内存态当真相源，重启后图与磁盘漂移 | 架构级禁止：图必须由 `task_event` 回放得到，M1 验收含崩溃注入 |
| 两套 DAG 模型并存（`depends_on` vs `waiting.on`） | M0 必须先收敛 |
| 复用 `swarm.rs` 导致持久化能力缺失 | 明确不复用为底座（§4.4） |
| `Completing` 语义被简化成「终态即结束」，导致级联中止误杀 | M2 专门验收该分离 |
| 直接 `SystemTime::now()` 使睡眠任务不可测 | M4 强制时钟注入 |

**明确不做**
- 不实现 Pi 的完整 commit publication 机制（SinoCode 用 JSONL 单行追加即可满足同一不变式）；
- 不做跨 Session 的任务迁移（`MigrationFailed` 仅保留原因码，不实现迁移逻辑）；
- 不在 UI 宣称「多智能体协调」——`swarm.rs` 的孤岛状态不因本项实施而改变；
- 不引入新的外部依赖（回放与投影用现有 `serde_json` 足够）。

---

## 8. 测试策略

| 层级 | 内容 | 位置 |
|---|---|---|
| 单元 | 状态迁移矩阵、归属不变式反例、`JoinPolicy` 聚合 | `task/tests.rs` |
| 属性 | 增量投影 == 全量回放 | `task/tests_projection.rs` |
| 集成 | JSONL 追加→回放→图查询；老会话兼容 | `session_store` 集成测试 |
| 故障注入 | 末行截断、seq 重复、乱序 | `task/tests_recovery.rs` |
| 端到端 | kill 重启后状态一致 | `tests/e2e` 或 CLI 冒烟 |

---

## 9. 验收标准（整体）

1. 会话内可创建多个对话，任务可按对话查询，映射关系在重启后保持。
2. 任何任务状态变更都能在磁盘上找到对应事件行；删除事件行会导致回放结果相应变化（证明无隐藏内存态）。
3. 归属不变式四条全部有反例测试。
4. `docs/pi-gap-analysis-2026-10.md` §9-7 状态与实际代码一致，无夸大。
5. `cargo test` 全绿、`cargo clippy -- -D warnings` 清零。

---

## 10. 与既有工作的边界

- 本项**不涉及** §7 执行器截断（已单独完成：旧函数 10 个生产调用保留尾部诊断语义，`web_fetch` 正文改用字符预算截断器）。
- 本项**不涉及** MCP OAuth（F 项，仍待需求确认）。
- 本项**不改变** `subagent/` 单层子代理能力；任务图是其上层编排，二者可并存。
