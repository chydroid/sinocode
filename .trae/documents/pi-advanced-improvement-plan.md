# CnCoder 借鉴 Pi 提升计划

> 状态：**待批准，未实施**。本文档为只读调研结论 + 分阶段提升计划，批准前不修改任何项目代码。
> 调研基线：cncoder `E:/develop/cncoder`（7 个 crate + Tauri GUI），Pi `E:\develop\cncoder-ref\pi`（12 个包）。
> 日期：2026-09-26。

## 0. 背景与调研范围

- 目标：全面对比 cncoder 与 Pi，识别 cncoder 的功能与设计短板，产出可落地、可验收的借鉴提升计划。
- 调研方式：全量列出双方目录结构；通读 Pi `agent`、`ai` 的 README 与核心源码（事件流、工具协议、多供应商、认证、重试、评估）；并行子代理覆盖 Pi 其余包（`tui`/`server`/`protocol`/`durable`/`evals`/`telemetry`/`client`/`chord`）与 cncoder 各 crate；主代理补查 cncoder `ARCHITECTURE.md`、`session.rs`（1001 行）、`telemetry.rs`（1053 行）、`cncoder-tools/src/registry.rs`（1222 行，内置工具全清单）等关键文件。
- 原则：**聚焦缺口，不重复建设**。cncoder 已具备会话分支/undo/redo、消息级 rewind、匿名遥测客户端、工具注册表（含 MCP/自定义/风险分级）、OS 级沙箱与审批队列、插件市场、Tauri GUI，这些不再列入计划。

## 1. 模块映射表（Pi Package → CnCoder Crate）

| Pi 包 | 职责 | CnCoder 对应 | 缺口摘要 |
|---|---|---|---|
| `agent` | Agent 循环、事件流、工具执行模式、扩展钩子 | `cncoder-core`（agent 循环） | 缺 `prepareRequest`/`finishTurn` 扩展点；重试策略偏粗 |
| `ai` | Provider/Model 抽象、认证、流式、重试、模型目录 | `cncoder-models` | 动态模型刷新覆盖不全；缺跨 Provider handoff 的完整契约 |
| `coding-agent` | 面向编码场景的 Agent 编排 | `cncoder-cli` + `cncoder-core` | 基本对齐，无重大缺口 |
| `tui` | 终端差分渲染 UI | Tauri GUI（非 TUI） | 架构不同，**不适用**，跳过 |
| `server` / `protocol` / `client` | 字节流 RPC、版本化握手、多客户端会话路由 | `cncoder-server` | 缺严格协议版本握手、多客户端会话路由 |
| `durable` / `session-backends` | 会话持久化、回放、分支、品牌类型 ID | `cncoder-core` `session.rs` | 缺品牌类型 ID 安全、回放/分支的持久化契约 |
| `evals` | 评估 harness、TranscriptEvent | 无 | 完全缺失 |
| `telemetry` | 回调式遥测契约 | `cncoder-core` `telemetry.rs` | 已有匿名批量静默失败客户端，可补充契约化 |
| `chord` / `coding-agent` 扩展 | 领域扩展 | `cncoder-plugins` | 基本对齐 |

## 2. 短板清单（cncoder 相对 Pi）

1. **Agent 扩展点缺失**：无 `prepareRequest`（请求构建前拦截/改写）与 `finishTurn`（轮次收尾钩子）。Pi 在 `agent` 中提供 tool execution mode、before/afterToolCall、prepareRequest、finishTurn、steering/followUp（Pi `packages/agent/README.md`）。
2. **工具参数校验静态化**：cncoder 用 `serde_json` 内联 schema（`registry.rs`），缺 Pi `ai` 中 TypeBox 编译式运行时校验（`validation.ts`，支持 `additionalProperties` 对象模式、缓存校验器）。
3. **重试策略偏粗**：cncoder 主要按错误类别简单重试；Pi 在 `agent/src/retry.ts`（242 行）区分 `NON_RETRYABLE`/`RETRYABLE`，`isRetryableProviderError` 支持 `x-should-retry` 头；`provider-retry.ts`（125 行）默认最大延迟 60s。
4. **动态模型刷新不全**：cncoder 仅 Gemini/Bedrock/Ollama 支持动态模型列表；缺 OpenAI 等主流供应商的动态目录刷新与跨 Provider handoff。
5. **会话持久化 ID 安全弱**：`session.rs` 用普通字符串/整数 ID；Pi `durable/types.ts`（749 行）用品牌类型 `ConversationId`/`EntryId`/`TaskId`/`Seq`、`ROOT_CONVERSATION_ID=1`，防止 ID 误用与跨会话串号。
6. **服务端协议不严格**：`cncoder-server` 无版本化握手（Pi `protocol.ts` 定义 `PROTOCOL_VERSION=8` + TypeBox 严格 schema + `ClientHello`/`ServerHello` + `additionalProperties:false`），无多客户端会话路由（Pi `session-router.ts` 312 行，`ClientAttachment` 管理）。
7. **无评估体系**：Pi `evals/harness.ts`（537 行）提供测试基座 + `vitest-evals` 集成 + `TranscriptEvent` 记录；cncoder 无对应 eval harness。

