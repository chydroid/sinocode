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

## 3. 提升计划

### P0 · 训练数据闭环（最高优先，G1–G5）

**目标**：把“只证明能看到 token id”升级为“导出的轨迹本身可被 TRL 消费”。

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| T1 完整 trace 落盘 | `harness_intel.rs`、`trajectory.rs`、新增 `crates/sinocode-core/src/trace.rs`（或同 crate 模块） | 侧车文件 `trace/<session>.jsonl`，不污染现有 `trajectory/*.jsonl` 字节；含 `node_id`、`prompt_token_ids`、`completion_token_ids`、`per_token_logps`、`loss_mask`、`request/response/metadata`；默认 `counts`，`full` 需显式配置 | 旧轨迹兼容；full 模式 roundtrip 后 ids/logps/mask 完全一致 |
| T2 loss_mask 构造与校验 | `harness_intel.rs` | `build_loss_mask(prompt_len, completion_len, usable_positions)`；prompt 全 0；completion 支持部分 0；长度不等/非法值/训练 prompt 为 fatal；沿用 `validate()` 的 warning 语义但不静默丢数据 | 对齐 OpenEnv `validate_training_turn` 的 4 类错误；含截断/部分 logprob 用例 |
| T3 logprob 模式探测 | `sinocode-models` provider 启动/健康检查路径 | 两次探测请求 T=1.0/2.0，比较 top-2 logprob gap；`processed` / `raw` / `unknown` 三态；raw 自动降级 EVAL 并写 warning；允许显式 override | 模拟 raw 与 processed 响应各一例；raw 不得生成 trainable trace |
| T4 reward 与 unscored 语义、导出 | `sinocode-evals::{metrics,runner}`、新增 exporter | `CaseOutcome.score: Option<f64>`；`None=unscored`，与 `success=false` 分离；保留 group_id/task_id/seed；导出 TRL 可读 JSONL（turn 级 + reward 镜像） | 导出文件被本仓 validator 接受；unscored 不被计入成功率/效率分基线；JSONL 重放一致 |
| T5 轨迹脱敏 | 复用 `sinocode-core::secrets_scan`，新增 `sinocode-cli` 导出子命令 | 凭据/邮箱/home/公网 IP 掩码；输出目录权限收紧；发现敏感信息时默认拒绝导出，需 `--force-redacted` | 含 `OPENAI_API_KEY=sk-...` 的样例轨迹导出后不含原值；CI gate 可用 |

### P1 · 安全硬化（G6–G10）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| S1 结构化安全 journal | `sinocode-sandbox` 新模块 + guard API | verdict（passed/suspicious/flagged/blocked）、signals、judge、tool、arguments、task、model、session；与现有 audit 并行；写入前脱敏；文件权限收紧 | blocked/suspicious 均可按 session 查询并复现；/capture 展示摘要 |
| S2 规则目录与判定链 | `harness_intel` 或新 `sinocode-guard` crate | severity 四档；request-only → 规则扫描 → 可选 judge；仅 judge 只能增加 block；allowance 只能豁免规则，不能豁免 self-protection；默认 log-only，配置可切 enforce | 误报样例（白名单 host、用户明确授权）不 block；高危样例 block；judge error 默认 fail-open 且记录 |
| S3 自我保护 | `hooks_sandbox.rs` + 权限规则 | 保护 guard/audit/trace/config/provider base URL 环境变量与设置文件；对原始参数与 JSON 解码后文本都匹配；插件不可豁免 | 模拟“改配置关闭 guard”“删审计”“重定向 base URL”均被拦截/告警 |
| S4 provenance 强化 | `harness_intel.rs`、`hooks_sandbox.rs` | 保留现有白名单注入；新增 enforce 模式、重定向链、host 规范化（子域/端口/IP）；只把用户与系统轮作为来源 | 白名单仍不误报；`attacker.xyz` 在 enforce 下阻断；重定向到无来源 host 被识别 |

### P2 · 评测与 rollout 工程（G6、G7）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| E1 有界并发与熔断 | `sinocode-evals/src/runner.rs` | `Semaphore` 限并发；case 级 timeout；连续失败阈值+指数退避；停止时清理在途任务 | 单 case 超时不影响其他 case；坏 provider 达阈值后快速失败 |
| E2 group 采样语义 | `runner.rs`、`metrics.rs` | `group_id` + `n_generations` + 同 task seed；unscored 与失败分离；capture 校验失败（成功 rollout）视为致命，transport 失败视为 unscored | 与 TRL `harbor_reward` 的同组语义一致 |
| E3 细粒度指标 | `metrics.rs`、`transcript.rs` | 按工具名统计调用/失败/延迟；`tool_budget` 从配置读取，替换硬编码 15；预算耗尽告警 | 报告可读出哪个工具吃预算；效率分门控不变 |
| E4 任务准入与复筛 | `sinocode-evals` 新子命令 | schema 校验、verifier 确定性、N 次重复抗抖动、去重/泄漏检查、canary 任务、成本预估，产出 report artifacts | 至少一套样例任务跑通并可解释为何入选/落选 |

### P3 · Adapter 与产品化（G11–G13）

| 任务 | 落点 | 关键设计 | 验收 |
|---|---|---|---|
| A1 adapter profile | `config.rs`、`openai.rs`、trace metadata | 命名 profile：lora name/rank/alpha/target/merge weights；由 profile 生成 `extra_body`；每次调用记录 adapter 版本与模型版本 | 切换 profile 后请求体正确；trace 可区分 adapter A/B |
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
