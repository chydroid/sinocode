# MCP 协议一致性门禁

> 内置、离线、可回归。`crates/sinocode-tools/tests/mcp_conformance.rs`

## 1. 它解决什么问题

SinoCode 的 MCP client 是**自研实现**（无 `rmcp` / 官方 SDK 依赖），stdio 与
Streamable HTTP 两套传输各自维护 JSON-RPC 类型。此前握手硬编码 `2024-11-05`
且把 `initialize` 响应直接丢弃，这类「协议层行为」靠散落单测挡不住回归：
改一个 header、改一次版本字符串，编译与既有单测都还是绿的。

本门禁用与官方套件同形的判定方式：本地起 scenario server → 驱动**真实的**
`McpHttpClient` → 每条断言记成 check → 与提交的基线比较，**基线通过项退化
或消失即失败**。

```bash
# 日常（CI 的 Test job 会跑，workspace 全量测试也已覆盖）
cargo test -p sinocode-tools --test mcp_conformance -- --nocapture

# 复核后升级基线（会重写 baseline，必须人工 review diff）
SINOCODE_UPDATE_MCP_BASELINE=1 \
  cargo test -p sinocode-tools --test mcp_conformance -- --nocapture
```

逐条结果写到 `target/mcp-conformance-checks.json`（不进版本库），CI 会作为
artifact 上传。基线文件：`crates/sinocode-tools/tests/mcp_conformance_baseline.json`。

## 2. 当前覆盖

11 个 scenario / 41 条 check，全部在 `passing`，`failing` 为空：

| scenario | 钉住的契约 |
|---|---|
| `initialize` | 请求受支持的 `protocolVersion`、发送 `notifications/initialized`、声明 `clientInfo`；能力表只含已实现的 `logging`（不声明未实现的 `sampling`/`roots`） |
| `version-header` | 协商结果可被读取；握手请求不带版本头，后续请求与通知带 `MCP-Protocol-Version` |
| `downgrade` | 服务端回 `2024-11-05` 时接受降级，并按降级后的版本发头 |
| `unknown-version` / `missing-version` | 服务端回未知版本或不回版本时按兼容模式继续，不伪造版本头、不让服务器不可用 |
| `session-id` / `no-session-id` | `Mcp-Session-Id` 正确透传；服务端没给时不得伪造 |
| `tools` | `tools/list` 全量解析、`tools/call` 原样传远端名、文本 content 抽取 |
| `sse` | `text/event-stream` 响应里 `data:` 行解析 |
| `sse-tool-list-changed` | SSE 流里先推 `notifications/tools/list_changed` 再给结果：通知代次必须 +1，且随后的 `tools/list` 结果不得被吞掉 |
| `jsonrpc-error` | 失败标记与服务端的错误消息不得丢失 |

判定规则（与 Pi `test/mcp-conformance/run.ts` 一致）：

- 基线里 `passing` 的 check 缺失或变 fail → 回归，测试失败；
- 新出现的 fail（未登记在 `failing`）→ 回归，测试失败；
- 场景整体没跑 → 回归；fail → pass 只报告、不阻断；
- `baseline.conformance` 与套件常量不一致 → 直接失败，要求复核后重建基线。

## 3. 为什么没有直接跑官方 `@modelcontextprotocol/conformance`

Pi（`D:\develop\pi`）在 CI 里跑 pinned `@modelcontextprotocol/conformance@0.2.0-alpha.11`
的 **client 模式**：官方套件启动 scenario HTTP server，被测 client 由 `--command`
拉起，完成 2025-03-26 / 2025-06-18 / 2025-11-25 的握手与 OAuth 回环。

直接搬到这里不成立，原因有三：

1. **被测方向不匹配**。官方 `server` 子命令只接受 `--url`（HTTP MCP server），
   而 SinoCode 的 `--mcp-server` 是 **stdio NDJSON**，没有 HTTP 监听；官方
   `client` 子命令则要求被测方按场景连 HTTP server 并调用指定工具，需要另写
   一个 Rust adapter binary。
