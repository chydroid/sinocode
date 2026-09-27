# Pi 提升计划 P1/P2 实施计划（P0 已完成）

> 状态：**待批准，未实施**。批准前不修改任何项目代码。
> 日期：2026-09-27。基线：workspace 版本 1.0.395，8 个 workspace 成员。
> 上游文档：[pi-advanced-improvement-plan.md](file:///e:/develop/cncoder/.trae/documents/pi-advanced-improvement-plan.md)

## 0. 审计结论（以代码为准，逐项复核）

### P1-1 动态模型目录刷新 + handoff —— 判定属实：**半完成，缺口在收尾三层**

- 库层 provider 已齐备：`ModelProvider::list_models()` trait 异步方法（默认返回 `UnsupportedFeature`）在 [provider.rs L1394](file:///e:/develop/cncoder/crates/cncoder-models/src/provider.rs#L1394)；OpenAI 兼容 `GET /models`（[L1826](file:///e:/develop/cncoder/crates/cncoder-models/src/provider.rs#L1826)）、Gemini、文心（L4390）、Ollama（L4720）、Bedrock 均已实现，包装器全部桥接。
- handoff Faux 单测已存在：[failover.rs L642-L764](file:///e:/develop/cncoder/crates/cncoder-models/src/failover.rs#L642)（能力不丢失 + 降级契约两个测试），本次只做回归确认。
- 缺口①：[router.rs L773](file:///e:/develop/cncoder/crates/cncoder-models/src/router.rs#L773) `ModelRouter::list_models(&self, &str) -> Option<&[String]>` 仍同步返回静态 `config().available_models`，无动态拉取/缓存/TTL/强制刷新/失败回退。
- 缺口②：server 仅有 `GET /api/models`（[models.rs L16](file:///e:/develop/cncoder/crates/cncoder-server/src/handlers/models.rs#L16)，走静态列表），路由表（[main.rs L513](file:///e:/develop/cncoder/crates/cncoder-server/src/main.rs#L513)）无刷新端点。
- 缺口③：GUI 无刷新入口。模型列表经 Tauri 命令 `list_available_models`（[lib.rs L4839](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs#L4839)，同样只读静态 config）与 `list_configured_providers`（L4894）获得；前端在 [ChatPanel.tsx L3084-3139](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx#L3084) 挂载时与 `config-changed` 事件时加载，无刷新按钮/命令。
- 同步 `list_models()` 调用点共 8 处：server 2、Tauri 4、CLI 2。方案保留该同步方法签名不变，避免无关 churn。

### P1-2 品牌类型 ID + 回放契约 —— 判定属实：**已有半成品新类型，持久化层与 rewind 回放有缺口**

- [session.rs L32](file:///e:/develop/cncoder/crates/cncoder-core/src/session.rs#L32) 已存在 `pub struct SessionId(pub String)`（字段完全 public，编译期防护为零）；`Session` 内部 id/parent_session_id 已用 SessionId，但 `SessionData`（持久化 DTO，[session_store.rs L117-167](file:///e:/develop/cncoder/crates/cncoder-core/src/session_store.rs#L117)）与 `SessionMetadata`（L73）的 id/parent_session_id 均为裸 `String`，SQLite 索引同样是 TEXT 列。
- **rewind 回放缺口属实**：`rewind_undo_snapshot` 是纯内存字段，[from_data() L705 硬编码恢复为 None](file:///e:/develop/cncoder/crates/cncoder-core/src/session.rs#L705)；且 [MessageRewindSnapshot L24-32](file:///e:/develop/cncoder/crates/cncoder-core/src/message_rewind.rs#L24) 只有 `Debug, Clone`，未实现序列化。即 rewind 后重开应用无法 undo，回放态与运行态不一致。
- 分支链路 parent_session_id 已持久化并恢复（to_data L740 / from_data L706）。
- 向后兼容机制成熟：SessionData 大量 `#[serde(default)]` 字段、JSON 为权威源 + SQLite 仅索引、.bak 恢复链路。新字段加 `#[serde(default)]` 即可旧文件直读。
- SessionId 在全仓仅 session.rs(16 处)/lib.rs(1 处) 使用；[protocol.rs L29](file:///e:/develop/cncoder/crates/cncoder-core/src/protocol.rs#L29) 的 `type SessionId = String` 是同名别名、属于未接线的孤岛模块，本次不动。
- 架构差异（影响照搬范围）：消息是 `Vec<ChatMessage>` 按下标定位（无稳定 EntryId），工具调用 ID 由 provider 生成（call_id String），快照 ID 已是 `Uuid`。Pi 的 EntryId/TaskId/Seq 在 cncoder 没有一一对应物，强行引入需改动 cncoder-models 的 ChatMessage 与 GUI 全链路，收益低。**建议品牌化范围收敛到真正跨边界、会串号的 ID（见 §2 待决项 D2）**。

### P1-3 严格协议 + 多客户端路由 —— 判定属实：**均无，但有两个可利用现状**

- 无版本握手：只有 `GET /api/version`（[main.rs L444](file:///e:/develop/cncoder/crates/cncoder-server/src/main.rs#L444)）返回应用版本；所有请求 DTO（[types.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/types.rs)）均为普通 serde，未拒绝未知字段。
- 无多客户端路由：SSE 仅存在于 `POST /sessions/{id}/chat` 的**发起连接**；[state.rs L44](file:///e:/develop/cncoder/crates/cncoder-server/src/state.rs#L44) `session_event_txs` 是 `session_id -> 单个 mpsc::Sender`，第二个客户端无法 attach 同一会话。已有基础：SSE 事件带递增 id 且支持 `Last-Event-ID`（[chat.rs L36-50](file:///e:/develop/cncoder/crates/cncoder-server/src/handlers/chat.rs#L36)），可演进为 attachment 级 seq。
- 可利用现状①：[protocol.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/protocol.rs) 孤岛模块已有 ProtocolRequest/ProtocolEvent DTO（含 Ping/Pong、session_id 等），但无 server/router/握手/版本号，且体量过大未接线。**建议 server 端定义小而严格的独立协议，不反向依赖该孤岛模块**（避免拖入无关 DTO）。
- 可利用现状②：Tauri GUI **不消费** cncoder-server 的 HTTP API（全仓前端无 `/api/*` fetch/EventSource，全走 invoke）。因此 P1-3 不存在 Tauri 前端同步问题，兼容窗口只影响外部 HTTP 客户端；不改动 Tauri GUI。

### P2-1 评估 harness —— 判定属实：**完全缺失，但复用基础好**

- workspace 无 evals crate（成员仅 8 个）；`tests/scenario/` 仅一份手工测试说明 README。
- 可复用：`AgentStreamEvent`（[agent.rs L881 起](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L881)，已 Serialize/Deserialize，且会话 JSON 的 `events` 字段就在持久化它）天然是 TranscriptEvent；CLI 已有 [headless.rs](file:///e:/develop/cncoder/crates/cncoder-cli/src/headless.rs#L20)（HeadlessConfig/HeadlessEvent JSONL/HeadlessResult 含 tokens/iterations/success/duration）可作 live 模式底座；cncoder-core 集成测试已有 Faux provider + 注册假工具的离线驱动范式（`crates/cncoder-core/tests/common/mod.rs`、`tests/integration/agent_test.rs`）。

### P2-2 遥测契约化 —— 判定属实：**有事件枚举与全局单例，无 sink 抽象/版本契约**

- [telemetry.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/telemetry.rs#L24)：`TelemetryEvent`（8 变体、tagged enum）已存在，但 `TelemetryClient`（L138）把缓冲、统计、HTTP POST、匿名 ID 全部揉在具体类型里；全局函数（L468 起）直接操作全局单例。宿主无法注入自定义 sink，事件契约无版本号。
- 必须保持的默认行为：`enabled: false`（L101）、匿名 ID、批量、flush 失败静默（已有测试 `test_flush_to_invalid_endpoint_silently_fails`）。

---

## 1. 实施顺序与总体原则

顺序：**阶段 A = P1-1 收尾 → 阶段 B = P1-2 → 阶段 C = P1-3（协议契约先确认）→ 阶段 D = P2-2 → 阶段 E = P2-1**。
每项独立提交节奏（但按约束不 commit）、独立回归；先写测试/契约再实现；不扩大范围。

通用验证（每项完成后）：

```powershell
$env:PROTOC='C:\protoc\bin\protoc.exe'
cargo test -p <涉及 crate>
cargo clippy --workspace --all-targets -- -D warnings   # 零警告
cargo fmt --all -- --check
```

涉及 GUI 时追加：`gui` 目录 `npm run typecheck`（tsc）与 `npm test`（vitest 相关文件）；完成后做 EXE 产物冒烟。
版本号：每个阶段完成递增 workspace patch（1.0.395 → 396…，单一版本源），**仅改号与 CHANGELOG，不 commit / 不打包 / 不发版 / 不 push**（除非你另行明确要求）。

---

## 2. 待你拍板的设计决策（D1-D5）

- **D1（P1-1 列表语义）**：动态拉取成功时，返回「动态目录 ∪ 静态 config.available_models」并集（动态在前），保证端点偶发漏报/权限不全时用户已配置模型不消失；失败或不支持动态目录时静默回退静态列表（warn 日志）。TTL 默认 300 秒，强制刷新绕过 TTL。
- **D2（P1-2 品牌化范围，重要）**：Pi 的 ConversationId/EntryId/TaskId/Seq 是 u64 自增；cncoder 会话 ID 是文件名型 String（UUID 与可读格式并存，**不能改 u64，否则旧会话全灭**）。建议：
  1. `SessionId` 字段私有化（`SessionId(String)` + `as_str()`/`From<String>`/`From<&str>`/`FromStr`/`AsRef<str>`，serde transparent 保持线上 JSON 完全不变）；
  2. 新增 `SnapshotId(Uuid)`（transparent）替换 `SessionSnapshot.id: Uuid`；
  3. 持久化 DTO（SessionData/SessionMetadata/SQLite）**线格式保持 String 不动**，在边界统一经 SessionId/SnapshotId 转换（兼容读取层）；
  4. **不**引入 EntryId/TaskId（无对应架构实体，churn 巨大），在代码注释中写明该取舍。
  即：用 String-based 品牌新类型实现「编译期防混用 + 旧数据零迁移直读」，而不是照搬 Pi 的 u64。
- **D3（P1-3 握手形态）**：不引入新 socket/websocket。采用**无状态 HTTP 握手**：`POST /api/protocol/hello` 交换版本 → 客户端后续请求带 `X-Protocol-Version` 头，中间件按 [MIN, CURRENT] 校验，越界返回 `426 Upgrade Required` 结构化错误；兼容窗口内「不带握手头」的旧客户端按旧宽松语义放行。多客户端路由新增 `GET /api/sessions/{id}/events` SSE fan-out + 内存环形回放缓冲；现有 `/chat` SSE 行为不变，只额外向路由器广播。
- **D4（P1-3 严格性执行方式）**：新增 `NegotiatedJson<T>` 提取器 + `KnownFields` 小 trait（声明式宏生成）：协商为 v1 的客户端，请求体先解析为 Value 做**顶层**未知字段拒绝，再反序列化；旧客户端走原宽松路径。v1 只保证顶层严格（嵌套严格留待 v2，契约会写明）。
- **D5（P2-1 门禁形态）**：新增 `cncoder-evals` crate，离线回放任务（Faux provider + 脚本化工具，零网络、确定性）作为普通 `cargo test` 随 CI 必过；真实模型任务 `#[ignore]` + `CNCODER_EVAL_LIVE=1` 手动触发，CI 增加一个 workflow_dispatch 的 live-evals 可选 job。

---

## 3. 阶段 A：P1-1 收尾（router TTL 缓存 + server 端点 + GUI 入口）

### A.1 cncoder-models：router 异步动态目录

文件：[router.rs](file:///e:/develop/cncoder/crates/cncoder-models/src/router.rs)

- 新增 `const MODEL_CATALOG_TTL_SECS: u64 = 300;` 与
  `struct CachedCatalog { fetched_at: std::time::Instant, models: Vec<String> }`；
  `ModelRouter` 增加字段 `catalog_cache: Arc<Mutex<HashMap<String, CachedCatalog>>>`。
  用 `Arc<Mutex<_>>` 而非裸 Mutex，使手动 `Clone`（L196-211）共享同一份缓存（Clone impl 中带过该字段）。
- 新增方法（不改动现有同步 `list_models`）：
  - `async fn list_models_cached(&self, provider: &str, force_refresh: bool) -> Vec<String>`：TTL 命中直接返回；未命中/force 调 `provider.list_models()`，成功后写缓存并返回**动态 ∪ 静态**并集（去重、动态在前）；`UnsupportedFeature` 或网络错误 → warn 日志 + 回退静态列表（永不把错误抛给列表 UI）。
  - `pub async fn refresh_catalog(&self, provider: Option<&str>, force: bool) -> HashMap<String, Vec<String>>`：单 provider 或全部 provider；多个 provider 用 `futures::future::join_all` 并发刷新，单 provider 失败隔离不影响其他。
  - `pub fn is_model_known(&self, model: &str) -> bool`：静态列表 ∪ 缓存目录，供切换校验使用。
- failover handoff：不改决策逻辑；handoff 后上层可用 refresh_catalog 重刷目标 provider（能力位仍来自 provider.config，现有 Faux 契约测试继续守护）。

测试（router.rs #[cfg(test)]，Faux provider 复用 failover.rs 风格）：
1. 首次调用触发动态拉取，TTL 内第二次不发起请求（用调用计数 AtomicUsize 验证）；
2. force_refresh=true 绕过 TTL；
3. 动态拉取报错 → 返回静态列表且不写缓存（下次仍重试）；
4. 不支持动态目录（默认 trait 实现）→ 静态回退；
5. 动态 ∪ 静态并集去重、动态在前；
6. Clone 后的 router 共享缓存（TTL 命中）；
7. 既有 `test_p1_1_handoff_*` 两测试不回归。

### A.2 cncoder-server：刷新端点与切换校验

文件：[handlers/models.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/handlers/models.rs)、[types.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/types.rs)、[main.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/main.rs)

- 新增 `POST /api/models/refresh`，请求体 `RefreshModelsRequest { provider: Option<String>, #[serde(default)] force: bool }`，返回与 GET 相同的 `Vec<ModelInfo>`（强制动态拉取后的目录）。
- `GET /api/models` 保持静态快速路径不变（刷新是显式动作）。
- `switch_model` 与 `validate_model_exists` 的模型存在性判定从「仅静态 config」改为 `router.is_model_known()`（静态 ∪ 缓存），使刷新发现的模型可直接切换；模型名字法校验不变。
- main.rs 路由表注册 + 现有 auth 中间件自动覆盖。

测试（server 内 axum 应用测试，复用 make_test_state）：
- refresh 对未配置动态端点的 provider 返回 200 与静态列表（回退路径）；
- 切换到「仅在缓存目录中」的模型被接受；未知模型仍 400；
- 路由表存在性（tower::ServiceExt 调用）。

### A.3 GUI（Tauri + React）：刷新入口

- [lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs)：新增命令
  `refresh_model_catalog(provider: Option<String>, force: Option<bool>) -> Result<Vec<RefreshedProviderModels>, String>`，
  返回 `{ name, provider_type, available_models }[]`（过滤 `__cncoder_auto__`）；注册到 invoke_handler；在命令注册处与既有命令风格一致（读锁 → router 刷新）。
- [ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)：模型下拉框头部/底部加小刷新图标按钮（loading 态 spinner、禁用防连点、失败 toast 提示）；成功后同时更新 `availableModels`（并集）与 `providerModelsMap`，沿用既有 `config-changed` 刷新管线。
- i18n：zh-CN/en 增加「刷新模型列表/刷新失败」文案（遵循现有 i18n 结构）。
- 前端测试：为刷新成功/失败的状态更新补一个 vitest（若 ChatPanel 整体挂载成本过高，则把 merge 逻辑抽成纯函数测试）。

风险与处理：
- 动态端点慢导致 UI 卡顿：刷新走独立命令、并发 provider、单 provider 超时由 reqwest 既有超时保证；不阻塞列表加载。
- 缓存与 config 热重载：热重载重建 router 后缓存为空，等同自然过期，不做跨重建共享。
- 脏数据端点返回超长列表：返回数量打日志，不截断（切换仍走名字法校验）。

---

## 4. 阶段 B：P1-2 品牌类型 ID + rewind 回放契约

### B.1 SessionId 收紧与 SnapshotId

文件：[session.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/session.rs)（+ 受影响调用点）

- `SessionId`：字段私有化；补 `as_str()`、`From<String>/From<&str>`、`FromStr`、`AsRef<str>`、`Borrow<str>`（供 HashMap 查找），`#[serde(transparent)]` 显式标注（newtype 线格式本就等同 String，行为不变）；修正 session.rs/lib.rs 内全部构造与 `.0` 访问。
- 新增 `SnapshotId(Uuid)`（transparent，derive Hash/Eq/Copy 等），替换 `SessionSnapshot.id: Uuid` 及 create_snapshot 等使用点；线格式保持 Uuid 字符串不变。
- 不改：protocol.rs 别名、GUI/server/CLI 的裸 String 传输边界（在 core 边缘转换）、SessionMetadata/SessionData 字段类型（保持 String）。

### B.2 rewind 快照持久化（回放契约核心）

文件：[message_rewind.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/message_rewind.rs)、session.rs、[session_store.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/session_store.rs)

- 给 `MessageRewindSnapshot` 加 `Serialize, Deserialize`（字段均已可序列化）。
- `SessionData` 增加 `#[serde(default, skip_serializing_if = "Option::is_none")] pub rewind_undo_snapshot: Option<MessageRewindSnapshot>`（默认 None；旧文件直读）。
- `to_data()` 输出该字段；`from_data()` 恢复它（替换硬编码 None）；恢复时校验 `visible_message_count <= messages.len()` 等基本一致性，异常则丢弃快照（容错）。
- 兼容读取层：在 session.rs/session_store 增加集中转换注释与 `impl From<SessionId> for String`/反向，确保所有 id 进出 DTO 只走一条路径；`extract_metadata` 等裸 JSON 读取保持现状。
- SQLite schema 不变（不索引该字段，JSON 仍为权威源）。

测试（session.rs / session_store.rs 单测，全部临时目录、零网络）：
1. **品牌防混用（编译期）**：测试代码中构造函数只接受对应类型（通过编译即验证）；SessionId serde 往返仍是裸 JSON 字符串；
2. **旧格式兼容**：手写最小旧版 SessionData JSON（无 snapshots 之后所有新字段，含无 rewind_undo_snapshot）→ `serde_json::from_str` + `from_data` 成功，`has_rewind_undo()==false`；
3. **rewind 回放一致**：新会话 → rewind_to_message → to_data/Save → load/from_data 重建 → `has_rewind_undo()==true` → `undo_rewind()` 恢复回滚前消息且计数一致；
4. **分支回放一致**：branch 后保存/重建 → parent_session_id 链接保持、标题/消息一致（在现有 test_session_branch 之上加持久化往返）；
5. SnapshotId 序列化与旧 Uuid 字符串 JSON 等价；
6. 现有 save/load/list/.bak 恢复测试全部不回归。

风险：
- SessionId 私有化可能波及未发现的构造点：以 `cargo test --workspace` + clippy 全量验证；GUI 只用 String 不受影响。
- rewind 快照会增大会话 JSON（一份消息副本）：它本就是内存中既有开销，且仅最近一次；`skip_serializing_if=None` + rewind 被新操作自然覆盖，体积可接受。

---

## 5. 阶段 C：P1-3 严格协议 + 多客户端会话路由

> **强制门：本节 §5.1 协议契约先经你确认，确认后才写实现代码。**

### 5.1 协议契约草案（v1，待确认）

**版本**：`CURRENT_PROTOCOL_VERSION: u32 = 1`，`MIN_PROTOCOL_VERSION: u32 = 1`。版本号只在发生不兼容变更时 +1；新增可选字段属兼容变更，不升版本。

**握手**：`POST /api/protocol/hello`，无需认证外的额外状态。

```jsonc
// 请求
{ "client_name": "cncoder-cli", "client_version": "1.0.396",
  "protocol_version": 1, "features": ["session-events"] } // features 可省略
// 成功响应 200
{ "protocol_version": 1, "min_protocol_version": 1,
  "server_version": "1.0.396", "features": ["session-events", "models-refresh"] }
// 不兼容 426 Upgrade Required
{ "error": "protocol_version_unsupported",
  "supported": { "min": 1, "current": 1 }, "message": "..." }
```

**后续请求约定**：
- 客户端每个请求带头 `X-Protocol-Version: 1`。
- 中间件：头缺失 → 视为 legacy 客户端，宽松解析、正常服务（兼容窗口），响应头回 `X-Protocol-Version: 1` 与 `X-Protocol-Deprecated: missing-handshake`（仅提示，不阻断）；头存在但 `< MIN` 或 `> CURRENT` → 426 结构化错误。
- 严格请求体：v1 客户端的 POST/PUT JSON **顶层**出现 DTO 未声明字段 → 400 `{ "error":"unknown_field", "field":"xxx" }`；类型错误照常 422/400。嵌套对象的未知字段 v1 不拒绝（v2 候选）。
- 响应体与 SSE 事件：保持现有 JSON 形状；SSE 事件新增统一信封字段时只增不删（见下）。

**会话事件路由（多客户端 attach）**：
- `GET /api/sessions/{id}/events?attachment_id=<uuid 可选，缺省服务端生成>`：建立 SSE attachment。服务端在 HTTP 200 前先校验会话存在（不存在 → 404，区别于静默空流）。
- 事件信封：`{ "seq": <u64, 会话内单调递增>, "attachment_id": "...", "type": "<现有 SseEvent type>", "data": { ...原事件扁平字段... } }`。为保持兼容，token/tool_call 等**原字段继续在顶层平铺**（现有 SseEvent 枚举不变），仅新增 `seq`/`attachment_id` 两个顶层字段（serde `#[serde(default)]` 友好旧消费者）。
- 回放：连接可带 `Last-Event-ID: <seq>`（沿用现有头），服务端从会话环形缓冲（默认保留最近 256 个事件）补发之后的事件；seq 过旧无法补全时先发一个 `event_replay_unavailable` 提示，再推实时事件。
- fan-out：推理任务产生的每个事件同时送达：①现有 /chat 发起连接（行为不变）；②该会话全部 attachments。慢消费者：单 attachment 缓冲（128）满则断开该 attachment 并计数，不影响其他客户端。
- detach：SSE 断开即注销；提供 `DELETE /api/sessions/{id}/attachments/{attachment_id}` 主动摘除（幂等）。
- 生命周期：attachment 注册表与会话事件路由器放在 AppState（`Arc<SessionEventRouter>`），路由器只依赖 SseEvent（可 clone），不持有 Agent/会话实体。

### 5.2 实现拆分（契约确认后）

新增文件：
- `crates/cncoder-server/src/protocol.rs`：版本常量、ClientHello/ServerHello（`deny_unknown_fields`）DTO、错误结构、版本校验函数、`KnownFields` 宏与 `NegotiatedJson<T>` 提取器、协议中间件（legacy 宽松 / v1 严格 / 越界 426）。
- `crates/cncoder-server/src/session_router.rs`：`SessionEventRouter`（`HashMap<session_id, SessionBus>`、`SessionBus` 内含环形回放缓冲 + `HashMap<attachment_id, mpsc::Sender<SseEvent>>`）、attach/detach/publish/replay。

修改文件：
- [state.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/state.rs)：AppState 增加 `event_router: Arc<SessionEventRouter>`；`session_event_txs` 旧表保留给 cancel 用途（或改为经 router 投递，实现时择优并在代码注释说明）。
- [chat.rs](file:///e:/develop/cncoder/crates/cncoder-server/src/handlers/chat.rs)：在现有 tx.send 旁路增加 `event_router.publish(session_id, event)`（薄封装 helper，避免散落双发）。
- [handlers/session.rs] + main.rs：新增 hello/events/attachments 路由；events handler 校验会话存在。
- types.rs：ChatRequest/CreateSessionRequest/SwitchModelRequest 等请求 DTO 注册 `KnownFields`（响应 DTO 不加严，避免输出契约自缚）。

测试（全部 axum 应用内测试，零真实网络/模型）：
1. hello 成功返回版本区间；protocol_version=99 → 426；protocol_version=0（<MIN）→ 426；
2. legacy（无握手头）请求体带未知字段 → 200（宽松）；v1（带头）未知字段 → 400 且错误体含字段名；
3. 两个 attachments attach 同一会话：publish 一串事件后两边收到相同有序事件且 seq 一致；
4. Last-Event-ID 断线重连只收增量；seq 过旧收到 replay_unavailable；
5. 慢消费者断开不影响另一 attachment；
6. attach 不存在的会话 → 404；DELETE attachment 幂等；
7. 现有 /chat SSE、cancel、鉴权中间件、CORS 测试不回归。

风险：
- /chat 双发（旧 tx + router）顺序一致性：以「先发旧 tx 再 publish」固定顺序，attachment 不回灌发起连接（发起连接不在注册表），避免重复。
- 严格化误伤：legacy 路径始终宽松，且 Tauri GUI 不走该 server，外部影响面小；错误体统一结构化便于客户端处理。

---

## 6. 阶段 D：P2-2 遥测契约化

文件：[telemetry.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/telemetry.rs)（单文件内重构，不改调用点语义）

- 定义 `pub const TELEMETRY_SCHEMA_VERSION: u32 = 1;` 与版本化信封：
  `VersionedTelemetryEvent { schema_version, emitted_at: DateTime<Utc>, payload: TelemetryEvent }`（serde 保持 tagged payload；文档注释写明兼容规则：只增变体/可选字段，破坏性变更必须升版）。
- 定义 sink 契约：
  `pub trait TelemetrySink: Send + Sync { fn emit(&self, ev: &VersionedTelemetryEvent); fn flush(&self) {} }`
  （emit 同步、内部自行缓冲；flush 为默认空实现，避免 async trait 复杂度）。
- 内置实现：`NullSink`（默认/关闭）、`HttpTelemetrySink`（迁移现有批量缓冲 + 定时 flush + endpoint POST + 静默失败逻辑）、`CallbackSink`（`Box<dyn Fn(&VersionedTelemetryEvent) + Send + Sync>`，供宿主/插件注入）、`VecSink`（测试收集， behind #[cfg(test)] 或 pub 供 evals 复用）。
- `TelemetryClient` 改为持有 `Arc<dyn TelemetrySink>`；统计摘要逻辑保留；新增 `TelemetryClient::with_sink(config, sink)` 与全局 `init_telemetry_with_sink`；`init_telemetry(config)` 默认按 enabled/endpoint 选择 Http 或 Null（**默认行为不变**）。
- 现有 `TelemetryEvent` 形状与全部 `global_track_*` 函数签名不动，调用方零改动。

测试：
1. 自定义 CallbackSink 能收到带 schema_version=1 的事件；
2. enabled=false 时 sink 不收到事件（默认行为）；
3. HttpTelemetrySink 对无效 endpoint flush 静默失败（迁移现有测试）；
4. 信封 JSON 快照测试（锁定线格式，防止破坏外部消费者）；
5. 缓冲/批量阈值与心跳行为与重构前一致（沿用现有测试）。

风险：全局单例初始化顺序——保持 OnceLock 懒初始化；新增 with_sink 仅在进程启动期调用，文档注明重复 init 的覆盖语义。

---

## 7. 阶段 E：P2-1 评估 harness（cncoder-evals 新 crate）

新增：`crates/cncoder-evals/`（Cargo.toml + src/lib.rs + runner/transcript/metrics/case 模块 + tasks/ + tests/），注册为 workspace 第 9 个成员。

- **case 格式**：`EvalCase { id, description, prompt, fixture_files: IndexMap<路径, 内容>, script: ScriptedTurn[] , expect: Expectations }`；
  `ScriptedTurn` 描述 FauxProvider 的逐轮响应（assistant 文本/工具调用）与脚本化工具返回（按 tool name + 参数匹配）；expect 支持：期望工具调用序列、期望文件最终内容/存在性、期望成功结束、迭代/token 上限断言。
- **transcript**：`TranscriptEvent { seq, elapsed_ms, kind: TranscriptEventKind }`，kind 覆盖 InferenceStart/Token/InferenceComplete/ToolCall/ToolResult/Done/Error（从 `AgentStreamEvent` 映射，提供 `From<&AgentStreamEvent>`）；支持 JSONL 写出与 `Transcript::from_jsonl` 离线读回（满足「可重放」）。
- **runner**：参考 `tests/common/mod.rs` 范式，在 tempdir 内构建 ToolRegistry（内置文件工具 + 脚本假工具）+ 实现 `ModelProvider` 的 ScriptedProvider（确定性零网络）驱动真实 AgentLoop，收集 AgentStreamEvent → Transcript。
- **metrics**：success（断言通过数/总数）、步数（迭代次数）、tokens（in/out，来自 usage 事件）、工具错误率（失败 tool_call/总 tool_call）、耗时；产出 `EvalReport`（JSON + Markdown 渲染，复用相似风格，不引新依赖）。
- **任务集**：`tasks/` 至少 1 个可运行离线任务（建议：「创建文件 → 读取确认」单工具往返任务；再加 1 个工具失败恢复任务）。
- **live 模式（可选）**：`#[ignore]` 测试或示例，基于 CLI headless 的配置装配对真实模型跑 case，需 `CNCODER_EVAL_LIVE=1`；默认永不触网。
- **CI**：普通 `cargo test -p cncoder-evals` 随 test job 必过（确定性）；ci.yml 增加 `evals-live` job，`if: github.event_name == 'workflow_dispatch'`。

测试（harness 自身）：
1. 离线任务集跑通并产出含全部 5 项指标的报告；
2. Transcript JSONL 写出→读回→指标复算一致（重放契约）；
3. 断言失败时报告标注失败项且进程退出码非零（CI 门禁语义）；
4. ScriptedProvider 轮次耗尽/工具脚本失配时给出明确错误而非 panic。

风险：AgentLoop 装配复杂度——先复用 core 测试辅助的最小构造路径；若测试辅助未 pub，则在 evals 内自建最小装配（不修改 core 生产 API，必要的挂钩以 pub(crate)→pub 的最小暴露处理并单独说明）。

---

## 8. 明确不做（沿用上游计划 §5 与本次范围收敛）

- TUI、TypeBox/vitest 等 TS 生态照搬；
- P1-2 不引入 EntryId/TaskId、不把会话 ID 改 u64、不动 SQLite schema 与孤岛 protocol.rs；
- P1-3 不引入 websocket/新二进制端口、不改 Tauri GUI；
- P2-1 不做模型评分器/LLM-as-judge（后续演进项）；
- 不 commit / 不发版 / 不 push；不动工作区既有未提交改动；不重构无关代码。
