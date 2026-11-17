# 2026-11-17 对照 Pi / ZCode 的能力提升方案

> 口径：只把 **本仓库 grep 到证据** 的项写成结论；未核实的写「待核实 + 取证命令」，
> 不当作缺陷清单。已证伪的对照项见 `docs/pi-gap-analysis-2026-10.md` §1，不再重复。

## 0. 结论

- 核心 agent 能力（工具执行、审批/沙箱、上下文压缩、条目树/分支、MCP client+server、
  子代理、SDK 钩子、skills、结构化任务清单）对照两者**没有发现落后项**；
  差距集中在 **GUI 交互层的流式呈现细节**。
- 本轮实施并完成闭环 1 项（P0）：**GUI 流式工具参数预览**（此前只有 TUI 有），
  含后端开关 + 100ms 合并节流、前端预览卡、轮次收尾兜底、3 条单测、1 条接线契约。
- 其余候选按证据强度分级，见 §3。

## 1. 检测方法

1. 读 Pi `D:\develop\pi\packages\coding-agent\docs/*` 与 ZCode
   `D:\develop\sinocode-ref\ZCode\docs/*` 的索引与关键设计文。
2. 对每个候选能力在本仓库 grep **生产调用点**（不接受仅 `pub use` 重导出、仅测试调用）。
3. 只有「零生产引用」或「只有某个前端宿主有」才列为缺口。

## 2. 已实施：GUI 流式工具参数预览（P0）

### 2.1 证据（改前）

| 事实 | 位置 |
|---|---|
| core 有 `ToolCallDelta` 事件并已发 | `crates/sinocode-core/src/agent/stream_inference.rs` |
| 默认关闭（避免给既有消费者造噪声） | `crates/sinocode-core/src/agent/mod.rs:1915-1920` |
| 仅 TUI 开启 | `crates/sinocode-tui/src/tui/engine_adapter.rs:485` |
| GUI 事件映射已存在但无人消费 | `gui/src-tauri/src/events.rs:107` |
| GUI 宿主未开启开关 | `gui/src-tauri/src/commands/chat.rs` |
| 前端事件类型/渲染缺失 | `gui/src/hooks/useAgent.ts`、`gui/src/utils/chatTransformers.ts` |

参考设计：ZCode `docs/streaming-tool-input-preview.md`（协议 kind、副作用边界、1s 采样）
与 `docs/performance/streaming-tool-input-backpressure.md`（逐 delta 重解析是 O(n²)）。

### 2.2 实现

- 后端：`agent_config.emit_tool_call_delta = true`；事件循环按 `index` 在 100ms 窗口内
  合并片段（**零丢失**，拼接语义与逐片一致），非增量事件前先冲刷，通道关闭/排空模式冲刷。
- 前端：`tool_call_delta` 事件类型 + 映射；`appendEvents` 建「调用中」预览卡
  （`streamIndex`/`streamingArgs`），**只拼接不解析 JSON**；`tool_call_started` 就地升级
  （权威参数覆盖半截 JSON，不产生第二张卡）；`finalizeFinishedTurn` 把断流遗留的
  预览卡标 `interrupted`。
- UI：卡片显示「参数生成中 · 已生成字符数」+ 末尾 160 字符。
- 副作用边界：预览阶段**不执行**任何工具，不落盘（`should_persist=false`），
  压缩/重放不包含增量事件。

### 2.3 验证

- `npm run typecheck` 通过
- `npx vitest run src/utils/chatTransformers.test.ts` 160 用例通过（新增 4 条）
- `cargo check --workspace --all-targets` / `cargo clippy --workspace --all-targets -D warnings` 通过
- `pwsh ./scripts/check-wiring.ps1` 通过（新增 `gui-tool-call-delta` 契约）
- 全量 `cargo test --workspace` / `npm run test` 结果见 CHANGELOG 对应条目

## 3. 候选清单（未实施）

