# DSH 对标：Goal 生命周期与配套能力全面提升计划（2026-12-28）

参考项目：`D:\develop\sinocode-ref\deepseek-harness`（DSH，只读，只借设计不抄代码）。
本文档列出经双侧源码核实的 **8 项「它强我弱/我无」** 改进点、分批实施顺序与风险控制。
所有「我弱」结论均给出本项目源码证据；已证伪或已有等价能力的项列入排除表，不立项。

## 一、改进点清单（8 项，双侧证据）

### 1. Goal 相位生命周期（phase / blocked_reason）——我无
- DSH：`packages/goal/goal/src/types.ts` —— `phase = active|paused|blocked|complete`，
  `blockedReason{code,message}`；相位是 durable 状态，驱动续轮与收尾语义。
- 本项目：`crates/sinocode-core/src/goal_evaluator.rs:103` `GoalCondition` 只有
  `completed: bool`，无法表达「暂停」「受阻」；`evaluate()` 满足/超限一律置
  `completed=true`（:334/:346），受阻与完成不可区分。
- 改进：新增 `GoalPhase`（serde snake_case，default=Active）与 `blocked_reason`，
  全部 `#[serde(default)]` + `skip_serializing_if` 保旧快照兼容。

### 2. update_goal 动作生命周期 + 权威检查——我弱
- DSH：`packages/goal/tool-goal/src/index.ts` —— `action = edit|pause|resume|complete|blocked`；
  `authority.ts`：create/edit/pause/resume 只允许 direct-human 顶层轮，complete/blocked
  允许 goal-round；模型不得 resume 持久暂停（GOAL_TOOL_RESUME_PAUSED）。
- 本项目：`agent/goal_tools.rs` update 只有 description/criteria 合并与 `clear:true`；
  模型任何轮次都可改写/清除用户目标，无权威区分；子代理调 goal 工具落到
  `executor/format_helpers.rs` `_ => ExecutionFailed("尚未实现执行逻辑")`——误导性报错。
- 改进：action 分派 + 轮次权威（DirectHuman / GoalRound）+ resume-paused 保护；
  executor 分发加 goal 分支，返回明确「仅主代理可用」拒绝。

### 3. revision CAS 防陈旧写——我无
- DSH：`GoalRef{id,revision}`，每次 durable 变更 revision+1，update 必填 id+revision，
  不匹配即拒绝（乐观并发控制）。
- 本项目：`GoalCondition.id` 存在但 `update_goal` 不校验；陈旧轮次可静默覆盖新目标。
- 改进：`revision`（default=1）每次 durable 变更递增；update 可选携带
  `goal_id`/`revision`，携带即强校验（兼容旧调用不带参数）；`get_goal` 返回
  id/revision/phase/rounds，供模型对照。

### 4. blocked 阈值 + 终态 wrap-up——我无
- DSH：`tool-goal/src/authority.ts` —— goal-round 内标 blocked 需 `roundsStarted>=3`
  （blockedAfterConsecutiveRounds），防止模型过早放弃；`wrapup.ts` 终态后注入
  `<goal_complete>/<goal_blocked>`：以会话事实为准、不再调工具、输出收尾总结。
- 本项目：无 blocked 概念，更无阈值与终态收尾注入。
- 改进：GoalRound 权威下 blocked 需 `rounds_started>=3`；终态回执携带收尾指令；
  Goal Gate 对 Paused/Blocked 不再强制 NeedsMoreWork（避免与模型受阻声明互相打架）。

### 5. 空闲自动续轮 goal-round driver——我无
- DSH：`goal-round-driver/src/index.ts` —— idle+armed+active 自动 followup
  `<goal_round>`（`prompt.ts`：Objective JSON + Round n/cap + 以工作区/工具结果为准 +
  完成前 get_goal 并标 complete）；人类输入优先；轮上限→block(round-limit)；
  取消→pause/disarm；默认 `maxGoalRounds=256`（goal/src/index.ts:241）。
- 本项目：`run_loop.rs:372 continue_goal_directive` 仅响应用户手打「继续」；
  长程目标每轮都要人工推一下。
