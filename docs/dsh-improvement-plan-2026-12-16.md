# DSH 对标提升与优化计划（2026-12-16）

参考项目：`D:\develop\sinocode-ref\deepseek-harness`（下称 DSH，TypeScript monorepo）。
本项目：SinoCode（Rust workspace）。

## 0. 方法与口径

- 4 个区域并行只读对比（agent 核心编排 / 工具与执行安全 / CLI·配置·扩展·SDK / 测试·基准·工程化），
  每个候选项都要求**双侧源码证据**（DSH 文件:行号 + SinoCode 文件:行号或 grep 空结果），
  只有「DSH 明确更优且 SinoCode 确实缺失/薄弱」才纳入。
- 明确排除：`docs/compaction-benchmark-pi-dsh.md` 已落地的 compaction 改进、
  `docs/message-channel-dsh-comparison.md` 已结论项、`docs/dsh-plugin-compat-assessment.md`
  的插件兼容（已结论不做）、`docs/skill-install-multi-ecosystem-plan.md` 已落地项，以及
  `SINOCODE.md` §6 已知技术债表（MCP OAuth、task graph 回调、script 会话隔离、官方 conformance、
  Virtual Models、HookEvent::default_mode、Scheduler::evaluate_all、ProtocolEvent::ToolProgress）。
- 不削弱安全：SinoCode 的沙箱/审批/审计比 DSH 强，不纳入「为对齐而放宽」的方向。
- 只借设计不抄代码；每个接线点都有真实生产调用点 + 回归测试。

共纳入 **16 项**（按优先级/批次分组）。

---

## 1. 改进项清单（≥10 项）

| # | 改进项 | DSH 证据 | SinoCode 现状证据 | 优先级 | 批次 |
|---|---|---|---|---|---|
| 1 | 搜索工具超限结果落盘（不再永久丢失） | `packages/fs/tool-fs-search/src/glob.ts:399`、`grep.ts:371-385`（post-execute `trySaveFormattedResult`） | `executor/list_grep.rs:441` `take(100)`、`search_shell.rs:183` `MAX_SHOWN=500`；`output_spool::spill_text` 仅 `run_command` 用 | P0 | 第一批（已实施） |
| 2 | MCP 资源列表 cursor 分页 + `resources/templates/list` | `packages/mcp/mcp-resources/src/tools.ts:17,41-53` | `mcp/mod.rs:1968-1978` 发 `{}`、丢弃 `nextCursor`；grep `resource_templates` 空 | P0 | 第一批（已实施） |
| 3 | 工具图片视觉能力门控 + 大图自动降采样 | `packages/fs/tool-fs/src/read-image.ts:136-138,179-189`、`attachment-local/src/store.ts:61,110-120` | `executor/read_file.rs:426,454-465` >3MB 直接拒绝；`impl_finalize.rs:1196-1211` 无条件注入；`supports_images` 仅 `sinocode-cli/src/repl/run.rs:388` 用 | P1 | 第一批（已实施） |
| 4 | 工具结果取回通道落盘持久化（>1MB 不再静默拒存） | `packages/spill/spill-policy/src/index.ts:104-131` | `tool_result_store.rs:81-84` >1MB `return`；提示文案 `args_truncate.rs:416` 仍承诺可取回 | P1 | 第二批（已实施） |
| 5 | 工具并发滚动补位 + 错误归因（不再整批栅栏/`unknown`） | `packages/core/tools/src/batch.ts:186-218`、`agent-loop/src/agent.ts:350-375` | `parallelism_budget.rs:322-336` `chunks()`；`impl_step.rs:621-627` 整批 await；`impl_core.rs:1767-1798` Err 填第一个空位 | P1 | 第二批（已实施） |
| 6 | 排队插话崩溃恢复接线（`restore_persisted_soft_interrupts` 零生产调用） | DSH 持久化投递机制 | `soft_interrupt.rs:305` 仅测试调用（`:644,660`）；`:201-219` 取走即清持久化 | P1 | 第二批（已实施） |
| 7 | RPC/headless 客户端持有审批（opt-in、fail-closed） | `packages/sdk/client/README.md:30`、`packages/acp/README.md:12` | `headless_adapter.rs:222-225` 一律 `Approved`；`headless.rs:323-324` 注释自认 | P1 | 第二批（已实施） |
| 8 | 子代理结构化输出契约 | `packages/subagent/subagent/src/structured.ts:20-30,96-110` | `subagent/mod.rs:705-713` 只有 `output: String`；`sinocode-models/src/structured_output.rs` 未接子代理 | P1 | 第三批（已实施） |
| 9 | 调度投递回执 / 历史 / 忙碌准入 | `packages/schedule`（`delivery-history.ts:19-38,47-64`） | `scheduler.rs:1135-1143` tick 即写 `last_run/run_count`；`:267` 仅 `last_run` | P1 | 第三批（已实施） |
| 10 | 计划审批模型侧闭环（`exit_plan_mode`） | `packages/plan/plan-mode/src/index.ts:69-90,139-160` | `agent/review.rs:1197-1233` `approve_plan` 盲执行预存 `planned_steps`；grep `exit_plan` 仅命中 `approve_plan` | P1 | 第三批（已实施） |
| 11 | 消息级反馈（评分/分类/备注，不进模型历史） | `packages/feedback/message-feedback/README.md:12,37-47,54-58` | 全仓 grep `thumbs\|message_feedback` 空；trajectory kind 可扩展 | P2 | 第三批（已实施） |
| 12 | 配置 JSON Schema 导出 + 生成式配置目录 | `apps/cli/src/dump-config-schema.ts:25-47`、`docs/config-catalog.md:1-8` | grep `dump.?config\|config.?schema` 空；`config.rs:991-1007` 校验已有（缺机器可读 schema） | P2 | 第三批（已实施） |
| 13 | 独立凭证存储 + `.env` 分层 + 热轮换 | `packages/credentials/credentials/README.md:12,54-63,93`、`credentials-local/README.md:71-80,109,115` | `config.rs:1726-1730` 环境变量 > 明文 `[api_keys]`；`:839-853` 仅告警；grep `dotenv\|keyring` 空 | P2 | 第三批（已实施） |
| 14 | LSP 代码导航工具（定义/引用/实现/hover） | `packages/lsp/tool-lsp/src/index.ts:109-123` | `types.rs:395` 仅 `CodeAnalysis` 枚举注释；全仓 grep LSP 关键词空 | P2 | 第四批（已实施） |
| 15 | 持久化格式指纹门禁 + 目录 | `docs/persistence-catalog.md:14-18`、`scripts/run-gates.ts:1031` | `trajectory.rs:24`、`harness_intel.rs:581`、`usage_accounting.rs:39` 有 `schema_version` 无指纹门禁；workflows grep 空 | P2 | 第三批（已实施） |
| 16 | 重放金样加深（全文期望 + 持久化日志/工作区期望） | `docs/testing.md:14,17,55`、`snapshots/` | `tests/fixtures/replay/*.json` 全是 `contains` 断言；`replay.rs:452-456` | P2 | 第三批（已实施） |

（另有 2 项低优先观察项：性能门禁内存端点/核心路径基准、本地 git 钩子分层检查点——见 §4。）

---

## 2. 逐项分析（为什么 DSH 优 / SinoCode 弱 / 怎么做 / 风险）