## 3. 提升项详解（含 Pi 参考位置、现状、建议、验收、优先级）

### P0（关键缺口，优先实施）

#### P0-1 引入 `prepareRequest` / `finishTurn` 扩展点
- **Pi 参考**：`packages/agent` 的 tool execution mode、before/afterToolCall、prepareRequest、finishTurn（`agent/README.md`）。
- **CnCoder 现状**：`cncoder-core` agent 循环无请求前拦截与轮次收尾钩子，第三方插件/策略无法在请求构建与轮次结束处注入。
- **建议**：在 agent 循环中新增 `prepareRequest`（每轮请求发送前调用，可改写消息/参数/系统提示）与 `finishTurn`（每轮完成后调用，可收集统计/触发后处理）两个 trait 方法，默认空实现，插件可覆盖。
- **涉及文件**：`crates/cncoder-core/src/agent.rs`（循环 + 钩子定义）、`crates/cncoder-plugins`（暴露扩展接口）。
- **验收标准**：① 存在两个可覆盖的钩子且默认不影响现有行为；② 单测验证自定义 `prepareRequest` 能改写本轮请求、`finishTurn` 能拿到轮次统计；③ 不破坏现有缓存分层（钩子注入内容归位动态段）。

#### P0-2 工具参数运行时校验（TypeBox 风格）
- **Pi 参考**：`packages/ai/src/utils/validation.ts`（350 行，TypeBox `Compile` 缓存校验器，支持 `additionalProperties` 对象模式）。
- **CnCoder 现状**：`registry.rs` 用 `serde_json` 静态 schema，缺运行时编译校验与额外属性策略控制。
- **建议**：引入轻量 JSON-Schema 运行时校验器（或封装），在工具调用入口按 schema 校验参数，支持 `additionalProperties` 策略（严格/宽松），校验结果可缓存。
- **涉及文件**：`crates/cncoder-tools/src/registry.rs`（注册时保留 schema 对象）、新增 `validation.rs`（校验器 + 缓存）、`executor.rs`（调用前校验）。
- **验收标准**：① 非法参数（缺必填/类型错/额外属性被禁）在执行前被拦截并给出结构化错误；② 校验器有单测覆盖 TypeBox 等价场景；③ 现有工具行为不变（默认宽松）。

#### P0-3 精细重试策略（对齐 Pi retry/provider-retry）
- **Pi 参考**：`packages/agent/src/retry.ts`（242 行，`NON_RETRYABLE`/`RETRYABLE` 分类 + `x-should-retry` 头）、`provider-retry.ts`（125 行，最大延迟 60s）。
- **CnCoder 现状**：`cncoder-models`/`cncoder-core` 重试按错误类别简单处理，缺响应头驱动的精细可重试判定。
- **建议**：新增可重试判定层：读取响应 `x-should-retry` 头与状态码，区分可重试（限流/瞬态 5xx）与不可重试（4xx 语义错误），带指数退避 + 抖动，最大延迟 60s；在 provider 调用统一入口接入。
- **涉及文件**：`crates/cncoder-models/src/provider.rs`（重试策略）、新增 `retry.rs`（判定 + 退避）。
- **验收标准**：① 4xx 语义错误不重试、限流/瞬态 5xx 按退避重试；② 尊重 `x-should-retry` 头；③ 单测模拟不同响应头验证行为；④ 不放大既有 401 误重试问题（认证错误归不可重试）。

### P1（能力增强）

#### P1-1 动态模型目录刷新 + 跨 Provider handoff
- **Pi 参考**：`packages/ai` 的动态模型刷新、跨 Provider handoff、OpenAI 兼容选项、Faux Provider 测试。
- **CnCoder 现状**：动态模型列表仅 Gemini/Bedrock/Ollama；缺 OpenAI 等主流供应商动态刷新与 handoff 契约。
- **建议**：扩展动态模型刷新到 OpenAI 兼容端点；定义跨 Provider handoff 契约（失败后切换到兼容 provider 并透传必要能力），用 Faux Provider 做可重复测试。
- **涉及文件**：`crates/cncoder-models`（模型目录 + handoff）、`provider.rs`。
- **验收标准**：① OpenAI 兼容端点可动态拉取模型列表；② 失败 handoff 到兼容 provider 有单测（Faux Provider）；③ 能力（工具/流式）在 handoff 后不丢失。

