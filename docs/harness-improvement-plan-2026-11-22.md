# SinoCode harness 能力提升计划（第二轮源码复查）

日期：2026-11-22
范围：基于已克隆到本机的三个公开仓库源码，对照 SinoCode 当前磁盘代码，找出**确实欠缺或只做了一半**的能力，形成可实施计划。本轮不改生产代码。

## 0. 复查依据与工作边界

### 0.1 上游源码版本

| 仓库 | 本地 commit | 重点读取内容 |
|---|---|---|
| `trl` | `ba6fb01` | `examples/async_grpo_harbor/{README.md,async_grpo_harbor.py,launcher.py}`、`trl/experimental/async_grpo/openenv_harness.py`、相关测试 |
| `safeagents` | `dcf38e0` | `README.md`、`docs/{commands.md,journal.md}`、`src/safeagents/{guard.py,scan.py,policy.py,selfprotect.py,journal.py,judge.py,scrub.py}` |
| `openenv` | `1f9a763` | `docs/source/environments/harbor.md`、`rfcs/006`、`src/openenv/core/harness/{training.py,rollout.py,capture/*}`、`envs/harbor_env/*` |

### 0.2 本项目已有但未提交的前置改动

同事审查已在本轮之前修改了 8 个文件（`git status --short` 可见）：

- `/capture` 补入自动补全与帮助，并新增 `deny_stats` 消费；
- host provenance 判定拆成可测试的纯逻辑，并注入沙箱 `allowed_domains`；
- 主循环与子代理路径都改为**跨 chunk 累积** token id，`TokenCapture::merge_chunk` + 两条落盘路径；
- 新增跨 chunk、子代理路径、白名单注入的回归测试；
- `check-wiring.ps1` 提高接线契约门槛（3 个文件）。

这些修复正是上一轮实现的真实缺陷，本计划把它们视为**已具备能力/前置基线**，不重复列为缺口，也不在本轮改动这些文件。

## 1. 已经具备、不再重复实施的能力

| 能力 | 本项目证据 | 结论 |
|---|---|---|
| 正确性门控工具效率分 | `crates/sinocode-core/src/harness_intel.rs::gated_efficiency_contribution`；`memory_accessors.rs::session_stats`；`crates/sinocode-evals/src/metrics.rs::compute_metrics` | 已落地，且 evals JSONL 重放一致 |
| host provenance 只读观测 | `crates/sinocode-core/src/agent/hooks_sandbox.rs::observe_host_provenance`；剔除 assistant 轮，注入白名单 | 已落地（默认只告警） |
| 审计拒绝统计与生产消费 | `crates/sinocode-sandbox/src/audit.rs::deny_stats`；`guard.rs::query_deny_stats`；CLI `/capture` | 已闭环 |
| OpenAI SSE 引擎原生 token 捕获 | `crates/sinocode-models/src/provider/openai.rs::capture_engine_token_ids`；`stream_inference.rs` 与 `run_single.rs` 两条落盘路径 | 已落地，但只到“计数落盘”为止（见 G1） |
| extra_body / LoRA 参数透传 | `config.rs::extra_body` → `extra_body_json` → `openai.rs::build_request_body` | 已落地，但仅 OpenAI 流式/请求构造路径 |
| 接线门禁 | `scripts/check-wiring.ps1` 69 条契约 | 已落地 |

## 2. 确定性缺口矩阵