### 1. 搜索工具超限结果落盘（已实施）
- **DSH**：glob/grep 超 `caps.maxResults` 时在 `tools/post-execute` 用 `trySaveFormattedResult` 保存**完整列表**到 spillStore，内联文本附 locator；溢写失败 fail-open。
- **SinoCode**：`search_files` 的 glob 分支 `take(500)`、ripgrep 分支 `take(100)`、fallback 分支 `MAX_RESULTS`——**超限部分在结果构造前就被丢弃**，`tool_result_store` 只能保留已截断文本，模型无从取回。`output_spool::spill_text` 已存在但只被 `run_command` 使用。
- **做法**：复用现有落盘机制（`output_spool::spill_list` / `spill_text_named`），超限时把完整列表写入 `.sinocode/search-output/`（与命令输出分开，避免互相淘汰），结果尾部附路径 + `read_file` 分页提示；落盘失败降级为原提示。**不改任何既有展示阈值和措辞**（CHANGELOG 有截断事故记录）。
- **风险/约束**：`list_grep` 恰达上限语义（`list_grep.rs:624-625` 修过的细节）保持不变；落盘目录在工作区内受现有路径边界约束；单文件最多 10 万行，超出如实标注。

### 2. MCP 资源分页 + 资源模板（已实施）
- **DSH**：`list_mcp_resources` / `list_mcp_resource_templates` 均接受 `cursor` 参数并原样透传给 `resources/list` / `resources/templates/list`。
- **SinoCode**：`mcp/mod.rs:1968-1978` 的 `list_resources` 固定发 `{}` 且丢弃 `nextCursor`；`resource_templates` 全仓 grep 空。分页服务器的资源只能看到第一页。
- **做法**：`list_resources` / 新增 `list_resource_templates` 接受 `cursor` 并返回 `(items, next_cursor)`；`list_mcp_resources` 工具加可选 `cursor`，输出/结构化结果回显 `nextCursor`；新增延迟池工具 `list_mcp_resource_templates`（进延迟池，不占 Tier1 前缀）。
- **风险/约束**：工具注册进延迟池（prompt 前缀字节不变）；stdio/HTTP 两种传输都要支持；某服务器不支持 templates 时逐服务器降级，不拖垮整体。

### 3. 工具图片视觉能力门控 + 大图降采样
- **DSH**：`read-image.ts:136-138` 执行前校验路由支持 image 输入，否则 `MODEL_DOES_NOT_SUPPORT_IMAGES`；大图入库时按 maxPixels/maxDimension/maxBytes 归一化降采样并记录原始尺寸（`:179-189` 附映射提示）。
- **SinoCode**：`read_file.rs:426` `IMAGE_READ_MAX_BYTES=3MB`，超限直接报错让模型「自行压缩」；`impl_finalize.rs:1196-1211` `push_tool_result_images` 无条件注入多模态消息，能力门控只在 CLI 用户附图入口（`repl/run.rs:388`）。非视觉模型会收到 `image_url` 导致 400 或静默丢图。
- **做法**：a) 工具结果注入前查 `router.supports_images(model)`（已有 API `sinocode-models/src/router.rs:2210`），能力位未知时与 CLI 现有口径一致放行、明确 `false` 时降级为文本元信息并附提示；b) 超限图片用 `image` crate 按长边/总像素降采样重编码，元信息附「已从 WxH 缩到 …」换算说明，仅降采样后仍超限才拒绝。
- **风险/约束**：不改 `read_file` 现有 3MB 常量语义（降采样后仍超限才拒绝）；`image` 依赖需评估体积与 `extension-wasm` feature 组合；门控口径必须与 `repl/run.rs:388` 一致，避免两处行为分叉。
- **本次实施情况**：门控与降采样均已实施。降采样用 `image` 0.25（`default-features = false`，仅开 png/jpeg/gif/webp），放在 `tokio::task::spawn_blocking` 里解码重编码；长边 >2048 或总像素 >400 万时缩小，带 alpha 输出 PNG、其余输出 JPEG（质量 82），最多重试 8 轮，仍超 3 MB 才按原错误拒绝；GIF 重编码会丢帧，不做自动降采样；元信息附「已从 WxH 缩到 AxB」与 `downsampled/downsample_note` details。

### 4. 工具结果取回通道落盘持久化（已实施）
- **DSH**：spillStore 是 session 归属的持久存储，覆盖所有工具文本，失败 fail-open。
- **SinoCode**：`tool_result_store.rs:81-84` >1MB 静默 `return`，而 `args_truncate.rs:416` 的截断提示仍承诺「full output available via read_tool_result」；64 条/32MB FIFO 可挤掉仍被引用的结果；进程重启全丢。仅 `run_command` 有 `output_spool` 落盘。
- **做法**：`store_result` 在超单条上限或容量淘汰时把全文写入 `.sinocode/tool-results/<tool_call_id>.txt`（复用 OutputSpool 目录/清理约定），`read_tool_result` 未命中内存时回读文件；失败继续 fail-open。
- **风险/约束**：工具输出目录清理策略（24 文件/24h）需与 `output_spool` 统一；路径必须保持在工作区内。

### 5. 工具并发滚动补位 + 错误归因（已实施）
- **DSH**：`batch.ts:186-218` `fillPool` 滚动补位（完成一个立刻启动下一个）；`agent.ts:350-375` `ToolCallRecovery` 为悬空 call 补保守 `tool/result`。
- **SinoCode**：`parallelism_budget.rs:322-336` 静态 `chunks()` 分批 + 整批 `await`（队头阻塞）；`impl_core.rs:1780-1793` 任务 panic/取消时把错误填到「第一个空位」且 `tool:"unknown"`，多任务失败时归因错位；`impl_step.rs:653-656` 注释自认中断丢弃同批结果。
- **做法**：`execute_concurrent` 改为按 `current_concurrent()` 上限的 `JoinSet` 滚动池，每个任务闭包捕获自身 `idx`；consumer 按模型序遍历取已提交结果；取消/终止路径给未启动 call 复用现有占位机制补合成 `tool_result`。
- **风险/约束**：串行/并行后处理必须共用 `finalize_tool_call`（项目规则 §5）；事件顺序（ToolCallStarted/Finished）配对不能乱；现有并行度测试须保持通过。

### 6. 排队插话崩溃恢复接线（已实施）
- **DSH**：持久化投递在重启后按 messageId 找回未完成投递。
- **SinoCode**：`soft_interrupt.rs:305` `restore_persisted_soft_interrupts` 全仓只有测试调用（`:644,660`）；`:201-219` `take_post_tool_soft_interrupt` 先 `mem::take` 再清持久化，注入前取消/崩溃则消息丢失。
- **做法**：在会话恢复/启动加载路径接入 `restore_persisted_soft_interrupts`（生产调用点 + 测试）；清持久化移到注入确认之后。
- **风险/约束**：不改变「取走即在内存队列」的现有语义；测试需要覆盖「重启后恢复」。

### 7. RPC/headless 客户端持有审批（fail-closed）（已实施）
- **DSH**：`sdk/client/README.md:30` opt-in 把 `approval/request` 发给客户端，handler 抛错→fail-closed 拒绝；未开 opt-in 保持原行为。
- **SinoCode**：`headless_adapter.rs:222-225` 无条件 `Approved`（测试固化），RPC 模式路径同样；无「客户端审批」通道。
- **做法**：新增 opt-in 能力（默认关闭保持兼容）：RPC/headless 客户端声明支持审批时，审批请求走 JSON-RPC 发给客户端，响应 `allowed-once|rejected|cancelled`，超时/错误 fail-closed；未声明时维持现状。
- **风险/约束**：RPC outbound JSONL 字节快照（`rpc_outbound_jsonl_contract_snapshot`）与 `docs/rpc.md` 同步；默认关保证旧客户端不受影响。

