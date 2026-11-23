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
- `metadata.source` 区分 `main_loop`（主循环）与 `subagent`（子代理）；
- `metadata.adapter` 是生效的 LoRA adapter 版本标签（见 §4.1），未配置 adapter 时不出现；
- `metadata.advantage` / `metadata.group_id` 是 GRPO 组内优势（见 §4.2），
  只有组内产生有效信号时才出现——**丢弃的组不写这个字段**，而不是写 0。

## 4. 组采样（GRPO）与 adapter 版本

### 4.1 adapter profile（`{name}-v{N}`）

手写 `extra_body` 能挂 LoRA，但没法回答"这批轨迹是哪个 adapter 产的"。配置层加一层命名 profile：

```toml
[[general.adapter_profiles]]
name = "reward"
version = 3
body = { lora = "reward_v3", return_token_ids = true, logprobs = true }

[[general.providers]]
name = "vllm"
provider_type = "openai"
api = "openai"
model = "base"
adapter_profile = "reward"          # 引用上面的 profile
```

- `body` **原样合并**进请求体顶层。SinoCode 不猜各家引擎的字段名（vLLM 认 `model`/`lora`，
  SGLang 认 `lora_path`），由用户按自己的服务填。
- 合并优先级：**profile 打底、手写 `extra_body` 覆盖**（显式覆盖优先）。
- 版本标签 `{name}-v{version}` 记进 `metadata.adapter`，训练侧据此区分 A/B。
- 原子性：profile 在 provider 构造期一次性解析成不可变快照，切 profile 只能重建 provider，
  不存在"一半请求还在旧 adapter"的中间态。

### 4.2 组采样与优势

```bash
SINOCODE_EVAL_N_GENERATIONS=4   # 同一个 case 跑 4 次，id 变 a#g0..a#g3
```

- 每次 rollout 用独立 session id，侧车 trace 也因此分开（否则 n 次写同一个文件）。
- 跑完按原始 case id 归组算优势：均值/样本标准差只在**已评分**样本上算，
  `advantage = (r - mean) / (std + 1e-4)`（对齐 TRL GRPOTrainer）。
- 三种情况整组丢弃、优势留空：全部未评分、只有 1 个已评分（样本标准差无定义）、
  零方差。零方差组 TRL 会算出全员 0 继续训练，这里直接丢弃——全 0 优势对策略梯度
  没有贡献，留着只会烧 rollout 预算。
- 报告里会渲染「任务区分度」：全过=太简单、全不过=太难，都没有梯度信号。

### 4.3 任务准入与复筛

```bash
SINOCODE_EVAL_ADMISSION=1   # 跑之前先做静态准入检查
```

准入挡的是结构性坏任务（空 prompt、没有脚本轮次、fixture 路径越界、id 重复），
在花 rollout 预算**之前**拒绝，被拒任务以「准入拒绝」出现在报告里而不是消失。
默认关闭：新规则不该让存量任务集突然集体消失。

开跑前会先打一条规模预估（`tracing::info!` 的「评测规模预估」），把要执行的
case 数、世代数、prompt/completion token 总量一起算出来——组采样会把 token 需求
乘上 `n_generations`，先让它可见，免得 `SINOCODE_EVAL_N_GENERATIONS=8` 一开才
发现账单翻了八倍。预估只统计**通过准入**的任务，被拒的不计入。

跑完之后按组内通过率判区分度：全过 = `太简单`、全不过 = `太难`，两者都没有梯度
信号，需要从训练/门禁集里降级；有通过有不通过 = `适中`。这行结论渲染在报告里。


## 5. logprob 模式：processed vs raw

不同引擎对 `logprobs` 的解释不同：

- **processed**：返回的是"按采样分布处理过"的 logprob；
- **raw**：返回的是模型原始 logits 上的 logprob（未过采样温度/截断）。

两者混用会让训练信号不可比。本实现用 T=1 / T=2 两次探测的 **top-2 logprob gap
比值**判别：`processed ≈ 0.5`、`raw ≈ 1.0`，结论写入 `logprob_mode` 字段。
`raw` 只能用于评测，不能直接进训练。

## 6. token / logprob 配对校验

引擎返回里 token id 与 logprob 是两个独立数组，长度本应一致。实现按 OpenEnv
`_pairing_mismatch` 的语义做**逐位置核对**：一旦错位，**保留 token id、丢弃整段
logprob**，并记一条 `token_logprob_pairing_mismatch` 告警——宁可少一个训练信号，
也不接受错位的训练信号。

### 6.1 `-9999.0`：占位值不是概率

官方 OpenAI 文档规定：token 不在 top-20 之内时 `logprob` 返回 `-9999.0`，
语义是「**该位置不可用**」，不是「概率极低」。把它当真实对数概率收下，训练侧
会拿一个假信号做重要性采样——形式上长度对齐、类型正确，语义却是错的。

处理：解析时**跳过该位置**，并记 `logprob_unavailable_sentinel` 告警。
被跳过后 `per_token_logps` 会短于 token 数，下游 `logprob_misalign` + 告警非空
双重把该样本挡在训练集外（`is_trainable() == false`，落盘时 warn 并跳过）。

不用 `NaN` 或 `-inf` 占位对齐：NaN 会污染任何下游统计，而 `-inf` 在重要性
采样里是合法的极端值，两者都比「缺一条样本」更危险。`TokenCapture::validate`
里还有一道同样的取值兜底，覆盖非流式与其他路径。

**存量数据**：本修复之前落盘的侧车文件里可能已经带着占位值（长度完全对齐，
光看长度永远发现不了）。`validate_training_turn` 里也加了取值检查，因此
`sinocode trace export` 与评测侧 `capture_fatal_reason` 都会把这类历史样本
判为非法——宁可少导出，也不让旧的脏样本混进新训练集。

## 7. 导出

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

## 8. 已知限制

- **token 级捕获只对「引擎肯给 token id」的 provider 生效**：目前是 OpenAI 兼容
  本地引擎（vLLM `--return-tokens-as-token-ids` / SGLang）。Anthropic、Gemini、
  Bedrock、文心等托管 provider 的响应里没有 token id，捕获会停在
  `CaptureLevel::Text`，`is_trainable()` 为假、不落训练轨迹（**降级而非伪造**）。
  流式与非流式两条路都按同一口径处理（见下条）。
- **非流式路径已补齐（A2）**：`ChatResponse.capture` 携带引擎 id，provider 用与流式
  完全相同的解析器（同一套 `token_id:N` 哨兵配对/错位丢弃规则）填充；流式不可用
  时的非流式回退也会结算捕获，source 记为 `fallback_nonstream`。
- **采集需显式开 `SINOCODE_TRACE_FULL=1`**：默认关闭是为了不给正常使用加 IO 与
  请求体负担；忘记开会导致导出为空，`trace export` 会明确提示。
- **`logprob_mode` 探测失败时为 `unknown`**：此时 `per_token_logps` 仍会落盘，
  但下游应先确认模式再训练。
- **结算只有一处**：`trajectory::settle_token_capture` 是唯一写入口，主循环
  （`main_loop`）、子代理（`subagent`）、非流式回退（`fallback_nonstream`）三条路
  都过它。「不可训练就跳过」的门控也只在这里实现一次，避免口径漂移。