| 项 | 来源 | 现状证据 | 结论 |
|---|---|---|---|
| 工具调用分组折叠 | ZCode `changes-tool-call-grouping.md` | `gui/src/utils/chatTransformers.ts:2106 collapseCompletedProcesses` | 已覆盖 |
| 工具调用渲染器注册表 | ZCode `agent-tool-call-renderer.md` | `gui/src/utils/toolRegistry` + `ToolDetailSlotView` | 已覆盖 |
| 工具内联 diff / 写文件预览 | ZCode `tool-inline-diff.md`、`write-tool-markdown-preview.md` | `message-item.tsx` 的 diff 提示 + 编辑器 diff 预览 | 已覆盖（GUI 侧以编辑器承担，非内联） |
| MCP 工具输出预算 | ZCode `mcp-tool-output-budget.md` | 本项目工具结果多层截断（执行器/上下文兜底/历史上限） | 已覆盖，见 `docs/pi-gap-analysis-2026-10.md` §7 |
| MCP 异步工具目录缓存 | ZCode `mcp-async-tool-catalog-cache.md` | `<deferred_tools>` 静态索引 + 轮次边界代次刷新 | 有意设计，见技术债表 |
| skills 加载 | Pi `skills.md` | `ProviderConfig.skill_loader` 在 `runtime.rs:99`、`headless.rs:586`、`provider_factory.rs:132` 装配 | 已接线 |
| 后台命令（bash 转后台） | ZCode `background-bash-output-details.md` | `run_command(run_in_background)` 生产调用点 `executor/impl_core.rs:1459`；`CommandOutput` 逐行流式 | 已覆盖 |
| 背景**子代理** join / 唤醒 | ZCode `agent-background-subagent-join.md`、`cli-background-subagent-wake-plan.md` | **已覆盖**：v1.0.446 起整批挂后台、工具立即返回占位（`agent/tool_execution.rs:1196-1294`），批完成由 `apply_async_completion` 就地回填（`agent/async_tools/impl_async.rs:117`），运行期可 `read_tool_result` 取 k/N 进度与已完成子代理结论 | 已覆盖，无需立项 |
| 流式正文逐字 reveal | ZCode `streaming-markdown-reveal.md` | `grep -rn "reveal" gui/src` 无命中；现有 rAF 批量渲染已按帧平滑 | 不做（无证据显示当前体验更差） |
| 流式 JSON schema 输出 | ZCode `todo-80-streaming-json-schema-output.md` | **已人工核实**：`structured_output.rs`（829 行）全仓仅 `crates/sinocode-models/src/lib.rs:35,73-75` 的 `pub mod` / `pub use` 与自身测试引用，**零生产调用**；已在零引用基线 `scripts/wiring-baseline.json:28`。仓内也没有重复的 JSON 提取实现可被它替换（`strip_prefix("```")` / `rfind('}')` 无命中） | **确认为死代码**。接线需要新增「会话级结构化输出配置」产品能力，属新功能而非接线，不顺手做；删除是 829 行公开 API 的破坏性变更，**待确认后再执行** |
| Pi codemode | Pi `codemode.md` | 核心思想已移植进 `script` 工具（`crates/sinocode-tools/src/script/engine.rs:3` 注明移植自 pi codemode；`registry/mod.rs:1516` 摘要回传） | 已覆盖 |
| Pi 提示词模板 | Pi `prompt-templates.md` | **已核实并补齐**：存活实现是 `crates/sinocode-plugins/src/commands.rs`（自定义命令模板 + YAML frontmatter，已接入插件系统；调用点 `cli/src/slash/mod.rs:1877`、`gui/src-tauri/src/commands/chat.rs:986`）。与 Pi 相比缺「引号分词」与 `${@:...}` 切片，**2026-11-17 已补齐**；`pipeline.rs`（657 行）是 SOP 流水线而非提示词模板，零生产调用另行处置 | 能力已覆盖且参数语义已对齐 Pi，不新建平行模块 |
| Virtual Models | Pi `virtual-models.md` | 技术债表已记录，需独立立项 | 明确不做（本轮） |

取证命令统一在仓库根执行，判定标准：**有生产调用点**才算已具备。

## 4. 建议顺序

1. ~~GUI 流式工具参数预览~~（本轮完成）
2. ~~背景子代理 join / 唤醒~~（已核实为已覆盖，无需实施）
3. ~~流式 JSON schema 输出~~（已核实为死代码；**接线下个会话立项**，任务书见 `docs/plan-structured-output-wiring.md`）
4. ~~Pi 提示词模板参数语义~~（2026-11-17 已补齐引号分词与 `${@:...}`，不新建平行模块）
5. 死代码处置（需产品确认）：`structured_output.rs`（829 行）与 `pipeline.rs`（657 行）
   均为零生产调用、仅 lib 重导出；删除需确认（破坏公开 API），保留则继续由零引用棘轮登记。
   `structured_output` 若按 `docs/plan-structured-output-wiring.md` 完成接线，应从基线移除；
   `pipeline.rs` 是 SOP 流水线，不是提示词模板，与 Pi 模板无关。
6. 其余按需；不做项以技术债表为准，不为对齐而削弱现有沙箱/审批。

## 5. 不做的

与 `SINOCODE.md` §6 技术债表一致：MCP OAuth、task graph 阻塞回调、`script` 会话级隔离、
Virtual Models、per-model compaction overrides、依赖 exact-pin、`ProtocolEvent::ToolProgress`
接线。Pi 无内置权限系统，本项目沙箱/审批/审计明显更强，不得为对齐而削弱。

## 6. 候选核实记录（2026-11-17）

| 候选 | 取证命令 | 结果 |
|---|---|---|
| 背景子代理 | `rg "apply_async_completion"`；读 `tool_execution.rs:1196-1294` | 后台批次 + 自动回填已存在（v1.0.446），非缺口 |
| 流式 JSON schema | `rg "StructuredOutputParser\|extract_json_from_text\|build_response_format"` | 仅模块自身测试 + `lib.rs` 重导出；无生产调用 |
| Pi 提示词模板 | `rg "prompt_template"`；读 `commands.rs` 与 `pipeline.rs` | 存活实现是 `plugins/commands.rs`（已接入 CLI/GUI），本轮已补齐引号分词与 `${@:...}`；`pipeline.rs` 是 SOP 流水线，不是提示词模板 |

判定标准未变：**有生产调用点**才算已具备；零引用模块不得仅凭台账删除，必须人工核实后处理。