### 8. 子代理结构化输出契约（已实施）
- **DSH**：`structured.ts:20-30` 子代理专属 `structured_output` 工具 + 尾随 prompt 指令；参数按调用方 JSON Schema 校验。
- **SinoCode**：`subagent/mod.rs:705-713` 结果只有 `output: String`；`sinocode-models/src/structured_output.rs` 已有 provider 级 `response_format.json_schema` 校验，未接子代理层。
- **做法**：并行/子代理定义可声明输出 schema；子代理结束前调用 `structured_output` 工具校验并回传结构化结果；未声明时保持纯文本。
- **风险/约束**：不改变现有子代理默认行为；schema 进工具 schema 会占 token，仅在声明时注入。

### 9. 调度投递回执 / 历史 / 忙碌准入
- **DSH**：`delivery-history.ts:19-38` 回执附 prompt 快照、按天窗口裁剪；`:47-64` messageId 游标分页。
- **SinoCode**：`scheduler.rs:1135-1143` tick 产生事件同时即写 `last_run/run_count` 并推进 `next_run`——投递失败/会话忙在任务记录上不可见；`:267` 仅 `last_run`。
- **做法**：tick 只产生候选事件；消费端在消息真正入会话后回写回执（成功/失败/忙碌跳过）；目标会话活跃时跳过并记 `outcome: busy`；历史查询挂到现有 schedule 命令。
- **风险/约束**：「空闲久只补射一次」语义（`scheduler.rs:1123` 注释 + `:1816` 测试）不能变；跨进程表锁 `with_table_lock` 沿用现有互斥。

### 10. 计划审批模型侧闭环（`exit_plan_mode`）
- **DSH**：`plan-mode/src/index.ts:69-90` 模型调用 `exit_plan_mode` 呈交计划，Approve → 下一步起执行；Keep planning → 用户反馈作为工具结果回模型修订。
- **SinoCode**：`agent/review.rs:1197-1233` `approve_plan` 把预存 `planned_steps` 逐个 `executor.execute`，模型不在环，步骤失败无自适应；无「继续规划」反馈（grep `exit_plan` 仅命中 `approve_plan`）。
- **做法**：Plan 白名单（`agent_mode.rs:183`）加 `exit_plan_mode(plan)` 工具：经现有问答/审批通道征询 Approve/Keep planning；Approve → 置 `plan_mode=false` 并把计划文本作为注入消息交回模型正常循环执行；Keep planning → 反馈作为工具结果返回；保留旧 `approve_plan` 兼容入口。
- **风险/约束**：仍走既有 security_gate/审批，不得绕过；headless/无问答通道时保持 plan 模式。

### 11. 消息级反馈
- **DSH**：`message-feedback/README.md:12,37-47` 评分/分类/备注持久化于会话日志，模型完全不可见（零 token 影响）。
- **SinoCode**：全仓 grep `thumbs|message_feedback` 空；已有 trajectory JSONL 审计流和 evals 框架，缺人工标注入口。
- **做法**：trajectory 新增 `message_feedback` kind（session_id / message_id / rating / category / note）；CLI `/feedback` 与 GUI 消息气泡按钮；「不进模型历史、不改推理路径」；evals 按标注筛选样本。
- **风险/约束**：旧 trajectory 字节不变（只增 kind，`docs/rpc.md:108` 约束）；备注长度上限与脱敏复用 `log_redact`。

### 12. 配置 JSON Schema 导出 + 生成式配置目录
- **DSH**：`dump-config-schema.ts:25-47` 不启动应用即输出 JSON Schema；`docs/config-catalog.md` 由脚本生成并由 doc-sync 校验新鲜度。
- **SinoCode**：grep `dump.config|config.schema` 空；`config.rs:991-1007` 有 `serde_ignored` 未知键告警、`:907-912` `ConfigSourceReport`，缺机器可读 schema 与生成式字段文档。
- **做法**：CLI 加 `--dump-config-schema`（stdout 只放 JSON、诊断走 stderr）；用 `schemars` 1.x（避开 `Cargo.toml:57-59` 的 indexmap 冲突）从 `Config` 导出 schema；生成配置目录文档并加一致性校验。
- **风险/约束**：新依赖需过 `--locked` 与大小棘轮；开放映射（`api_keys`）用 `additionalProperties` 表达；生成文件标注 do-not-edit。

### 13. 独立凭证存储 + `.env` 分层 + 热轮换
- **DSH**：配置只存键名（`credentials/README.md:12`），`describe` 永不回值（`:54-58`），轮换后下一次请求即生效（`:93`）；本地存储优先级 存储文件 > 启动环境 > 项目 `.env` > home `.env`（`credentials-local/README.md:71-80`）。
- **SinoCode**：`config.rs:1726-1730` 环境变量 > 配置文件明文 `[api_keys]`；`:839-853` 权限检查仅 Unix 告警、Windows 不检查；grep `dotenv|keyring` 空。
- **做法**：新增 `~/.sinocode/credentials.toml`（仅 keys 段），优先级改为凭证文件 > 进程环境 > 项目 `.env` > home `.env` > 兼容旧 `[api_keys]`（读时告警引导迁移）；每次取 key 按 mtime 缓存热重读；POSIX 建 600 并对过宽权限拒载；凭证文件路径加入沙箱 `protected_files`。
- **风险/约束**：优先级反转是用户可感知行为变更（需 CHANGELOG 说明）；`.env` 加载不得污染全局进程环境；文档（配置模板、`docs/rpc.md`）同步。

### 14. LSP 代码导航工具（第四批）
- **DSH**：`tool-lsp/src/index.ts:109-123` 单一 `lsp` 工具，四操作 goToDefinition / findReferences / goToImplementation / hover，1-based UTF-16 坐标，60s 超时，结果双限（maxLocations=100 / maxResultChars=16000）；provider 不可用返回结构化 `LSP_UNAVAILABLE`。
- **SinoCode**：`types.rs:395` 仅 `CodeAnalysis` 分类注释；全仓 grep LSP 关键词空。
- **做法**：普通 stdio JSON-RPC 子进程（LSP framing），注册进延迟池；只读操作归只读类、仍受进程树治理；结果复用现有双限截断。
- **风险/约束**：不进入 Tier1 prompt 前缀；服务端索引耗时需超时预算；沙箱子进程治理不得绕过。

### 15. 持久化格式指纹门禁
- **DSH**：`persistence-catalog.md:14-18` + `persistence-schema.json` 机器清单，SHA-256 指纹，字段/可选性变更必触发；`run-gates.ts:1031` 列为门禁。
- **SinoCode**：`trajectory.rs:24`、`harness_intel.rs:581`、`usage_accounting.rs:39` 各有 `schema_version`，但无类型指纹/目录/变更门禁，serde 字段漂移静默通过；workflows grep 零命中。
- **做法**：新增 `crates/sinocode-core/tests/persistence_fingerprint.rs`：为持久化根类型构造规范化样本序列化，SHA-256 与入库清单 `docs/persistence-schema.json` 比对；不匹配失败并提示递增 `schema_version` + 登记变更。
- **风险/约束**：Rust 无 TS 反射，指纹只覆盖样本序列化形状；serde 字段顺序固定；`gui/src-tauri/src/persistence.rs` 一并纳入盘点。

