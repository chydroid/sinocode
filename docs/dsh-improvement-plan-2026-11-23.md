# SinoCode 对照 DSH 的提升方案（含三轮评审）

日期：2026-11-23
输入：`docs/dsh-gap-analysis-2026-11-23.md`
基线：`v1.0.593`（`bf482713`）
约束：遵守仓库 `AGENTS.md`——先移植/接线/验证接线；只提交本次改动的文件；
局部改动先跑靶向验证；不为对齐而削弱现有沙箱/审批/审计。

## 0. 目标与成功指标

| 目标 | 指标 | 现状 |
|---|---|---|
| 审批可复盘 | 每次需审批操作产生 `asked` + `decided` 两条审计，带同一 request id 与决定来源 | 单条终态 |
| 无应答者不静默放行 | `approval_policy=never` 时无 UI 直接拒绝并留证 | 回退 `check_operation` |
| 后台作业可控 | 模型可用 `job_list/job_output/job_kill` 管理后台命令 | 只能 `read_file` + `taskkill` |
| 文档不腐化 | CI 校验 Markdown 相对链接与引用目标存在 | 无 |
| 不新增每轮 token | 新工具全部进 `deferred` 池 | 既有分层不变 |

## 1. 分阶段路线图

### P0 · 可靠性与安全（本轮部分实施）

| ID | 任务 | 落点 | 验收 | 本轮 |
|---|---|---|---|---|
| P0-1 | 审批审计对：`ApprovalPhase::{Asked,Decided}` + `decided_by`，同一 `permission_request_id` | `sinocode-sandbox/src/audit.rs`、`guard.rs` | 有应答者/无应答者/超时三路径各产出两条；旧日志可反序列化 | ✅ |
| P0-2 | `approval_policy`（`ask`/`never`），`never` 无应答者直接拒绝 | `sandbox/config.rs`、`guard.rs` | `never` 下返回 `PermissionDenied`，审计 `decided_by=policy.never`；默认 `ask` 行为不变 | ✅ |
| P0-3 | 会话级重放快照（keyless） | `crates/sinocode-core/src/agent/tests/replay.rs` + `tests/fixtures/replay/*.json` | 录制会话重放后消息/工具调用/请求次数/模型可见面一致；`SINOCODE_SNAPSHOT=update` 可刷新断言 | ✅ |
| P0-4 | Windows 文件系统写隔离（受限令牌 + capability SID） | `sandbox/os_sandbox.rs` + 新模块 | `workspace-write` 下越界写被 Win32 拒绝；失败不降级为无限制 | ⏳ 需独立立项 |

### P1 · 能力面与验证系统

| ID | 任务 | 落点 | 验收 |
|---|---|---|---|
| P1-1 | 后台作业工具 `job_list/job_output/job_kill` | `sinocode-tools/src/registry/mod.rs`、`executor/` | 列表含 id/pid/命令/状态/退出码；输出可分页；kill 幂等；全部 deferred | ✅ |
| P1-2 | 覆盖率门禁（核心 crate 增量） | `.github/workflows/ci.yml` | `sinocode-sandbox` 行覆盖 ≥80% 已落地；其余 crate 分批扩围 | ✅ 部分 |
| P1-3 | 性能预算门禁 | `crates/sinocode-tools/tests/perf_*` 现有基准 → CI | 长会话/大文件阈值可回归 | ✅ |
| P1-4 | 文档链接/引用门禁 | `scripts/check-docs.ps1` + CI | 相对链接坏链失败；跳过 URL/anchor | ✅ |
| P1-5 | 清理死代码 `session_log.rs` | `core/agent/*`、`session_log.rs` | 12 处 `log_entry` 调用点移除；`cargo check` 绿 | ✅ |
| P1-6 | LSP 工具 | 新 crate/模块 + `lsp` deferred 工具 | 定义/引用/诊断三类查询 |
| P1-7 | 持久终端工具 | 基于现有 `pty` 能力 | `terminal_open/send/read/close` |
| P1-8 | 附件存储 + 图像卸载 | `tools/attachment_store.rs`、`core/agent/image_offload.rs`、`entry_tree.rs` | 卸载按张数+字节保留最新且投影不动历史；卸载时落内容寻址仓库，占位符带 id，`read_attachment` 可恢复 | ✅ |
| P1-9 | 压缩持久锁/孤儿检测 | `compaction_event.rs` + 镜像 | 崩溃后 `start` 无 `end` 可检测，拒绝二次压缩 |
| P1-10 | 子代理控制面 | `subagent/impl_control.rs`、`agent/subagent_control.rs` | 4 个工具已落地；消息仅内联模式，Fork 进程模式明确不支持 | ✅ |