2. **协议能力与 OAuth 未就绪**。SinoCode 客户端此前硬编码 `2024-11-05`，且
   OAuth 明确挂起（`docs/mcp-oauth-assessment.md:116`）；官方 client 场景里
   大量是 `auth/*`，照搬只会把多数场景登记成「预期失败」，挡不住真实回归。
3. **运行前提不同**。Pi 的 runner 明确要求 POSIX shell + Node 22 + 首次联网拉包
   （`run.ts:286-289` 对 win32 直接返回失败），而本项目 CI 有 Windows matrix，
   本机开发也以 Windows 为主。

因此本轮先把**能实证、能挡回归的那部分**做成离线门禁，同时修掉它暴露的
协议缺陷（版本协商）。这不是「用自制单测替代官方套件」，两者覆盖面不同：
自建套件守的是本项目现有实现的回归，官方套件守的是对协议标准的符合度。

## 4. 接入官方套件的前置条件

按依赖顺序，满足后再立项（不要只做第 1 步就宣称接入完成）：

1. 协议版本协商升级到 `2025-11-25`，补 Streamable HTTP 会话生命周期与
   GET SSE 长连接（`tools/list_changed` 通知消费点已在本轮落地，见 §6）；
2. 决定 MCP OAuth 是否立项（当前结论是「现在不做」，改动需先推翻该评估）；
3. 二选一：给 `--mcp-server` 增加 Streamable HTTP 模式（走官方 `server --url`），
   或新增一个 conformance adapter binary（走官方 `client --command`）；
4. runner 用 pinned 版本 + `baseline.json` + `pass → fail` 判定，CI 放 Linux job，
   并保留本自建套件（离线、覆盖本机开发路径）。

## 5. 新增协议行为时的约定

改 `crates/sinocode-tools/src/mcp/` 或 `mcp_server.rs` 的握手、header、通知、
结果解析行为时：

- 在 `mcp_conformance.rs` 加对应 scenario / check，**不要只加断言不登记基线**；
- 本地先跑一次门禁，确认新 check 真能挡住改动（可临时改坏实现验证变红）；
- 需要更新基线时用 `SINOCODE_UPDATE_MCP_BASELINE=1` 生成并 review diff；
- 禁止把真实失败直接写进 `failing` 了事——那等于把回归合法化。

## 6. `notifications/tools/list_changed` 的上层刷新链路

本轮把此前被吞掉的通知接成了完整闭环，分三层：

| 层 | 位置 | 职责 |
|---|---|---|
| 协议层 | `mcp/mod.rs::ToolListGeneration` | stdio 通知 match、HTTP SSE 事件、JSON 响应三处共用 `observe_notification()`，命中即代次 +1 |
| 客户端 | `McpClient::tool_list_generation()` / `mark_tool_list_changed()` | 两种传输统一读代次；宿主也可主动标记「工具表可能已变」 |
| 上层 | `AgentLoop::poll_mcp_tool_changes()`（`agent/mcp_tools.rs`） | `run_turn` 主循环每轮开头比对所有客户端代次之和，变化才 `refresh_mcp_tools()` |

**为何不在收到通知的瞬间刷新**：stdio 只有一条 stdin 写端，此刻重入
`tools/list` 会与在途请求争抢；HTTP SSE 同理仍在事件流中。延后到轮次边界
才不会破坏在途请求。

### 客户端 stdio 常驻 reader（2026-11-15 补齐）

旧实现的每个请求自己持 stdout 锁逐行读，因此**完全没有在途请求时没人在读
stdout**：服务端空闲推送要等下一次请求才被解析，并发响应还得靠
`early_responses` 暂存「代读」到的别人的响应。现改为：

| 层 | 位置 | 职责 |
|---|---|---|
| 常驻读取任务 | `mcp/stdio_reader.rs::drive_stdio_reader`（由 `StdioMcpClient::start` 装配） | 独占 stdout，逐行解析；通知即时回调宿主，响应按 JSON-RPC id 投递 |
| 分发器 | `ResponseRouter`（`register` / `deliver` / `mark_closed`） | 请求侧注册 oneshot 后写 stdin；EOF 广播 `Closed` 并让后续请求立即失败，不再空等 300s |
| 通知处理 | `handle_stdio_notification` | 取消（cancel token）/ 进度 / 日志 / 工具表变更（推进代次），只读观测与转发，不重入 `tools/list` |