#### P1-2 会话持久化品牌类型 ID + 回放契约
- **Pi 参考**：`packages/durable/types.ts`（749 行，品牌类型 `ConversationId`/`EntryId`/`TaskId`/`Seq`，`ROOT_CONVERSATION_ID=1`）、会话回放/分支。
- **CnCoder 现状**：`session.rs` 用普通字符串/整数 ID，无编译期防误用；rewind/分支持久化契约不完整。
- **建议**：引入新类型品牌化会话/条目/任务 ID（`struct ConversationId(u64)` 等），持久化层统一读写；明确回放与分支的序列化契约（ID 不跨会话串号）。
- **涉及文件**：`crates/cncoder-core/src/session.rs`、`session_store`（持久化）。
- **验收标准**：① ID 类型编译期防混用；② 会话回放后分支/rewind 状态与运行态一致（单测）；③ 旧会话数据可迁移读取（向后兼容）。

#### P1-3 服务端严格协议 + 多客户端会话路由
- **Pi 参考**：`packages/protocol`（`PROTOCOL_VERSION=8`、TypeBox 严格 schema、`ClientHello`/`ServerHello`、`additionalProperties:false`）、`packages/server/session-router.ts`（312 行，`ClientAttachment`、多客户端路由）。
- **CnCoder 现状**：`cncoder-server` 无版本化握手与多客户端会话路由。
- **建议**：在 server 引入协议版本握手（ClientHello/ServerHello + 严格 schema 拒绝未知字段）；实现会话路由器，支持多客户端 attach 同一会话、事件按 attachment 路由。
- **涉及文件**：`crates/cncoder-server/src/protocol.rs`（新增握手）、`session_router.rs`（新增路由）。
- **验收标准**：① 版本不匹配握手被拒；② 多客户端可 attach 同一会话并各自收事件（单测/集成）；③ 未知协议字段被拒。

### P2（长期演进）

#### P2-1 评估 harness（对齐 Pi evals）
- **Pi 参考**：`packages/evals/harness.ts`（537 行，测试基座 + `vitest-evals` 集成 + `TranscriptEvent`）。
- **CnCoder 现状**：无系统化 agent 评估 harness。
- **建议**：新增 `cncoder-evals` crate（或测试模块）：提供固定任务集 + 转录事件记录 + 指标（成功率/步数/token/工具错误率），可离线回放。
- **涉及文件**：新增 `crates/cncoder-evals`、`cncoder-core` 暴露转录事件接口。
- **验收标准**：① 至少一个固定任务集可运行并产出指标；② 转录事件可重放；③ 接入 CI 可选门禁。

#### P2-2 遥测契约化（对齐 Pi telemetry）
- **Pi 参考**：`packages/telemetry` 回调式遥测契约。
- **CnCoder 现状**：`telemetry.rs` 已有匿名/批量/静默失败客户端，但契约偏内部。
- **建议**：把遥测事件抽成稳定对外契约（trait + 事件枚举），允许插件/宿主注入自定义 sink，保持默认关闭与匿名。
- **涉及文件**：`crates/cncoder-core/src/telemetry.rs`。
- **验收标准**：① 事件契约稳定（语义化版本化）；② 可注入自定义 sink；③ 默认行为不变（关闭/匿名/静默失败）。

## 4. 实施路线图与建议

- **阶段一（P0，约 1–2 周）**：P0-1 扩展点 → P0-2 工具校验 → P0-3 精细重试。彼此独立可并行，但都改 agent/provider 热路径，需各自独立回归。
- **阶段二（P1，约 2–3 周）**：P1-1 模型目录/handoff → P1-2 会话品牌 ID → P1-3 服务端协议/路由。P1-3 涉及 server 新接口，需先定协议再实现。
- **阶段三（P2，长期）**：P2-1 evals、P2-2 遥测契约化，作为质量与可观测性演进。
- **风险与依赖**：
  - P0-1/P0-3 改 agent/provider 热路径，须严格做缓存分层与回归（避免击穿 prompt cache、误重试）。
  - P0-2 引入运行时校验器需控制性能（缓存），默认宽松以不破坏现有工具。
  - P1-2 品牌 ID 需数据迁移（旧会话可读），建议新类型 + 兼容读取层。
  - P1-3 新协议需前后端/客户端同步，建议加协议版本号并保留兼容窗口。
  - 全程遵循：先写测试/契约 → 实现 → 全工作区 `cargo test`/clippy/前端 tsc 回归，改完必验证产物冒烟。

## 5. 明确不做（架构不同/不适用）

- **TUI 差分渲染（Pi `tui`）**：cncoder 为 Tauri GUI，非终端 TUI，不引入终端渲染栈。
- **Pi 特定 TypeScript 生态（TypeBox 直接依赖、vitest-evals 直接依赖）**：以等价 Rust 能力实现契约，而非照搬 TS 依赖。

## 6. 实施计划

根据以上计划。**先要对计划中发现的问题和修复提升方案进行逐项严格审查，确认本计划可行，然后将按阶段实施**
