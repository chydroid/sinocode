# SinoCode vs pi-app：差距分析与改进方案

> 对齐对象：`E:\develop\sinocode-ref\pi-app`（基于 `@earendil-works/pi-coding-agent`）。
> 目标：识别本项目薄弱、而 pi-app 明显更好的方面，并给出可落地的改进方案与取舍。
> 状态：`[x]` 表示本轮已实施；`[ ]` 表示已出方案待下轮实施。

---

## 一、第 1 项：已实施的高价值改进（借鉴 pi 并彻底落地）

### [x] 1. 压缩过程透明化（TimelineSummary 独立展示 + 结构化解析）

pi-app 把「压缩摘要」作为独立 TimelineSummary 消息展示，且用 `<read-files>` / `<modified-files>` 结构化标签让前端解析。
SinoCode 此前 `compaction` 事件在前端只是 `flushAssistant()` 丢弃，用户对"压缩后丢了什么"完全不可见。

已落地（全链路）：
- 后端 `AgentStreamEvent::CompactionPerformed` 新增 `summary: Option<String>`，压缩完成事件携带 LLM 摘要。
- Tauri lib.rs 实时路径 + 两条历史回放路径把 `summary` 透传给前端；CLI 打印摘要首行。
- 前端 `summary.ts::parseCompactionSummary` 解析 `<read-files>/<modified-files>` 标签，分层返回正文/已读文件/已修改文件。
- 前端新增 `compaction_summary` 显示项，`ChatPanel::CompactionSummaryCard` 默认折叠、展开分三区展示。

收益：压缩过程对用户可见；压缩摘要即"任务续点"，配合上一轮的 `compaction_tolerance_remaining`，从"看不见+提前结束"双管齐下杜绝压缩后任务中断/失忆。

---

## 二、第 3 项：输入缓存命中率 + 输出 Token 精简分析

### 输入缓存命中率（缓存已较成熟，无需大改）

探索结论：SinoCode 在 prompt cache 上已具备 pi/前沿 Coder 的多层设计，并非薄弱点：
- `context.rs::build_system_message_split`：**Tier1 静态 / Tier2 半动态 / Tier3 动态** 三 tier 拆分系统提示。
- `build_system_message_incremental` + `compute_static_hash`：Tier1 未变时增量复用，跳过 prefill 重建。
- 会话时间戳而非每次推理时间（`agent.rs:2336/7834`）：系统提示在会话内保持不变。
- Tier1 静态消息标记 cache_control（Anthropic）/ 依赖自动前缀缓存（DeepSeek）。

**仍可精进的小项（低风险、下轮做）**：
- 压缩后注入的 `forced_continue_msg` / `progress_summary` 是 `ChatMessage::system` 且被 insert 到消息列表最前。这会把系统前缀从"纯静态"变成"每轮动态系统"，使 Tier1 哈希变化、令整个前缀缓存失效。建议：把压缩恢复提醒改为**插到动态后缀之前**（而非位置 0），或作为 `role:"user"` 的续行提示，避免污染 Tier1 静态前缀。（需验证模型能否看到靠后的提醒，语义权衡后再动。）
- `prompt_cache.rs::compute_hash` 对每条 system 内容做完整 SHA256——内容级全等判定，无"最长公共前缀"能力。对增量稳定场景足够，暂不改。

### 输出 Token 精简

- **压缩 prompt 分层**（已在前轮落地）：prose 精简 + 结构化保留 todo/plan；"可压缩"清单明确引导模型丢弃冗余探索内容。
- **压缩恢复提醒精简**：`forced_continue_msg` 复用 `compacted_summary`，不再重复注入前言。
- **压缩摘要卡片默认折叠**（本轮落地）：用户按需展开，聊天流不被大段摘要刷屏。
- **CLI 压缩摘要只打首行**：避免控制台刷屏。

---

## 三、第 2 项：深入对比，薄弱点 & 改进方案（≥10 项）

> 下表按「到达用户价值 / 实施成本」排序，权衡取舍避免过度工程。

