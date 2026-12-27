# 系统提示词契约

本文是 SinoCode 主智能体系统提示词的**唯一契约文档**：说明每一段提示词注入到哪一层、
在什么条件下出现、哪些内容禁止改动，以及改动后必须跑哪些回归用例。

- 实现入口：`crates/sinocode-core/src/agent/step_prompt.rs`（分层装配）
- 段落文本：`crates/sinocode-core/src/context/prompt_sections.rs`（所有面向模型的长文案）
- 分层构建：`crates/sinocode-core/src/context/prompt.rs`（`build_system_message_split`）
- 回归用例：`crates/sinocode-core/src/agent/tests/`、`crates/sinocode-core/src/context/tests.rs`
- 提示词语言：默认系统提示词为**英文**（v1.0.599 起，与 v1.0.598 中文版做 A/B 对比）；工具名、参数名与 XML/分节标记保持不变。回归断言按英文文案钉住语义等价短语。

## 1. 消息装配顺序

每轮 `step_build_prompt` 产出的 `final_messages` 固定为：

| # | 角色 | 内容 | 说明 |
|---|------|------|------|
| 1 | system | `policy_block()` + Tier1 静态前缀 | 仅当 Tier1 非空；`policy_block` 字节稳定 |
| 2 | system | Tier2 半动态中段 | 仅当非空；独立缓存断点 |
| 3 | system（`name = sinocode_dynamic`） | Tier3 动态后缀 | provider 发送层重定位到当轮最后一条 user/tool 消息 |
| 4 | user（`name = fewshot`） | few-shot 工具调用示例 | 每轮确定性重建，字节不变 |
| 5 | — | 对话历史 | 压缩后的 `self.messages` |

历史中不允许残留任何「每轮重写」的 system 消息：构建时会剥离开头/结尾 system 消息、
`name=fewshot` 消息与 session-context 信封，再重新注入到对应层。

## 2. 三层定义

### Tier1 静态前缀（会话期间必须字节不变）

来源（按拼接顺序）：

| 段 | 触发条件 | 来源 |
|----|----------|------|
| 自定义系统消息，否则默认提示词 | 始终 | `DEFAULT_SYSTEM_PROMPT` |
| `## 子代理并行` | 工具表含 `run_subagents_parallel` | `SUBAGENT_PARALLEL_SECTION` |
| `<sandbox_config>` | 沙箱配置非空 | 宿主注入 |
| `<developer_instructions>` | 开发者指令非空 | 宿主注入 |
| 项目指令 + 优先级声明 | 项目指令非空 | `PROJECT_INSTRUCTIONS_PREAMBLE` |
| `<project_context>` | 检测到技术栈 | 按项目路径进程内缓存 |
| `<skills_metadata>` | Skills 非空 | 插件运行时 |
| 工具使用指南 | 非空 | `ToolRegistry::system_prompt_section()` |

低频工作流优先放 Skill：Tier1 只保留一行「名称 + 何时用」元数据，模型在命中触发词时
用 `read_file` 读 `skill://<名称>` 获取完整流程。定时任务采用此模式
（`scheduled-tasks`），不再为 `schedule_*` 单独占用延迟工具索引。

**禁止放入 Tier1**：当前时间/日期、模型名、Git 状态、todo 进度、活跃规则、
记忆/checkpoint/mission 等任何逐轮可能变化的内容。它们一旦进入 Tier1，会让整段
前缀缓存（Anthropic `cache_control`、OpenAI 系自动前缀缓存）每轮失效。

### Tier2 半动态中段（偶尔变化，独立缓存断点）

| 段 | 触发条件 | 位置 |
|----|----------|------|
| `<directory_instructions>` | 已探索目录追加 | `build_system_message_split` |
| 输出风格指令 | `output_style` 非空 | `step_prompt.rs` |
| `=== 环境信息（权威，禁止臆造路径）===` | 始终 | `step_prompt.rs` |
| `=== 长期记忆（跨会话）===` | 接入持久化记忆存储 | `MEMORY_CONTRACT_SECTION` |
| `=== 渲染环境（桌面 GUI）===` | `config.gui_surface = true` | `GUI_SURFACE_SECTION` |

环境信息里的日期使用**会话创建日期**（天粒度），不是当前时间。

### Tier3 动态后缀（允许逐轮变化）

| 段 | 触发条件 |
|----|----------|
| 活跃规则 | 命中当前路径规则 |
| `【当前任务进度】` | 本任务用过 `todo_write` |
| Git 快照（分支/脏净/最近 5 条提交） | 项目在 Git 仓库内；每用户轮次采集一次 |
| `[[当前模型]]` | 始终 |
| `=== 计划模式（Plan Mode）===` | `config.plan_mode = true` |
| checkpoint 重建上下文 | 压缩后存在 checkpoint |
| Mission 提醒 | 会话有活跃 Mission |
| 自主循环提醒 | `max_iterations > 1` 且 `iteration > 0` |
| 并行派发提醒 | 宽泛任务且尚未派发子代理 |
| 压缩提示 | `compaction_count > 0` |
| session-context 信封 | 构造出非空信封 |

Tier3 全部由 `sinocode_dynamic` 单条 system 消息承载，provider 发送层把它移到
当轮最后一条 user/tool 消息之后。**不要**把动态内容以 user/system 消息形式插进
历史中部——这会击穿其后全部历史的前缀缓存（v1.0.402 的 todo 进度消息、早期
session-context 信封都是此类回归）。