### P2 · 体验与架构

| ID | 任务 | 落点 | 验收 |
|---|---|---|---|
| P2-1 | `exit_plan_mode` / goal / schedule 工具 | core 元工具 + 配置 | goal 3 工具已落地；`exit_plan_mode` 需宿主可批准 UI、schedule 需常驻调度器，均暂缓（强行接线会成死代码） | ✅ 部分 |
| P2-2 | 交付物 `present` + worktree 工具 | tools + GUI | 交付物卡片可打开源文件 |
| P2-3 | token surface 计量（节点定价 + usage 锚点） | `token_counter.rs`、CLI/GUI `/context` | `measure_context` 与热路径同口径并给出每条消息价格；两个宿主共用 | ✅ |
| P2-4 | 会话级审批策略持久化 | `session` + `guard` | 重启后策略保留 |
| P2-5 | GUI 作业/计划/日程面板 | `gui/src/components` | 与 CLI 同数据 |
| P2-6 | 会话渲染注册式节点 | `ChatPanel.tsx` 拆分 | 新工具卡不改核心 |
| P2-7 | 生成式架构目录 + 重复代码检测 | `scripts/` | module graph 新鲜度；jscpd 等价 |

### P3 · 观察项

浏览器/桌面操作、Office 文档、voice input、live share、i18n 全量。

## 2. 三轮评审

### 第一轮：事实核查（只改文档中的错误，不改代码）

逐条复核差距矩阵的引用与计数，发现并修正 6 处：

| 原表述 | 复核结果 | 修正 |
|---|---|---|
| DSH 37 个工具包 | `packages/**/tool-*` 且含 `package.json` = **33** | 改为 33 个工具包、76 个模型可见名（按 `docs/tool-catalog.md` 表格解析：78 个名字，去重 76） |
| DSH 543 个快照场景 | `snapshots/**/snapshot.yml` = **369** | 改为 369 |
| DSH 40+ 个 `verify-*` | `scripts/verify-*.ts` = **88** | 改为 88 |
| DSH 95 个 `ui-*` 包 | `packages/client/ui-*` = **65** | 改为 65 |
| SinoCode 18 个内置工具 | `Tool::new` 唯一名 16 + 冻结清单 5 常驻/11 按需 | 改为 16（5 常驻 + 11 按需） |
| SinoCode 21 个 md | 加本轮新文件后 22 | 改为 22 |

同时确认 3 条关键证据成立：

1. **G2 fail-open**：`guard.rs` 的 `RequiresPermission` 分支在 `!has_notifier()` 时回退
   `check_result`；非 strict 模式下未知命令的 `check_operation` 返回 `Approved`，
   因此无 UI 环境会放行。✅
2. **G8 后端已具备**：`impl_background.rs:744,829` 已有 `list_background_processes` /
   `kill_background_process`，缺的只是模型工具与注册。✅
3. **G24 死代码**：`rg "set_session_log" crates` 仅定义处；`SessionLog::` 仅在
   `session_log.rs` 测试内；因此 `log_entry` 恒为 no-op。✅

### 第二轮：可行性、成本与风险

| 决策 | 理由 |
|---|---|
| R2-1 不引入 Cordis / `ctx` 服务模型 | Rust 已有 trait + registry；移植等于重写，收益低于成本 |
| R2-2 **本轮不改 `sinocode-core::config`** | 改 core 公共类型会强制重编全部下游（AGENTS.md 实测约 20 分钟/次）；审批策略先落在 `sinocode-sandbox::SandboxConfig`，并提供 `SINOCODE_APPROVAL_POLICY` 环境覆盖，config 接线列入 P1 |
| R2-3 新工具全部 `deferred` | 保持每轮输入 token 不增长；复用现有 `<deferred_tools>` 机制 |
| R2-4 文档门禁先做「相对文件链接存在性」 | 锚点/跨仓引用误报高；先用最小可靠规则，历史坏链按 baseline 处理 |
| R2-5 `session_log.rs` 删除推迟 | 12 处调用点跨 core 多个文件，与本轮并行改动冲突风险高；先记录证据，单独立项 |
| R2-6 不复制 DSH 代码 | DSH 为 MIT，但本仓 Apache-2.0 且要求原创；只取设计，不引入其源码 |
| R2-7 不把「每文件 100% 覆盖」照搬 | Rust 巨型 crate 编译成本高；先做核心 crate 的增量门槛 |