- 改进：`rounds_started`/`max_goal_rounds` 入 GoalCondition；run_turn 外层驱动
  goal-round（Active + auto_continue + rounds<cap + 无待处理用户输入 + 非取消/错误），
  上限→Blocked(round-limit)。**安全收口**：模型 create_goal 默认不开自动续轮
  （auto_continue=false），仅宿主 `/goal set`/`resume` 显式开启——防止模型自建
  目标后无限自转（比 DSH 的 armed 语义更保守，属有意差异）。

### 6. /goal 宿主命令三端扩展——我弱
- DSH：`command-goal/src/index.ts` —— 状态|objective 创建|edit|pause|resume|clear，
  零模型 token。
- 本项目：REPL `slash/mod.rs:1135`、TUI `tui/commands.rs:1192`、GUI
  `commands/chat.rs:1191` 都只有 set/clear/status；GUI 快照
  `gui/src/types/index.ts:400` 无 phase。
- 改进：三端补 pause/resume/edit（含 maxrounds）；快照与展示带 phase/rounds；
  宿主 pause/resume 走与模型工具同一套生命周期折叠（权威=DirectHuman，
  且宿主 resume 可解除持久暂停——这是宿主与模型的权威差异）。

### 7. @session 跨会话引用——我无
- DSH：`packages/context/session-reference` —— bounded read-only 展开历史会话，
  untrusted 警告包装、≤3 引用、字节预算，防 prompt 爆炸与注入。
- 本项目：`context_reference.rs:49` `ReferenceType` 仅 File/Folder/Symbol/Docs/Url/Skill；
  `session_store` 的 load/list 能力已在（read_session_history/list_sessions 工具），
  但输入框 `@session:<id>` 引用不存在。
- 改进：ReferenceType 加 Session；解析 `@session:<id前缀>`；展开走 session_store
  只读加载，尾部消息优先、字节预算截断、untrusted 包装、单条消息上限 3 个引用。
  展开点复用 `run_loop.rs:804` 与 `run_single.rs:181` 现有管线。

### 8. 后台 job 元数据持久化——我无
- DSH：后台任务表 durable，重启后仍可追踪/读输出。
- 本项目：`executor/job_tools.rs` 头注释明言「不持久化作业表（进程退出即失效）」；
  `executor/mod.rs:583` 内存 HashMap、:586 计数器每进程从 0 起；日志已落盘
  `.sinocode/background/bg-<id>.log`（impl_background.rs:470）但重启后 job_list 为空，
  模型无法追踪上一进程的作业。
- 改进：job 元数据快照落盘（`.sinocode/background/jobs.json`），启动时加载并把
  非终态作业标记 `missing`（进程已不在）；job_list/job_output 对 missing 作业仍可读
  历史日志；计数器从快照最大 id 续起，避免 id 复用覆盖旧日志。

## 二、实施批次与验证

| 批 | 内容 | 主要落点 |
|---|---|---|
| 1 | 项 1/2/3：phase+revision+action+权威+CAS，restore 折叠同步，registry schema，子代理明确拒绝 | core `goal_evaluator.rs`/新 `agent/goal_lifecycle.rs`/`goal_tools.rs`/`construct.rs`；tools `registry/mod.rs`/`list_grep.rs`/`format_helpers.rs` |
| 2 | 项 4：blocked 阈值+终态收尾+Goal Gate 相位语义 | `goal_gate.rs`/`goal_lifecycle.rs` |
| 3 | 项 6：三端 /goal pause/resume/edit + GUI phase 展示 | CLI slash/tui、GUI chat.rs、gui/src |
| 4 | 项 5：goal-round 自动续轮 driver（含轮上限→blocked、人类输入优先） | `run_loop.rs` run_turn 外层 |
| 5 | 项 7/8：@session 引用 + job 元数据持久化 | `context_reference.rs`、`executor/job_tools.rs`/`impl_background.rs` |

每批：靶向测试（`cargo check -p` → `cargo test -p <crate> --lib <过滤>`）→ 新增
check-wiring needle 契约 → `cargo fmt` → `pwsh scripts/check-wiring.ps1`。
收尾：AGENTS.md §2 完整序列 + preflight（含 WSL Linux clippy）。CHANGELOG 顶部新段。