`early_responses` 暂存表与 `MAX_MISMATCH` 兜底随之删除：响应从不「读错行」。
`cancel`、`Drop`（终止进程树 + abort reader）、300s 超时、EOF 带 stderr 诊断
的语义保持；`stop → start` 会换掉旧 router，避免上一次 EOF 的 closed 标记
让新连接的请求立即失败。

契约由 `scripts/check-wiring.ps1` 三条（`mcp-stdio-reader-assembly` /
`mcp-stdio-response-router` / `mcp-stdio-notification-handler`）守住，
`crates/sinocode-tools/src/mcp/tests.rs` 的 duplex 时序用例与
`mcp_conformance.rs` 的 `stdio-idle-notifications` scenario（4 条 check，已登记
基线）覆盖「空闲期零请求收到通知」「乱序响应（含字符串 id）各归其主」
「EOF 立即关单」「坏行只让最老请求失败」。

**边界（不宣称严格端到端实时）**：客户端侧任意空闲期下行现在都能被实时读到；
本项目自带的 MCP server 仍按 §"Server 侧" 的节奏**只在每条响应之后**比对并
补发 `notifications/tools/list_changed`（stdio 单流，不能插在在途响应中间），
所以服务完全空闲时变更仍要等下一次请求由 server 下发。健康 watchdog
（每 60s）与 `/mcp refresh` 继续作为兜底。

### Client 侧能力声明（2026-12-02）

客户端 `initialize` 的 `capabilities` 只声明 `logging`：`notifications/message`
有真实处理入口（日志级别映射）。`sampling` / `roots` 反向请求未实现，故不声明——
虚报会让服务端发起 `sampling/createMessage` / `roots/list` 后一直等待超时。
stdio 与 HTTP 两条路径共用 `client_initialize_params()`
（`crates/sinocode-tools/src/mcp/mod.rs`），回归由
`test_client_initialize_capabilities_only_logging` 守住。

### Server 侧（2026-11-15 补齐）

`mcp_server.rs` 现在声明 `capabilities.tools.listChanged = true`，并在 `serve()`
的每条响应之后比对 `ToolRegistry::tool_list_generation()`，有变化就补发一条
`notifications/tools/list_changed`。四条约束：

- **握手完成前不发**：客户端还没声明自己能处理通知；
- **代次没变不重复发**，一次变更只发一条；
- **多次连续变更合并**：三次注册只在下一次请求时发一条，客户端重拉一次即可；
- **只在响应之后发**：stdio 只有一条输出流，在请求处理中途插一行会与在途
  响应交错，客户端的逐行解析会错位。

代次由 `ToolRegistry` 维护，只在改变 `all()` 结果的写路径递增（注册、注销、
清空、延迟工具装载、MCP 工具展开/注销）；只改延迟池或只改按需目录不算变更，
避免虚假通知。构造 `McpServer` 时以当时代次为基线，否则握手后第一条请求就会
误报「工具表变了」。

Server 侧契约由 `crates/sinocode-tools/tests/mcp_server_protocol.rs` 守：
3 个用例，用 `tokio::io::duplex` 驱动**生产 `serve()`**，断言能力声明、握手前
不发、响应之后发、不重复、多次变更合并、以及重拉 `tools/list` 能看到新工具。
断言不用「超时即无输出」（取消 `read_line` 有 cancel-safety 隐患），而是
「再发一条请求，下一行必须是它的响应」——多推或提前推都会让断言变红。

两侧的分工仍是：server 只在响应之后补发，client 在轮次边界比对代次后重拉。
客户端自 2026-11-15 起有常驻 reader（见上），空闲期到达的下行会被实时读取；
server 侧的「空闲不发」是 stdio 单流的有意节奏，不是客户端读不到。
