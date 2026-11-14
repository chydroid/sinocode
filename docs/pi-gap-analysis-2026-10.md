# Pi 对照差距研究报告（2026-10-02）

> 对照对象：`D:\develop\pi`（Pi 参考实现，按本报告既有固定提交对照）
> 本项目：SinoCode @ `v1.0.503`（当前工作树含未发布的 §7 截断迁移）
> 方法：逐个模块读源码 + 全仓引用扫描，区分「真差距 / 伪差距 / 不适用」
> 状态：**持续维护中的对标结论；实施进展见 §11 与 CHANGELOG**
>
> **基线说明（重要）**：本研究起始于 v1.0.413，随后已完成多轮 A–F 对标实施。
> 因此本文早期版本号和行号仅保留为历史证据；当前状态以实际代码、§11 和 CHANGELOG 为准。

---

## 0. 方法论与结论摘要

Pi 是 TypeScript monorepo（13 个包，约 18 万行 TS），SinoCode 是 Rust workspace + Tauri GUI（8 个 crate，约 21 万行 Rust）。**两者不是同类竞品，不能"抄代码"，只能"取设计"**。

本研究**否定了 5 个看起来像差距的假设**，也**发现了 1 个此前未被识别的系统性模式**。最重要的三条结论：

| # | 结论 | 性质 |
|---|---|---|
| A | SinoCode 存在 **10 个零引用模块、合计 7,724 行死代码**，其中两个明确标注"借鉴 Pi"——移植了但没接线 | **系统性模式，此前未识别** |
| B | `agent.rs` 单文件 28,343 行、单个 `impl` 块 19,092 行；串行/并行工具路径是两份手工同步的代码，**已导致 4 个同一根因的 bug** | **架构级，最高维护风险** |
| C | SinoCode 已有 `did you mean` 纠错机制，但**主拦截路径绕过了它**——模型实际拿到的是全量清单 | **具体、低风险、高收益** |

### 0.2 v1.0.414 已消化（不在本报告差距清单内）

研究期间提交的 v1.0.414（`aca4a37`）已落地以下项，**本报告不再重复提出**：

| 已落地 | 证据 |
|---|---|
| overflow 精确检测模块（30+ provider 模式 + 限流排除 + 静默/length 零输出） | `overflow_detect.rs`（新增） |
| 压缩水位改用真实 usage 锚定估算 + 6 类前缀变更事件失效回退 | `token_counter.rs`、`agent.rs:12308 invalidate_token_anchor` |
| length 截断轮：同批工具调用全部失败化，不执行 | — |
| 压缩摘要 read-files/modified-files 程序化跨压缩累积 | `file_manifest.rs`（新增，已接线） |
| edit_file 三条指南（逐字精确 / 最小唯一 / 多匹配必限定） | — |
| 工具输出 2000 行 / 50KB 行级硬上限（整行边界 / UTF-8 安全） | `context.rs:5814-5818`、`:5818 hard_cap_tool_output` |

**这张表说明对照工作是有节奏、有产出的**——本报告的价值在于指出**这张表之外**的部分。

---

## 1. 反向结论：被证伪的假设（避免无效改造）

研究的第一价值是**排除**。以下 5 项经核查**不是差距**，不应列入改造清单：

| 假设 | 实际情况 | 证据 |
|---|---|---|
| SinoCode 缺少工具输出双限（2000 行/50KB） | **完全等价**，且首行超限处理更优（在 UTF-8 边界内保留诊断信息，Pi 返回空） | `context.rs:5814-5818`、`:5846-5856`（注释明写"对标 Pi truncate.ts"） |
| SinoCode 缺少上下文溢出的 provider 模式覆盖 | **已全量吸收**，连 Pi 的 `NON_OVERFLOW_PATTERNS`（Bedrock 限流误判排除）都在 | `overflow_detect.rs:80-180` vs `pi/packages/ai/src/utils/overflow.ts` |
| SinoCode 缺少重试/熔断/退避 | **SinoCode 明显更强**：三级退避 + jitter + 三态熔断 + 工具冷却 + 模型降级切换；Pi 引擎级重试为零 | `agent.rs:609/18131-18185`、`circuit_breaker.rs:60-209`；Pi `agent-loop.ts:245-256` 遇错即停 |
| SinoCode 缺少卡死/退化检测 | **SinoCode 明显更强**：5 层卡死守卫 + 4 类模型退化检测（各自独立恢复预算） | `agent.rs:8758-8910`、`:330-371`；Pi 无对应物 |
| SinoCode 缺少崩溃恢复 | **已有等价能力**，且设计更清晰（显式区分"可安全重放/结果未知不可重放"） | `crash_recovery.rs:54-118`、`tool_intent_log.rs:27-135` |

**另有 3 项属"架构不适用"，应排除**：

- Pi `bc2d8dc1c`（OpenAI grammar tool call 的 `ctc_*` id 修复）—— codemode 语法工具特有，SinoCode 无此功能
- Pi `TaskScheduler` 并发任务调度 —— SinoCode 的 `scheduler.rs` 是 cron 定时器，两者不是同一层东西（范畴错误）
- Pi `proxy.ts` SSE 代理 —— SinoCode 不走代理架构

---

## 2. 系统性发现：7,724 行死代码，含"移植未接线"的 Pi 借鉴模块

### 2.1 扫描结果

全工作区口径（`crates/` + `gui/src-tauri/src/`），排除 `pub mod X;` 声明行后统计外部引用数：

| 行数 | 模块 | 备注 |
|---:|---|---|
| 1,827 | `sinocode-core/plan_dag.rs` | |
| 1,408 | `sinocode-core/telemetry.rs` | |
| 1,275 | `sinocode-core/productivity.rs` | |
| 1,059 | `sinocode-core/setup_hints.rs` | |
| 560 | `sinocode-plugins/config_import.rs` | |
| 409 | `sinocode-core/prompt_templates.rs` | **注释标注"借鉴 Pi harness/prompt-templates"** |
| 399 | `sinocode-core/active_char_estimate.rs` | |
| 378 | `sinocode-core/secret_input.rs` | |
| 212 | `sinocode-core/file_mutation_queue.rs` | **注释标注"借鉴 Pi tools/file-mutation-queue.ts"** |
| 197 | `sinocode-core/log_redact.rs` | |
| **7,724** | **合计 10 个模块** | |