| ID | 上游机制与证据 | 本项目现状证据 | 影响 | 优先级 |
|---|---|---|---|---|
| G1 | OpenEnv `TrainingTrace` / `TrainingTurn` 要求 `prompt_token_ids`、`completion_token_ids`、`per_token_logps`、`loss_mask`、`node_id`、`request/response/metadata`（`openenv/src/openenv/core/harness/training.py:11-48`） | `trajectory.rs:50-59` 的 `TokenCapture` 事件只落盘 `prompt_token_count` / `completion_token_count` / `prompt_tokens` / `completion_tokens` / `warnings`；`rg "loss_mask" crates` 只命中注释 | **当前捕获数据不可用于训练**：token id/logprob 在内存里被丢弃，落盘只剩计数 | P0 |
| G2 | OpenEnv `validate_training_turn`：`loss_mask` 长度必须等于 prompt+completion、prompt 段必须全 0、只能是 0/1（`capture/validate.py:146-170`）；TRL README 明确 mask 覆盖 prompt+completion | `TokenCapture::validate` 只检查 id/logprob 长度与缺失，无 mask 构造与校验 | 无法表达“哪些 completion token 参与 loss”，也无法正确处理被拒绝/截断的 logprob | P0 |
| G3 | OpenEnv 启动时探测 T=1/T=2 的 top-2 logprob gap，区分 `processed_logprobs` 与 `raw_logprobs`；raw 降级为 EVAL（`docs/source/environments/harbor.md:240-266`） | 本项目无探测；`extra_body` 只透传参数，不验证服务端 logprob 模式 | raw logprob 会“看起来 fully trainable”，训练重要性比错误，且失败无显式边界 | P0 |
| G4 | TRL `harbor_reward`：`env_reward=None` 为 unscorable，必须排除出 group baseline；超时保留 verifier 分数；group 内同 seed/同任务（`async_grpo_harbor.py:131-156`；`openenv_harness.py:223-260`） | `EvalMetrics` 只有 `success: bool` / `tool_error_rate` / `efficiency`，无 `score: Option<f64>`、无 unscored 状态、无 group/seed 概念 | 评分失败被当成 0 分，无法做 GRPO 式分组基线 | P0 |
| G5 | safeagents `scrub` 对轨迹中的凭据、邮箱、home、公网 IP 做掩码，且可 CI gate（`README.md` Publishing trajectories；`docs/commands.md:39-42`） | 本项目只有 `secrets_scan` 用于工具参数/编辑文件告警；无轨迹脱敏导出命令 | 完整 token 捕获一旦导出即存在泄露风险，不能直接沉淀数据集 | P0 |
| G6 | TRL rollout worker：有界并发、连续失败熔断+指数退避、会话关闭清理、每任务 agent timeout（默认 300s）、capture 失败与 transport 失败区分（`openenv_harness.py:180-200,223-330`） | `crates/sinocode-evals/src/runner.rs:139-145` 的 `run_suite` 串行 `for` 循环；无 case 级 timeout、无熔断/退避、无 group 并发 | 无法做批量 rollout；单个坏 provider 会拖垮整轮 | P1 |
| G7 | Harbor 数据管线：5.9 万环境 → 1127 候选 → 858 验证 → 442 打分 → 171 有效任务；OpenEnv 验证文档强调 verifier 确定性、oracle replay、canary、leakage（`docs/plans/hub-environment-validation-pipeline.md`） | `rg "curat\|dedup\|flak\|leakage\|canary\|verifier" crates/sinocode-evals` 无命中 | 任务集无准入与复筛，效率分提升可能来自坏任务/泄漏题 | P1 |
| G8 | safeagents journal 记录 `verdict/passed/flagged/blocked/suspicious`、`signals`、`judge`、`tool/arguments/model/task`，0600 权限（`docs/journal.md`）；判定链为 request-only → atif-scan severity → judge（只能加 block） | `AuditEntry`（`sandbox/audit.rs:50-68`）只有 operation/target/risk/result/details；`secrets_scan` 是点状检查，无 severity 规则目录、allowance 语义、judge 接口 | 看不到“为什么拦”，无法回放/调阈值、无法评估误报 | P1 |
| G9 | safeagents self-protection 保护代理自身控制面：停止/降级代理、改 journal、改 base URL 环境变量、改 harness settings、写 allowance（`selfprotect.py:15-83`） | 本项目有 `protected_files` 与工作区信任，但无针对 guard/审计/轨迹/配置/base URL 控制面的专门保护 | 模型可通过工具调用削弱或绕过观测与拦截层 | P1 |
| G10 | safeagents request-only checks 对未声明工具与“无来源 host”直接阻断，且剔除模型自身轮次；支持 `--allow-host` 子域 | 本项目 provenance 默认 `warn!` 不阻断（`hooks_sandbox.rs`），只处理当前 host 字符串，不做重定向链/IP/端口规范化 | 合法场景误报已由白名单修复，但恶意场景仍只记录不拦截；重定向可绕过 | P1 |
| G11 | OpenEnv 通过代理在 HTTP 层捕获，覆盖任意 harness；TRL 消费的是 trainer 无关数据 | 只有 `openai.rs::capture_engine_token_ids`；其他 provider 全为 `None`（`anthropic.rs`、`bedrock.rs`、`gemini.rs`、`wenxin.rs`、`router.rs`）；OpenAI 非流式 `ChatResponse` 无 token 字段 | 非 OpenAI/非流式/托管 provider 全部 EVAL-only 且无显式降级标记 | P2 |
| G12 | TRL LoRA 配置含 rank/alpha/target modules、合并权重、模型版本随 weight sync 更新（`async_grpo_harbor.py:196-199,279-286`；`openenv_harness.py:218-223`） | 本项目只有 `extra_body` 原样透传；`rg "lora|gguf|merge weights|adapter registry" crates` 只命中注释/测试字符串 | 无法记录“这次 rollout 用的哪个 adapter”，无法做跨 profile A/B 与合并实验 | P2 |
| G13 | safeagents 有实时 verdict 直方图、journal 查询、sink；OpenEnv UI 提供 training trace / capture audit 下载 | `/capture` 只是 `slash/mod.rs` 中的 ad-hoc 字符串分支，未进入 `core/slash_commands.rs::SlashCommand`；GUI/server 无消费；无 JSON/MD 导出；`DEFAULT_TOOL_BUDGET` 硬编码 15 | 观测结果不可跨会话聚合、不可导出、GUI 不可见；命令源不一致 | P2 |

