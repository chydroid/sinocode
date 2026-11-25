# Goal Gate 寒暄死循环 — 根因分析与修复实施计划

- 事故会话：`session_202611251449327000000`（2026-11-25 14:49:43 → 14:50:13，30s，v1.0.596）
- 用户输入：`你好`（2 字符）
- 实际计费：输入 **118,288** / 输出 **1,486** tokens，**8 次**完整推理，**0** 次工具调用
- 本文只做分析与计划，**未改动任何代码**

---

## 1. 事故回放（数据来自会话事件流，非推测）

`events` 序列（`InferenceComplete` 8 条）：

| # | 时刻 (UTC) | prompt | completion | 产出正文 |
|---|---|---|---|---|
| 1 | 06:49:49 | 14,162 | 130 | `你好！我是 SinoCode，有什么可以帮你的？` |
| 2 | 06:49:53 | 14,323 | 129 | 同上（逐字相同） |
| 3 | 06:49:56 | 14,487 | 129 | 同上 |
| 4 | 06:49:58 | 14,648 | 132 | 同上 |
| 5 | 06:50:01 | 14,812 | 205 | 同上 |
| 6 | 06:50:04 | 15,049 | 204 | 同上 |
| 7 | 06:50:07 | 15,285 | 205 | 同上 |
| 8 | 06:50:13 | 15,522 | 352 | 换成「看起来我们还没有开始具体任务…」 |

- 8 条 assistant 回复中，**前 7 条正文完全相同**（24 字符），仅 `reasoning_content` 有变化。
- 每次 `InferenceStart.iteration` 均为 **0**。
- `messages` 中 user 角色 **8 条**：1 条真实 `你好` + **7 条**引擎注入的
  `回复主要是提问。请基于现有信息继续执行任务；确实缺必要信息时，请说明缺什么、已尝试过什么。`
- 第 1–7 次推理全部被计入浪费：**102,766 输入 / 1,134 输出**，占本次会话总输入的 **86.88%**。
- 最后 1 次（第 8 次）之所以能停下，仅仅因为回复长度跨过了某条阈值（见 §2.3），
  **不是机制被修好，而是碰巧逃逸**。

---

## 2. 根因：一个"首轮豁免"判据被自己的注入内容反向击穿

### 2.1 直接触发点

`crates/sinocode-core/src/agent/goal_gate.rs:640-696`（启发式规则 5 / 6）：

```rust
// 规则 5：内容过短 → 需要更多工作
if content_trimmed.len() < 30 {
    self.state.goal_gate_react_count += 1;
    return GoalGateVerdict::NeedsMoreWork("回复过短。请明确总结已完成的工作；…".to_string());
}

// 规则 6：内容主要是提问 → 需要继续工作
if content_trimmed.len() < 500 {
    // … question_signals 计数 / ends_with_question
    if ends_with_question || question_count >= 2 {
        if self.state.tool_call_count > 0 { return Completed; }   // 已动过手 → 放行
        self.state.goal_gate_react_count += 1;
        return GoalGateVerdict::NeedsMoreWork(
            "回复主要是提问。请基于现有信息继续执行任务；\
             确实缺必要信息时，请说明缺什么、已尝试过什么。".to_string(),
        );
    }
}
```

被注入的文案与会话里那 7 条逐字一致 → **确认走的就是规则 6**。

`你好！我是 SinoCode，有什么可以帮你的？`

- 24 字符 → 逃过规则 5 的 `< 30`；
- 以 `？` 结尾 → 命中规则 6 的 `ends_with_question`；
- `tool_call_count == 0` → 走"未动过手"分支 → `NeedsMoreWork`。

### 2.2 首轮豁免为什么没救下来（核心缺陷）

`goal_gate.rs:381-383`：

```rust
let has_prior_tool_work = self.messages.iter().any(|m| m.role == "tool");
if self.config.max_iterations <= 1 || (self.state.iteration == 0 && !has_prior_tool_work) {
    return GoalGateVerdict::Completed;
}
```

规则 2 的设计意图是"首轮还没干过活，检查无意义，直接放行"。它用
**「`messages` 里是否存在 `role == "tool"`」** 作为"是否干过活"的判据。

这个判据在本会话里是**恒真**的，因为：