`sinocode-tools` 无死模块（该 crate 纪律良好）。

### 2.2 为什么这是"模式"而非疏忽

两个模块**明确写着借鉴 Pi**，且实现完整（`file_mutation_queue.rs` 有 `FileMutationQueue` 结构、`lock()`、`with_file_lock()`、`normalize_path()`；`prompt_templates.rs` 14KB），**但全仓零调用点**。

这说明流程里缺一个环节：**移植 → 接线 → 验证接线**。只完成了前两步。同类风险还有：

- `context_selector.rs` 自述为"死岛模块"（R10-DEEP-016）
- `context.rs` 里 `should_auto_compact()` 注释最详尽、参数最像主开关，**但无任何生产调用方**；真实逻辑在 `agent.rs:10052-10090`。这是**维护陷阱**：读代码的人会得出错误结论

### 2.3 影响判定

- **运行时**：无影响（死代码不执行）
- **维护**：中等——7,724 行需要持续通过 clippy/编译，且会误导读者
- **认知**：高——`file_mutation_queue` 的存在会让人误以为"文件写冲突已受保护"，实际未启用

> **待确认**：这两个 Pi 借鉴模块是否本应接线？如果是，则"接线"可能比"删除"更有价值。需在改造前确认设计意图。

### 2.4 实施阶段分诊结论（v1.0.416 / v1.0.418 已完成）

10 个零引用模块按「是否有活的等价实现」分为三类，**已全部处置完毕**：

| 类别 | 模块 | 处置结果 |
|---|---|---|
| **A. 确属重复**（有存活且在用的等价实现） | `prompt_templates`(409) 重复 `plugins/commands.rs`；`config_import`(560) 重复 `plugins/import_config.rs`(1246) | ✅ **已删**（v1.0.416，969 行） |
| **B. 真实能力但从未接线**（类型零外部引用） | `plan_dag`(1827)、`telemetry`(1408)、`productivity`(1275)、`setup_hints`(1059)、`active_char_estimate`(399)、`secret_input`(378) | ✅ **已删**（v1.0.418，6,340 行）——依据见下表 |
| **B'. 有用且项目缺少** | `log_redact`(197) | ✅ **已接线**（v1.0.418）：新增 `RedactingWriter` 在日志落盘前抹掉 URL 整段 query；同时修掉其 `redact_url_queries` 只对「整词 URL」生效的真实缺陷 |
| **C. 有价值但接线有风险** | `file_mutation_queue`(212) | ⏳ 见 §2.5，需专门设计 |

**死代码总量：10 个 / 7,724 行 → 1 个 / 212 行。**

B 类的删除依据（逐个核实，非凭印象）：

| 模块 | 删除依据 |
|---|---|
| `plan_dag` | **文件头谎称**"已通过 Agent 工具链注册为 `plan_dag_*` 系列工具"，实测注册表 **0 匹配**；能力被已落盘 + 已有 GUI 组件的 `task_tree` 与 `todo_write` 覆盖；其注册表是纯内存进程内全局变量（`:1240`），进程退出即丢 |
| `telemetry` | 默认 `enabled: false` 且**全仓无任何读取方**（config / CLI / GUI 均无开关）；外发数据属产品与合规决策；数据能力被本地落盘的 `trajectory.rs` 覆盖且无隐私风险 |
| `productivity` | 与活着的 `usage_accounting.rs`（JSONL 权威账本 + 跨进程文件锁 + SQLite 投影）及 GUI Dashboard **约 70% 重叠**，且重叠字段全部是活实现更权威；接线会造出第二套 token 统计 + 第二个 5 分钟后台定时器（双进程并发写） |
| `setup_hints` | 向导部分与 GUI Settings 重复；`detect_api_key` 只查 7 个硬编码环境变量，与 `config.rs:818-874` 的真实 5 级解析链不符，接线会对用配置文件设 key 的用户**误报** |
| `active_char_estimate` | 项目度量上下文用 token 不用字符（`failover.rs:289` 即把 chars 转 token）；`token_counter.rs` 33 处在用且有 LRU + EMA 校准；接线只增 `mark_dirty` 同步负担，零新功能 |
| `secret_input` | CLI **无交互式密钥输入路径**（密钥来自环境变量/配置文件），GUI 已用 `type="password"` 掩码；且其手写 `unsafe` 清零只能覆盖最后一次分配，测试实际未验证清零 |

**留档（未来可重写）**：`setup_hints` 的 `detect_disk_space`（Windows `GetDiskFreeSpaceExW` FFI）与
`detect_git`（正确使用 `CREATE_NO_WINDOW`）实现扎实，若将来做 `sinocode doctor` 命令值得重写；
`productivity` 的 `code_reviews`/`tests_run`/`lines_changed` 若要，应加到已在记录 tool_call 的
`trajectory.rs`，而非复活平行模块。

**能力落差留档**：`prompt_templates` 支持位置参数 `$1`/`$@`/`${@:N}`，存活的 `commands.rs` 只支持 `$ARGUMENTS`。
若将来需要位置参数，应**加到 commands.rs（活的）**，而非复活平行死模块。

### 2.5 `file_mutation_queue` 深查：隐患是真的，但不能简单接线

**并行子代理确实会并发写同一文件**，已核实：

- `MAX_CONCURRENT_AGENTS = 4`（`subagent.rs:37`）
- 真实并发：`JoinSet`（`subagent.rs:1012`）
- `general` 子代理工具集**含 `write_file` / `edit_file` / `run_command`**（`subagent.rs:639-651`）
- **无 worktree / 目录隔离**

但现有机制已覆盖大部分风险：

| 风险 | 现状 |
|---|---|
| 半写 / 文件损坏 | ✅ 已防。所有编辑工具走**原子写**（tmp + `sync_all` + rename） |
| `edit_file` 并发改同区域 | ✅ 会**响亮报错**（`old_str` 锚点找不到 → `EditConflict` 可恢复错误） |
| `edit_file` 并发改不同区域 | ✅ 实际安全（执行时新鲜读取，`:5626`） |
| **`edit_file` 的 read→write 窗口** | ⚠️ **真实存在**：两子代理几乎同时读同一文件，A 写完后 B 用旧内容计算再写，A 的改动被**静默覆盖** |
| `write_file` 并发覆盖 | ⚠️ 语义冲突，**加锁也解决不了**（是"最后写者赢"，不是数据撕裂） |
| `run_command` | ⚠️ 路径无界，无法按文件加锁 |