### 16. 重放金样加深
- **DSH**：`testing.md:14,17,55` 快照比对 assembled requests + normalized transcript + persisted-log expected；变更场景独立比对 `workspace.expected/`；多版本历史格式夹具并存。
- **SinoCode**：`crates/sinocode-core/tests/fixtures/replay/*.json` 仅 7 个，期望字段全是 `contains` 子串断言；`replay.rs:452-456` 有刷新机制但断言深度弱；无持久化轨迹期望、无旧格式兼容夹具。
- **做法**：扩展 `replay.rs` 的 `Observed`，捕获规范化完整转录并与全文金样比对；追加持久化日志期望与旧版本轨迹夹具。
- **风险/约束**：金样需确定性（时间/路径脱敏），避免跨平台抖动；CI 的 keyless replay lane（`ci.yml:287-288`）继续跑。

---

## 3. 实施批次与验证

| 批次 | 内容 | 验证 |
|---|---|---|
| 第一批（本次） | #1 搜索落盘、#2 MCP 分页/模板、#3 图片视觉门控 | `cargo test -p sinocode-tools --lib executor` 靶向过滤 → `cargo check -p sinocode-tools -p sinocode-core` → 受影响 crate 单测 → `pwsh ./scripts/preflight.ps1` 收尾 |
| 第二批 | #4 结果落盘、#5 并发滚动池、#6 soft_interrupt 恢复接线、#7 RPC 审批 | 同上 + `rpc_outbound_jsonl_contract_snapshot` 快照评审 |
| 第三批 | #8 子代理结构化输出、#9 调度回执、#10 exit_plan_mode、#11 消息反馈、#12 config schema、#13 凭证存储、#15 持久化指纹、#16 重放金样 | 同上 + docs 同步（`docs/rpc.md` / `docs/json.md`） |
| 第四批 | #14 LSP 工具 | 新增 crate 依赖评估 + 接入延迟池 |

通用约束：每批完成后按 `SINOCODE.md` §2 的顺序分层验证；提交前跑 `pwsh ./scripts/preflight.ps1` 与 `pwsh ./scripts/check-wiring.ps1`。

### 第一批实施记录（2026-12-16）

- **#1 搜索超限落盘**：`executor/output_spool.rs` 新增 `spill_list`；`list_grep.rs`（ripgrep 两分支与 glob 分支）、`search_shell.rs` 超限时把**完整列表**写入 `.sinocode/search-output/` 并在结果尾附路径与 `read_file` 取回提示；落盘失败降级为原提示。不改任何既有展示阈值与措辞。
  - 回归：`output_spool::tests::spill_list_writes_prefixed_file_with_all_lines` 等 7 个落盘单测。
- **#2 MCP 分页/模板**：`mcp/mod.rs` 增加 `ResourcePage` / `ResourceTemplateInfo` / `ResourceTemplatePage` 与 `parse_resource_page` / `parse_resource_template_page` / `cursor_params`；stdio 与 HTTP 两条传输的 `list_resources_page` / `list_resource_templates_page` 均透传 `cursor` 并回传 `nextCursor`；执行器 `list_mcp_resources` 接受 `cursor`（无 `server` 时明确失败）并回显 `nextCursors`；新增延迟池工具 `list_mcp_resource_templates`（`registry/mod.rs` 注册、`impl_core.rs` 分发）。
  - 回归：`mcp::tests::resource_page_keeps_next_cursor` / `resource_page_without_cursor_is_last_page` / `resource_template_page_parses_mcp_field_names` / `cursor_params_only_when_non_empty`。
- **#3 图片视觉门控**：`agent/async_tools/impl_finalize.rs` 增加 `current_model_supports_images`（路由模式取最后一次实际路由到的模型，`None` 按支持处理，与 CLI 附图入口同口径）；`push_tool_result_images` 在模型明确不支持时改为注入文本元信息并把原图存入附件仓库发 `attachment_id`，不再发多模态消息。大图自动降采样仍留在第二批（未新增 `image` 依赖）。
  - 回归：`agent::tests::part3::tool_images_degrade_to_text_when_model_lacks_vision` / `tool_images_attach_multimodal_when_model_supports_vision`。
- **#3 大图自动降采样（补齐）**：`executor/read_file.rs` 新增 `downsample_image`（长边 2048 / 总像素 400 万；带 alpha → PNG、其余 → JPEG q82；最多 8 轮缩放，降采样后仍超 3 MB 才拒绝；GIF 明确拒绝并说明丢帧）；超限读取改走 `spawn_blocking` 避免阻塞异步执行器；3 MB 常量语义与原有错误文案保持不变。
  - 回归：`executor::tests::part1::downsample_image_shrinks_oversized_image` / `downsample_image_keeps_alpha_as_png` / `downsample_image_refuses_gif` / `read_file_downsamples_oversized_image`（端到端）。

本次验证结果：`cargo check -p sinocode-tools --all-targets` 通过；`cargo clippy -p sinocode-tools -p sinocode-core --all-targets -- -D warnings` 通过；`cargo test -p sinocode-tools --lib` 866 passed / 0 failed；core 靶向 `tool_images_` 2 passed；`check-wiring.ps1`（178 条契约、零引用 28/28）、`check-file-sizes.ps1`、`check-docs.ps1` 通过。未执行 `preflight.ps1` 全量（尚未提交/推送）。

### 第二批实施记录（2026-12-16）

- **#4 工具结果落盘持久化**：`sinocode-tools/src/tool_result_store.rs` 新增 `spill_root` / `spill_file_name`（安全字符化 + 哈希后缀防穿越）/ `spilled_path` / `spill_to_disk`（fail-open）/ `prune_spill_dir`（64 文件 / 24h，每 32 次写触发）/ `read_spilled` / `read_result`；`store_result` 超 1MB 不再静默 `return`，而是记入 `seen` 并完整落盘（内存语义不变：`get_result` 仍 None）；容量淘汰条目（≥8KB）在释放锁后落盘；磁盘 IO 一律不持 store 锁。`executor/format_helpers.rs` 的 `execute_read_tool_result` 改用 `read_result`，内存未命中回读 `.sinocode/tool-results/`。
  - 回归：`tool_result_store::tests::{test_oversize_result_spills_to_disk_and_reads_back, test_evicted_large_result_reads_from_disk}`；`cargo test -p sinocode-tools --lib tool_result_store` 17 passed、`read_tool_result` 10 passed。
- **#5 并发滚动补位 + 错误归因**：`executor/impl_core.rs` 新增 `execute_concurrent_with_limit(calls, max_concurrent)`（JoinSet 滚动池，完成一个立刻补位，取代 `chunks()` 静态分批），`execute_concurrent` 委托传 `usize::MAX`；`HashMap<tokio::task::Id, usize>` 把 `JoinError` 归因到真实 idx 与真实工具名；兜底缺失结果按 `calls[idx].0` 命名。`sinocode-core/src/agent/async_tools/impl_step.rs` 删除静态分批整批等待，改为传 `parallelism_budget::current_concurrent().max(1)`。
  - 回归：`executor::tests::part3::{concurrent_pool_rolling_fill_avoids_head_of_line_block, concurrent_pool_attributes_panic_to_its_own_slot}`（2 passed）。
