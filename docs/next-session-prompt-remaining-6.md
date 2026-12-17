# 新会话提示词：继续推进 DSH 对标剩余 6 项

> 用法：把本文件**全文**作为新会话第一条消息发送。仓库根：`D:/develop/sinocode`（Rust workspace）。

---

你在仓库 `D:/develop/sinocode` 继续一项已开工的工程：对照参考项目 DSH
（`D:/develop/sinocode-ref/deepseek-harness`，TypeScript monorepo）得出的 16 项改进计划，
**#1–#10 已实施、验证并提交**，现在只剩 6 项。

## 0. 开工前必读

- 计划与全部证据：`docs/dsh-improvement-plan-2026-12-16.md`（提交 `1ecf8e2d`）。里面每项都有
  DSH 文件:行 与 SinoCode 文件:行/grep 空结果 的双侧证据、批次表、排除项，以及 #1–#10 实施记录。
- 当前 HEAD = `1ecf8e2d`，工作树干净。最近 10 个提交就是 #1–#10：
  `ae18b854`(#1) `1f07013b`(#4) `52ef45b1`(#2) `e99ede60`(#5) `bbd861ca`(#3)
  `035b1a0f`(#8) `6295d915`(#6) `d9c18525`(#10) `59fd60bc`(#7) `e3982dc7`(#9)。
- **第一步先跑 `pwsh ./scripts/preflight.ps1`**：这 10 个提交只做过 Windows 侧 clippy，
  Linux cfg（`cfg(not(windows))` 分支）还没被编译过；有红先修，再开工。
- 仓库规则以 `SINOCODE.md` 为准：分层验证顺序、接线契约、文件 ≤9000 行、
  提交只 `git add <本次文件>`（禁 `git add -A`）、禁 `git reset --hard` / `stash` / `--no-verify`。
- 通用红线：不改既有截断阈值与措辞；新工具进延迟池（不增加 Tier1 prompt 前缀字节）；
  不削弱沙箱/审批/审计；默认关闭的新能力必须保证旧客户端字节行为不变。

剩余 6 项，建议按此顺序做（风险由低到高）：

| 顺序 | 项 | 规模 |
|---|---|---|
| 1 | #15 持久化格式指纹门禁 | 小 |
| 2 | #16 重放金样加深 | 中 |
| 3 | #11 消息级反馈 | 中 |
| 4 | #12 配置 JSON Schema 导出 | 中 |
| 5 | #13 独立凭证存储 + .env 分层 | 中大（先出设计） |
| 6 | #14 LSP 代码导航工具 | 大（先出设计） |

---

## 1. #15 持久化格式指纹门禁

**现状（已核实）**
- `crates/sinocode-core/src/trajectory.rs:24` `TRAJECTORY_SCHEMA_VERSION: u32 = 1`；
  记录外壳 `TrajectoryRecord { schema_version, seq, ts, #[serde(flatten)] event }`，
  `event` 是 `#[serde(tag = "kind", rename_all = "snake_case")]` 的 `TrajectoryEvent`（`:28`），
  变体：`RunStart` / `ModelUsage` / `TokenCapture` / `ToolCall` / `TurnComplete` / `RunEnd`。
- `crates/sinocode-core/src/harness_intel.rs:581` `TRAINING_TRACE_SCHEMA_VERSION`；
  `:611-614` `TrainingTrace { schema_version, .. }`。
- `crates/sinocode-core/src/usage_accounting.rs:39` `USAGE_SCHEMA_VERSION: i32 = 1`（SQLite `usage_state`，`:484-486`）。
- `crates/sinocode-core/src/session_store/mod.rs:2310` `SESSION_JSONL_VERSION: u32 = 2`；
  `SessionData` 在 `session_store/mod.rs:567`。
- 缺陷：有版本号、无类型指纹/清单/门禁，serde 字段漂移可静默通过。
- DSH 证据：`docs/persistence-catalog.md:14-18` + `persistence-schema.json`（本项目无对应文件）。

**要求**
1. 新增 `docs/persistence-schema.json`：每个持久化根类型的「路径 + schema_version 常量位置 +
   规范化样本 SHA-256」；同时新建 `docs/persistence-catalog.md` 说明清单用途与变更流程。
2. 新增 `crates/sinocode-core/tests/persistence_fingerprint.rs`：为每类根类型构造**确定性样本**
   （固定 ts / 路径 / id），序列化后取 SHA-256 与清单比对；不一致即失败，并在断言消息里提示
   「字段形状变更 → 递增对应 schema_version 并更新清单」。
3. 至少覆盖：会话 JSONL（`SessionData`）、`TrajectoryRecord`、`TrainingTrace`、
   `usage_accounting` 的 schema 常量、调度任务表（`scheduler.rs` 的 `ScheduledTask`，
   注意 #9 新增的 `last_delivery` / `delivery_history` 是 `skip_serializing_if`——无回执时
   不得写出新键，指纹必须固化这一语义）。
4. 清单刷新只能走显式开关（如 `SINOCODE_UPDATE_PERSISTENCE_FINGERPRINTS=1`），
   普通测试运行不得静默改写。
5. 接线：在 `scripts/check-wiring.ps1` 或 `check-docs.ps1` 增加「清单存在且被测试引用」契约。

**验证**：`cargo test -p sinocode-core --test persistence_fingerprint`、`pwsh ./scripts/check-docs.ps1`。

---

## 2. #16 重放金样加深

**现状（已核实）**
- 实现：`crates/sinocode-core/src/agent/tests/replay.rs`；`Observed` 结构在 `:250`；
  断言全是子串：`:514`、`:554`（`text.contains(&expected.contains)`）；`preview()` 在 `:592`；
  刷新入口在 `:600-612`（`system_prompt_contains` / `tool_names_contains` 人工维护）。
- 夹具：`crates/sinocode-core/tests/fixtures/replay/*.json` 共 7 个，`expect` 字段为
  `request_count` / `messages[{role, contains}]` / `tool_results[{tool_call_id, contains}]` /
  `system_prompt_contains` / `tool_names_contains`。
- DSH 证据：`docs/testing.md:14,17,55`（assembled request 全文快照 + 规范化 transcript +
  persisted-log 期望 + `workspace.expected/`）。

**要求**
1. 夹具新增可选 `messages_exact`（或等价 `text_exact`）字段：规范化后全文比对；
   规范化必须覆盖空白、绝对路径、临时目录、时间戳。旧 `contains` 字段保持兼容。
2. 新增至少 2 个场景夹具：工具失败重试、持久化轨迹（trajectory JSONL）期望；
   轨迹期望同样走规范化。
3. **不要**把既有 7 个夹具整体改成全文断言（会造成大面积金样漂移）；只新增场景。
4. 金样刷新沿用现有显式刷新入口，普通 CI 只比对。

**验证**：`cargo test -p sinocode-core --lib replay`；确认 `ci.yml` 的 keyless replay lane 仍绿。

---

## 3. #11 消息级反馈（评分/分类/备注，不进模型历史）

**现状（已核实）**
- DSH：`packages/feedback/message-feedback/README.md:12,37-47,54-58`。
- SinoCode：无消息级反馈（全仓 grep `thumbs` / `message_feedback` 空）；
  `TrajectoryEvent` 是封闭枚举（`trajectory.rs:28`），扩展成本低；
  消息稳定 id **只存在于会话持久化**（`SessionData`，
  `ChatMessage` 的 `Serialize` 有意不输出 id，见 `SINOCODE.md` §5）。

**要求**
1. `TrajectoryEvent` 新增 `MessageFeedback { message_id, rating, category?, note? }`；
   `TRAJECTORY_SCHEMA_VERSION` 递增到 2，旧行解析保持兼容（未知 kind 跳过）。
2. 存储落在会话侧：`SessionData.message_feedback: Vec<...>`，带
   `#[serde(default, skip_serializing_if = "Vec::is_empty")]`——无反馈时旧文件字节不变；
   按 `message_id` 覆盖写（一条消息只保留最新评价）。
3. 入口三条都要接：CLI `/feedback <message_id|last> <up|down> [note]`（`crates/sinocode-cli/src/slash/`）、
   RPC 请求 `message_feedback`（`rpc_mode.rs`，出站回 ack）、GUI `ChatPanel` 消息操作区 👍/👎。
4. 边界：反馈**绝不**进入 `messages` 历史 / provider 请求体；`message_id` 必须存在，未知 id 明确失败；
   rating 非法值拒绝。
5. 同步 `docs/rpc.md`（新增请求 + 事件），`check-wiring.ps1` 增加两条 needle
   （trajectory 写入点、RPC 分支）。

**验证**：core 单测（覆盖写、旧文件兼容、未知 kind 跳过）+ `cargo test -p sinocode-cli --bins`；
GUI 侧 `cd gui && npm run typecheck`。

---

## 4. #12 配置 JSON Schema 导出

**现状（已核实）**
- `crates/sinocode-core/src/config.rs:145` `SinoCodeConfig`；子结构 `AmbientSettings:196`、
  `GeneralConfig:220`、`MemoryConfig:368`、`ProviderEntry:400`、`AdapterProfile:522`、
  `SandboxConfig:688`、`ServerConfig:745`；开放式映射（`api_keys` / `tool_permissions`）在 `:989` 附近。
- 已有配置校验（`config.rs` 内 `validate`），但无机器可读 schema。
- DSH 证据：`apps/cli/src/dump-config-schema.ts:25-47`、`docs/config-catalog.md:1-8`。

**要求**
1. 新增子命令 `sinocode config schema`，输出 JSON Schema（draft 2020-12）；
   来源优先顺序：`schemars` 派生 > 手写 schema + 快照测试。若引入依赖，先说明编译增量。
2. schema 必须标注：哪些键支持环境变量覆盖、哪些是开放式映射、默认值。
3. 新建 `docs/config-catalog.md`（对齐 DSH 命名），README「文档」段补链接。
4. 快照测试：`config schema` 输出稳定（显式刷新开关，不在普通测试中静默改写）。

**验证**：`cargo test -p sinocode-cli --bins config`、`cargo metadata --locked`、`check-docs.ps1`。

---

## 5. #13 独立凭证存储 + `.env` 分层 + 热轮换

**现状（已核实）**
- `config.rs:160` `api_keys: HashMap<String, ApiKeyValues>`；`:68-79` 一把或按优先级多把；
  `:1574-1584` 先查 `std::env::var`；`get_api_keys` 在 `:1737`，明文兜底在 `:1730-1737`；
  `:839-853` 明文只告警。全仓 grep `keyring` / `dotenv` 空。
- DSH 证据：`packages/credentials/credentials/README.md:12,54-63,93`、
  `credentials-local/README.md:71-80,109,115`。

**要求（先设计后编码）**
1. 先产出 `docs/credentials-design.md`：威胁模型、来源优先级（环境变量 → OS keyring → 明文配置并告警）、
   轮换/失效语义、迁移与回滚路径。
2. 最小可用实现：keyring 后端（Windows Credential Manager / macOS Keychain / Linux Secret Service），
   **默认关闭**（`credentials.backend = "config" | "keyring"`）；未启用时新旧配置字节行为一致。
3. key 不得出现在日志、错误、轨迹、RPC 回包中；新增脱敏测试。
4. keyring 读失败 **不得静默回退明文**：明确 warn 并跳过该 provider（与 #7 的 fail-closed 口径一致）。

---

## 6. #14 LSP 代码导航工具

- DSH：`packages/lsp/tool-lsp/src/index.ts:109-123`。
- SinoCode：无 LSP；仅 `types.rs:395` 的 `CodeAnalysis` 枚举注释提到，无实现。
- 要求：先评估实现载体（`tower-lsp` vs 手写 JSON-RPC over stdio）、依赖与编译增量；
  再新增延迟池工具 `lsp_definition` / `lsp_references` / `lsp_implementations` / `lsp_hover`，
  配 `lsp` 配置段（server 命令、root、超时），子进程走现有沙箱治理，超时 fail-closed，
  结果走既有双限截断，不进 Tier1 前缀。

---

## 7. 每项通用验收流程

1. `cargo fmt --all -- --check`
2. `cargo clippy -p <crate> --all-targets -- -D warnings`
3. 靶向测试 → `cargo test -p <crate>`
4. `pwsh ./scripts/check-wiring.ps1`（含新增契约）、`check-docs.ps1`、`check-file-sizes.ps1`
5. 提交前 `pwsh ./scripts/preflight.ps1`（含 WSL Linux cfg clippy）
6. 每项单独提交：`git add <本次文件>`，格式 `feat|fix|docs: <描述>`（参照最近提交）
7. 在 `docs/dsh-improvement-plan-2026-12-16.md` 追加该项实施记录（落点、测试名、验证结果）

**效率约束**
- 同一 target 下不要并发跑两个 cargo 编译（抢 build lock）。
- `sinocode-core` 是巨型 crate：一次改完再验证，先 `cargo check -p <crate>`。
- 需要并行探索不同区域时用子代理；改动互不重叠的 crate 才并行。
