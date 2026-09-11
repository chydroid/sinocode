# 借鉴 Pi 的差距分析与提升方案（第三版 · 全面重写）

## 实施进度（截至 1.0.260）

- ✅ **A 工具级并行执行（安全子集）**：`agent.rs::process_tool_calls` 三阶段实现（守卫→只读批 `FuturesUnordered` 并发+按 idx 归位→顺序输出），27 项工具测试通过。
- ✅ **B per-file 变更串行队列**：新增 `file_mutation_queue.rs`（规范化路径 + 作用域锁），6 项测试通过。
- ✅ **D 提示词模板**：新增 `prompt_templates.rs`（frontmatter + $1/$@/${name} 替换），7 项测试通过。
- ✅ **C 工具意图日志 + 操作级工具记忆**：新增 `tool_intent_log.rs`（JSONL + replay 分类 + set/load_memo），6 项测试通过。消费方（崩溃自动重放/中断注入）并入下方"差距一"待落地。
- ✅ **一/二/三b**：1.0.261 全部落地——差距一（工具意图日志消费方 `close_pending_writes` + `recover_interrupted_tool_calls`）、差距二（`generate_branch_summary` 分支摘要注入）、差距三b（`ProviderFailoverPrompt` 故障切换可见）。

---

## 研究范围与方法

参考项目：Pi（`E:\develop\cncoder-ref\pi`，Anthropic 开源 TypeScript 编码智能体 monorepo）。
本项目：CnCoder（Rust + React + Tauri）。

本轮为**第三次深入研究**。前两版只覆盖了模型层重试/故障切换、effect system、分支摘要等 3 个点，明显不足。本轮把 Pi 的 `agent/src/harness` 核心源码按**文件编辑、运行时驱动、会话存储、扩展钩子**四个簇逐文件通读（user: drive/structural、edit-diff、file-mutation-queue、lane、reconcile、deferred、restore、reducer、jsonl storage、values、prompt-templates、hooks、skills），并用 Grep 反查 CnCoder 对应能力是否缺失。**每一项差距均为"已验证缺失"**，非推测。

> 诚实结论：CnCoder 在压缩管线、安全检查点、usage_accounting、SQLite 会话索引、并行子代理、断路器等方面与 Pi 持平甚至领先。但本轮发现了 **4 个先前未覆盖的真实差距（A/B/C/D）**，加上遗留的 3 项（一二三），共 7 项。其中 A（并行工具执行）与 B（per-file 变更队列）有强关联，是本轮最大发现。

---

## Part Ⅰ · 本轮新发现的高价值差距（重点）

### 差距 A：工具级"并行执行" + 依赖感知派发 + 结果 reconcile（Pi lanes）

**Pi 的做法**（`runtime/drive/lane.ts`、`reconcile.ts`、`reducer.ts`）：
- 一次 assistant 消息里的多个工具调用，按 `steeringMode/followUpMode` 进入 **lane**（并发通道），可**并发执行**，不再是逐个等待。
- 并发返回的乱序结果由 `reconcileOperation` 归位到正确槽位（校验 turnId/sourceIndex/resultEntryId），防止结果错位与模型幻觉。
- `reducer.ts` 对每个事件做状态归约，保证并发下 lane state 一致。

**CnCoder 现状（已验证缺失）**：
- `agent.rs` 中 `for (idx, tc) in tool_calls.iter().enumerate()` 循环内 `await execute_tool_with_retry(...)` 逐个执行、逐个等待——一轮工具调用是**严格串行**的。
- 全 `cncoder-core` 无 `join_all` / `FuturesUnordered` 出现（并行子代理是另一套，不走工具调用这一层）。
- 无 reconcile 层，工具结果直接按序填入，无错位校验。

**提升方案**（先做"安全子集"，避免重构主循环翻车）：
1. 将本轮 tool_calls 按其是否"只读/同文件写"分桶：只读工具（read/grep/codegraph/web_search）与**不同文件**的写可安全并行。
2. 用一个 `FuturesUnordered` + 序号（idx）并发执行只读桶，结果按 idx 归位；写桶经 per-file 队列（差距 B）串行。
3. 归位后做一次"结果-调用"指纹核对（args_hash 一一对应），防止错位。