**成本评估**：本轮三项改动只触及 `sinocode-sandbox`（5.3k 行）与
`sinocode-tools`（49k 行，opt-level 3），不触发 core 级联重编；文档脚本零 Rust 编译。

### 第三轮：对抗性评审（找方案自身的坑）

| 质疑 | 结论与修正 |
|---|---|
| 新增 `Pending` 变体会被 `deny_stats` 当成拒绝，污染拒绝率 | **修**：`deny_stats` 改为只统计 `Denied{..}`，并加测试；`Pending` 的 `is_allowed()` 仍为 false |
| `asked` 日志会让审计量翻倍 | 可接受：环形缓冲 1000 条、追加写；`query` 增加 `phase` 过滤；`deny_stats` 排除 asked |
| job 工具会不会跨会话杀别人的进程 | `background_processes` 属于 `ToolExecutor` 实例；GUI 每会话建 executor；子代理若共享父 executor 则可见父作业（符合「管理委派工作」），跨进程子代理不可见。文档注明边界，不加跨会话能力 |
| `job_output` 与 `run_command` 返回日志路径重复 | 不重复：`job_output` 返回结构化 stdout/stderr/exit_code 且可分页，不需要模型拼路径读文件 |
| 文档门禁在 Windows 上路径分隔符误报 | **修**：统一 `\`→`/`、跳过 `http(s)/mailto/#`、只校验 `git ls-files` 中的 md；新增文件先 `git add` |
| 只校验存在性会漏「链接到错误章节」 | 接受为第一阶段边界；锚点校验列入 P2-7 |
| `never` 策略会破坏 headless 既有用法 | 默认 `ask` 不变；`never` 需显式开启（env 或后续 config），并在 CHANGELOG 写明行为 |
| 新增审计字段会破坏旧日志读取 | 全部 `#[serde(default)]`；旧 CSV 列顺序不变，新列追加在末尾 |
| 冻结工具清单测试会失败 | 这是**刻意**的契约：更新 `deferred_tool_inventory_is_frozen` 并在 CHANGELOG 记录 |
| 本轮不做 G1（快照）是否避重就轻 | 诚实标注：G1 仍是最高价值，但需要 mock 适配器 + 录制/回放工具链，单独立项；本轮先把「可观测 + 可运维」补齐，避免大改未验证 |

**评审后仍成立的风险**：
1. 未做 Windows 写隔离，安全边界仍是「白名单 + 审批 + Job Object」；
2. 未做快照重放，「单测绿产品坏」风险仍在；
3. 文档门禁只覆盖相对链接，不覆盖跨仓 URL 可达性。

## 3. 本轮实施范围（已确认）

1. **审批审计对 + `approval_policy`**（P0-1/P0-2）
2. **后台作业工具**（P1-1）
3. **文档链接门禁**（P1-4）

明确不做：G1 快照、G3 Windows 写隔离、G24 死代码删除（均已在路线图登记）。

## 4. 验证命令

```powershell
cargo fmt --all -- --check
cargo test -p sinocode-sandbox
cargo test -p sinocode-tools --lib registry
cargo clippy -p sinocode-sandbox -p sinocode-tools --all-targets -- -D warnings
pwsh ./scripts/check-docs.ps1
pwsh ./scripts/check-wiring.ps1
cargo metadata --locked --format-version 1 > $null
```

## 6. 实施记录（2026-11-23）

### 6.1 改动文件

| 文件 | 改动 |
|---|---|
| `crates/sinocode-sandbox/src/audit.rs` | `ApprovalPhase`、`AuditEntry.approval_phase/decided_by`、`AuditFilter.phase`、`deny_stats` 只计 `Denied`、4 个新测试 |
| `crates/sinocode-sandbox/src/config.rs` | `ApprovalPolicy { Ask, Never }` + `SandboxConfig.approval_policy` |
| `crates/sinocode-sandbox/src/permission.rs` | `ApprovalResult::Pending`（等待中，不算放行）；旧接口遇到 Pending 按拒绝 |
| `crates/sinocode-sandbox/src/guard.rs` | 派发前落 `asked`；`decided_by` 标注来源；`never` fail-closed；`SINOCODE_APPROVAL_POLICY` 覆盖 |
| `crates/sinocode-sandbox/src/lib.rs` | 导出 `ApprovalPhase` / `ApprovalPolicy` |
| `crates/sinocode-tools/src/registry/mod.rs` | 新增 `register_job_tools`（3 个 deferred 工具） |
| `crates/sinocode-tools/src/executor/job_tools.rs` | 3 个工具实现 + UTF-8 安全分页 + 7 个测试 |
| `crates/sinocode-tools/src/executor/format_helpers.rs` | 3 个分派分支 |
| `crates/sinocode-tools/src/executor/mod.rs` | `mod job_tools;` |
| `crates/sinocode-tools/src/registry/tests.rs` | 冻结清单 11 → 14 个延迟工具 |
| `scripts/check-docs.ps1`、`scripts/docs-link-baseline.txt` | 文档链接门禁 + 历史基线 |
| `scripts/check-wiring.ps1` | 4 条新契约（97 → 101） |
| `.github/workflows/ci.yml` | `Documentation Links` job |
| `README.md` / `CHANGELOG.md` | 工具清单、文档链接、变更记录 |