1. `agent/step_prompt.rs:660-661` 每轮把 few-shot 示例并入消息列表：
   ```rust
   let few_shot_messages = builder.build_few_shot_messages();
   final_messages.extend(few_shot_messages);
   ```
2. `context/prompt.rs:810-903` 的 few-shot 块**本身就含 4 条 `ChatMessage::tool_result`**
   （`ex1_tool_1`、`ex1_tool_2`、`ex2_tool_1`、`ex2_tool_2`，`role = "tool"`），
   只是带了 `name = "fewshot"` 标记。
3. `step_prompt.rs:674` 把装配结果**整体回写**进 `self.messages`：
   ```rust
   self.messages = final_messages;
   ```
   于是 few-shot 里的假工具结果**留在真实历史里**。
4. 剥离点只有两处（`step_prompt.rs:144`、`step_prompt.rs:487`），但都发生在
   **下一次** `step_build_prompt` 的开头；而 `goal_gate_check` 是在
   **本次** `step_decide` 的 `FinalResponse` 分支里同步调用的
   （`step_decide.rs:1731`），此刻 few-shot 还在 `self.messages` 里。

**结论**：`has_prior_tool_work` 在首轮就被 few-shot 的假 `tool` 消息判成 `true`
→ 规则 2 永不放行 → 检查继续往下走 → 撞上规则 6。

这一步是本事件的**唯一必要成因**：没有它，`你好` 在第 1 次推理后就应直接放行。

### 2.3 为什么第 8 次逃脱了

第 8 次回复 132 字符、332 字节、**结尾是 `。` 而不是 `？`**，且不含"告诉我/请提供"等
提问关键词 → 逃过规则 6；`len >= 30` → 逃过规则 5；`tool_call_count == 0` →
逃过规则 7（`request_needs_tools("你好")` 为 false）；`worked_in_session` 为 true
但 todo 为空 → 逃过 7.8；结尾非悬空 → 逃过 7.9；`tool_side_worked` 为 false →
逃过 7.6 → 落到规则 8 默认 `Completed`。

即：**靠"把问号去掉"才活下来**，机制本身没有任何一环自我纠正。

### 2.4 起爆放大器（"费好大劲"的观感来源）

| 环节 | 行为 | 位置 |
|---|---|---|
| 计数器不区分成因 | 规则 5/6 递增 `goal_gate_react_count`，但**没有**像其它几条规则那样先调用 `gate_block_repeat_without_progress()` | `goal_gate.rs:640-696` vs `448/480/573/792/820` |
| 匮乏的硬保护 | 只有到 `MAX_GOAL_REACT = 12` 才放行（本次是 7 次后靠长度阈值逃脱，与上限无关） | `mod.rs:318` |
| 无"重复回复"检测 | 7 次完全相同的正文没有任何 stop 条件；`dedup_repeated_block` 只处理**单条消息内部**的重复块，不比对**跨迭代**的相同回复 | `step_decide.rs:1613` |
| 注入身份是真实 user | `step_decide.rs:1755` 用 `ChatMessage::user(&hint)`（**不是** `user_injected`），提示以真实用户口吻进入历史，模型把它读成"用户在催我做任务" | `step_decide.rs:1755` |
| 模型被误导 | 注入文写"继续执行任务"，而真实目标只是 `你好`；Mission 提醒又写着「本轮要完成的任务目标: 你好 / 状态: 活跃」，模型只能反复礼貌询问 | `mission.rs:350` |

会话里第 6 次之后的 Thinking 已经明确出现
`"The user is just saying '你好' (hello) repeatedly"` /
`"the user keeps sending the same message about '回复主要是提问'"` ——
**模型已经识破了这个循环，但没有任何机制允许它跳出，只能靠最后换一种句式蒙对**。

---

## 3. 附带发现（同一根因，建议一并收口）

### 3.1 判据污染不止一处

`has_prior_tool_work` 这一判据的"污染源"是 `self.messages` 里混入的 few-shot 假 `tool`。
同样按 `role == "tool"` 扫描 `self.messages` 的还有：

- `goal_gate.rs:820` 附近的 `worked_in_session`（7.8 todo 检查）—
  `self.state.tool_call_count > 0 || has_prior_tool_work`；