## 2.1 四仓深度复查补充结论

四个并行源码审查代理的结论进一步细化了上述矩阵，以下为必须纳入实施的补充项：

| 来源 | 补充缺口 | 实施含义 |
|---|---|---|
| OpenEnv RFC 006 / capture | `loss_mask` 覆盖 `prompt_token_ids + completion_token_ids`，prompt 段全 0；completion 段可部分 0（工具结果/环境输出、logprob 被拒）；无 logprob 时保留 token 但 mask=0，logprob 填 0.0 | T2 不能只做长度对齐，必须实现 `build_loss_mask` 与 `validate_training_turn` 的不变量 |
| OpenEnv `upstream.py::_pairing_mismatch` | `token_id:N` 哨兵需逐位置核对 token 与 logprob 通道；不一致时丢弃该 turn 的 logprob 但保留 id 作 context | `capture_engine_token_ids` 增加配对检查，产生结构化 warning，而不是只看长度 |
| OpenEnv `graph.py` | 多轮调用需按 `prompt_ids + sampled_ids` 最长前缀建图，识别尝试/重试/子 agent/压缩分支，`discarded_nodes()` 标记未继续分支 | P0 增加 `rollout_graph` 基础结构（node_id/parent_id/prefix/role/discarded），先支持线性链再扩展 fork |
| OpenEnv `contract.py::measure_retokenization_skew` | 若任何路径用 `apply_chat_template` 重渲染 prompt，需量一次 exact-match；本项目不重分词，仅需诊断脚本兜底 | 加入诊断命令，不作为热路径 |
| TRL `async_grpo_trainer.py` | group 层 `None→NaN`、全 NaN 丢弃、零方差组丢弃、优势归一化；连续不可评分熔断（默认 10×并发次数）+ 指数退避；版本化 adapter 原子发布 `{name}-v{N}` | E1/E2 与 A1 必须包含这些语义，否则只是“像 RL”的统计，不可与 TRL 对齐 |
| TRL `launcher.py` | 三进程 supervisor、健康检查失败重启、串行 warm-up；HF sandbox tar ownership 补丁导致 reward 全 None | 作为长程可选，不纳入本轮 P0 实现；写入风险清单 |
| safeagents `selfprotect.py` | 自我保护必须早于规则扫描，且不可被插件 allowance 豁免；对原始参数与 JSON 解码后文本双检 | S3 顺序与不可豁免语义写死在判定链中 |
| safeagents `policy.py` | 未声明工具检测是 request-only 检查，独立于沙箱注册表；裸 IP 只在外联行计数，URL host 全文本计数；子域匹配 | S4 补齐 declared tools 与更细的 host 规范化 |
| safeagents `journal.py` / `sinks.py` | journal 只记非 passed 调用，0600/0700 权限；sink 用有界队列、单 in-flight、250ms 软超时、不打印 payload | S1 与 A3 的审计出口按此设计，避免阻塞响应路径与二次泄露 |
| safeagents `scrub.py` | 凭据/邮箱/home/公网 IP 五类脱敏，跨字符串传播，二次扫描确认 | T5 的验收以“二次扫描无残留”为准 |
| SinoCode 代码审计 | `is_trainable()` 目前零生产消费；`with_efficiency()` 零生产调用；evals 效率分用 `ended_done` 而非断言成功，且不影响 case 通过判定 | P0 导出前调用 `is_trainable()`；B5 修正效率分成功信号与门控位置 |