- **#6 软中断崩溃恢复**：`agent/construct.rs` 的 `set_session_id`（会话绑定/重建唯一入口）调用 `soft_interrupt::restore_persisted_soft_interrupts`；`soft_interrupt.rs` 新增 `RESTORED` 进程内幂等集合与 `IN_FLIGHT` 暂存，`persist_soft_interrupts` 快照改为「队列 ∪ in-flight」（锁序 queue→in_flight），新增 `settle_taken(session_id, acked, requeue)` 在注入确认后结算；`clear_session` 三处内存 + 文件一并清。生产 ack 点：`run_loop.rs` 注入后（`:146`）、无正文直接结算（`:88`）、follow-up 非 UserMessage 放回（`:192`）、手动压缩成功后（`:219`）。
  - 回归：`soft_interrupt::tests::{test_taken_interrupt_survives_crash_until_settled, test_restore_is_idempotent_within_process, test_settle_taken_requeue_keeps_single_copy}`；`cargo test -p sinocode-core --lib soft_interrupt` 22 passed。`check-wiring.ps1` 新增 `soft-interrupt-restore` / `soft-interrupt-inflight-settle`。
- **#7 RPC/headless opt-in 客户端审批**：`headless_adapter.rs` 新增 `ApprovalKind` / `ApprovalPrompt` / `ApprovalResolver` 与 `resolve_client_approval`（审批事件在泵的两条分支先行拦截、拦截后不再交 `handle_event` 以免二次自动批准）；`headless.rs` 新增 `run_turn_with_client_approval`（`run_turn` 6 参签名不变、委托传 `None`）。`rpc_mode.rs` 新增请求 `set_approval { enabled, timeout_ms? }` / `approval_response { request_id, decision: allowed_once|rejected|cancelled }`，出站 `RpcOutbound::ApprovalRequest { request_id, kind, tools }` + `ApprovalToolInfo { tool, detail, arguments }`；`RpcSession` 持有 `client_approval` / `approval_timeout_ms`（默认 300s）/ `pending_approvals` / `next_approval_id`；`client_approval_resolver` 超时 / 本轮取消 / 通道断开一律 fail-closed 返回 `Rejected`，超时或取消时回一条 `command="approval_request", success=false` 的 response；**默认关**，未 opt-in 的旧客户端字节行为不变。`docs/rpc.md` 已同步请求表、出站字段与快照说明。
  - 回归：`rpc_mode::tests::{client_approval_is_off_by_default_and_opt_in_toggles, approval_response_for_unknown_request_is_rejected, client_approval_resolver_routes_request_and_accepts_decision, client_approval_cancelled_and_rejected_map_to_rejected, client_approval_resolver_fails_closed_on_timeout, client_approval_resolver_fails_closed_on_cancel}` + `headless_adapter::tests::client_approval_intercepts_approval_and_permission_events`（6 passed）；`rpc_outbound_jsonl_contract_snapshot` 扩展 `approval_request` 形状；`cargo test -p sinocode-cli --bins` 750 passed / 0 failed。`check-wiring.ps1` 新增 `client-approval-intercept` / `client-approval-resolver` / `client-approval-turn-wiring`。

第二批验证结果：`cargo clippy -p sinocode-cli -p sinocode-tools -p sinocode-core --all-targets -- -D warnings` 通过（顺带修复 `tool_result_store.rs` 的 `manual_is_multiple_of` 与 `run_loop.rs` 的 `iter_next_slice` 两处 clippy 告警）；`check-wiring.ps1` 183 条契约 0 失败、发布链 4 条 0 失败、零引用 28/28；`cargo test -p sinocode-cli --bins` 750 passed；core `soft_interrupt` 22 passed；tools `tool_result_store` / `read_tool_result` 17 + 10 passed；`executor::tests::part3` 新增 2 测试 passed。


## 4. 低优先观察项（未纳入本次 16 项）

- 性能门禁内存端点 + core 用户路径基准（DSH `benchmarks/AGENTS.md:10-14,19` vs `perf_large_file.rs:27-57` 仅 tools 墙钟）。
- 本地 git hooks 分层检查点（DSH `lefthook.yml` vs 本项目无）。
- `docs/defensive-patterns/` 评审规则库（纯文档，无机械门禁）。

## 5. 排除项（复核后确认不纳入）

- compaction P0/P1（v1.0.618 已落地）、消息通道（`docs/message-channel-dsh-comparison.md`）、
  DSH 插件兼容（`docs/dsh-plugin-compat-assessment.md` 已结论不做）、多生态技能安装（已落地）。
- bash 超时移交后台、长输出落盘、terminal 工具族、web SSRF 防御（SinoCode 更强或等价）。
- ask_user timed 模式、todo-reminder、session 搜索、subagent 控制面（已等价或更强）。
- 已知技术债表各项（MCP OAuth、task graph 回调、script 会话隔离、官方 conformance、Virtual Models、
  HookEvent::default_mode、Scheduler::evaluate_all、ProtocolEvent::ToolProgress）。
- 依赖 exact-pin（有意不做）；远程遥测（trajectory 是本地审计流，非遥测契约）。

## 6. 第三批实施记录（2026-12-16）

- **#8 子代理结构化输出契约**：
  - `subagent/mod.rs`：`SubagentConfig.output_schema: Option<serde_json::Value>`（默认 `None`，旧路径字节不变）；`SubagentResult.structured: Option<serde_json::Value>`；常量 `STRUCTURED_OUTPUT_TOOL_NAME = "structured_output"`；`SubagentManager::validate_structured_output` 复用 `sinocode-models::structured_output` 的 provider 级校验。
  - `subagent/impl_prompt.rs`：仅当 `output_schema` 声明时，`build_system_prompt` 追加「结构化输出契约」段（未声明零字节变化），`filter_tools` 注入 `structured_output` 工具（参数直接用调用方 schema）。
  - `subagent/impl_loop.rs`：内联循环识别 `structured_output` 调用——参数先剥离框架 `tool_to_definition` 注入的 `intent`（调用方 schema 自己声明则保留），再按 schema 校验；通过则填充 `structured` + JSON 文本 `output` 并立即结束（不再发下一轮），不通过把校验错误作为工具结果回给模型允许重试；未声明 schema 时调用该工具返回错误提示。
  - Fork 路径走同一 `run_agent_loop`，`SubagentResult.structured` 随 JSON 序列化回传，无需额外接线。
  - 回归：`subagent::tests::part2::{test_structured_contract_absent_without_schema, test_structured_contract_injected_with_schema, test_validate_structured_output_accepts_and_rejects, test_structured_output_tool_ends_subagent_with_json, test_structured_output_validation_error_allows_retry}`（4 passed，其中 `intent` 剥离在端到端用例内覆盖）。