### 差距 B：per-file 变更串行队列（Pi file-mutation-queue）

**Pi 的做法**（`tools/file-mutation-queue.ts`）：按 canonical path 为每个文件维护串行队列，同一文件的读写/编辑严格互斥，不同文件才可并发——是"并行工具安全写文件"的前提。

**CnCoder 现状（已验证缺失）**：有 `edit_transaction.rs`（跨文件原子回滚，是优势），但**没有按文件的并发互斥队列**。当前因工具串行所以不出问题；一旦上差距 A 的并行写，就会出现同文件并发覆盖。

**提升方案**：新增 `file_mutation_queue.rs`：`HashMap<PathBuf, Mutex<()>>` + 路径规范化（与现有 path-utils 一致），`with_file_lock(path, fut)` 提供作用域锁；写类工具（edit/write/structured_edit）统一走该锁。

### 差距 C：操作级工具记忆 / 参数持久化（Pi op.tool_memo / tool_args）

**Pi 的做法**（`session/values.ts`）：以 `pi.op.tool_memo`、`pi.op.tool_args` 为 value address，按 namespace 持久化**工具级记忆**，工具可在崩溃/中断/换操作间保留自身状态（如"上轮已 scan 到行 500，这轮接着行 1500"）。

**CnCoder 现状（已验证缺失）**：无工具级 memo；仅有 `persistent_memory.rs`（会话记忆，非工具作用域）与 `tool_cache.rs`（结果缓存，非可写状态）。工具无法跨崩溃恢复自身进度。

**提升方案**：并入"差距一"的工具意图日志——每条意图记录追加 `{memo: Option<JSON>}`，工具执行中可 `set_tool_memo`，恢复时读回注入。先做最简版本：memo 存意图日志文件，挂在 tool_call_id 下。

### 差距 D：用户可编辑的提示词模板（Pi prompt-templates）

**Pi 的做法**（`prompt-templates.ts`）：提供 `.md` 提示词模板，YAML frontmatter（`name/description`），正文支持 `$1/$@/$ARGUMENTS/${@:N}` 参数替换；模型/用户可显式调用模板拼装上下文（贴近 Claude Code 的 slash-command 提示词库，但更通用）。

**CnCoder 现状（已验证缺失）**：有 `skills.rs`、`slash_commands.rs`，但**没有"带 frontmatter + 参数替换、可被模型调用的提示词模板"**这一层。前端也没有模板管理入口。

**提升方案**：新增 `prompt_templates.rs`：扫描 `.cncoder/prompts/*.md`，解析 YAML frontmatter + 参数替换（`$1/$@/$ARGUMENTS`），注册为一种特殊工具供模型选用；前端 ToolBrowser 同步展示。范围小、风险低、用户价值直观。

---

## Part Ⅱ · 前两版已识别、尚待落地的差距

### 差距一：工具调用的"持久化意图 + 崩溃/中断恢复与安全重放"（effect system）【1.0.261 已落地】
`crash_recovery.rs` 只能做 PID 存活检测，无法定位哪个工具中途断裂。方案：新增 `tool_intent_log.rs`——执行前写 `{tool_call_id, tool_name, args_hash, replay:never/safe, status:pending}`，完成后写 `status:done`；崩溃恢复时对 `replay="safe"`（read/grep/codegraph/web_search）自动安全重放，对不安全用"中断标记"收尾注入 `tool_result(isError=true, "工具执行被中断，结果未知")`。✓ 已实现消费方：`close_pending_writes()` + `AgentLoop::recover_interrupted_tool_calls()` 在 GUI 会话初始化注入中断标记。