**结论**：该模块**不是重复代码**，也确实对应一个真实窗口（`edit_file` 的 read→write）。
但接线到执行器热路径有**重入死锁风险**（若某工具内部再次调用受锁保护的工具，
tokio `Mutex` 不可重入 → 死锁），且需要为每个工具抽取路径参数。

**建议**：接线需要专门设计（见 §11 备注），不宜顺手做。

---

## 3. 架构级差距：`agent.rs` 巨型文件与串行/并行双路径

### 3.1 规模事实

| 指标 | 数值 |
|---|---|
| `agent.rs` 总行数 | **28,343** |
| 单个 `impl AgentLoop` 块 | **19,092 行**（`:3338`–`:22429`），占全文件 67% |
| 块内方法数 | 263（93 个 `pub`） |
| `match` 语句 | 163 |
| `AgentLoop` / `State` / `Config` 字段数 | 74 / 48 / 38 |
| 测试代码 | 5,554 行、222 个 `#[test]` |
| `context.rs` | 9,571 行 |

最大方法：`step_execute` **1,663 行**、`run` 1,458 行、`step_decide` 1,281 行、`step_build_prompt` 628 行。

### 3.2 这是真差距，且有实证

> ⚠️ **2026-10-02 修正**：本节初版把问题定位在 `process_tool_calls`，**这是错的**（错在函数归属与漏报数量）。
> 经实施阶段逐行核实：`process_tool_calls`（`:20288-20845`，558 行）**已经是目标形态**（见 §3.5）。
> 真正的双路径重复在 **`step_execute`**（`:15918-17581`，1,663 行）。以下为核实后的事实。

**证据一：`step_execute` 内的串/并行双路径已产生 9 处「并行路径遗漏」类修复**（初版误记为 4 处）：

| 位置 | 注释 |
|---|---|
| `:16441` / `:16462` / `:16665` | Bug H1：并行工具路径遗漏 **E2 计数**（同一处重复修 3 次） |
| `:16557` / `:16705` | Bug H2：并行工具路径遗漏 **E3 审计**（修 2 次） |
| `:16600` / `:16740` | Bug H1：并行工具路径遗漏 **E2 limit 检查**（修 2 次） |
| `:16581` | BUG-032：并发工具路径遗漏 **file_activity 记录** |
| `:16589` | BUG-002：并发工具路径遗漏 **软中断注入** |

分叉点 `:16171`（`is_parallelizable`），其后密布 `} else {`。**每次都补上了，根因未变**；
且同类问题在并行分支**内部**也在自我复制（E2 计数被修 3 次）。

**证据二：约 6 项能力只存在于一侧**（在 `step_execute` 内各仅出现 1 次）：
`create_checkpoint`（checkpoint 创建）、`publish_tool_started` / `publish_tool_completed`（事件发布）、
`task_mutation_observed`（任务变更观测）、`maybe_spawn_background_watch`（后台 watch）、
`is_anchor_reread_tool`（锚点重读）——**并发侧均缺失**；而 `parallelism_budget` 两侧都有（6 处）。

**证据三：`run()` 开头手工重置 12 个跨轮次计数器**（`agent.rs:8516-8554`）。漏一行就是"上轮状态污染本轮"，长会话下极难定位。Pi 的对应循环全部可变状态只有 5 个局部变量（`agent-loop.ts:171-176`），出作用域即销毁。

**证据四：状态机存在两套不一致的入口。** `transition_to`（`:22268`）文档声称"确保只允许合法的状态转换"，实际只有赋值；`handle_event`（`:22128-22240`）另有一张约 110 行的完整转换表；而 `step_*` 系列直接写 `self.state.state` 绕过前者。测试 `test_invalid_transition`（`:23713`）的注释坦承了这一点。**精心维护的转换表对真实控制流几乎无约束力。**

### 3.5 反例：`process_tool_calls` 不是问题（初版误判的靶子）

`process_tool_calls`（`:20288-20845`）结构如下：

- **Phase 1** 逐项守卫检查（共享）
- **Phase 2** 执行批次（`:20490-20511`，**仅 22 行**）：`if parallel { FuturesUnordered… } else { for… }`
  ——两个分支都只往 `results_by_idx` 填，**纯调度差异**
- **Phase 3**（`:20513-20845`）按原始索引遍历 `pending` 的**单一共享后处理管线**，与调度方式无关

**这正是 Pi 的形态**（薄调度器 + 共享原语）。初版建议的"最小切口"落在这里是错的——此处**没有可重构的结构性重复**。

### 3.3 Pi 的对照做法

Pi 的 `executeToolCallsSequential` / `executeToolCallsParallel`（`agent-loop.ts:530-660`）**共 130 行**，两者共享三段：
- `prepareToolCall`（`:707`）— 守卫
- `executePreparedToolCall`（`:820`）— 执行
- `finalizeExecutedToolCall`（`:853`）— 后处理

**差异被压缩到只有"怎么调度"一个维度**。这正是消除"漏改一条路径"的结构性答案。

### 3.4 最小切口建议

不必重写整个 `agent.rs`。**只重构 `process_tool_calls`（`:20244-20810`，564 行）**，抽出共享后处理管线，两种调度策略只负责调度。边界清晰、可独立验证、一次性消除风险 A 的 4 个已知 bug 和未来所有同类 bug。

---

## 4. 数据一致性差距：无会话级原子提交层

### 4.1 SinoCode 现状：四条写入路径无共同事务边界

```
self.messages.push(...)        (内存)
self.event_tx.send(ToolCallFinished)  (UI —— 用户已看到"成功")
self.log_entry(...)            (落盘；失败仅 warn)
session_store::save_data()     (整份 SessionData 覆盖写)
```

**顺序是反的**：UI 事件先发，落盘在后（`agent.rs:16522-16531` 对比 `:22316`）。

