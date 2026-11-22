# 训练轨迹（Training Trace）采集与导出

> 对齐 Hugging Face OpenEnv RFC 006 的 `TrainingTrace` / `TrainingTurn` 契约，
> 目的是让 SinoCode 的 agent 运行记录**可以被 TRL 一类训练框架直接消费**，
> 而不是只能当评测报告看。设计取舍见
> `docs/harness-improvement-plan-2026-11-22.md`。

## 1. 为什么不能只落计数

此前 `trajectory.rs` 的 `TokenCapture` 事件只记 `prompt_tokens` / `completion_tokens`
这类**计数**。计数能算效率分，但训练要的是：

| 训练必需 | 计数能提供 | 结论 |
| --- | --- | --- |
| `prompt_token_ids` / `completion_token_ids` | 否 | 必须逐 token 落盘 |
| `per_token_logps`（行为策略的 logprob） | 否 | 必须从引擎返回里取 |
| `loss_mask`（哪些位置参与损失） | 否 | prompt 段必须全 0 |
| `reward` | 否 | 且"未评分"绝不能被写成 0 |

**绝不重新分词**：token id 必须来自推理引擎（vLLM / SGLang 的
`prompt_token_ids` / `token_ids`），不允许用 `apply_chat_template` 本地重渲染
prompt——重渲染出的 id 与引擎实际前向的 id 不是同一串，训练信号会错位。

## 2. 开启采集

采集默认**关闭**（零开销、请求体字节不变）。两个开关都要打开：

1. 进程级开关：

   ```bash
   SINOCODE_TRACE_FULL=1
   ```

2. provider 侧让引擎返回 token id 与 logprob（`extra_body` 原样透传进请求体）：

   ```toml
   [[general.providers]]
   name = "local-vllm"
   # ...
   [general.providers.extra_body]
   return_token_ids = true
   logprobs = true
   ```

   注意 `logprobs` / `return_token_ids` 是引擎侧扩展字段，标准 OpenAI 接口不认。

## 3. 落盘位置与格式

```
<SINOCODE_HOME>/trace/<session_id>.jsonl      # 每行一个 TrainingTurn
```

`SINOCODE_HOME` 缺省为 `~/.sinocode`。Unix 下文件权限尽力设为 `0600`；
Windows 没有等价 POSIX 位，尽力而为。

单行结构（`TrainingTurn`，字段缺失即校验失败）：

```json
{
  "node_id": "sess-1:3",
  "parent_node_id": "sess-1:2",
  "prompt_token_ids": [1, 2, 3],
  "completion_token_ids": [4, 5],
  "per_token_logps": [-0.5, -0.25],
  "loss_mask": [0, 0, 0, 1, 1],
  "reward": null,
  "request": { "messages": [] },
  "response": { "content": "..." },
  "metadata": { "session_id": "sess-1", "source": "main_loop" }
}
```

- `loss_mask` 覆盖 **prompt + completion 全长**，prompt 段必须全 0；
- `reward: null` 表示这一轮**未被评分**，与 `0.0`（评分为 0）语义不同；
- `metadata.source` 区分 `main_loop`（主循环）与 `subagent`（子代理）。

## 4. logprob 模式：processed vs raw

不同引擎对 `logprobs` 的解释不同：

- **processed**：返回的是"按采样分布处理过"的 logprob；
- **raw**：返回的是模型原始 logits 上的 logprob（未过采样温度/截断）。

两者混用会让训练信号不可比。本实现用 T=1 / T=2 两次探测的 **top-2 logprob gap
比值**判别：`processed ≈ 0.5`、`raw ≈ 1.0`，结论写入 `logprob_mode` 字段。
`raw` 只能用于评测，不能直接进训练。

## 5. token / logprob 配对校验

引擎返回里 token id 与 logprob 是两个独立数组，长度本应一致。实现按 OpenEnv
`_pairing_mismatch` 的语义做**逐位置核对**：一旦错位，**保留 token id、丢弃整段
logprob**，并记一条 `token_logprob_pairing_mismatch` 告警——宁可少一个训练信号，
也不接受错位的训练信号。

## 6. 导出

```bash
# 1) 先跑评测，得到 EvalReport JSON
# 2) 按报告里的 case_id 关联本地 trace，导出（默认脱敏）
sinocode trace export report.json --out-dir ./training-traces

# 查看某会话已落盘的轨迹（不导出）
sinocode trace show <session_id> --limit 5
sinocode trace show <session_id> --json

# 采集开关与目录状态
sinocode trace status
```

产物：

```
training-traces/<case_id>.training_trace.jsonl        # 每行一个 TrainingTurn
training-traces/<case_id>.training_trace.meta.json    # schema_version / score / turns
```

JSONL 里每行都是**纯样本**，下游可直接喂；`schema_version` 放在旁路 meta 里，
避免往样本流里混非样本行。

### 脱敏

默认开启，两级：

1. `sinocode_core::secrets_scan` 的密钥模式（AWS / OpenAI / Anthropic / GitHub 等）；
2. 通用 PII 正则：邮箱、`C:\Users\` / `/home/` / `/Users/` 路径、公网 IPv4、`Bearer xxx`。

替换为 `[REDACTED]`，对象 key 一并替换，替换后再做一次**残留二次扫描**，
仍有残留就直接报错、不写文件。

真要关闭（仅在受控环境）：

```bash
SINOCODE_ALLOW_UNREDACTED_EXPORT=1 sinocode trace export report.json --no-redact
```

## 7. 已知限制

- **只覆盖流式 + OpenAI 兼容 provider**：非流式路径与其他 provider 目前没有
  token 级捕获，导出时这些 case 会被跳过（不是静默产出错样本）。
- **采集需显式开 `SINOCODE_TRACE_FULL=1`**：默认关闭是为了不给正常使用加 IO 与
  请求体负担；忘记开会导致导出为空，`trace export` 会明确提示。
- **`logprob_mode` 探测失败时为 `unknown`**：此时 `per_token_logps` 仍会落盘，
  但下游应先确认模式再训练。