## 3. 不变式

1. **Tier1 字节稳定**：同一会话内，除显式重建（MCP 工具表变化、项目指令重载）外，
   `compute_static_hash()` 必须保持不变；`build_system_message_incremental` 复用上次结果。
2. **条件段落跟随真实能力**：`run_subagents_parallel` 段按 `available_tools` 注入；
   该集合由 `construct.rs` 从 `ToolRegistry` 的活跃工具 + 延迟目录合并而来。
   `available_tools` 为 `None`（宿主未注入）时按「未知」处理，照常注入以保持向后兼容。
3. **项目指令不覆盖安全**：`PROJECT_INSTRUCTIONS_PREAMBLE` 声明项目指令优先于通用
   行为约定，但安全与如实汇报不可覆盖；该声明必须与 `<project_instructions>` 同段出现。
4. **few-shot 确定性**：`build_few_shot_messages` 每轮生成字节相同的消息；压缩前会被
   剥离，压缩后重新注入，避免示例文本进入摘要或被当成真实任务。
   示例必须演示「进展播报 + 工具调用同一条消息」：带 `tool_calls` 的助手消息不得
   留空正文，否则示例会教模型只发调用、不说话，与默认提示词的播报契约相反
   （2026-12-21 会话 71 步助手正文全空，折叠摘要因此拿不到任何可见进展）。
5. **段落在 `prompt_sections.rs`**：所有面向模型的成段文案集中在该文件；构建代码只做
   选择与分层，不再内联长文案。新增段落必须同时更新本文与回归用例。
6. **不写项目专属构建/打包规则**：此类约定写入项目记忆或 Skill，避免被模型原文复述。
7. **压缩提示词末尾约束**：`build_compaction_prompt` 的最后一句必须是
   `REMINDER: ... Do NOT call any tools.`，且位于 `Additional focus` 之后；
   该函数不注入 `sinocode_dynamic`，属于独立管线。
8. **不泄漏敏感信息**：任何段落不得包含密钥、凭据或用户隐私；快照/记忆只放摘要。

## 4. 修改流程

1. 文案改 `context/prompt_sections.rs`；分层改 `context/prompt.rs` / `agent/step_prompt.rs`。
2. 判断层归属：逐轮变化 → Tier3；会话内稳定但与会话绑定 → Tier2；会话内恒定 → Tier1。
3. 补/改对应回归用例（见下节），确认输出按预期分层。
4. 本地验证（CI 不监听 master，质量门靠本机）：

```bash
cargo test -p sinocode-core --lib prompt
cargo test -p sinocode-core --lib -- context::tests
cargo test -p sinocode-plugins --lib skill_metadata
rustfmt --edition 2021 --check crates/sinocode-core/src/context/prompt.rs \
  crates/sinocode-core/src/context/prompt_sections.rs \
  crates/sinocode-core/src/agent/step_prompt.rs
```

## 5. 回归用例清单

| 契约点 | 用例 |
|--------|------|
| 默认提示词关键约束 | `context::tests::test_system_prompt_*` |
| 进展播报：开始前/检查点各 1–2 句，挂在下一个工具调用上，不单独占一轮 | `context::tests::test_system_prompt_requires_progress_narration` |
| few-shot 演示播报 + 工具调用同一条消息（正文不得留空） | `context::tests::test_few_shot_demonstrates_progress_narration_with_tool_calls` |
| 想好即做：禁 echo 占位、延迟工具按名直调、探索有界（v1.0.646） | `context::tests::test_system_prompt_forbids_placeholder_and_requires_same_turn_action` |
| 并行子代理段与自动分批同口径（一次调用，禁手工拆批，v1.0.646） | `context::tests::test_subagent_section_matches_auto_batching_semantics` |
| 总结内容三要素（逐项作答/具体建议/终端精简） | `context::tests::test_system_prompt_summary_answers_questions_and_suggests_next_steps` |
| 子代理段按工具表裁剪 | `context::tests::test_subagent_section_gated_by_tool_table` |
| 记忆契约仅在有存储时注入 | `agent::tests::part1::test_build_prompt_injects_memory_write_contract` |
| GUI 能力段仅 GUI 注入 | `agent::tests::test_build_prompt_injects_gui_surface_guidance` |
| 计划模式段仅计划模式注入 | `agent::tests::test_build_prompt_injects_plan_mode_guidance` |
| 计划模式只读批量放行 | `agent::tests::test_plan_mode_readonly_batch_detection` |
| Git 快照内容与仓库外跳过 | `agent::tests::git_snapshot_*` |
| 当前模型名注入 | `agent::tests::part1::test_build_prompt_injects_current_model_name` |
| 分层/字节稳定/条件段归层 | `agent::tests::prompt_trajectory::*` |
| Skills 清单预算与降级 | `sinocode_plugins::runtime::tests::skill_metadata_*` |

## 6. 相关但不在本契约内

- 子代理系统提示词：`crates/sinocode-core/src/subagent/impl_prompt.rs`（独立构建）。
- 压缩/摘要提示词：`crates/sinocode-core/src/context/mod.rs::build_compaction_prompt`。
- 工具描述与参数说明：由各工具实现提供，经 `ToolRegistry::system_prompt_section()` 汇总。