### 6.2 验证结果

```text
cargo test -p sinocode-sandbox                   112 passed, 0 failed
cargo test -p sinocode-tools --lib               768 passed, 0 failed, 1 ignored
cargo test -p sinocode-core --test integration    62 passed, 0 failed
cargo clippy -p sinocode-sandbox -p sinocode-tools --all-targets -- -D warnings   通过
cargo fmt --all -- --check                        通过
pwsh ./scripts/check-docs.ps1                     42 个 md / 73 条链接 / 19 条历史基线 / exit 0
pwsh ./scripts/check-wiring.ps1                   101 条契约 0 失败；29 个模块 0 漂移
cargo metadata --locked --format-version 1        通过
```

**负向实证**：

1. 文档门禁：在 `docs/dsh-gap-analysis-2026-11-23.md` 追加
   `[坏的临时链接](docs/does-not-exist-xyz.md)` 后，门禁报
   `docs/dsh-gap-analysis-2026-11-23.md:212 -> docs/does-not-exist-xyz.md` 并 exit 1；
   删除后恢复 exit 0。
2. 接线契约：首次把 needle 写成 `register_job_tools()` / `execute_job_list(executor)` 时
   门禁报「实际 1」并失败（证明契约不是空转）；改为 `register_job_tools` /
   `execute_job_list` 后通过。

### 6.3 未在本轮实施（已登记，不宣称完成）

| 项 | 原因 |
|---|---|
| G1 会话重放快照 | 需要 mock 适配器 + 录制/回放工具链，单独立项；是下一阶段第一优先 |
| G3 Windows 写隔离 | 需要 Win32 受限令牌 + capability SID + Low integrity 的完整设计；风险高，须单独评审 |
| G24 `session_log.rs` 死代码 | 12 处调用点跨 core，需与其它 core 改动合并验证，避免多次 20 分钟级联重编 |
| G5/G6 覆盖率与性能门禁 | 需要先确定阈值口径与 CI 预算 |
| `approval_policy` 配置文件接线 | 需要改 `sinocode-core::config` + CLI/GUI 两处构造，触发全下游重编，留到下个版本 |

### 6.4 已知边界

- `approval_policy` 已支持配置文件（`[sandbox].approval_policy`）并在 CLI/GUI 构造路径接线；
  GUI 暂未提供可视化开关，可手改 `config.toml`。
- `job_*` 只管理**当前 executor** 的后台作业；跨会话不可见，跨进程子代理不可见。
- 文档门禁只校验相对文件链接存在性，不校验锚点与跨仓 URL 可达性。
- 审批 `asked` 会多一条审计记录；`recent_entries` 仍有 1000 条上限，环形缓冲行为不变。
- 旧版本二进制读到新审计日志里的 `Pending` 行会跳过该行（`load_audit` 对无法解析的行告警跳过）；
  新版本读旧日志不受影响（新字段全部 `serde(default)`）。
- `job_output` 的 `structured_content` 只放元数据，窗口内容只在正文出现一次；单次窗口上限 1MB。

## 7. 第二阶段实施记录：会话级重放快照（keyless）

### 7.1 设计

`crates/sinocode-core/src/agent/tests/replay.rs` 用「夹具里的脚本化模型响应」驱动**真实
AgentLoop**，断言四类可观测面：

| 断言 | 说明 |
|---|---|
| `request_count` | 模型调用次数（压缩/门控/重试导致的额外请求会立刻暴露） |
| `messages` | 从**真实用户轮**开始的消息角色序列 + 关键片段（跳过会随工作区变化的会话上下文/Git 快照/few-shot 前缀） |
| `tool_results` | 按 `tool_call_id` 找到工具结果并断言内容片段 |
| 模型可见面 | 每次请求都以 `system` 开头、带 `user`；工具调用后的下一次请求必须带 `tool` 历史；首个请求的 system prompt 含关键标记、工具 schema 含预期工具名 |

夹具目录：`crates/sinocode-core/tests/fixtures/replay/`。当前 5 个场景：