> ⚠️ **2026-10-02 修正：本节的核心危害描述不成立，已降级为 P3。**
>
> 初版写的是「若此刻崩溃 → 重放时模型重新执行该工具 → 写类工具产生重复副作用」。
> **端到端核实后不成立**：
>
> 1. `SessionLog::open` 在全仓**只出现在 `session_log.rs` 自己的测试里**——
>    生产代码**从不回读**这个日志。它是只写不读的审计轨迹。
> 2. 会话重开走的是 `session_store.load(&id)` → `SessionData`
>    （`gui/src-tauri/src/lib.rs:7207` `map_session_messages(data)` 的入参来自
>    `state.session_store.load`），**与 `session_log` 无关**。
> 3. 因此 `log_entry` 缺失**不会**导致工具重放，也不会产生重复副作用。
>
> 剩下的真实问题只有「审计日志与 UI 展示的时序不一致」——属整洁度问题，非数据正确性问题。
>
> 同时，「`log_entry` 改异步」这一半**也已否决**：`session_log: Option<SessionLog>`
> （非 `Arc`），每次 `append` 是「序列化 + 写入已打开的 `BufWriter` + `flush`」，
> 小条目为几十微秒级；改 `spawn_blocking` 需先把字段改成 `Arc<SessionLog>`，
> 而 **spawn_blocking 自身的调度开销可能就超过这次写入本身**。收益近零、复杂度是实的。
>
> **教训（与 §8.1 同类）**：判断一项改造的价值，必须把「读取侧」一并核实到底，
> 不能只看写入侧的代码形状。本次是我第二次犯这个错
> （第一次是 `suggested_keep_recent`，见 §8.1）。

更严重的是 `log_entry` 是**同步函数**（`agent.rs:6941`），持 `Mutex<BufWriter<File>>`（`session_log.rs:181-190`）——**同步阻塞文件 I/O 直接跑在 async 执行器上**，工具密集轮次每轮 flush。

### 4.2 Pi 的四步结算

`session.ts:419-442` 严格有序，且第 3 步带 `withoutAbortSignal(context)`：

```
1. change(tx)            → 失败即回滚并抛错
2. tx.settleSuccess()    → 装配原子批
3. storage.commit(writes, withoutAbortSignal(ctx))  ← 唯一持久化点，逃逸取消
4. tx.adopt(seq)         → 纯指针交换，无 I/O
5. #publish(...)         → 最后才通知 listeners
```

加三态失败策略：`StorageRejected`（保证无副作用）可继续；其他错误 → session poisoned（后续操作全部报错，要求 reopen）。**内存与磁盘分家时选择整体失败，而不是继续错下去。**

### 4.3 关键澄清（避免过度解读）

SinoCode 的**单文件原子性做得很好**：`session_store.rs:501-540` 的 `atomic_write` 用同目录 tmp + 唯一后缀 + `sync_all()` + `.bak` + rename，还修过两个具体 bug。

**真差距只在**：多条写入路径无共同事务边界 + 先 emit 后落盘 + 同步 I/O 阻塞执行器。

---

## 5. 具体缺陷：`did you mean` 机制存在于错误路径上

这是本次研究中最"可惜"的一条——**能力已具备，但主路径绕过了它**。

### 5.1 SinoCode 有完整实现

`executor.rs:4714` `suggest_tool_names()`：Levenshtein 编辑距离 + **显式别名映射**（处理模型臆造其他 AI 助手的工具名，如 `create_file`→`write_file`），返回最多 3 个建议。`executor.rs:4800` `format_tool_suggestion()` 输出 `（你是否想调用: X？）`。带 4 组单测（`:9664-9706`）。

### 5.2 但它只挂在执行器路径上

`format_tool_suggestion` 的调用点只有两处，**都在 executor 内部**：
- `executor.rs:1140`（风险检查阶段的 registry 未命中）
- `executor.rs:1324`（执行阶段的 registry 未命中）

### 5.3 而模型实际命中的是 agent.rs 的前置拦截

`agent.rs:12908-12967`：`is_tool_registered` 为 false 的工具，**在执行器之前**就被拦截，
反馈文本（`agent.rs:12960-12964`，v1.0.414 后**逐字未变**）：

```
工具 'xxx' 不存在。请只使用本轮工具清单（tools 定义）中提供的工具名，检查拼写后重试；
可用工具包括: <全部工具名逗号拼接>
```

**只给全量清单，不复用已有的定向建议。**

### 5.4 Pi 的对照做法

Pi 的 `guard()` 用 Proxy 拦截不存在的成员访问，错误消息包含（`prelude-source.ts:127-131`）：

```js
message += " Did you mean " + close.slice(0, 5).join(", ") + "?";
else if (names.length <= 20) message += " Available: " + names.join(", ") + ".";
if (hint) message += " " + hint;
```

匹配算法是**归一双向包含**（`comparable(name).includes(wanted) || wanted.includes(comparable(name))`）——先找归一化后的精确匹配，再退化为子串包含，**最后才退化为全量列出（且仅当候选 ≤20 个时）**。

### 5.5 为什么这个差距值得修

Pi 的设计原则是**"错误消息即恢复指令"**：错误不描述"发生了什么"，而是描述"下一步怎么做"。SinoCode 有工具（Levenshtein + 别名映射，甚至比 Pi 的编辑器距离还多一层别名表），只是没接到主路径。

**收益**：减少模型"臆造工具名 → 盲目重试"的循环轮次（代码注释里已记录真实会话中 `create_file` 被连续调用的案例）。
**成本**：低——函数已存在且有测试，只需在 `agent.rs` 的反馈文本里拼接。

> **待确认**：需先验证 agent.rs 前置拦截与 executor 路径的实际可达性关系，确认改动确实生效且不引入重复提示。

---

## 6. 能力缺口：MCP OAuth 完全缺失

这是 Pi **最新改动**（Oct 1 连续 4 个提交）集中的地方，也是 SinoCode 的确定性能力缺口。

### 6.1 Pi 侧（最新）

| 提交 | 内容 |
|---|---|
| `5806068c2` | MCP OAuth 凭证按"服务器名 + URL"存储（同 URL 不同账号可分别登录） |
| `e529a82c9` | step-up 授权保留已授予的 scope（修复反复重新登录） |
| `8ce69e9d2` | 空/`null` 可选 OAuth 字段视为缺失（修复 `Invalid scope`） |
| `d850edee9` | 新增 `oauth.authServerMetadataUrl` + 校验 RFC 9207 `iss` |
| `a4715ec9b` | **在 CI 跑官方 MCP 客户端一致性测试套件** |

实现规模：`packages/coding-agent/src/extensions/mcp/oauth.ts` 461 行，MCP 扩展全目录 3,914 行。

### 6.2 SinoCode 侧