## 3. 提升计划

### P0 · 训练数据闭环（最高优先，G1–G5）

**目标**：把“只证明能看到 token id”升级为“导出的轨迹本身可被 TRL 消费”。

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| T1 完整 trace 落盘 | `harness_intel.rs`、`trajectory.rs`、新增 `crates/sinocode-core/src/trace.rs`（或同 crate 模块） | 侧车文件 `trace/<session>.jsonl`，不污染现有 `trajectory/*.jsonl` 字节；含 `node_id`、`prompt_token_ids`、`completion_token_ids`、`per_token_logps`、`loss_mask`、`request/response/metadata`；默认 `counts`，`full` 需显式配置 | 旧轨迹兼容；full 模式 roundtrip 后 ids/logps/mask 完全一致 |
| T2 loss_mask 构造与校验 | `harness_intel.rs` | `build_loss_mask(prompt_len, completion_len, usable_positions)`；prompt 全 0；completion 支持部分 0；长度不等/非法值/训练 prompt 为 fatal；沿用 `validate()` 的 warning 语义但不静默丢数据 | 对齐 OpenEnv `validate_training_turn` 的 4 类错误；含截断/部分 logprob 用例 |
| T3 logprob 模式探测 | `sinocode-models` provider 启动/健康检查路径 | 两次探测请求 T=1.0/2.0，比较 top-2 logprob gap；`processed` / `raw` / `unknown` 三态；raw 自动降级 EVAL 并写 warning；允许显式 override | 模拟 raw 与 processed 响应各一例；raw 不得生成 trainable trace |
| T4 reward 与 unscored 语义、导出 | `sinocode-evals::{metrics,runner}`、新增 exporter | `CaseOutcome.score: Option<f64>`；`None=unscored`，与 `success=false` 分离；保留 group_id/task_id/seed；导出 TRL 可读 JSONL（turn 级 + reward 镜像） | 导出文件被本仓 validator 接受；unscored 不被计入成功率/效率分基线；JSONL 重放一致 |
| T5 轨迹脱敏 | 复用 `sinocode-core::secrets_scan`，新增 `sinocode-cli` 导出子命令 | 凭据/邮箱/home/公网 IP 五类掩码，跨字符串传播；二次扫描无残留；输出目录权限收紧；发现敏感信息时默认拒绝导出，需 `--force-redacted` | 含 `OPENAI_API_KEY=sk-...` 的样例轨迹导出后不含原值；CI gate 可用 |
| T6 trace 一致性与分支图 | `capture_engine_token_ids`、`harness_intel.rs` | `token_id:N` 哨兵逐位置配对；不一致时保留 id、丢弃 logprob 并标 warning；按 prompt 前缀建 rollout graph，支持 `discarded_nodes()` | 注入错位哨兵时不产生错误 logprob；分支轨迹可导出节点与父子关系 |
| T7 trainable 门控生产消费 | 导出器与 `/capture` | 导出前必须调用 `is_trainable()`；trainable 与 eval-only 显式区分；`with_efficiency()` 若保留则必须接入生产，否则删除 | 非 trainable 样本不会产生训练导出；接线门禁覆盖 |