- `goal_gate.rs:1124` 的 `build_goal_evidence`（取"最近工具结果"做 judge 证据）—
  可能把 few-shot 的 `"# 旧标题\n\n这是项目使用说明文档。"` 或
  `"src/config.ini:12: TODO: 补充超时处理"` 当成**真实工具结果**喂给 LLM judge；
- `async_tools/impl_step.rs:34` 的 `existing_tool_result_ids`（防重复执行）—
  few-shot 的 `fs1..fs4` 会进集合，虽然当前不会与真实 call_id 撞，但语义上是脏的。

### 3.2 规则 5 用**字节**长度判"过短"

`content_trimmed.len()` 是字节数，而同一函数里规则 6 用 `chars()` 口径
（`has_any_question_mark` 分支靠 `< 500` 的字节数）。
中文 1 字符 = 3 字节 → `"好的"`（6 字节）会被判"过短"而拦截，
`"好的！"`（9 字节）也是；一个 10 字的合规短答复（30 字节）刚好卡在边界。
口径不一致会让判别结果随语言漂移，属于同类脆弱性。

### 3.3 缺"这轮压根没有任务"的显式判据

系统提示词 `prompt_sections.rs:52` 已经写明「形态随任务：纯问答直接答，一句能答就一句」，
但 Goal Gate 侧没有对应的"纯问答轮次不做门禁"判断。它拿
`max_iterations <= 1` 当"问答模式"，而 GUI/CLI 的自主循环恒为 500 ——
于是**所有**轮次都被当成"执行型任务"来审查。
`is_greeting_only`（`memory_accessors.rs:14-37`）已经有成熟的寒暄判定词表与测试，
却只用于"跳过记忆检索"，没有复用到门禁。

---

## 4. 为什么现有测试没抓到

- `test_goal_gate_single_turn_skips_check`（`tests/part1.rs:3670`）只覆盖
  `max_iterations = 1`，**恰好绕开**真实 GUI 的 500；
- 仓内**没有任何** `iteration == 0 && max_iterations > 1 && messages 含 few-shot tool` 的用例；
- `grep` 全域无 `has_prior_tool_work` 的单测（`tests/*` 零命中）；
- few-shot 的契约测试只验"确定性/分层"（`docs/system-prompt-contract.md` §3 第 4 条、
  `context::tests::test_few_shot_*`），**从不验"它不会污染门禁判据"**。

---

## 5. 修复实施计划（按优先级，均待批准后动手）

### P0 — 让"是否做过真实工具工作"不再被 few-shot 污染（根治）

**目标**：`has_prior_tool_work` 只统计**真实**工具结果。

1. 在 `goal_gate.rs` 把判据改为排除装配段：
   ```rust
   let has_prior_tool_work = self.messages.iter().any(|m| {
       m.role == "tool" && m.name.as_deref() != Some("fewshot")
   });
   ```
   （few-shot 的 `tool` 消息统一带 `name = "fewshot"`，见 `context/prompt.rs:898-901`，
   可直接按标记过滤，无需按 id 前缀猜。）
2. 更稳的做法是**不靠 `messages` 猜**，改用引擎已有的权威计数：
   `self.state.tool_call_count`（本轮累计）+ `self.turn_had_tool_call`（本轮是否执行过工具，
   `run_loop.rs:680` 每轮复位）。`iteration == 0 && tool_call_count == 0` 即"首个推理轮、
   零工具" → 直接 `Completed`。
3. 同类判据一并修为同一函数，避免下次再漂：
   - `worked_in_session`（7.8）；
   - `build_goal_evidence` 取"最近工具结果"时跳过 `name == "fewshot"`；
   - `existing_tool_result_ids`（`impl_step.rs:34`）同样跳过 few-shot。

**验收**：写单测 `test_goal_gate_first_turn_ignores_fewshot_tool_messages`——
`max_iterations = 500`、`iteration = 0`、`messages` 预置
`build_few_shot_messages()` 全量 + 一条真实 `你好` 与 24 字符寒暄回复，
断言 `goal_gate_check(...) == Completed` 且 `goal_gate_react_count == 0`。
**该用例在旧代码上必须失败**（负向实证），修后才过。

### P0 — 从结构上杜绝"同一回复反复被拦截"（防复发）

即使 P0-1 修好，其它规则（3.5/3.6/7.8/7.9）同样存在"拦了又拦"的风险。加一道
**确定性**短路（不依赖 LLM judge）：