- `McpServerConfig`（`mcp.rs:72`）只有 `name` / `command` / `args` / `env` / `auto_connect` —— **无任何认证字段**
- HTTP transport（`mcp.rs:55-63`）只支持**静态 headers**（`HashMap<String,String>`）
- 全仓 grep `mcp.*oauth` → **零结果**
- 但 `sinocode-models/src/auth.rs` 有 OAuth —— **证明项目有 OAuth 工程能力，只是没用到 MCP**

### 6.3 影响判定

- **不是** stdio-only（`mcp.rs` 有完整的 HTTP+SSE transport，含 `handle_sse_response`）
- **真缺口**：任何用 OAuth 的远程 MCP 服务器（Linear、Sentry、GitHub 等）**无法接入**，用户只能手工获取并粘贴长期 token——安全性差、会过期

### 6.4 优先级判断

**这是能力缺口，不是一个"补强点"。** 实施成本高（OAuth 2.1 + PKCE + 动态客户端注册 + token 刷新 + 浏览器回调）。建议**先确认是否有真实用户需求**，再决定是否投入。

---

## 7. 架构债务：执行器层截断散落约 20 处

SinoCode **有**统一双限（`context.rs:5814-5818`），但工具级截断、上下文溢出兜底与会话历史上限是三层不同责任；各层的保留方向、单位和标记契约仍需明确，不能把它们概括成“第一层必然破坏结构”：

```
executor.rs 逐工具截断（~20 处，阈值 30 ~ 120,000）
    ↓
guard_context_overflow → hard_cap_tool_output（2000 行 / 50KB）  ← 统一兜底
    ↓
cap_tool_output_for_history（512KB）
```

三层语义不一致：

| 类别 | 位置 | 语义 | 与 Pi 对比 |
|---|---|---|---|
| A | `truncate_output_smart`（当前 **10 个生产调用点**） | 错误行优先；回退为 60% 头 + 40% 尾；按字节预算、吸附完整行 | 仍用于模型结果：命令 stdout/stderr、后台结果、MCP 撤销诊断和 web 错误页预览；尾部诊断语义使其不能机械换成 head-only。不是废弃代码，也不是“非模型正文” |
| B | `truncate_at` + `drain`（3 处流式缓冲） | **丢头留尾**——但这是**正确设计**，不是缺陷（见下方修正） | Pi 无对应场景（其 `OutputBuffer` 是单次 head/tail 保留） |

> ⚠️ **2026-10-02 修正：B 类的「方向相反」不是缺陷。**
> 实施阶段核实：这 3 处位于 `tokio::spawn` 的**实时流式缓冲**
> （逐行读 stdout 推进共享 buffer）与 `append_bg_line`（后台输出追加）。
> 流式场景下**保留最新输出、丢弃最旧输出才是正确语义**——用户看一个长任务时
> 要的是刚才发生了什么，不是最初那 900KB。且它已插入
> `"...[output truncated]...\n"` 标记行，不存在"无标记的残缺输出"。
>
> **但它确实有一个真缺陷**（v1.0.421 已修）：`truncate_at` 只对齐到**字符边界**，
> 未对齐**行边界**，于是缓冲区首行可能是从中间切断的半行。该缓冲内容会经
> `read_tool_result` 回读给模型，缺头的代码会诱导模型产出语法错误——
> 与 v1.0.420 修的静态截断是同一类缺陷，只是发生在流式路径。
| C | `truncate_output_smart_v2`（`args_truncate.rs:344`，**7 个生产调用点**） | Pi 式双限：行数+字节双限、从头保留完整行 | `search_files` 三路径、`list_directory`、会话历史/列表及 MCP 撤销诊断已迁移；**web_fetch 正文已改用专用字符上限截断器 `truncate_web_text`（`web.rs:8`），严格满足用户 `max_length` 参数契约，不属于 v2 双限入口**。命令诊断、后台输出、MCP 撤销 stderr 与 web 错误页短预览仍由 A 类旧函数处理（见下行） |
| D | `truncate_web_text`（`web.rs:8`，**1 个生产调用点**） | web_fetch 专用：按**字符**（非字节）预算截断，marker 计入预算；`max_chars ≤ marker` 时退化为 head-only **并保留 `…` 截断标记**（预算为 0 时返回空串，绝不超预算）；UTF-8 边界安全 | Pi 无对应（其 web 抓取是字节双限）；SinoCode 因 `web_fetch` 的 `max_length` 参数是**用户可配置字符数**，不能用固定字节双限替代，这是独立契约而非缺陷 |

> **注意**：v1.0.414 补的"2000 行 / 50KB 行级硬上限"属于**后置兜底层**（`guard_context_overflow`），
> 与本节讨论的**前置执行器层**不冲突——兜底只能约束长度，**无法恢复被前置截断破坏的行结构**。

**阈值离散度 4,000 倍**：`30 / 100 / 200 / 250 / 300 / 8000 / 10000 / 25000 / 50000 / 80_000 / 120_000`，其中 `120_000`（`:9384`）与 `80_000`（`:9409`）**是硬限的 2.4× / 1.6×**——输出要先膨胀到 120KB 才轮到兜底收口，此时行结构已不可恢复。

**核心矛盾**：兜底只能约束**长度**，无法恢复被前置截断破坏的**结构**。

---

## 8. 上下文压缩：SinoCode 更强的地方 + 真实弱点

**必须先纠正：SinoCode 的压缩体系整体强于 Pi**，以下为其独有且 Pi 没有的机制：

- 4 级加力确定性天花板（`context.rs:2362-2470`，零 LLM 兜底）
- 压缩死循环治理（水位 60% 达标线 / 70% 无效线 / 20% 冷却闸门 / 零删减标志）
- 截断幂等不动点（`BUDGET_TRUNCATED_MARKER` 等标记，识别旧输出不再重截）
- **四重任务锚定**（最早用户指令永不截断、前 2 条 user 不丢、最早助手陈述保留、提示词强制注入目标）
- `@file/@symbol/@url` 外部引用（`context_reference.rs` 1,373 行，Pi 侧无对应物）
- 前缀缓存对齐信封（`session_context.rs`，SHA-256 digest + Section 稳定序）

**真实弱点 4 项**：