- **#9 调度投递回执 / 历史**：
  - `scheduler.rs`：`ScheduledTask` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] last_delivery: Option<DeliveryReceipt>` 与 `#[serde(default, skip_serializing_if = "Vec::is_empty")] delivery_history: Vec<DeliveryReceipt>`——**没有回执时不写出新键**，旧版本宿主导出的字节形状不变；新增 `DeliveryOutcome { Delivered, Skipped, Busy, Failed }`（带 `label()`）与 `DeliveryReceipt { outcome, at, detail }`；`TaskScheduler::record_delivery(task_id, outcome, detail) -> bool` 单次持 `with_table_lock` 写入并落盘（任务已删除返回 `false`），`delivery_history(task_id)` 只读查询；历史按 `MAX_DELIVERY_HISTORY` 有界、最新在前。
  - tick 仍只推进 `last_run/run_count/next_run`（「空闲久只补射一次」语义未变）；回执由**消费端**在消息真正投递/被跳过/忙时回写，三宿主全部接线：
    - `crates/sinocode-cli/src/repl/pump.rs`：`record_delivery_receipt` 辅助（毒化锁也取回数据），覆盖 EndSession/NeedsConsole 跳过、斜杠命令成功/解析失败、Prompt 成功/出错。
    - `crates/sinocode-cli/src/tui.rs`：`enqueue_triggered_task` 持 `shared scheduler`，入队记 `Delivered`、EndSession 记 `Skipped`、派发失败记 `Failed`。
    - `gui/src-tauri/src/lib.rs`：常驻 watcher 的投递回调按前端事件派发结果回写 `Delivered`/`Failed`（闭包持有 scheduler 句柄，锁毒化恢复）。
  - 查询与展示：`sinocode schedule list` 增加「最近投递」列，新增 `sinocode schedule history <id>`（`cli_args.rs` + `schedule_cmd.rs`）；REPL `/tasks`（`slash/mod.rs`）与 TUI `/schedule list`（`tui/commands.rs`）展示最近一次回执结果。
  - 回归：`scheduler::tests::{test_record_delivery_persists_and_is_bounded, test_legacy_task_table_without_delivery_fields_loads, test_task_without_receipt_serializes_without_new_keys}`；`cargo test -p sinocode-core --lib scheduler::` 36 passed；`cargo test -p sinocode-cli --bins schedule` 2 passed；`cargo clippy -p sinocode-cli --all-targets -- -D warnings` 通过；`cargo check -p sinocode-gui` 通过。
  - 接线契约：`check-wiring.ps1` 新增 `schedule-delivery-receipt`（`record_delivery`，`minFiles = 4`：core + 三宿主）；184 条契约 0 失败、零引用 28/28。

- **#10 计划审批模型侧闭环 `exit_plan_mode`**（对标 DSH plan-mode 的 `exit_plan_mode` 呈交计划 → 用户批准/继续规划）：
  - `sinocode-tools/src/registry/mod.rs`：新增 `register_exit_plan_mode_tool`（`plan` 必填字符串，System / Low / 串行），进 `DEFERRED_BUILTIN_TOOLS` 延迟池（不增加 Tier1 prompt 前缀字节），并在 `register_builtin_tools` 注册。
  - `crates/sinocode-core/src/context/prompt_sections.rs`：`PLAN_MODE_SECTION` 引导模型用 `exit_plan_mode` 呈交计划正文并说明批准/继续规划的回答语义。
  - `agent/mod.rs`：`AgentLoop` 新增 `pending_exit_plan: Option<(String, String)>`（tool_call_id, 计划正文）；`agent/construct.rs` 初始化 `None`。
  - `agent/step_decide.rs`：计划模式分支（非只读批次）先拦截 `exit_plan_mode`——它不是变更步骤，不记入 `planned_steps`，转交 `handle_exit_plan_mode`。
  - `agent/review.rs`：`handle_exit_plan_mode`——plan 为空直接回报错误让模型重试；无交互通道（headless/子代理）**fail-closed** 保持计划模式并回报计划正文；有交互通道时占位 tool_result、发 `ToolCallStarted`（复用 ask_user 卡片：问题「计划已就绪，是否批准执行？」+ 选项「批准执行 / 继续规划」）并置 `pending_exit_plan` 进 WaitingApproval。`plan_approval_from_answer` 只认明确批准措辞（批准 / 批准执行 / approve / approved / yes / y / ok），其余一律按继续规划；`settle_exit_plan_answer` 批准则 `plan_mode = false`、清空旧 `planned_steps`（避免 `/approve` 再执行一遍）、发 `PlanApproved`，其余把反馈写回 tool_result 让模型修订计划。
  - `agent/run_loop.rs`：WaitingApproval 的 ask_user 回答分支最前调用 `settle_exit_plan_answer`（已结算则直接回 BuildingPrompt，不再追加 user 消息）；取消/通道关闭分支清掉 `pending_exit_plan` 并把 tool_result 改为「计划确认被取消，计划模式保持开启」。
  - 回归：`agent::tests::{test_plan_approval_answer_is_fail_closed, test_exit_plan_mode_without_channel_keeps_plan_mode, test_exit_plan_mode_approval_exits_plan_mode, test_exit_plan_mode_feedback_keeps_plan_mode}`（4 passed）；`cargo test -p sinocode-tools --lib -- registry` 48 passed（冻结盘点一致）。
  - 接线契约：`check-wiring.ps1` 新增 `exit-plan-mode-intercept`（`handle_exit_plan_mode`，`minFiles = 2`）与 `exit-plan-mode-settle`（`settle_exit_plan_answer`，`minFiles = 2`）。

## 7. 第三批续实施记录（2026-12-17）

开工前 `pwsh ./scripts/preflight.ps1`：12 项全绿（439s），#1–#10 的 Linux cfg（`cfg(not(windows))`）首次验证通过。

- **#15 持久化格式指纹门禁**：
  - `docs/persistence-schema.json`：机器清单，6 条 entry（`session_data` / `trajectory_record` / `training_trace` / `usage_daily_record` / `scheduled_task_plain` / `scheduled_task_with_receipt`），每条含 `path` + `version_const`（文件:常量）+ `schema_version` + 规范化样本 SHA-256。
  - `docs/persistence-catalog.md`：清单用途、指纹算法、变更流程（区分兼容/不兼容变更 → 递增 `schema_version` → 显式刷新 → review diff）。
  - `crates/sinocode-core/tests/persistence_fingerprint.rs`：确定性样本（固定时间戳/路径/id）序列化取 SHA-256 与清单比对；`SINOCODE_UPDATE_PERSISTENCE_FINGERPRINTS=1` 是唯一改写清单的方式，普通测试只比对并提示「递增 schema_version + 刷新清单」。另显式断言无回执 `ScheduledTask` 不写出 `last_delivery` / `delivery_history` 键（#9 兼容语义）。`TrajectoryRecord` 样本覆盖全部 6 个事件变体；`SessionData` 样本覆盖 `serialize_messages_with_ids` 注入钩子；`TrainingTrace` 含一个完整 `TrainingTurn`。
  - 接线契约：`check-wiring.ps1` 新增 `persistence-schema-manifest`（清单存在且含 `entries`）与 `persistence-fingerprint-test`（测试引用清单路径）。
  - 回归：`cargo test -p sinocode-core --test persistence_fingerprint` 2 passed（普通模式与刷新模式各一次）；`check-wiring.ps1` 186 条契约 + 6 条发布链契约 0 失败；`check-docs.ps1` 通过。

## 8. 第四批续实施记录（2026-12-17）

### #16 重放金样加深（已实施）

落点：`crates/sinocode-core/src/agent/tests/replay.rs`、`crates/sinocode-core/tests/fixtures/replay/{tool_failure_retry,trajectory_tool_calls}.json`。

- 夹具 schema 扩展（旧夹具零字节变化）：
  - `Expect.messages_exact: Vec<ExactMessageExpect>`（`role` + `text`）与 `Expect.trajectory_exact: Vec<String>`，均 `#[serde(default, skip_serializing_if = "Vec::is_empty")]`；旧 7 个夹具不写这两个字段，断言强度不变。
  - `Fixture.entry: Entry { Run(默认), RunSingle }`（`#[serde(default)]`，`rename_all = "snake_case"`）。