### 差距二：分支切换时的"分支摘要"（branch-summarization）【1.0.261 已落地】
`session.rs` 有 `branch()` 复制历史，但切分支后旧分支上下文不压缩保留。方案：`context.rs` 复用 `compact()` 摘要管线，分支创建时把源分支压缩为结构化摘要挂到新分支头部，复用 `AgentStreamEvent::CompactionSummary`。✓ 已实现 `generate_branch_summary()` 并以 system 消息注入新分支。

### 差距三a：重试退避可取消（✅ 已实现）
`ChatRequest.cancel_token` + `ModelError::Cancelled` + `provider.rs` 内 `cancellable_sleep`；用户点"停止"即可打断退避。

### 差距三b：故障切换可见（✅ 1.0.261 已实现）
`router.rs` 静默切换；复用 `ProviderFailoverPrompt::to_user_notice()` + `AgentStreamEvent::Warning`，把"切换+原因+预计重发 token"推给聊天窗。✓ 已实现 `AgentLoop::failover_user_notice()`。

---

## Part Ⅲ · 第四轮研究：harness 之外的新差距（1.0.262 待评估）

> 本轮把研究范围从 `harness` 核心扩展到 Pi 的 **modes/权限、扩展宿主、compaction 语义、模型认证/流式/协议** 四块（第四轮），并用 Grep 反向核实 CnCoder。结论：**权限分级、审批队列、Hook 门控、压缩管线、子代理编排（单/并行+共享黑板）均与 Pi 持平**，故不计为差距；真正验证过的**新增差距集中在两块**：认证抽象 与 运行时宿主扩展 API。

### 差距 E：模型接入的"认证层"缺失（OAuth 登录/刷新/多账号）【已验证缺失】

**Pi 的做法**（`packages/ai/src/auth/oauth/`）：
- `device-code.ts`：按 RFC 8628 实现**设备码 OAuth**——发起设备码、长轮询、处理 `slow_down`、按服务端 interval、超时与 abort。
- `load.ts`：按 provider 动态注册 OAuth flow，覆盖 Anthropic / OpenAI Codex / GitHub Copilot / OpenRouter / Kimi / XAI / Radius 等。
- 提供 `access_token + refresh_token` 持久化 + **自动刷新**，多账号可切换；是"登录型"厂商（订阅/BYOK 网页授权）的唯一入口。

**CnCoder 现状（已验证缺失）**：`ProviderConfig`（`crates/cncoder-models/src/provider.rs`）只有 `base_url/api_key/secret_key` 字符串；全仓 Grep `oauth|device.?code|authorize|verification_uri` 无任何登录流实现。唯一例外是文心一言单厂商硬编码的 `oauth/2.0/token` 换 access_token（provider.rs:3618）。**没有任何面向用户 OAuth 的设备码/浏览器授权/刷新/多账号体验**。当对接 Kimi/文心/以及未来登录型厂商时是硬缺口（API-key 靠用户去厂商控制台自取，门槛高）。

**提升方案**：给模型层加统一"认证接口"抽象——`enum AuthKind { ApiKey, Bearer, OauthDevice }`；新增 `auth/mod.rs` 实现设备码流（复用 `tauri` 打开浏览器 + RFC 8628 轮询）+ `refresh_token` 自动刷新与 `~/.cncoder/auth/*.json` 持久化；GUI 设置页加"登录"入口与账号列表。价值：高（架构性，一次到位覆盖所有登录型厂商）；难度：中高；涉及 `crates/cncoder-models/src/provider.rs`、`provider.rs`、新增 `crates/cncoder-models/src/auth.rs`、`gui` 设置页。

### 差距 F：运行时"宿主扩展 API"缺失（注册工具/命令/动态上下文资源）【✅ 1.0.263 已落地】

**Pi 的做法**（`packages/coding-agent/src/core/extensions/loader.ts` + `index.ts`）：
- 扩展通过**宿主 API** 程序化交互：`api.on(event)` 订阅事件、`api.registerTool(tool)` 注册新工具、`api.registerCommand(cmd)` 注册新命令（loader.ts:278-308、672-723 发现规则）。
- `examples/extensions/dynamic-resources/`：扩展能在运行期贡献**动态提示词/上下文资源**。