### P1 · 安全硬化（G6–G10）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| S1 结构化安全 journal | `sinocode-sandbox` 新模块 + guard API | verdict（passed/suspicious/flagged/blocked）、signals、judge、tool、arguments、task、model、session；与现有 audit 并行；写入前脱敏；文件权限收紧 | blocked/suspicious 均可按 session 查询并复现；/capture 展示摘要 |
| S2 规则目录与判定链 | `harness_intel` 或新 `sinocode-guard` crate | severity 四档；request-only → 规则扫描 → 可选 judge；仅 judge 只能增加 block；allowance 只能豁免规则，不能豁免 self-protection；默认 log-only，配置可切 enforce | 误报样例（白名单 host、用户明确授权）不 block；高危样例 block；judge error 默认 fail-open 且记录 |
| S3 自我保护 | `hooks_sandbox.rs` + 权限规则 | 保护 guard/audit/trace/config/provider base URL 环境变量与设置文件；对原始参数与 JSON 解码后文本都匹配；插件不可豁免 | 模拟“改配置关闭 guard”“删审计”“重定向 base URL”均被拦截/告警 |
| S4 provenance 强化 | `harness_intel.rs`、`hooks_sandbox.rs` | 保留现有白名单注入；新增 enforce 模式、重定向链、host 规范化（子域/端口/IP）；只把用户与系统轮作为来源 | 白名单仍不误报；`attacker.xyz` 在 enforce 下阻断；重定向到无来源 host 被识别 |
| S5 未声明工具与 judge | `guard.rs`、`hooks_sandbox.rs` | request-only 检查工具名是否在本轮请求声明集合中；judge 只允许增加 block；fail-open/ fail-closed 可配置；sink 有界队列+单 in-flight+250ms 软超时 | 未声明工具在 enforce 下拦截；judge error 不解除 block；sink 不阻塞工具执行 |

### P2 · 评测与 rollout 工程（G6、G7）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| E1 有界并发与熔断 | `sinocode-evals/src/runner.rs` | `Semaphore` 限并发；case 级 timeout；连续失败阈值+指数退避；停止时清理在途任务 | 单 case 超时不影响其他 case；坏 provider 达阈值后快速失败 |
| E2 group 采样语义 | `runner.rs`、`metrics.rs` | `group_id` + `n_generations` + 同 task seed；`Option<f64>` 的 `None→NaN`、全 NaN 组丢弃、零方差组丢弃、优势归一化；unscored 与失败分离；capture 校验失败（成功 rollout）视为致命，transport 失败视为 unscored | 与 TRL `harbor_reward` / `async_grpo_trainer` 的同组语义一致 |
| E3 细粒度指标 | `metrics.rs`、`transcript.rs` | 按工具名统计调用/失败/延迟；`tool_budget` 从配置读取，替换硬编码 15；预算耗尽告警 | 报告可读出哪个工具吃预算；效率分门控不变 |
| E4 任务准入与复筛 | `sinocode-evals` 新子命令 | schema 校验、verifier 确定性、N 次重复抗抖动、去重/泄漏检查、canary 任务、成本预估，产出 report artifacts | 至少一套样例任务跑通并可解释为何入选/落选 |