- 规范化（`normalize_snapshot_text`）：workdir 三种写法（原样 / JSON 转义 / 正斜杠）→ `${WORKDIR}` 并连尾部折叠为 `<ABS_PATH>`；ISO / 毫秒 / 秒时间戳、UUID、Windows/Unix 绝对路径 → 占位符；逐行折叠空白并剔除空行；幂等。
- 轨迹金样（`canonical_trajectory_lines`）：把每条 `TrajectoryRecord` 序列化为单行 JSON，`seq` / `ts` / `duration_ms` / `cost_usd` 固定为 `"<VAR>"`，字符串字段过同一规范化；`run_fixture` 在夹具声明 `trajectory_exact` 时持 `crate::test_env_lock()`、`SINOCODE_HOME` 指向 `workdir/.sinocode-home`、`reset_writers()`、`agent.set_session_id("replay-<name>")`，收尾复原。
- 旧 `contains` 断言改为 `contains_normalized`：原文优先，失配时两侧规范化 + 单行折叠，并容忍 `preview()`（单行 + 120 字符 + `…`）的截断省略号——否则长消息的 `contains` 必然失配。
- `ReplayProvider` 实现 `chat_stream`（把录制响应摊成 `ChatStreamChunk`：正文/工具调用一个 choice 块、usage 单独末块）：`run_single` 走 `infer_stream → chat_stream`，trait 默认实现返回 `UnsupportedFeature("流式输出")`，否则请求数恒为 0。
- `run_fixture` / `assert_fixture` 按入口断言：`Entry::RunSingle` **不注入** system 消息（其请求是 `request_messages()` 的投影，run_single.rs:329；system prompt 只在 `run()` 的 `step_build_prompt` 构建，step_prompt.rs:359），故 system 前缀断言仅对 `Entry::Run` 生效；`trajectory_tool_calls` 不声明 `system_prompt_contains`。
- 新场景夹具：
  - `tool_failure_retry`：先错路径 `notes.tx` → 文件不存在 → 模型纠正为 `notes.txt` 成功（3 次请求，6 条 `messages_exact` 全文金样，工具失败结果含 `<ABS_PATH>` 规范化）。
  - `trajectory_tool_calls`：`entry: run_single` + `trajectory_exact`（3 行：`model_usage` / `tool_call(read_file)` / `model_usage`），验证真实生产入口写出的轨迹 JSONL 形状稳定。
- 顺手修复 #15 遗留的 clippy 告警：`persistence_fingerprint.rs` 的 4 个 `assert!(CONST >= 1)` 改为 `const { assert!(...) }`（`assertions_on_constants`，`--all-targets -- -D warnings` 下必红）。
- 验证：`cargo test -p sinocode-core --lib agent::tests::replay` 2 passed（3 个夹具含新 2 个，普通模式）；`cargo clippy -p sinocode-core --all-targets -- -D warnings` 通过；`check-wiring.ps1` 186 条契约 + 6 条发布链契约 0 失败；`check-docs.ps1`、`check-file-sizes.ps1` 通过。

### #11 消息级反馈（已实施）

落点：`crates/sinocode-core/src/message_feedback.rs`（新）、`trajectory.rs`、`session_store/mod.rs`、`slash_commands.rs`、`crates/sinocode-cli/src/slash/{mod,session}.rs`、`crates/sinocode-cli/src/rpc_mode.rs`、`gui/src-tauri/src/commands/chat.rs`、`gui/src/components/chat/message-item.tsx`、`gui/src/utils/chatTransformers.ts`。

- 轨迹：`TrajectoryEvent::MessageFeedback { session_id, message_id, rating, category, note }` + `record_message_feedback`；`TRAJECTORY_SCHEMA_VERSION` 1→2（只增 kind，旧记录仍可解析，旧夹具字节不变）。持久化指纹清单 `docs/persistence-schema.json` 同步刷新（sha256 + schema_version=2）。
- `message_feedback.rs`：唯一写入口 `submit()`（校验 rating 别名 up/down、category ∈ {accuracy,style,completeness,safety,other}、note ≤500 字符且经 `log_redact::redact_url_queries` 脱敏 + 控制字符折叠），读侧 `for_session()` / `latest_for_message()`（后写覆盖先写）。
- 会话侧存储：`SessionData.message_feedback: Vec<MessageFeedback>`（serde 默认空，旧会话文件兼容）；两条保存路径在字段为空时调 `latest_per_message()` 从轨迹派生回填——轨迹仍是唯一写入源，会话文件只是投影。
- 三路生产入口（全部调用 `message_feedback::submit`）：
  - CLI `/feedback <message_id|last> <up|down> [--category X] [--note 文本]`（`slash/session.rs::handle_feedback`，纯解析函数独立单测）。
  - RPC `{"type":"message_feedback", message_id, rating, category?, note?}`（`rpc_mode.rs`，`last` 解析为最后一条助手消息，未知 id 返回 `success=false`），`docs/rpc.md` 请求表已同步。
  - GUI `submit_message_feedback` Tauri 命令 + 助手气泡 👍/👎 按钮；消息 DTO（`ChatMessageData` / `SessionMessage` / `ChatDisplayItem`）透出持久化 `messageId`（load 时 `ensure_message_ids` 已回填）。
- 红线保持：反馈**不进模型历史、不触发推理**（`submit` 只写轨迹），旧客户端/旧会话字节行为不变。
- 接线契约：`check-wiring.ps1` 新增 `message-feedback-write`（`message_feedback::submit(` ≥3 文件）与 `message-feedback-persist`（`message_feedback::latest_per_message(` ≥1 文件）。
- 回归：`cargo test -p sinocode-core --lib message_feedback` 6 passed；`cargo test -p sinocode-cli message_feedback`（RPC 端到端：写轨迹、`last` 解析、未知 id 拒绝、不进模型历史）passed；`cargo test -p sinocode-core --test persistence_fingerprint` 2 passed；`gui` 的 `message-item.test.tsx` 22 passed（新增赞/踩调用与无 id 不渲染两例）。

### #12 配置 JSON Schema 导出 + 生成式配置目录（已实施）

落点：`crates/sinocode-core/src/config_schema.rs`（新）、各配置类型的 `JsonSchema` 派生、`crates/sinocode-cli/src/{cli_args,commands}.rs`、`docs/config-schema.json`、`docs/config-catalog.md`。

- 依赖：workspace 统一 `schemars = { version = "1", features = ["derive"] }`（1.2.1 已被 serde_with 引入 Cargo.lock，`--locked` 不新增版本树；1.x 不依赖 indexmap，避开根 `Cargo.toml` 的 `IndexMap<K,V>` 泛型冲突）。core/models/tools/sandbox 四个 crate 各自 `schemars = { workspace = true }`。
- 派生：`SinoCodeConfig` 全部嵌套类型补 `schemars::JsonSchema`（含 `ApiKeyValues`(untagged)、`OutputStyle`(含 `Custom{instructions}` 结构变体)、跨 crate 的 `AgentLoopConfig`/`CircuitBreakerConfig`/`ExtendedThinkingConfig`/`EffortLevel`/`ReasoningEffort`/`PermissionPolicy`/`CustomToolConfig`/`SecurityMode`/`Severity`/`ApprovalPolicy`/`NotificationType`/`MediaModelConfig`/`EmailConfig`/`AdapterProfile`）。models 与 agent 各有一个 `EffortLevel`，用 schema 重命名避免 `$defs` 撞名。
- `config_schema.rs`：`config_schema()` = draft 2020-12 根 schema + 派生表达不了的标注：
  - `x-sinocode-env`（`SINOCODE_PROVIDER` / `SINOCODE_MODEL` / `SINOCODE_CONTEXT_WINDOW` / `SINOCODE_PROJECT_ROOT` / `SINOCODE_APPROVAL_POLICY`，与 `apply_env_overrides` 及沙箱 guard 逐条对齐）；
  - `x-sinocode-open-map`（`api_keys` / `agent.tool_permissions`，保留 `additionalProperties`）。
  - 标注表与类型定义漂移时直接 panic（快照测试会失败提醒同步），不会静默丢标注。
  - `render_catalog()` 由同一 schema 渲染 Markdown 目录（类型/必填/默认/环境变量/说明）。