| # | pi-app 做得更好 | SinoCode 现状/差距 | 改进方案与取舍 | 优先级 |
|---|---|---|---|---|
| 1 | `/compact` 手动压缩斜杠命令 + 自定义压缩指令 | 仅自动压缩触发，无可手动压缩入口 | 暴露 `compress_context` Tauri 命令 + 前端斜杠命令/按钮；自动与手动统一走 `step_compact`；长期加 `user directives` 参数 | 中 |
| 2 | ask_user 多模态 ExtensionUi（select/confirm/input/editor/custom） | 仅单选 options 的 ask_user | 扩展 `ask_user` 工具 schema：`ask_kind ∈ {select,confirm,input,editor}`；后端 `ApprovalRequired` 带 `kind` + `submissionSchema`；前端按 kind 渲染对应输入 UI（combobox/文本/多行编辑器） | 中 |
| 3 | QueuedMessages 队列化（运行时 steering / followUp） | 运行时不可插话，只能等 done | 后端新增 `queue_user_steer` Tauri 命令，把消息写入既有 `soft_interrupt` 队列（UserMessage）；Agent 在**迭代边界 + 工具后安全点**消费并注入为 `user` 消息；前端运行中可连续发多条补充消息，面板展示「排队中 / 已发送 / 失败」状态 | ⭐用户青睐 → 本轮已实施 |

| 4 | code review / refactor / test 子 Agent 自动编排 | 有 subagent 框架但缺少面向任务的默认编排 & 结果回写 | 借鉴 pi 的 ModeAgent/PlanCheck：任务完成前自动触发 `repo_map` + review 子 agent 校验，产出并入总结；加入 `auto_review` 配置开关（默认关，避免成本） | 中 · 本轮已实施 (v1.0.171) |
| 5 | 编辑冲突检测与并行编辑合并 | 无：单会话串行编辑 | 在多轮 edit 之间做 file→edits 追踪，检测同一文件被重复/冲突修改，提示用户或自动合并；优先级低但不引回归 | 低 · 本轮已实施 (v1.0.172) |
| 6 | 手工工具执行 hook（preTool/postTool） | 工具调用仅内建，无可插拔 hook | 在 executor 前后增加 hook 点；纳入 PluginManager 生命周期；需先有插件系统（已有雏形）再扩展 | 低 |
| 7 | TimelineSummary 允许"展开原始 diff/长输出" | 已有 DiffViewer，但压缩卡片不可展开原始消息 | 压缩卡片预留"查看被压缩的原始消息"懒加载入口（按需向后端取，前 `N` 条被裁消息） | 低 · 本轮已实施 (v1.0.172) |
| 8 | 会话/消息引用跳转（链接式） | 无跨消息跳转 | 前端给 user/assistant 消息加稳定 id 锚点，支持 `#msg-<id>` 定位与跳转 | 低 · 本轮已实施 (v1.0.172) |
| 9 | ExtensionUi 双向（agent 请求 / 用户回填再注入） | ask_user 结果仅回调 | 扩展 submitUserInput 返回结构化值（对象）而非仅 string，供 agent 拿到字段化答案 | 中 · 本轮已实施 (v1.0.171) |
| 10 | 索引/索引失效的增量事件 | 会话事件里无 repo_map 失效通知 | 订阅 fs 变更，repo_map 变化时发 `repo_map_invalidated` 事件，前端提示刷新符号/引用 | 低 · 本轮已实施 (v1.0.172) |

### 收敛原则
- 优先做「到达用户价值高、回归风险低」的：如 `/compact`（#1）、压缩卡片懒加载（#7）、扩展 ask_user 结构化回填（#9）。
- 缓存类（三、1）与「可插拔 hook」（#6）依赖系统现状，列为下阶段，避免快速硬改引入回归。

### [x] QueuedMessages 队列化（本轮实施，v1.0.170）

复用既有 `soft_interrupt` 软中断队列，避免另起一套，回归风险低：