## 三、风险控制（不改坏现有功能）

- **旧数据兼容**：GoalCondition 新字段全部 `#[serde(default)]`+`skip_serializing_if`；
  过 `persistence_fingerprint` 实测，若指纹变化须有意刷新并 review diff。
- **回执前缀契约**：`已创建目标/已更新目标/已清除目标条件` 前缀保留（restore 折叠与
  `agent/tests/part2.rs` goal 系列断言依赖）；新动作新增前缀并同步 restore。
- **restore 折叠一致性**：live 执行与历史恢复共用同一纯函数折叠（新
  `goal_lifecycle.rs`），杜绝两套语义漂移；revision 由确定性重放得出。
- **registry 文案契约**：`registry/tests.rs:537` 断言 create_goal 提示词
  （长程/主动/任何语言/单轮排除），改 schema 不动这些词。
- **Goal Gate 不削弱**：Active 相位下 gate 行为完全不变；仅 Paused/Blocked 放行收尾
  （用户/模型显式声明的暂停/受阻，继续强制反而违背意图）。
- **自动续轮默认关**：模型 create_goal 不 arm；仅宿主显式开启。上限、取消、
  用户输入优先三重护栏；GUI/TUI 每轮重建引擎的场景由 GoalUpdated 快照回写携带
  rounds_started，防跨重建重置计数。
- **needle 契约**：新接线点全部登记 check-wiring；needle 不进注释/测试。

## 四、排除表（已核实不立项）

| 候选 | 排除原因 |
|---|---|
| worktree 工具 | 已有 `register_worktree_tools`（registry/mod.rs:1623） |
| read_session_history / list_sessions | 已有真实执行分支（format_helpers.rs） |
| MCP 资源工具 | 已有 register_mcp_resource_tools（对标 DSH 完成） |
| 会话标题 pin / turn 文件汇总 / compaction / inbox claim | 见 docs/dsh-improvement-plan-2026-12-16.md、docs/pi-dsh-loop-gap-2026-12-26.md 已处理或证伪 |
| 工具输出双限/重试/熔断/沙箱审批 | AGENTS.md §7：等价或本项目更强，不得为对齐削弱 |

## 五、实施进度

- [x] 批 1：goal 生命周期 core+tools（GoalPhase/blocked_reason/revision CAS/
      action 分派/权威折叠 `agent/goal_lifecycle.rs`；executor goal 分支明确
      「仅主代理」拒绝；registry update_goal action enum）
- [x] 批 2：blocked 阈值（GoalRound 权威下 rounds_started>=3）+ 终态收尾回执 +
      Goal Gate 对 Paused/Blocked 放行收尾（Active 语义不变）
- [x] 批 3：REPL/TUI/GUI `/goal pause|resume|edit`（宿主走 core 权威入口，
      resume 可解除持久暂停）+ GUI phase/rounds 展示；gui typecheck + 965 tests 绿
- [x] 批 4：run_turn 外层 goal-round driver（`plan_goal_round` 纯函数 +
      `【Goal Round】` 权威前缀 + 用户插话让路守卫 + 轮上限→Blocked(round-limit)；
      默认 auto_continue=false 仅宿主开启）；111/111 goal 测试绿
- [x] 批 5：@session 引用（≤3 个、24KB 预算、单条 4KB 尾部截断、untrusted 包装、
      前缀匹配歧义拒绝；46/46 context_reference 测试绿）+ job 元数据持久化
      （`.sinocode/background/jobs.json`，4 应用入口 enable；重启 missing 标记、
      job_list 合并历史、job_output 回退读 bg-<id>.log、kill/check/list 四路终态
      回写、id 续起；17/17 job 测试绿）
- [x] 收尾：check-wiring 243 条契约全绿（新增 goal-round/session-reference/
      job-persistence 契约 8 条 + goal-condition-restore needle 升级为
      ensure_goal_state_restored）；docs/sdk.md §7 生命周期字段、README @session；
      完整验证序列 + CHANGELOG（见 CHANGELOG 顶部段）