| # | 弱点 | 证据 | 严重度 |
|---|---|---|---|
| 1 | **无后台压缩档**。Pi 在 `blocking - 32768` 就启动后台压缩且不抢控制权；SinoCode 唯一触发点要求「超阈值 **且**（有 pending_boundary **或** 已进入最后 16K）」，不调 `todo_write` 的会话完全依赖 16K 缓冲 | `agent.rs:10052-10090` vs Pi `generation.ts:317-319` | 高 |
| 2 | ~~**`oversized_compaction` 只诊断不恢复**。`suggested_keep_recent` 解析出来了、警告发了，然后丢掉~~ **（实施阶段修正：见下）** | `agent.rs:11552-11564`、`oversized_compaction.rs:38/117-134` | ~~高~~ → **降级为低** |
| 3 | **`safe_compaction_cutoff` 双实现**（`compaction_safety.rs:41` 与 `context.rs:6353`），修一个不惠及另一个；且回退策略**无上界**——一次孤儿 tool result 可能把 cut 点推很远，实际保留超预算 | `compaction_safety.rs:41-107` | 中 |
| 4 | **压缩阈值三个权威源**，其中 `should_auto_compact` + `auto_compact_threshold` 是死代码（注释最详尽，最易误导） | `context.rs:3119-3133`、`:2099` | 中（维护陷阱） |

**Pi 在一个场景严格更优**：工具结果配对失败时，Pi **合成**一个 `isError:true` 的占位结果（`context.ts:153-163`），上下文长度恒定可控；SinoCode 选择"向前回退 cut 点直到配对"或"放弃压缩"——**预算约束被配对约束单方面覆盖**。

### 8.1 实施阶段修正：`suggested_keep_recent` 的实际价值远低于初评（降级 高 → 低）

初评把"`suggested_keep_recent` 算而不用"列为 P1 高价值。**实施前核查发现这个判断需要修正**：

1. **SinoCode 已有更强的确定性兜底**。`context.rs:2362 enforce_context_ceiling` 是 4 级加力、零 LLM 调用的确定性天花板，其文档明确写 调用点①"**每次压缩后强制达标**（目标=阈值 60%）"、②"压缩冷却/无效闸门关闭时的窗口保护"、③"4 层管线第 4 层的 LLM 抑制兜底"。也就是说"压缩了但水位仍超标"这个场景**已被覆盖**。
2. **接线会引入第二套竞争机制**。把 `suggested_keep_recent` 接到压缩参数，等于为同一问题再加一条更弱的路径（它只设一个尾部预算，而 ceiling 是真正强制执行的），两者语义重叠、优先级不明，反而增加事故面。
3. **触发面窄**。它只在 provider 错误文案可解析出两个 token 数（OpenAI 格式）时才有值；Anthropic / z.ai / Qwen 等格式走不到。
4. **量纲问题是真的但影响小**。`DEFAULT_KEEP_RECENT = 4` 的单位是"消息条数"而非 token，用条数做水位决策在数学上不成立——但既然不接线，这条只是遗留瑕疵。

**结论**：降级为 P3。可选处置：(a) 保留现状 + 在 `diagnostic_message` 里补一句"已由确定性天花板兜底"说明；(b) 若将来要接线，须先与 `enforce_context_ceiling` 明确优先级。

---

## 9. 其他差距（简表）

| # | 差距 | Pi | SinoCode | 证据 |
|---|---|---|---|---|
| 1 | **输出提交节流** | `Progress`：`max(100ms, bytes/100KiB/s)`，在途至多一个，变更合并 | 无。每个 token 一次 `send().await`，channel 1024；GUI 卡顿会**反压 agent 推理** | Pi `output.ts:217-288`；Cn `agent.rs:3368` |
| 2 | **`log_entry` 同步 I/O** | 全异步且在线内串行 | 同步阻塞文件 I/O 跑在 async 上 | `agent.rs:6941` + `session_log.rs:181-190` |
| 3 | **子代理 abort 级联** | 所有权树，abort 自底向上，子任务先完成清理 | `cancel_session` 扁平取消**所有**活跃 turn | Pi `scheduler.ts:1253-1263`；Cn `turn_cancel_registry.rs:92` |
| 4 | **followUp 队列** | 外层循环专门处理"agent 停止时到达的消息" | 仅 steering（迭代边界）；agent 即将正常收尾时残留的 `UserMessage` 插话不会在本轮继续处理 | Pi `agent-loop.ts:310-317`；Cn `run_loop.rs:1398-1412`（本轮已实施收尾消费，方法 `drain_follow_up_soft_interrupts` 在 `run_loop.rs:97-124`） |
| 5 | **轮次间扩展钩子** | `prepareNextTurn` 独立钩子（压缩挂载于此），返回 context/model/thinkingLevel | 已有 `PrepareRequest`/`FinishTurn`，但缺少轮次间统一改写下一轮 context/model/thinkingLevel 的独立钩子 | Pi `agent-loop.ts:186-200`；Cn `hooks_sandbox.rs:19-176`（v1.0.502 已新增 `PrepareNextTurn` Gate 钩子 + `apply_next_turn_patch`，见下方实施说明） |
| 6 | **MCP 工具名注册期去歧义** | 清洗后重名者**加 8 位 hash 后缀**（Codex 同款），并在注册时拒绝仅 `-`/`_` 之差的服务器名 | 调用期四级匹配（更细），但注册期不去歧义 | Pi `mcp/tools.ts:80-92`；Cn `agent.rs:12326-12370`、`types.rs:1270` |
| 7 | **定期调度** | task graph 视图、per-conversation agent、extensions | 无对应物 | `durable/harness/task-graph.ts` |

**第 6 条值得展开**：两者策略根本不同。Pi 在**注册期**主动消除歧义（两个工具清洗后同名 → 都加 hash，模型永远看到唯一名）。SinoCode 在**调用期**被动猜测（`resolve_tool_name` 四级匹配，未找到返回原名）。若两个 MCP 工具仅差 `-`/`_`，SinoCode 的 canonical 匹配会**静默返回先匹配的那个**——有调错工具的风险。

**第 4 条（v1.0.501 实施说明）**：Pi 外层循环在 `agent_response` 即将 `end_turn` 时调 `getFollowUpMessages()`（`agent-loop.ts:310-317`），若队列中有 `UserMessage` 插话则将其注入、循环继续而不是结束；非用户消息则保留。SinoCode 对应接线点在 `run_loop.rs` 正常收尾分支（`AgentOutput::Text` + `Finished` 出口，`run_loop.rs:1368-1412`）：退出前消费 `queue_user_steer`，其中 `UserMessage` 变体拼入本轮继续处理（与 steering 相同的注入方式），非 `UserMessage`（steering 指令等）保留到下次进入。不引入新队列结构，复用现有 `queue_user_steer` 通道，改动限于收尾分支 1 处 + 日志，`agent.rs` 零改动，故无需全量回归 §12-2 的巨型文件风险。

