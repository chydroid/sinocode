# RPC 与 HTTP 控制面契约

> 两种「让外部程序驱动 SinoCode」的方式：长驻 RPC（`--mode rpc`）与本地 HTTP 服务。
> 单行输出格式见 [json.md](json.md)，库嵌入见 [sdk.md](sdk.md)。

## 1. `--mode rpc`：stdin/stdout JSONL 持久会话

```bash
sinocode --mode rpc
```

- **装配一次、持久复用**：`RpcSession::assemble` 建好 `AgentCore`，多轮 `prompt` 共享上下文。
- **stdin**：每行一个 JSON 请求（LF 分帧，载荷内无裸换行）。
- **stdout**：每行一个 JSON 出站记录，由单写任务顺序输出，事件与响应不交错。
- **stderr**：日志/诊断。解析方只读 stdout。
- **EOF**：stdin 关闭后等当前 turn 结束再退出，不静默杀任务。

### 请求（`RpcRequest`）

`id` 是**顶层可选字段**，响应原样带回；`type` 为内部 tag（snake_case）。

| `type` | 额外字段 | 行为 |
|---|---|---|
| `prompt` | `message: string` | 跑一轮，累积上下文；事件透传，结束给 `response` |
| `abort` | — | 取消当前 turn（child token + task abort 双通道） |
| `get_state` | — | 返回 `model / busy / message_count / iterations / prompt_tokens / completion_tokens` |
| `get_messages` | — | 返回 `messages: [{role, content}]` |

```json
{"id":"1","type":"prompt","message":"列出 src 下的文件"}
```

### 出站（`RpcOutbound`）

```json
{"type":"response","id":"1","command":"prompt","success":true,"data":{"output":"...","aborted":false}}
{"type":"event","event":{"type":"tool_call_start","iteration":1,"tool":"list_directory","arguments":"{}"}}
```

- `response`：`id`（请求无 id 时省略）、`command`、`success`、`data`（可省略）。
- `event`：内嵌 `HeadlessEvent`，字段表见 [json.md](json.md) §2。
- `prompt` 的 `response` **异步到达**：请求行只表示受理，等 `done` 事件或
  `command=prompt` 的响应再判定完成。

### busy 门（当前边界）

一个 turn 在跑时再发 `prompt` 会立即返回 `success=false` 且 `data.message` 说明
「会话忙，M1 不排队，请先 abort 或等待完成」。不会排队、不会丢消息后静默执行。
`abort` 只取消本轮 child token，不影响之后的 prompt。

### 协议快照测试

`crates/sinocode-cli/src/rpc_mode.rs` 的 `rpc_outbound_jsonl_contract_snapshot`
锁定 `response` / `event` 两类出站行的字段形状；请求解析另有测试覆盖。

---

## 2. HTTP 服务（`sinocode-server`）

本地 HTTP 控制面，路由定义在 `crates/sinocode-server/src/main.rs`，全部以 `/api/` 开头。

| 分组 | 路由 |
|---|---|
| 元信息 | `GET /api/health`、`GET /api/version` |
| 会话 | `POST/GET /api/sessions`、`GET/DELETE /api/sessions/{id}` |
| 对话 | `POST /api/sessions/{id}/chat`、`POST /api/sessions/{id}/cancel`、`GET /api/sessions/{id}/messages` |
| 配置 | `GET/PUT /api/config`、`POST /api/config/init` |
| 工具 | `GET /api/tools`、`POST /api/tools/{name}/execute` |
| 文件 | `GET/POST /api/files/tree`、`GET /api/files/read`、`POST /api/files/write`、`POST /api/files/edit` |
| 模型 | `GET /api/models`、`POST /api/models/switch`、`POST /api/models/refresh` |
| 事件 | `GET /api/sessions/{id}/events`（SSE） |
| 协议 | `POST /api/protocol/hello` |
| 附件 | `DELETE /api/sessions/{id}/attachments/{attachment_id}` |

**协议版本**：`protocol.rs` 的 `CURRENT = MIN = 1`；客户端用 `X-Protocol-Version`
头协商，`POST /api/protocol/hello` 返回协商结果，版本越界返回 426。

**SSE**：`GET /api/sessions/{id}/events` 支持 `Last-Event-ID` 断线重连。事件类型名
由 `types.rs::sse_event_type_name` 统一映射：`token`、`tool_call`、`tool_result`、
`done`、`error`、`command_output`；载荷为 `SseEvent`（`#[serde(tag = "type")]`）。

> 边界：HTTP 服务当前不含用量/成本/trajectory 端点。`trajectory.rs` 是本地
> JSONL 审计流，**读取入口只有 CLI**（`sinocode session trajectory <会话ID>`，
> 支持 `--kind` / `--limit` / `--json`），不属 RPC / HTTP 契约；需要程序化消费时
> 直接读 `<SINOCODE_HOME>/trajectory/<会话ID>.jsonl`，schema 见
> `TrajectoryRecord`（`schema_version` / `seq` / `ts` / `kind`）。
>
> `kind` 现含 `run_start` / `model_usage` / `token_capture` / `tool_call` /
> `turn_complete` / `run_end`。`token_capture` 仅在 provider 返回引擎原生
> `prompt_token_ids` / `token_ids` 时写入，记录计数、捕获档位与告警，**不保存
> token id 或文本**。写入按**整次推理**结算：token id 跨 chunk 累积（prompt 全量
> 取最新、completion/logprob 按序追加），流收尾时合并 usage 落盘——真实 SSE 中
> token id 随内容块到达、usage 只在收尾块，二者分块不影响捕获。主循环与子代理
> （run_single）两条推理路径均已接入。REPL 的 `/capture` 读取本会话同类事件并
> 展示（同时输出沙箱审计「检查 N 次、拦截 M 次」摘要），是该事件的生产消费点；
> 普通 provider 不产生该事件，旧 JSONL 字节保持不变。