**CnCoder 现状（已验证缺失）**：`PluginRuntime`（`crates/cncoder-plugins/src/runtime.rs`）是**配置/文件驱动**——导入 Claude Code 的 skills/slash commands/rules/hooks、扫描 `SKILL.md` 匹配加载，能力来自"预置文件"，**没有"第三方扩展在运行期编程式注册新工具/命令/订阅事件/贡献上下文"的宿主 API**。真要新增一个工具，开发者得改 Rust 源码注册，不能像 Pi 那样由扩展热插拔。

**提升方案**：在 `PluginRuntime` 之上加一层"扩展宿主" trait——`register_tool(Box<dyn ToolDef>)`、`register_command(SlashCommand)`、`subscribe(HookEvent)`，把扩展声明的工具/命令并入工具注册表；动态资源通过现有 hook 观察者口子注入 prompt。价值：中（生态开放性）；难度：中高；涉及 `crates/cncoder-plugins/src/runtime.rs`、`crates/cncoder-tools/src/registry.rs`、`agent.rs` 工具装载。

> **落地（1.0.263）**：声明式宿主扩展，`<root>/.cncoder/extensions/*/extension.json` 声明 `tools`（复用 `CustomToolConfig`）+ `resources`（Text/File/Glob）。`PluginRuntime` 加 `register_extension/extension_tools/dynamic_resources/render_dynamic_resources`；`cncoder-cli/cli-provider_factory/server/gui` 四个执行器把 `extension_tools()` 并入 `register_custom_tools`；`agent.rs` 会话初始化时渲染扩展动态资源并经 `add_system_prompt` 注入。覆盖面：工具注册 + 动态上下文（命令注册与符号级 `register_tool` 回调器尚未做，命令后续若需走 `SlashCommand` 目录即可）。

### 观察项（非重点，供后续评估，不拟优先实施）

- **preflight 预检回调**：Pi `AgentSession` 暴露 `preflightResult` 供外部模式观察"prompt 是否被接受/拒绝"；CnCoder 已有权限/审批链路与 Hook 门控，强相关但缺"协议化的预检观察接口"。低价值。
- **结构化 SSE 流事件**：Pi `pi-messages.ts` 提供 `text_delta/thinking_delta/toolcall_delta/done/error` 结构化事件；CnCoder 流以回合/增量字发（`chatTransformers` 清洗），未按 thinking/toolcall 增量细化。体验相关，非架构短板。低价值。
- **子代理"链式编排"**：Pi subagent 扩展支持 single/parallel/chain；CnCoder 已有单/并行 + `SharedBlackboard`，链式可由模型顺序调用子代理实现，属持平，不计差距。

---

## 实施顺序与范围

| 项 | 内容 | 风险 | 涉及 |
|----|------|------|------|
| A | 工具级并行执行（安全子集）+ 结果 reconcile | 高 | agent.rs（工具执行段）；新增 reconcile 模块 |
| B | per-file 变更串行队列 | 低 | 新增 file_mutation_queue.rs; tool_core.rs 写类工具接入 |
| C | 操作级工具 memo | 低 | tool_intent_log.rs（并入差距一）; agent.rs |
| D | 提示词模板 frontmatter+参数替换 | 低 | 新增 prompt_templates.rs; skills.rs; 前端 ToolBrowser |
| 一 | 工具意图日志 + 中断标记 + 安全重放 | 中 | 新增 tool_intent_log.rs; crash_recovery.rs; agent.rs |
| 二 | 分支摘要生成与注入 | 低 | context.rs; session.rs; agent.rs |
| 三b | 故障切换可见（Warning 事件） | 低 | router.rs; agent.rs; 复用已有前端 |

每项上线前：`cargo check` + 新增单测 + 前端 vitest（如涉及）。版本递增 + CHANGELOG + EXE 构建 + Gitee 发布按现有流程。

**实施建议**：B 是 A 的安全前提，先做 B → 再做 A（只读桶并行 + 写桶经 B 串行）；C 并入一；D 独立低风险可随时做。