**第 5 条（v1.0.502 实施说明）**：Pi `prepareNextTurn`（`agent-loop.ts:186-200`，`types.ts:191` `PrepareNextTurnContext extends AgentTurnContext`）在每轮 assistant 回复 + 工具结果落地后、下一次 provider 请求前调用，可独立改写 `context / messages / model / thinkingLevel`（`AgentLoopTurnUpdate`），压缩即挂载于此。SinoCode 本轮实施对应能力：

- **新钩子**：`HookEvent::PrepareNextTurn`（Gate，`hooks_sandbox.rs:180-205`），输入为含 `turn / iteration / last_message_type` 的完整 AgentState 快照；插件可返回 `modified` 改写 `model / thinking_level`（映射到 `extended_thinking`：`off`→禁用，`low/high/xhigh`→对应 `EffortLevel` + 预算）、追加动态 `context`，或返回 `deny` 拦截。
- **触发点**：`run_loop.rs` 正常收尾分支（`AgentOutput::Text` + `Finished` 出口，`run_loop.rs:1321-1360`）在 follow-up 消费循环之后、收尾之前，若**经历过 ExecutingTools 且未 abort**则触发一次（`pnt_turn_pending` 标志在迭代顶部清零、工具成功落地时置位，保证轮次边界语义与 Pi 一致——首轮无工具结果时不触发）。deny 拦截则走 `AgentOutput::Error` 收尾。
- **与 `PrepareRequest` 的优先级**：`PrepareNextTurn` 先于 `PrepareRequest` 执行（轮次边界在前、请求级在后），后者仍可覆盖单次请求参数，二者互不冲突。
- **未挂载压缩**：② `thinkingLevel` 已实现（`extended_thinking` 本身即分档思考）；③ 压缩仍内联在 `step_decide`，本轮**不**把压缩挂载到 `PrepareNextTurn`（压缩策略已稳定，挂载会引入竞争机制，与 §8.1 降级 §9-1 的理由一致），仅保留钩子触发点供插件改写下一轮参数。
- **测试**：`part2.rs` 新增 8 条 `test_pnt_*`（无 hook_manager 放行、文本钩子透传、gate deny 拦截、model/thinking_level 改写、非法 thinking_level 忽略、历史类键忽略、非对象 patch 忽略、无钩子 manager 调用安全），全部通过；`cargo build -p sinocode-core` 零告警。

---

## 10. 工程质量对比

| 维度 | Pi | SinoCode |
|---|---|---|
| 测试 | vitest；**存储后端一致性测试套件**（`storage-conformance.ts` 保证 JSONL/SQLite 行为一致）；CI 跑官方 MCP 客户端一致性套件 | **3,132 个测试**（core 2,117 / tools 386 / models 270 / plugins 194 / sandbox 84 / cli 46 / server 31 / evals 4） |
| CI | GitHub Actions | **完整**：fmt / clippy `-D warnings` / rustsec audit / MSRV / test（2 OS）/ evals 门禁 / build（3 OS）/ GUI build |
| 依赖卫生 | — | `proptest` 在 Cargo.toml 声明但**零使用** |
| 文档 | 结构化 CHANGELOG + 设计文档 | CHANGELOG 极详尽（含根因/字节数表格/验证清单）；`BUG_REPORT.md` 6 轮系统审查 |

**判定：SinoCode 的工程质量在多数维度不落后，甚至更强**（CI 完整度、测试数量、CHANGELOG 详尽度）。Pi 唯一明显领先的是**一致性测试套件模式**——用同一套抽象测试同时约束多个存储后端，这值得学但优先级不高（SinoCode 只有一种存储后端）。

**最大工程风险**仍是 §3（巨型文件 + 双路径）与 §2（7,724 行死代码反映的"移植不接线"流程缺口）。

---

## 11. 优先级建议与实施进展

> 状态栏：✅ 已完成 / ⬇️ 已降级 / ⏳ 待做