| 夹具 | 覆盖 |
|---|---|
| `plain_answer` | 单轮文本，无工具 |
| `read_file_then_answer` | 工具调用 → 结果回填 → 总结 |
| `read_missing_file_recovers` | 工具失败 → 错误进入历史 → 模型继续 |
| `todo_write_then_answer` | 任务清单更新 → 全部完成 → 总结 |
| `todo_incomplete_blocks_summary` | **Goal Gate 拦截不完整总结** → 纠偏消息 → 第二次总结（3 次请求） |

命令：

```powershell
cargo test -p sinocode-core --lib replay
SINOCODE_REPLAY_DEBUG=1    # 打印实际消息链
SINOCODE_SNAPSHOT=update   # 刷新 messages / tool_results 断言片段（需人工复核 diff）
```

### 7.2 验证

```text
cargo test -p sinocode-core --lib            2509 passed, 0 failed
cargo test -p sinocode-core --lib replay       18 passed（含 5 个夹具 + 夹具自检）
cargo clippy -p sinocode-core --all-targets -- -D warnings   通过
```

**负向实证**：把 `read_file_then_answer` 的最终 assistant 断言改成不存在的标记
`绝不存在的标记XYZ`，测试报
`[read_file_then_answer] 第 3 条 assistant 消息缺少片段 ... 实际内容：<summary-start>...`
并失败；恢复后通过。证明快照不是空转。

### 7.3 边界（不夸大为「完整录制」）

- 模型响应来自夹具，**不联网**；没有实现「连真实模型重新录制」，需要 API key，单独立项。
- 工具真实执行，因此夹具必须自带 `working_files` 并跑在临时目录；依赖网络/时钟/平台差异的工具
  不适合作为快照场景。
- 只断言「消息链 + 模型可见面」，不断言 token 精确值（估算器变化不应让快照红）。
- 夹具 JSON 经 `serde_json` 读写会按键名排序；`update` 后请审阅格式差异。

## 8. 第三阶段实施记录：图片卸载（image offload）

### 8.1 设计

图片以 base64 内联进请求：一张 1MB 的 PNG 约占 1.33M 字符，长会话里旧图每轮重复计入
输入 token。`agent/image_offload.rs` 在**请求构建时**做投影：

| 规则 | 说明 |
|---|---|
| 保留最新 | 从最新消息往前保留，直到张数（默认 4）或字节预算（默认 2MB）先用完 |
| 整条卸载 | 一条消息里的图片全部保留或全部替换，避免半图半文 |
| 历史不动 | `self.messages` 保留原图；rewind/导出/UI 不受影响 |
| 占位可追溯 | 替换文本写明媒体类型/约多少 KB，并提示可用 `read_file` 重新读取原文件 |
| URL 图片 | 按 0 字节计，但占图片张数配额 |

三条请求构造路径统一走 `project_for_request()`（context_edit 投影 + 图片卸载），
接线契约 `image-offload-request-projection` 防止只接一两路。

配置：`AgentLoopConfig.max_inline_images`（默认 4）、`max_inline_image_bytes`（默认 2MB）。

### 8.2 端到端快照

新增夹具 `image_offload_keeps_newest.json`：真实 `read_file` 连续读取 5 张图，
断言每次请求的内联图片张数为 `[0, 1, 2, 3, 4, 4]` —— 第 6 次请求保留了最新 4 张，
最旧 1 张被卸载。这是「投影真的接在请求路径上」的直接证据。

### 8.3 验证

```text
cargo test -p sinocode-core --lib image_offload   5 passed
cargo test -p sinocode-core --lib agent::tests::replay   3 passed（6 个夹具）
```

### 8.4 边界

- 未实现 content-addressed 附件存储：卸载后原图仍在会话 JSON 里，但无法按 id 重新装载；
  `read_file` 重新读取原文件仍是唯一恢复路径。
- 只处理 user 多模态消息里的图片块（当前协议图片只在那里）。
- 默认值偏保守（4 张 / 2MB）；极多小图或极小预算可通过配置调整。

## 9. 第四阶段：覆盖率门禁（G5）

### 9.1 基线

本机 Windows GNU 工具链没有 `profiler_builtins`，覆盖率改在 WSL(Ubuntu) 用
`cargo-llvm-cov` 测得（2026-11-24）：

| 文件 | 行覆盖 |
|---|---|
| `approval_queue.rs` | 87.38% |
| `audit.rs` | 89.26% |
| `config.rs` | 99.21% |
| `guard.rs` | 91.28% |
| `os_sandbox.rs` | 54.30%（平台分支多，Linux 上只跑一半） |
| `permission.rs` | 79.62% |
| `security.rs` | 95.47% |
| **合计** | **84.87%**（3608 行，546 行未覆盖） |

