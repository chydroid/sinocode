# Headless / JSON 输出契约

> 目标读者：把 SinoCode 接进 CI、脚本或其它程序的集成方。
> 本文描述**当前实现**的 stdout 契约，字段形状由 `headless.rs` 的
> `HeadlessEvent` / `HeadlessResult` 序列化定义，并由快照测试锁定（见文末）。
> 跨会话的双向控制面见 [rpc.md](rpc.md)，作为库嵌入见 [sdk.md](sdk.md)。

## 1. 入口与输出格式

非交互入口：`-p/--prompt "<文本>"`、`--headless "<文本>"`、`--stdin`（管道）、`-m/--message`。

```bash
sinocode -p "解释 src/main.rs" --output-format text
sinocode -p "跑测试" --output-format json
sinocode -p "跑测试" --output-format jsonl      # 逐事件 JSONL
sinocode -p "跑测试" --output-format quiet      # 只由调用方渲染最终结果
```

`--output-format` 取值（`OutputFormat::from_str`，大小写不敏感）：

| 值 | 别名 | stdout | 用途 |
|---|---|---|---|
| `text` | — | 最终文本（由 `main.rs` 经 markdown 渲染器输出一次） | 人读 |
| `json` | — | **一次** `HeadlessResult` 的 pretty JSON | 脚本取最终结果 |
| `json-stream` | `jsonl`、`ndjson` | **每行一个** `HeadlessEvent` JSON，含末尾 `done` | 流水线实时消费 |
| `quiet` | `silent` | 不输出事件与工具日志 | 调用方自行处理 |

**stdout / stderr 分工**：stdout 只放上述结构化输出；工具日志走 `stderr`
（`tool_log` 在 `quiet` 下也关闭）。`text` 模式下 `run_headless` 本身不打印，
由 `main.rs` 统一渲染一次，避免重复输出。

## 2. JSONL 事件（`json-stream`）

序列化规则：`#[serde(tag = "type", rename_all = "snake_case")]`，每个事件一行、
LF 结尾、字段全为 snake_case。**不要**按行尾逗号或数组括号解析，它是 NDJSON。

| `type` | 字段 | 含义 |
|---|---|---|
| `inference_start` | `iteration: usize` | 开始一次推理 |
| `inference_complete` | `iteration: usize`, `content: string`, `tool_call_count: usize` | 推理结束 |
| `tool_call_start` | `iteration: usize`, `tool: string`, `arguments: string` | 工具开始（`arguments` 是 JSON 文本） |
| `tool_call_complete` | `iteration: usize`, `tool: string`, `success: bool`, `duration_ms: u64`, `output: string` | 工具结束 |
| `done` | `output: string`, `tokens_used: usize`, `iterations: usize`, `success: bool`, `duration_ms: u64` | 本轮最终状态，**必为最后一行** |

媒体生成工具沿用上表的工具事件契约：`tool` 为 `spawn_image` 或 `spawn_video`；
成功时 `tool_call_complete.output` 是包含 `kind / model / output_path / remote_id`
的 JSON 文本，图片工具另附图片内容供文本模型查看；素材本体写入项目目录，不进入事件载荷。

`--mode rpc` 的 `event` 出站行复用同一套 `HeadlessEvent` 序列化，故字段表通用。

## 3. 最终结果（`json`）

`HeadlessResult` 字段：`output`、`tokens_used`、`prompt_tokens`、
`completion_tokens`、`iterations`、`success`、`duration_ms`。
`tokens_used = prompt_tokens + completion_tokens`。输出为 `to_string_pretty`，
即**多行** JSON，不是 JSONL——解析时按整体 `serde_json::from_str` 读取。

## 4. 契约保证与演进

- 新增事件变体必须同步更新本文表格和快照测试；删除/重命名字段视为破坏性变更。
- 事件顺序：`inference_start` → `inference_complete` → 0..N 组
  `tool_call_start`/`tool_call_complete` → （下一轮推理或）`done`。
- 快照测试：`crates/sinocode-cli/src/headless.rs` 的
  `headless_event_jsonl_contract_snapshot`，逐个断言 5 种事件的完整 JSON 形状。

## 5. 最小消费示例（Python）

```python
import json, subprocess
p = subprocess.Popen(
    ["sinocode", "-p", "列出 src 下的文件", "--output-format", "jsonl"],
    stdout=subprocess.PIPE, text=True,
)
for line in p.stdout:
    if not line.strip():
        continue
    event = json.loads(line)
    if event["type"] == "done":
        print(event["output"], "success=", event["success"])
```

## 6. 会话导出 JSONL（与 stdout wire 区分，勿混淆）

`SessionStore::export_jsonl` 产出的是**文件交换格式**（`sinocode-session-jsonl
v2` 条目日志），不是上文的 `HeadlessEvent` stdout 流。消息稳定 id 迁移后：

- 每条 `message` 条目的 `id` 直接取 `ChatMessage.id`；其 `message` 对象也带
  同一个 `id`。旧文件可能两者都缺、或条目仍是位置式 `m{i}`，导入时按条目
  id 回填，`context_edit.target_id` 因此能跨导出/导入稳定定位。
- **stdout wire 零变化**：`ChatMessage` 的自定义 `Serialize` 有意不输出
  `id`，发给模型的请求体、RPC `get_messages` 与 `--output-format jsonl` 的
  字节与迁移前完全一致（prompt 前缀缓存不受影响）。稳定 id 只经
  `serialize_messages_with_ids` 注入会话 JSON / JSONL 镜像 / 快照。
- 兼容回放：旧会话 JSON 缺 `id` 时按 `#[serde(default)]` 读成 `None`，由
  `ensure_message_ids` 按「会话 id + 位置 + 内容」确定性派生，同一文件
  跨进程加载得到相同 id。
- 运行时会话内的三处「整段换消息」路径同样保 id：上下文压缩三路
  （LLM 摘要 / 规则压缩 / 降级）用 `carry_over_message_ids` 继承尾部未改动
  消息的 id 并给新摘要发 uuid；`/rewind` 的 undo 快照（`MessageRewindSnapshot`）
  与检查点对话快照（`conversation_snapshot_json`）都复用同一持久化形状。
  因此导出条目 id 在压缩、回滚、重开应用之间保持稳定。
- 会话 JSON / JSONL `meta` 可选携带 `goal_state`：
  `{"status":"active","condition":{…}}` 保存目标完整快照，
  `{"status":"cleared"}` 是 `/goal clear` 或 `update_goal(clear)` 的显式墓碑，
  防止重启、分支或重建引擎后从旧 `create_goal` 历史复活目标。字段缺省
  （`None`）表示旧会话/未记录，恢复时回退到事件流最后一条 `goal_updated`
  或消息历史折叠；`None` 序列化时省略，旧会话字节不变。