1. 在 `goal_gate_check` 入口记录「本次用户轮次内出现过的最长正文 / 是否已有
   `N` 次连续的近乎相同回复」；
2. 若本条 `content` 与上一轮已输出的 assistant 正文**归一化后完全相同**（去空白、
   去标点、折叠大小写），且 `goal_gate_react_count >= 2`，则直接 `Completed` 并记一条
   `warn!`，附"疑似复读，已放行避免死循环"。

> 为什么不用现有 `gate_block_repeat_without_progress()`：它只在**特定几条规则内**
> 才被调用（448/480/573/792/820），规则 5/6 完全没接；且它以
> `work_tool_call_count` 为判据，对"零工具寒暄"无意义。

**验收**：`test_goal_gate_identical_reply_twice_releases`——连续两次相同 content，
第二次必须 `Completed`；同时补一条反向用例确认"内容不同、确有进展"时仍会拦截。

### P1 — 纯寒暄轮次不进执行型门禁

1. 复用 `is_greeting_only`（`memory_accessors.rs:14`，已有 `greeting_gate_tests` 覆盖）
   把它提为 `pub(super)`，在 `goal_gate_check` 早期加入：
   ```rust
   // 本轮用户消息是纯寒暄/客套 → 不做执行型门禁审查
   if crate::agent::heuristics::is_greeting_only(&user_goal) { return Completed; }
   ```
   判定用 `effective_task_goal()`（已是权威目标，见 `impl_step.rs:1290`），
   不要扫 `messages[0]`（那是 few-shot / 项目上下文）。
2. 该短路必须放在规则 0（系统变更回读）**之后**——系统变更回读是确定性正确性检查，
   优先级高于"寒暄"。

**验收**：`test_goal_gate_greeting_turn_not_blocked`（`你好` / `hi` / `在吗？` 三种）
+ 负向 `test_goal_gate_greeting_with_request_still_blocked`（`你好，帮我修下这个 bug`
  仍走正常门禁）。

### P1 — 注入文案的身份与措辞

1. `step_decide.rs:1755` 把 `ChatMessage::user(&hint)` 改为
   `ChatMessage::user_injected(&hint)`，与其它引擎注入（`run_loop.rs:715`、
   `state_machine.rs:44`、`async_tools/impl_step.rs:1226`）保持一致：
   - 前端不渲染成用户气泡（否则用户看到 7 条自己没发过的"用户消息"，
     本会话 `messages` 里那 7 条就是这种形态）；
   - 模型不会把它读成"用户在催"。
2. 规则 6 的文案补一句**允许放行**的出口，例如：
   > `若本请求本身只是寒暄或无需工具即可完成的问答，直接给出一句完整答复即可，不要再追问。`
   目前文案只有"继续执行任务"这个方向，等于把模型逼进"必须做点什么"的死角。

**注意**：改文案会动系统/注入提示词的回归基线，需同步 `docs/system-prompt-contract.md`
与相应 `context::tests`；且注入文案不进 Tier1 字节稳定段，不影响前缀缓存。

### P2 — 长度判据统一为字符口径

`goal_gate.rs:640` 的 `content_trimmed.len() < 30` 改为
`content_trimmed.chars().count() < 30`（与同函数规则 6 的 `chars()` 口径一致）。
同时核对规则 6 的 `< 500`、7.6/7.7 的 `< 500`、`stop_needs_judge` 的 `< 800`，
统一成字符口径并在注释里标明"字符，不是字节"。

**验收**：`test_goal_gate_short_reply_threshold_is_chars`——`"好的。"`（3 字符 / 9 字节）
按字符口径判"过短"，`"已完成。\n\n- a\n- b\n- c"` 这类多行短总结不被误判。

### P2 — 观测：让这类死循环可诊断

1. `goal_gate_check` 每次返回 `NeedsMoreWork` 时，`debug!` 里打印
   **命中的规则号 + 关键量**（`len`、`len_chars`、`ends_with_question`、
   `tool_call_count`、`react_count`、`has_prior_tool_work`）。
   本会话排障时，GUI 日志文件（`~/.sinocode/logs/sinocode-2026-11-25.log`）
   为 **0 字节**，所有线索只能从会话 JSON 反推——这次运气好留了事件流，
   否则连"走了哪条规则"都无从判断。