### 9.2 门禁

CI 新增 `Coverage (sandbox + tools)`：

```yaml
env:
  RUSTUP_TOOLCHAIN: stable-x86_64-unknown-linux-gnu
  RUSTFLAGS: ""
run: cargo llvm-cov --target x86_64-unknown-linux-gnu -p sinocode-sandbox --summary-only --fail-under-lines 80
run: cargo llvm-cov --target x86_64-unknown-linux-gnu -p sinocode-tools --summary-only --fail-under-lines 70
```

必须显式覆盖仓库 `.cargo/config.toml` 的 Windows 默认 target 与 `crt-static`。
`sandbox` 基线 84.87%（门槛 80%）、`tools` 基线 72.66%（门槛 70%），各留约 3-5pp 余量；
后续按 crate 扩围再提高。

### 9.3 顺带修掉的跨平台缺陷

覆盖率在 Linux 跑测试时暴露：
`permission::tests::test_path_matches_protected_directory_trailing_slash`
用 `C:\Users\...\.ssh\id_rsa` 断言 Windows 路径语义，在 Ubuntu 上 `Path` 不把 `\`
当分隔符，必然失败。修复：

- 原用例改用 POSIX 路径 + `.ssh\\` 尾缀，验证的是「尾部分隔符规范化」本身；
- Windows 反斜杠路径语义单独放进 `#[cfg(windows)]` 用例。

这与 `ci.yml` 的 ubuntu 矩阵直接相关，属于真实缺陷，不是测试环境噪声。

### 9.4 边界

- 目前覆盖 `sinocode-sandbox`（80%）与 `sinocode-tools`（70%）；`sinocode-core` 代码量最大、
  构建最重，待单独测出基线后加入。
- 覆盖率只证明「行被执行」，不证明行为正确；与 §7 的重放快照互补。
- 本次扩围顺带修掉了 `sinocode-tools` 在 Linux 上的 11 个测试问题（3 个调用已删除 API +
  8 个把 Windows 路径/权限语义写成跨平台断言），Ubuntu CI 现在可跑。

## 10. 第五阶段：附件仓库与恢复闭环

### 10.1 设计（与已有图片链路融合，不新增并行实现）

| 环节 | 实现 |
|---|---|
| 写入 | `image_offload` 卸载图片时调用 `AttachmentStore::store_image`，落 `<id>.json` |
| id | `sha256(base64)` 的 64 位十六进制；同图去重；`load_image` 校验 id 防路径穿越 |
| 占位符 | `[图片已移出上下文… read_attachment(attachment_id="<id>") 可重新查看]` |
| 取回 | 延迟工具 `read_attachment` 读取仓库并以多模态图片返回 |
| 失败降级 | 仓库写失败时占位符退化为「用 read_file 重读原文件」，不阻断请求 |
| 保留 | 写入后按文件数保留最近 512 个，避免无限增长 |

**没有新增平行模块**：写入点就是已有的 `project_image_offload`，取回点是现有
executor/registry 的延迟工具机制，与 `job_*` 完全同构。

### 10.2 验证

```text
cargo test -p sinocode-tools --lib attachment    7 passed
cargo test -p sinocode-core --lib image_offload   5 passed
cargo test -p sinocode-core --lib agent::tests::replay   2 passed（6 夹具）
```

快照 `image_offload_keeps_newest` 现在同时断言：请求图片张数 `[0,1,1]`，且请求文本
里出现 `read_attachment`——证明占位符真的进入了模型可见请求。

### 10.3 边界

- 只存图片；其他二进制附件（PDF/Office）仍走各自工具。
- 仓库是**本地非加密**存储；敏感截图会落盘，需由用户/沙箱策略决定是否允许读图。
- 保留策略只按文件数，不按总字节；超大图多时仍可能占较多磁盘。

## 11. 第六阶段：子代理控制面

### 11.1 融合点（没有新调度器）

| 工具 | 复用的既有机制 |
|---|---|
| `list_agents` | `SubagentManager::list_active` + `active_agents` 活跃表 |
| `send_message` | 新增 per-agent 无界收件箱；内联循环每轮开始 `try_recv` 注入 user 消息 |
| `wait_agent` | 轮询 `active_agents`（100ms），默认 60s / 上限 600s |
| `interrupt_agent` | 已有 `cancel()` + `ActiveSubagent.cancellation_token` |

