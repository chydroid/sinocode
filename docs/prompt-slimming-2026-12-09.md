# 提示词精简（2026-12-09）：量测、对标、删了什么、留了什么

## 结论

- greeting 基线（系统提示 + 工具 schema + few-shot）本地估算 **8681 → 8485**
  token（-2.3%）。其中静态提示 4965→4833、工具 schema 3202→3138。
  静态段略降是因为本次**新增了两条 `run_command` 指南**（+153 token，见下），
  去重与压缩的净收益约 -350 token，两者相抵后为 -196。
- 单个最大冗余不是"字数"，而是两处**结构性重复**：
  1. `## Save tokens` 整段与 `## Working principles` 里已有规则重复（失败分类、
     不重复读、只输出新信息）；
  2. `<tool_usage_guidelines>` 里只有 guidelines、没有 snippet 的工具
     （`run_command` / `todo_write`）**没有工具名头**，bullet 被模型读成上一个
     工具的指南 —— 这不只是浪费 token，是错误归属。
- 没有删掉"给弱模型的护栏"（铁律清单、总结三要素、拒绝后不重试、禁止编造
  URL）。理由见「保留项」。

## 怎么量的

`crates/sinocode-core/tests/token_diagnostic.rs`（已有回归闸门，上限 8800）：

```text
before: 8681 (policy 112, static 4965, fewshot 402, tools 3202)
after : 8485 (policy 112, static 4833, fewshot 402, tools 3138)
```

（静态段 +153 是本次新增的两条 `run_command` 指南：后台命令别接 tail/head、
同一 target 不要并发跑两个 cargo；去重/压缩净减约 350，故合计 -196。）

工具侧明细（5 个常驻工具，34 个延迟工具只占名字索引）：

| 工具 | token | 说明 |
|---|---:|---|
| `edit_file` | 1005 → 941 | `edits[]` 与顶层单编辑字段各有一份长描述，压回短句 |
| `run_command` | 670 | schema 7 参数 + 2 条指南（本次新增 2 条指南，净+40） |
| `todo_write` | 622 | 参数契约在指南里重复了一遍 |
| `search_files` | 551 | |
| `read_file` | 350 | |

## 对标：DSH 与 ZCode 的做法

- **DSH**（`snapshots/*/system-prompt.expected.md`，约 30KB，但其中 ~2/3 是
  `run_code` 的 SDK 类型声明，只在启用 PTC 时出现）：行为约束是**一行一条**
  的祈使句，没有编号"工作原则"长段；每条工具规则紧挨它对应的工具说明
  （"Use the read tool — not shell cat/sed/head/tail"），不另设"省 token"章节。
- **ZCode**（`apps/zcode-cli/docs/design/v2/loop/system-prompt-contract.md`）：
  明确要求 stable system prompt **"compact"**、**"does not mirror runtime tool
  schemas"**，工具 schema / 项目指令 / skills / 当前日期**都不进默认 system
  blocks**；静态段（global cache）与动态段（org cache）分块；并有意删掉了
  `Task Behavior` / `Risky Actions` / `Communication Style` 这几个旧标题段——
  正是"早期写作留下的分类壳，内容已经在别处"。
- 共同点：**行为契约短、按工具就近、不重复**。我们原来的 `Save tokens`
  章节和重复的 summary 规则正好相反。

## 本次删除/合并

| 动作 | 位置 | 理由 |
|---|---|---|
| 整段删除 `## Save tokens` | `DEFAULT_SYSTEM_PROMPT` | 5 条里 4 条与原则 1–7 重复；唯一独有的「失败分类处理」「只输出新信息」并入原则 7 |
| 压缩原则 1/2/5/6 的长句 | 同上 | 保留全部约束点，删除举例式赘述（如 "for complex tasks, list goal/deliverables/limits/acceptance/assumptions and recheck scope after user corrections"） |
| `edits[]` 内字段描述去重 | `edit_file` schema | 顶层与批量两种形态各写一份长描述，模型分不清哪个生效 |
| 补 `**name**:` 工具名头 | `registry::system_prompt_section` | 修复指南错误归属（见上） |
| 标题去掉"可能已过时" | `git_snapshot` | 每轮都在提示词里写"stale"，模型会把它当成待办去反复确认 |

## 保留项（有意不动）

- **`## Tool-use iron rules` 五条**：`required` 在 `edit_file` 里被有意置空
  （由 executor 给出带示例的错误），schema 侧不再强制，这条清单是唯一的
  前置约束，删掉会让"只传 file_path 就调用"的事故复发。
- **总结三要素 / `<summary-start>` 契约**：Goal Gate 与 TUI/REPL 共用同一口径，
  已有回归测试钉住。
- **`<deferred_tools>` 名字索引（约 1600 token）**：项目规则明确这是"有意设计"
  （保 Tier1 字节稳定、不给基线会话加载全部 schema）。要减只能改成动态检索，
  会动 prompt cache 语义，需独立立项。
- **few-shot（402 token）**：弱模型靠它学工具调用格式；对强模型是冗余，但成本
  低，且删除会改变新会话首轮行为，暂不动。

## 更新（2026-12-11）：护栏抬到 8900

v1.0.646 的三类根因修复（占位循环守卫失效 / 危险命令误拦 / 错误重试误导）为弱模型
护栏刻意保留了两条 `DEFAULT_SYSTEM_PROMPT` 增量（铁律新增「推理中的计划不算进展」、
deferred tools 按名直调）与原则 3「探索有界同轮首改」、原则 6 灾难命令清单，
使本地估算基线 8800 → 8876（+76 token）。`crates/sinocode-core/tests/token_diagnostic.rs`
护栏同步抬到 8900，余量 24；再次膨胀须先删冗余项腾预算，不得继续抬护栏。

## 更新（2026-12-11，v1.0.647）：护栏抬到 10200

session_202612111714464680002 的占位循环根因是 `write_file` /
`run_subagents_parallel` 在延迟池里、不在模型侧 tools 数组，但提示词却教它
直调（详见 `docs/session-analysis-2026-12-11.md`）。修复把这两个工具提回核心集，
schema（约 1.1k）+ guideline 片段（约 0.1k）+ 提示词打磨增量进入 greeting 基线：
8876 → 10164（+1288）。同一次有意的能力扩展（提示词教的与工具暴露必须同表），
护栏抬到 10200，余量 36；`<deferred_tools>` 索引机制本身不动（保留项仍有效），
再次膨胀须先删冗余项腾预算，不得继续抬护栏。

同日（v1.0.647 提示词精简，对照 DSH/ZCode 删「诱导反复思考」表述）：
`DEFAULT_SYSTEM_PROMPT` 静态段 5456 → 4685（-771），基线 10164 → 9393。
护栏保持 10200（余量回升 807），为后续思考强度调节等功能预留预算，不再抬护栏。

## 后续（未做，需实测）

按模型能力分档（`prompt_profile = full|lean`）：强模型只发"原则 + 铁律"，
弱模型保留 few-shot 与逐条细则；用 `model_catalog` 的能力位（上下文窗口、
是否支持工具/推理）选档。改动会触及缓存前缀与 Goal Gate 文案，必须有对照
会话数据再落地，单独立项。