### P3 · Adapter 与产品化（G11–G13）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| A1 adapter profile | `config.rs`、`openai.rs`、trace metadata | 命名 profile：lora name/rank/alpha/target/merge weights；由 profile 生成 `extra_body`；每次调用记录 adapter 版本与模型版本；采用 `{name}-v{N}` 原子发布，避免 rollout 读到半更新 adapter | 切换 profile 后请求体正确；trace 可区分 adapter A/B；版本发布原子可回退 |
| A2 provider 覆盖与降级 | `types.rs`、各 provider | 非流式 OpenAI 也提取 token 字段；其他 provider 明确写入 `capture_level=text` + warning，不伪造 token id | 托管 provider 不产生假的 trainable 事件 |
| A3 命令与 UI 消费 | `slash_commands.rs`、`commands.rs`、CLI trace 子命令、GUI | `/capture` 进入核心命令源；新增 `sinocode trace report/export` 支持 JSON/MD；GUI 展示捕获与拦截统计；补接线契约 | CLI/GUI 看到同一数据；无零引用死代码 |

## 4. 实施顺序与风险控制

1. **建议顺序**：P0 → P1 → P2 → P3。P2 依赖 P0 的 score/trace 语义；P3 A1 依赖 P0 的 trace metadata。
2. **同事审查改动**：实施前先确认其 8 个文件如何处理（接受/驳回）。若接受，本计划直接在其之上叠加；若驳回，需把跨 chunk 累积与 deny_stats 消费重新纳入 P0/P1。
3. **隐私风险**：full trace 默认关闭；导出必须先脱敏；文件权限与日志路径纳入测试。
4. **兼容性风险**：新增 trace 侧车文件而非改现有 trajectory schema；旧 JSONL 继续可读。
5. **误报风险**：安全规则默认 log-only；enforce 模式显式开启；保留 allowance 与白名单。
6. **门禁**：每阶段均跑 `cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`check-wiring.ps1`、`cargo metadata --locked`，GUI 侧 typecheck/vitest/e2e；新增接线契约防止死代码。

## 5. 待用户确认的决策点

1. 实施范围：全量 P0–P3，还是先做 P0/P0+P1？
2. full token trace 是否默认关闭（建议：默认关闭，按 provider 显式开启）。
3. provenance 是否保持默认只告警（建议：保持，enforce 由用户显式开启）。
4. 是否本阶段就做 adapter 注册表与 GUI 面板，还是等 P0 trace 落地后再评估。

## 6. 实施状态（2026-11-22 第二轮）

决策确认：全量 P0–P3；full token trace **默认关闭**（按 provider 显式开 `return_token_ids`）；
provenance/安全判定 **默认只告警**（`security_mode = "log_only"`，enforce 显式开）。

### 已完成并有生产调用点

| 任务 | 落点 | 验收证据 |
| --- | --- | --- |
| T1 完整 trace 落盘 | `core/harness_intel.rs`、`core/trace.rs` | 23 个 `harness_intel` 单测（含 `training_trace_sidecar_roundtrip`） |
| T2 loss_mask | `build_loss_mask` / `validate_training_turn` | prompt 段全 0、长度/取值/错位四类错误各有断言 |
| T3 logprob 模式探测 | `models/provider/openai.rs` | `logprob_mode_probe_distinguishes_processed_from_raw`、`capture_drops_logprobs_on_token_sentinel_mismatch` |
| T4 reward / unscored | `TrainingTurn.reward: Option<f64>`、导出写 `null` | `export_writes_redacted_jsonl_and_keeps_unscored_reward_null` |
| T5 轨迹脱敏 | `evals/export.rs` | `scrub_value_replaces_secrets_and_pii` + 残留二次扫描 |
| T6 trace 一致性 | `validate_training_trace`（版本/唯一/逐条） | `build_training_trace_checks_uniqueness_and_reward_length` |
| T7 trainable 门控 | 两条推理路径落盘前 `is_trainable()` | 接线契约 `training-trace-trainable-gate` |
| CLI 入口 | `sinocode trace export/show/status` | 接线契约 `training-trace-export` |
| P1 安全判定链 | `sandbox/security.rs` + `core/agent/security_gate.rs` | 7 + 5 个单测；接线契约 `security-gate-wired` |
| P2 报告渲染 | `evals/metrics.rs` | `report_renders_unscored_count_and_tool_breakdown` |
| 文档 | `docs/training-trace.md`、`CHANGELOG.md` | — |

### 第二轮续做（同日，P2/P3）

| 任务 | 落点 | 验收证据 |
| --- | --- | --- |
| E2 组采样语义 | `core/harness_intel.rs::group_advantages`、`evals/runner.rs` | 5 个优势单测（归一化/N 全空/零方差/单样本/浮点噪声）+ 4 个 runner 归组单测 |
| E4 任务准入 | `evals/admission.rs` + runner 闸门 | 6 个单测；默认关闭，`SINOCODE_EVAL_ADMISSION=1` 生效 |
| E4 复筛 | `admission::screen_scores` + 报告渲染 | `report_renders_group_screening_verdict` |
| A1 adapter profile | `config.rs`、`provider/transport.rs`、两条推理路径 | 3 个配置单测（展开/覆盖/缺省版本）+ 接线契约 `adapter-profile-wired` |
| E4 成本预估 | `admission::estimate_cost` + runner 开跑前日志 | 4 个单测（世代累乘/0 归一/接受过滤迭代器/空集）；接线契约 `eval-cost-estimate-wired` |
| A2 非流式捕获 | `models::types::ResponseCapture`、`openai.rs` 非流式解析、`trajectory::settle_token_capture` | 3 个 `harness_intel` 单测（并入/空捕获降级/只有 id）+ 3 个 `types` 单测（缺字段兼容/空值不序列化/往返）；接线契约 `nstream-capture-parsed`、`nstream-capture-wired` |
| E4 canary 冒烟集 | `evals/canary.rs` + CLI `sinocode eval canary` | 5 个单测（全过/运行级错误优先/断言失败/零用例不算通过/套件 id 与准入）；实测 `3/3 通过，337ms`；接线契约 `eval-canary-wired` |
| P3 安全观测消费 | `agent::observe_journal` + GUI `get_security_summary` + 仪表盘卡片 | 2 个 core 单测（三档计数与不泄露原文 / limit 只截断明细） + 3 个前端单测；接线契约 `security-journal-observed` |
| 报告细化 | `evals/metrics.rs` | `report_renders_unscored_count_and_tool_breakdown` |
| logprob 占位值过滤 | `openai.rs::capture_engine_token_ids` + `TokenCapture::validate` + `validate_training_turn` | 4 个单测（丢弃占位/全占位只留 id/对齐但含占位仍不可训练/存量脏样本导出被拒）；接线契约 `logprob-sentinel-blocked` |

### 复检中发现的既有缺陷（非本轮计划内）

| 缺陷 | 为什么算缺陷 | 修复 |
| --- | --- | --- |
| `-9999.0` 被当成真实 logprob | 官方 OpenAI 用该值表示「top-20 之外，logprob 不可用」。此前直接 `as_f64()` 收下，长度对齐、类型正确、`validate` 不报错，训练侧会把它当真实信号做重要性采样——正是 RFC 006 说的「格式完美但语义错误」 | 解析层跳过该位置 + 记 `logprob_unavailable_sentinel`；`validate` 再加一道取值兜底（覆盖非流式/其他 provider/存量数据）。不用 NaN 或 `-inf` 占位：前者污染统计，后者是合法的极端值 |

**一处与 TRL 的有意差异**：零方差组 TRL 会算出全员 0 的优势继续训练；本实现判定
「全 0 优势对策略梯度没有贡献」，直接丢弃并 warn，避免烧 rollout 预算还把无效组
记成"学到了东西"。差异已写进 `group_advantages` 的文档注释。

### 仍未做（下一轮）

| 项 | 为什么延后 |
| --- | --- |
| 其他托管 provider 的 token 级捕获 | 链路已通（`ChatResponse.capture` + `absorb_response`），但 Anthropic / Gemini / Bedrock / 文心的响应体里**没有 token id**，无从解析。硬凑只能靠本地重分词，而 RFC 006 明确禁止（会产出与引擎不一致的假样本）。因此保持 `CaptureLevel::Text` 降级，不伪造 |