2. `SessionStats` 增加 `goal_gate_react_count` / `task_gate_react_count`
   （`generate_progress_summary` 里已在汇总，见 `impl_step.rs:1713`，
   但 `SessionStats` 事件未暴露）。这样"输入 118k / 输出 1.5k / 0 工具"的异常
   在指标层面就能被识别，而不必人工读会话。

---

## 6. 验证与门禁

```bash
cargo test -p sinocode-core --lib goal_gate      # 目标用例集
cargo test -p sinocode-core --lib -- agent::tests # 含新增负向用例
cargo test -p sinocode-core --lib prompt          # 若动了注入文案
cargo test -p sinocode-core --lib -- context::tests
cargo clippy -p sinocode-core --all-targets
cargo fmt --check
```

**必须满足的负向实证**（否则视为没修好）：

1. 新增的 `test_goal_gate_first_turn_ignores_fewshot_tool_messages`
   在**打补丁前**运行必须 `FAILED`（证明它真能抓住本次根因）；
2. 用本会话的**真实消息序列**（`你好` + 7 条注入 + 24 字符正文）做回放夹具，
   断言修复后只发生 **1 次**推理、`goal_gate_react_count == 0`；
3. 长任务回归不能退化：`你好` 之后**紧跟**真实任务的会话
   （如 `session_202610161139127020005`：`你好` → 14 文件汇总任务）中，
   第 2 轮的真实任务必须**照常**受门禁约束（不能被 P1 的寒暄短路误放行）。

---

## 7. 结论

一句话：**这不是"模型太笨反复追问"，而是"一条首轮豁免规则被 few-shot 示例里的假
`tool` 结果反向击穿，于是一个 24 字符的礼貌反问被判成'任务未完成'，被注入 7 次
'继续执行任务'，直到模型碰巧换了一种不带问号的句式才逃脱。"**

要补的不是"更强的催促"，而是三样缺失的东西：

1. **判据要干净**——"做过工具工作"必须看真实工具结果或权威计数器，
   不能被装配段（few-shot / 注入提示）污染（§5 P0-1、P0-2）；
2. **要有出口**——同类回复连续被拦截时必须有确定性放行，不能只靠 12 次上限
   或"碰巧换个句式"（§5 P0-2）；
3. **要有"这不是任务"的认知**——纯寒暄/纯问答轮次根本不该进执行型门禁，
   注入文案也要告诉模型"一句话答完就可以停"（§5 P1）。

---

## 8. 实施记录（2026-11-25，修正版）

根因判断按 §2 采纳。实施时对 §5 的方案做了四处修正，原因见下表。

| 项 | 文档原方案 | 实际实施 | 原因 |
|---|---|---|---|
| 真实工具判据 | 规则 2 内过滤 `name=="fewshot"` | 新增 `AgentLoop::has_real_tool_work()`，同时用于规则 2、`worked_in_session`、`build_goal_evidence`、`existing_tool_result_ids` | 只改规则 2 会让同样的假结果继续污染「最近工具证据」与「已执行过」集合 |
| 首轮豁免 | `iteration==0 && tool_call_count==0` 即放行 | `first_turn_without_work && is_pure_social_or_qa(goal)` | `tool_call_count` 是**会话累计**（`run_loop.rs:551`），不是本轮；裸放行会让规则 7 不可达，首轮「创建文件却只回已完成」会被静默接受 |
| 重复回复出口 | 新增「上一轮 assistant 正文归一化相同」检测 | 复用 `gate_block_repeat_without_progress()` + `record_summary_gate_block()` | 现有闩锁的语义正好是「同一轮拦截后无新有效工作就放行」，零工具场景第 2 次即放行；无需新增跨迭代状态与归一化比较 |
| 长度口径 | `len()` 改 `chars().count()` | **未改**，保持字节口径 | 现有规则 5/6 都是字节；改字符会让 24 字符的礼貌反问命中规则 5，把门禁改得更严，与减少死循环的目标相反 |
| 注入身份 | 仅改 `user_injected` | `user_injected` + `【Goal Gate】` 前缀，并接入 `is_agent_hint` / `resolve_root_task_goal` / `effective_task_goal` | `user_injected` 只写 `name`，role 仍是 `user`；不加前缀模型与目标回溯仍会把它当用户新指令 |

代码落点：