执行点在 `AgentLoop`（`agent/subagent_control.rs`），与 `run_subagents_parallel` /
`memory_*` 同一拦截链路；registry 只登记元数据（延迟池），不复制执行逻辑。

### 11.2 关键约束

- **只在请求边界注入消息**：子代理下一轮推理前才读收件箱，因此不会在
  tool_call/tool_result 配对中间插入 user 消息。
- **Fork 进程模式不支持消息**：父进程没有子进程的活通道，`send_message` 返回明确错误；
  不做「假装送达」。
- `ActiveAgentGuard` 在 Drop 时同时清理活跃槽位与收件箱，覆盖正常/报错/panic/abort 四路。

### 11.3 验证

```text
cargo test -p sinocode-core --lib subagent_control   1 passed
cargo test -p sinocode-tools --lib registry          42 passed
```

测试覆盖：未知 id/空消息拒绝、收件箱投递与一次性取走、非活跃 id 的 wait 立即返回、
已完成 id 的 cancel 报错、未启用 SubagentManager 时 4 个工具优雅失败。

## 12. 第七阶段：目标工具与 token 计量

### 12.1 目标工具（复用 `/goal` 与 Goal Gate）

| 工具 | 行为 |
|---|---|
| `get_goal` | 返回 `root_goal` + `GoalCondition`（描述/成功条件/完成状态） |
| `create_goal` | 已有目标时拒绝；否则写 root_goal + `GoalCondition::custom` |
| `update_goal` | 改描述/条件（省略字段保留原值），`clear=true` 等价 `/goal clear` |

执行点在 AgentLoop（`agent/goal_tools.rs`），与 `memory_*`、子代理控制同一拦截链路；
Goal Gate 的收尾仲裁直接消费这份条件，因此不是「只写不读」的展示字段。

**为什么暂缓 `exit_plan_mode` / `schedule_*`**：

- `exit_plan_mode` 必须由**用户**批准才能真正退出只读模式。现有批准入口只有 CLI
  `/approve`，GUI 没有审批 UI；模型侧自行退出会削弱 Plan Mode 的安全语义。
  做成「返回等待用户 /approve」的工具又没有任何宿主消费，属于死代码。
- `schedule_*` 的 `TaskScheduler` 是 **REPL 进程私有**（GUI 明确文档说明没有常驻调度器）。
  在 core 内再建一个调度器会与 REPL 重复执行；把 REPL 的句柄注入 AgentLoop 需要
  跨 crate 重构，收益与风险不匹配。两者都留待独立立项。

### 12.2 token 计量（`/context` 与压缩触发同源）

- `token_counter::measure_context` 返回 `{ total, per_message, anchor_used }`；
  `total` 与热路径 `estimate_context_tokens` 完全同口径（锚点优先、缺失回退词法）。
- `AgentLoop::measure_context()` 提供当前会话快照；CLI `/context` 用它显示
  当前估算、压缩阈值、计量口径与最大消耗的 3 条消息。
- GUI `/context` 从 `字符数 / 3` 改为调用同一套 core 词法计量，工具定义改用
  `TokenCounter::count_tokens`（`/tools-audit` 同步）。**边界**：GUI 的
  `current_messages` 只有聊天历史、没有 AgentLoop 的 usage 锚点与系统提示，
  因此界面明确标注「不含系统提示」，两个宿主用同一计量函数但数字不必相等。
- 热路径不调用 `measure_context`（避免每轮多次的 per-message Vec 分配）。

### 12.3 验证

```text
cargo test -p sinocode-core --lib goal_tools_create_get_update_clear   1 passed
cargo test -p sinocode-core --lib measure_context_matches_estimate     1 passed
cargo test -p sinocode-tools --lib registry                            42 passed
cargo check -p sinocode-cli / -p sinocode-gui                          通过
```

## 13. 第八阶段：死代码清理、性能门禁与自查修复（2026-11-24）

### 13.1 清理 `session_log.rs`（P1-5）

| 项 | 内容 |
|---|---|
| 证据 | `set_session_log` 全仓零调用；`SessionLog::` 只在本文件测试；12 处 `log_entry(...)` 恒为 no-op |
| 删除 | `session_log.rs`（417 行）+ `lib.rs` 的 `pub mod` / `pub use` + `AgentLoop.session_log` 字段 + 三个访问器 |
| 调用点 | 用户消息（`run_loop`/`run_single`）、助手消息（`run_single`/`step_infer`×2）、工具结果（`step_decide`/`state_machine`/`impl_async`/`impl_finalize`×2）、压缩事件（`impl_step`） |
| 能力不减 | 审计仍由 `sinocode-sandbox::audit` 与 `session_entry_log` 承担；本模块从未产生过实际日志 |
| 棘轮 | 该模块此前靠 `pub use` 被当成「有引用」，所以**不在**零引用基线里（re-export 假阳性的实例）；删除后基线 29 条不变 |