- CLI：`sinocode config schema` 输出 JSON（stdout 只放产物，可重定向）；`--catalog` 输出与 `docs/config-catalog.md` 同源的 Markdown。
- 新鲜度：`docs/config-schema.json` / `docs/config-catalog.md` 由 `crates/sinocode-cli` 快照测试比对；刷新须显式 `SINOCODE_UPDATE_CONFIG_SCHEMA=1 cargo test -p sinocode-cli --bins config_schema_snapshot`，普通测试运行绝不改写文档。
- 接线契约：`check-wiring.ps1` 新增 `config-schema-cli`（`config_schema::config_schema_pretty(`）与 `config-schema-catalog`（`config_schema::render_catalog(`）。
- 回归：`cargo test -p sinocode-core --lib config_schema` 7 passed；`cargo test -p sinocode-cli --bins config_schema_snapshot` 2 passed（含刷新模式生成两份文档）。

### #13 独立凭证存储 + `.env` 分层 + 热轮换（已实施）

落点：`crates/sinocode-core/src/credentials.rs`（新）、`config.rs` 取 key 解析链、CLI `commands.rs` / `provider_cmd.rs`、GUI `gui/src-tauri/src/commands/config.rs`、沙箱/加固清单。

- 存储：`<SINOCODE_HOME>/credentials.toml` 的 `[keys]` 段，与 `ApiKeyValues` 同形（单把=字符串，多把=数组）；原子写（同目录临时文件 + rename），POSIX 以 `600` 创建；读时权限宽于 `600` 直接拒载并回落到下一优先级来源（Windows 不做权限判断，与 `check_config_permissions` 口径一致）。
- 热轮换：按 `mtime + 长度` 缓存，文件被改写后下一次取 key 即重读，无需重启（`invalidate_cache()` 供测试/显式刷新）。
- 优先级：凭证文件 > 显式 `api_key_env` > 提供商隐式环境变量 > 项目 `.env` > 用户 `.env` > 旧 `[api_keys]` 明文（读时 debug 提示迁移）。`.env` 只在内存解析（`parse_dotenv` / `dotenv_value`），**不写入进程环境**，避免污染子进程与并发会话。
- 写入口一致性（红线：凭证文件优先级最高 ⇒ 写 config 而不写凭证文件会「改了不生效」）：
  - `credentials::save_keys`（CLI `config set api_keys.*`、CLI `provider remove`、GUI `set_config` 的 `api_key.*` 分支、GUI `remove_custom_provider`）；
  - `credentials::adopt_plaintext` / `sync_after_upsert`（`provider add`、GUI `save_provider`）：`plaintext_key_cleared` 时删除凭证条目，改名时迁移旧名条目，其余把 `config.api_keys` 明文迁入并清出 config。
  - GUI `set_config` 替换首把时保留 2..N 的既有池，且优先取凭证文件里的池，避免把多把池压成一把。
- 展示：CLI `config show` 分列「凭证文件」「config.toml 明文（建议迁移）」并打印凭证文件路径；`provider show` 的 `describe_key_source` 首位报告「凭证文件 …（掩码 + 把数）」；GUI `get_config` 用凭证文件覆盖同名 `api_keys`。
- 保护：凭证文件进 `protected_files`（sandbox / tools）与 `harden_permissions` 的 secrets 清单；`config init` 模板的 `[api_keys]` 注释改为提示迁移到 `credentials.toml`。
- 接线契约：`check-wiring.ps1` 新增 `credentials-resolve`（`credentials::keys_for(` ≥3 文件）、`credentials-write`（`credentials::save_keys(` ≥3 文件）、`credentials-sync`（`credentials::sync_after_upsert(` ≥2 文件）。
- 回归：`cargo test -p sinocode-core --lib credentials` 8 passed（新增 `adopt_plaintext_moves_legacy_keys_into_credentials_file`、`sync_after_upsert_clears_credentials_when_plaintext_key_cleared`、`sync_after_upsert_moves_renamed_credential_entry`；`insecure_permissions_are_refused` 为 `cfg(unix)`）。

### #14 LSP 代码导航工具（已实施）

落点：`crates/sinocode-tools/src/lsp.rs`（新，895 行）、`registry/mod.rs`（延迟池注册）、`executor/format_helpers.rs`（分派）、`types.rs`（`ToolContext::lsp`）、`crates/sinocode-core/src/config.rs`（`[lsp]` 段）、五处生产入口注入。

- 客户端：手写 LSP `Content-Length` framing 的 stdio JSON-RPC，**不新增 crate 依赖**（复用既有 tokio / serde_json / `process_tree`）。`spawn_with_process_tree` 起语言服务器 → `initialize` → `initialized` → 单次请求 → `shutdown`/`exit`，收尾 `terminate_tree()`；`workspace/configuration` 请求回 null 数组，避免服务端卡在拉配置上。
- 单工具四操作：`operation` ∈ `goToDefinition` / `findReferences` / `goToImplementation` / `hover`（另有短别名），参数 `file_path` / `line` / `column`（1-based，UTF-16 列）+ 可选 `language`；`select_server` 按 language → 扩展名 → 唯一服务器三级匹配。
- 双限与错误码：位置结果去重后 `MAX_LOCATIONS=100`（总数按唯一位置计，截断时附「已截断」提示），最终文本再过 `truncate_output_smart`（`maxResultChars`）；`LSP_UNAVAILABLE`（未启用/未配置服务器/程序不存在）、`TIMEOUT`（默认 30s，`kill` 句柄调 `terminate_tree()`）、`EXECUTION_FAILED`、`INVALID_ARGS`、`NOT_FOUND`、`CANCELLED`。服务端 stderr 由 `drain_stderr` 保留尾部 20 行拼进错误信息。
- 默认关闭：`LspConfig::default()` = `enabled=false, timeout_secs=30, servers=[]`；`ToolContext::lsp` 带 `#[serde(default)]` + `Default`，95 处既有构造点靠默认值兜底，旧客户端字节不变。
- 接线：`register_builtin_tools` → `register_lsp_tool()`（`ToolCategory::CodeAnalysis`、`RiskLevel::Low`、60s 超时、可并行），`"lsp"` 按名升序插入 `DEFERRED_BUILTIN_TOOLS`（不占 Tier1 前缀）；`format_helpers.rs` 的 `match tool_name` 分派到 `crate::lsp::execute_lsp`；`runtime.rs` / `provider_factory.rs` / `headless.rs` / `server/main.rs` / `gui/state.rs` 五处注入 `config.lsp`。
- 接线契约：`check-wiring.ps1` 新增 `lsp-tool-dispatch`、`lsp-tool-registry`、`lsp-config-wiring`（≥3 文件）、`lsp-config-wiring-host`（≥2 文件）。
- 回归：`cargo test -p sinocode-tools --lib lsp` 8 passed（URI 往返、去重截断、hover 两种形态、服务器选择三级、操作别名）；`cargo test -p sinocode-tools --lib registry` 48 passed（含工具清单冻结与延迟池字节稳定性）。