- `crates/sinocode-core/src/agent/goal_gate.rs`
  - 规则 1.9：`is_greeting_only(effective_task_goal())` 纯寒暄短路（在规则 0 系统变更回读、1 反应上限、1.5 阻塞批次之后）。
  - 规则 2：首轮豁免改为「无真实工具工作 + 纯寒暄/纯问答」；动作请求继续落到规则 7。
  - 规则 5/6：接 `gate_block_repeat_without_progress`，第 2 次无新工作直接放行；拦截时打印规则号与关键量。
  - 规则 6 文案补出口：「若本请求本身只是寒暄或无需工具即可完成的问答，直接给出一句完整答复即可，不要再追问。」
- `crates/sinocode-core/src/agent/step_decide.rs`：注入改 `ChatMessage::user_injected(format!("【Goal Gate】{hint}"))`。
- `crates/sinocode-core/src/agent/run_loop.rs`：`is_agent_hint` 认 `【Goal Gate】`；目标回溯跳过 `is_user_injected()`。
- `crates/sinocode-core/src/agent/async_tools/impl_step.rs`：`effective_task_goal` 跳过注入消息；`existing_tool_result_ids` 跳过 few-shot。
- `crates/sinocode-core/src/agent/memory_accessors.rs`：`is_greeting_only` 提为 `pub(super)`。

新增测试（`agent/tests/part1.rs`）：

1. `test_goal_gate_first_turn_ignores_fewshot_tool_messages`——few-shot 全量 + 真实 `你好` + 24 字符反问 → `Completed`、`react_count == 0`。
2. `test_goal_gate_first_turn_action_request_still_blocked`——首轮「请创建 hello.py」+ 0 工具 + 不调工具的回复 → 仍 `NeedsMoreWork`（证明规则 7 没被修死）。
3. `test_goal_gate_greeting_short_circuits_after_prior_tool_work`——已有工具工作的会话里发 `你好` → `Completed`、`react_count == 0`。
4. `test_goal_gate_greeting_with_request_not_short_circuited`——`你好，帮我修下这个 bug` → 仍 `NeedsMoreWork`。
5. `test_goal_gate_repeated_short_reply_releases`——规则 5 第 2 次相同短回复 → `Completed`。
6. `test_goal_gate_repeated_question_releases`——规则 6 第 2 次相同提问 → `Completed`。
7. `test_effective_task_goal_skips_injected_user_messages`——注入消息不会被当成任务目标，`【Goal Gate】` 被 `is_agent_hint` 识别。
8. `test_run_greeting_produces_single_inference`——走真实 `run()`（自然带上 few-shot 装配），
   `你好` + 24 字符反问只产生 1 条真实助手消息、0 条 `【Goal Gate】` 注入。
   **负向实证**：临时恢复旧判据（`role=="tool"` 不过滤 few-shot）并关掉寒暄短路后，
   该用例 `FAILED`，消息序列里出现 `("user", Some("agent-injected"))` 与第 2 条 assistant；
   恢复代码后通过。

验证结果（本机，Windows）：

```text
cargo check -p sinocode-core --all-targets        -> Finished
cargo clippy -p sinocode-core --all-targets -D warnings -> Finished（零告警）
cargo test -p sinocode-core --lib goal_gate       -> 36 passed / 0 failed
cargo test -p sinocode-core --lib -- agent::tests -> 567 passed / 0 failed
cargo test -p sinocode-core --lib                 -> 2530 passed / 0 failed
cargo test -p sinocode-cli --bins injected        -> 1 passed / 0 failed
cargo fmt --all -- --check                        -> OK
pwsh ./scripts/check-wiring.ps1                   -> 112 条契约全通过
cargo metadata --locked --format-version 1        -> OK
```

未做（单独立项）：

- GUI 侧过滤器：`map_session_messages` 仍把 `agent-injected` 的 user 消息原样下发，GUI 会渲染成用户气泡（CLI TUI 已过滤）。本次修复后每轮最多 1 条，不再是 7 条刷屏；与既有 `Task Gate` 注入同形态，属展示层统一问题。
- `SessionStats` 暴露 `goal_gate_react_count` / `task_gate_react_count`。
- GUI 日志文件 0 字节（`~/.sinocode/logs/sinocode-*.log`）：独立问题，未定位初始化链路。
- 规则 5/6 的字符阈值重标定（需中英文用例与独立实测）。