### 13.2 性能预算进 CI（P1-3）

既有 `perf_concurrent` / `perf_large_file` 是带硬上限的 `#[ignore]` 用例，但从未在 CI 跑。

- 新增 `Perf Budgets (tools)` job：`--ignored` 跑 50 并发读、10 并发写、20 独立 executor
  搜索、10k 行读/搜；本地实测 22ms / 20ms / 456ms / 4.4ms / 84ms。
- 预算用 `SINOCODE_PERF_BUDGET_MULTIPLIER` 缩放，CI 设 **3x** 适配共享 runner；
  仍能拦住数量级回归（并发退化、搜索退化）。
- 门槛不是绝对性能承诺：只保证不去掉并发/不引入平方级扫描。

### 13.3 本轮自查修掉的问题

| 问题 | 影响 | 修复 |
|---|---|---|
| `estimate_context_tokens` 委托 `measure_context` | **每轮热路径**多分配一个 per-message Vec，与注释相反 | 恢复独立求和；同口径由测试锁死 |
| `create_goal` 注释称「不覆盖已有目标」 | 实际 `root_goal` 会被自动派生并覆盖，注释误导 | 按真实语义改写注释/CHANGELOG；拒绝条件明确为「已有显式 GoalCondition」 |
| `job_output` stderr 无下一页偏移 | 按 stdout 的 `next_offset` 续读会跳过 stderr 中段 | 增加 `stderr_has_more` / `stderr_next_offset` |
| 附件写入用固定 `<id>.tmp` | 并发卸载同一张图时互相覆盖/rename 失败 | 临时名带 pid+纳秒；rename 目标已存在按成功处理 |
| GUI `/context` 把「消息估算」标成总上下文 | GUI 没有系统提示/锚点，数字会明显偏小 | 界面标注「不含系统提示」，工具定义单列并用同一 `TokenCounter` 估算 |
| `usage_accounting` 空账本草测偶发红 | 并发 AgentLoop mock usage 借别人的 `SINOCODE_HOME` 写账本 | 线程局部写入闸门 + TempDir 活到用例结束；core 连跑 15 次全绿 |

### 13.4 仍未实施（独立立项，不宣称完成）

| 项 | 为什么不在本轮硬做 |
|---|---|
| P0-4 Windows 写隔离 | 需要受限令牌 + capability SID + Low integrity 的完整设计与 Win32 实测，风险高 |
| P1-6 LSP 工具 | 全新子系统（语言服务器生命周期、stdio/JSON-RPC、项目根发现），不是接线量级 |
| P1-7 持久终端 | 仓库当前**没有** pty 依赖；引入 `portable-pty` + 会话管理需独立评审 |
| P1-9 压缩锁/孤儿检测 | 需要持久化锁协议与崩溃恢复语义，且要避免与现有压缩三路冲突 |
| P2-1 `exit_plan_mode` / `schedule_*` | 见 §12.1：前者缺宿主批准语义，后者缺常驻调度器，硬接即死代码 |
| P2-2 `present` / worktree 工具 | 需要先有 GUI 交付物载体；CLI `/batch` 的 worktree 逻辑仍是进程内实现 |
| P2-4 会话级审批策略 | 需要会话持久化字段 + 运行中 guard 重建 + GUI 开关，牵动三个宿主 |
| P2-5 GUI 作业/计划面板 | 需要 GUI 数据源与渲染，当前只有 CLI 侧 |
| P2-6 渲染注册式节点 | 前端重构（`ChatPanel` 拆分），与本轮 Rust 侧无耦合 |
| P2-7 架构目录/重复代码检测 | 需要先定「生成物 + 基线 + 误报策略」，否则会变成噪声门禁 |

**结论**：DSH 借鉴中「可融合、可验证」的条目已全部落地；以上 10 项均需要新子系统或
跨宿主改造，继续塞进同一版本只会增加未验证代码，故明确留在路线图。

## 14. 回滚

- 审批：删除 `ApprovalPhase`/`decided_by`/`approval_policy` 相关改动；旧日志因
  `serde(default)` 仍可读，无需迁移。
- 作业工具：从 `register_builtin_tools` 的 deferred 列表移除三个工具并删除 dispatch 分支，
  冻结清单同步回退。
- 文档门禁：移除 CI job 与脚本；不影响运行时代码。