| 优先级 | 项 | 理由 | 状态 / 风险 |
|---|---|---|---|
| **P0** | 接线 `did you mean` 到主拦截路径（§5） | 能力已有、函数有测试；直接减少模型盲目重试轮次 | ✅ **v1.0.415 已完成并推送**（`993df15`） |
| **P0** | 重构消除串/并行双路径（§3） | 4→**9 处**已发生 bug 的同一根因 | ✅ **Phase A + Phase B 均已完成**（A 补漏 v1.0.417；B 结构合并 v1.0.422：`step_execute` 1,733→969 行，−44%，9 处历史修复注释归零） |
| ~~P1~~ → **P3** | ~~`log_entry` 改异步 + 引入最小提交层（§4）~~ | ⬇️ **实施阶段核实后降级**：`session_log` 生产代码**从不回读**（GUI 走 `session_store.load`），"重放重复执行写工具"的危害不成立；改异步的收益亦近零（见 §4 修正） | ⬇️ 已降级 · 不建议做 |
| **P1** | 收敛执行器截断到唯一入口（§7） | 消除散乱阈值与半行截断 | ✅ **首批已完成，持续迁移中**（v1.0.420/421 已修复行边界与 120K/80K 超限；当前 `search_files` 两条模型正文路径已迁移至 v2 双限入口；web 短预览、命令诊断、后台输出等独立语义入口仍保留，后续按场景收敛） |
| **P2** | 加后台压缩档（§8-1） | 复用现有 Plan-Boundary 机制 | ✅ **已完成**（复用 Plan-Boundary 后台压缩机制，threshold*90% 即后台触发） |
| **P2** | 输出提交节流（§9-1） | 防 GUI 反压推理；有真实事故记录 | ✅ **已完成**（主路径 `stream_inference.rs` 100ms/512 字符缓冲 + `run_single.rs` infer_stream/子代理路径同款补齐，消除最后一处逐 token 发送） |
| **P2** | MCP 工具名注册期去歧义（§9-6） | 避免清洗后重名导致静默调用错误工具 | ✅ **已完成**（注册时检测重名并追加稳定 8 位 hash 后缀；拒绝仅 `-`/`_` 之差的服务器名） |
| **P2** | 合并 `safe_compaction_cutoff` 双实现（§8-3） | 纯机械合并；**但两处失败语义相反（返回原 cutoff vs 返回 0），须分别保留，勿盲改** | ✅ **已完成**（统一核心 `compaction_safety::safe_compaction_cutoff_with_policy` + `Unresolvable` 策略枚举；`context/compaction.rs` 委托 Abort 语义，原调用点签名与行为不变） |
| **P3** | 死代码处置：确认 `file_mutation_queue` / `prompt_templates` 设计意图后接线或删除（§2） | 需先确认意图 | ✅ 当时已完成（v1.0.416~419：8 删 2 接线）。⚠️ **2026-11-14 复核更正**：「全仓零引用模块归零」不成立——同类问题复发（`extension-wasm` 门控、`Extension::tools()`、`context_selector.rs`、`swarm.rs`）。现由 `scripts/check-wiring.ps1` 的接线契约 + 零引用棘轮在 CI 强制检查，基线仍有 30 个候选（含假阳性，禁止仅凭台账删代码）；两个自述死岛经全仓核实已删除 |
| **P3** | 清理压缩阈值死代码 `should_auto_compact`（§8-4） | 维护陷阱 | ✅ **已完成**（方法、`with_` 构造器、`set_`/getter 全部删除；保留 `ContextSnapshot.auto_compact_threshold` 快照持久化字段——有意的序列化语义，非死代码） |
| ~~P1~~ → **P3** | ~~接通 `suggested_keep_recent`~~ | ⬇️ **实施阶段核查后降级**：`enforce_context_ceiling`（4 级确定性加力、每次压缩后强制达标）已兜底同一场景，接线会引入竞争机制。详见 §8.1 | ⬇️ 已降级 · 不建议做 |
| **P3** | followUp 队列（§9-4） | 对齐 Pi 外层循环收尾语义；影响面仅 `run_loop.rs` 收尾分支，不改 `agent.rs` | ✅ **v1.0.501 已实施**（`run_loop.rs` 正常收尾分支退出前消费 `queue_user_steer` 中的 `UserMessage` 插话，非 `UserMessage` 保留待下次进入；仅 1 处接线 + 日志，无行为回归） |
| **P4** | 轮次间扩展钩子 `PrepareNextTurn`（§9-5） | Pi 独立钩子点；SinoCode 现有 `PrepareRequest`（Gate，改写请求）+ `FinishTurn`（Observer）已覆盖大部分轮次间需求 | ✅ **v1.0.502 已实施**（新增 `HookEvent::PrepareNextTurn` Gate 钩子 + 轮次边界触发 + `apply_next_turn_patch` 改写 model/thinking_level；见下方实施说明） |
| **P4** | 定期调度 task graph（§9-7） | 独立新机制（task graph 视图 + per-conversation agent + extensions），非既有差距修补；本轮范围外 | ✅ M0–M5 已实施（专项规划：`docs/plan-task-graph-conversation-mapping.md`。M0 契约收敛、M1 类型/状态机/回放 + **持久化闭环**（`SessionData.task_events` 事件流落盘 + `SessionData::task_graph()` 回放，集成测试 2 例）、M2 归属不变式、M3 图投影与 watch（`task/view.rs`：回放构建 + `advance` 增量推进，与全量回放同判据；`TaskGraphWatch` 引用计数卸载；≥1000 次投影等价性测试）、M4 调度与阻塞原因（`task/sched.rs`：runnable 判定、`BlockedReason`、`Clock` 注入，睡眠任务被中止标记时立即唤醒）、M5 重启恢复（`task/restart.rs`：`plan_restart` 纯函数产出待落盘事件，`abandon_on_restart` 级联中止、`restart_limit` 阻塞；端到端重启测试 `test_restart_recovery_matches_disk`）+ **主循环接线与宿主落盘**（`agent/run_loop.rs` 三触发点发 `Created`/`Completed`/`Failed`；`task/sink.rs` 的 `TaskEventHost` 原子 seq + `append_task_event` 落盘；CLI `attach_task_event_sink` 装配，提交 `efe56056`）；**消费入口已开放**（`task/consume.rs` 的 `TaskConsumeView` 只读派生视图 + CLI `/task-graph`，阻塞原因由 `Scheduler` 现算不写事件，5 单测）；**增量流推送已落地**（`TaskGraphWatch::subscribe()` + `TaskConsumeView::subscribe()` 转发，`advance`/`try_advance` 成功分支推新快照，卸载后 `changed()` 报 `Closed`，`consume_view_subscribe_forwards_snapshots` 单测覆盖）；**阻塞变化回调（等价 Pi `subscribeBlocked`）未实现**（`Scheduler` 阻塞原因仍为无状态纯函数，未挂回调通道；当前消费方式为 pull，与 §4.1「不提前造抽象」一致）；**GUI 消费入口已接线**（`TaskGraphPanel` + `get_task_graph` command + TitleBar/命令面板/Editor tool-tab 挂载 + agent-event 驱动刷新 + 10s 轮询兜底；宿主 `TaskEventHost` 由 `AppState.task_event_hosts` 长期持有防 drop 卸载）；故仍不宣称完整调度可用） |
| **P4** | MCP OAuth（§6） | 高风险能力缺口（OAuth 2.1 + PKCE + 动态注册 + 回调/刷新），需先确认有真实 MCP OAuth 用户需求再立项 | ⏳ 挂起 · 不在本轮 |

---

## 12. 改造前的三条前置提醒

1. **压缩阈值是事故驱动的**。注释里密布「v1.0.297 修复」「22 连压实测」等记录。任何"清理"前，先建当前阈值与历史事故的对应关系，否则容易 reintroduce 已修过的 bug。

2. **`agent.rs` 的改动必须小步 + 全量回归**。19,092 行的 `impl` 块意味着局部改动的影响面难以静态推断。建议每次只动一个方法，并跑全量测试。

3. **区分"移植"与"接线"**。§2 揭示的流程缺口意味着：不能只看"模块是否存在"就判定能力已具备。评估任何能力前，**必须确认它有生产调用点**。

---

*本报告基于源码静态分析，未修改任何代码。所有结论均附 file:line 证据，可逐条复核。*