- **后端**：
  - 新增 Tauri 命令 `queue_user_steer(sessionId, content, urgent=false)`：[lib.rs](file:///e:/develop/sinocode/gui/src-tauri/src/lib.rs) 内实现，把消息写入 `soft_interrupt` 队列（`SoftInterruptSource::UserMessage`），返回该会话当前待处理条数。
  - `inject_soft_interrupts` 统一三处注入点：[agent.rs](file:///e:/develop/sinocode/crates/sinocode-core/src/agent.rs)：并发工具后置、串行工具后置（G14）+ **新增迭代边界 `drain_steering_queue`**（每次推理前消费）。用户来源以 `role:user` 注入（让模型当作新指令回应）、系统通知仍为 `system`。
- **前端**：
  - [`ChatPanel.tsx`](file:///e:/develop/sinocode/gui/src/components/ChatPanel.tsx) `handleSend` 运行分支改为调用 `invoke("queue_user_steer", { sessionId, content })`；输入框在运行中保持可发送。
  - 新增「补充消息」队列面板：展示每条的状态（排队中 / 已发送 / 发送失败）、待处理计数；Agent 产出新内容或任务结束、切换会话时自动推进状态并清空。
- **收益**：Agent 运行中可连续发多条消息实时 steering/followUp，无需等 `done`。区分于 `send_message`（立即打断重开一轮）。

### [x] B 组低优先级项（本轮实施，v1.0.172）

在修复「压缩后任务总结不相关 / 提前结束」「search_in_file 参数兼容」两大关键问题后，实施 B 组低优先级改进：

- **#7 压缩卡片懒加载**：[agent.rs](file:///e:/develop/sinocode/crates/sinocode-core/src/agent.rs) 在压缩时对尾部最多 30 条被裁消息做 `CompactionSourceMsg`（role + 截断 content）快照，随 `CompactionPerformed.source` 下发；[ChatPanel.tsx](file:///e:/develop/sinocode/gui/src/components/ChatPanel.tsx) 的 `CompactionSummaryCard` 增加「查看被压缩的原始消息」懒加载入口，按需展开原始内容。
- **#8 会话/消息引用跳转**：[chatTransformers.ts](file:///e:/develop/sinocode/gui/src/utils/chatTransformers.ts) 用 djb2 哈希为 user/assistant 消息生成稳定锚点 `#msg-<id>`；ChatPanel 监听 `hashchange` 自动滚动定位 + 短暂高亮，每条消息带「复制跳转链接」按钮。
- **#5 编辑冲突检测**：[chatTransformers.ts](file:///e:/develop/sinocode/gui/src/utils/chatTransformers.ts) `computeFileEditWarnings` 追踪 file→edits 序列，对同一文件被重复修改的编辑工具调用在卡片上显示黄色「潜在冲突」提示（含此前修改次数）。
- **#10 repo_map 失效事件**：[fs_watch.rs](file:///e:/develop/sinocode/gui/src-tauri/src/fs_watch.rs) 用 `notify` 递归监听项目根，排除 `target`/`node_modules`/`.git`/`.sinocode` 等噪音目录，900ms 去抖合并后 emit `repo_map_invalidated`；[lib.rs 新增 `codegraph_refresh` 命令](file:///e:/develop/sinocode/gui/src-tauri/src/lib.rs) 重建 CodeGraph 索引；[useRepoMapInvalidation.ts](file:///e:/develop/sinocode/gui/src/hooks/useRepoMapInvalidation.ts) 前端监听并弹「刷新索引」toast，完成后提示符号数。

---

## 四、后续迭代验收
1. `/compact`：运行中或结束后输入 `/compact` 触发压缩并回显摘要卡片。
2. `ask_user`：工具返回 `editor` 类型时前端多行编辑并回填结构化值。
3. 压缩卡片：默认折叠、展开可见 body + 已读/已改文件三区。
4. 全链路：`cargo check --workspace` + 前端 `tsc --noEmit` 零错误。