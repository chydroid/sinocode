# 输入缓存命中率复盘（2026-12-09）：为什么 51% 不是提示词问题

## 结论（先看这一段）

今天（12-09）仪表盘 49%–51% 的输入缓存命中率**不是 SinoCode 的提示词前缀抖动**，
而是 **magpie 网关把 `auto/hy4flash-free` 路由组配置成了 `routing: rotate`**：
同一会话的相邻请求被轮流发到 `workbuddy` / `workbuddy-ai` /
`opencode-zen-free` 三个上游（底下还有多个账号），每个上游的 prompt cache
是**独立命名空间**，换过去就等于全新冷启动。

- 本项目侧能做的（稳定前缀、动态后缀后置、会话路由键、子代理键继承）**已经做了**，
  但在「每个请求都可能换上游」的前提下，任何前缀优化都拿不到命中。
- 12-07 同模型还是 87.7%；12-08 起零命中开始成片出现（40.3% 的请求零命中），
  12-09 的逐请求账本显示同一会话的请求确实在 `workbuddy` / `workbuddy-ai` /
  `opencode-zen-free` 之间轮转（见下文证据 3）。
- 修复动作很小：把该组的 routing 从 `rotate` 改成 `order`（或在 SinoCode 里
  直接指定组内的单个成员模型）。实测单成员模型命中率 99%+。

## 账本口径（先排除误读）

`~/.sinocode/usage/*.jsonl` 的 `cache_hit` 是 provider 上报值，v1.0.640 起带
`cache_reported` 区分「网关未上报（观测盲区）」与「真 0 命中」。按
`cache_reported != false` 聚合：

| 日期 | 输入 token | 命中 token | 命中率 | 请求数 | 零命中请求 |
|---|---:|---:|---:|---:|---:|
| 12-05 | 71,095,346 | 51,382,336 | 72.3% | 1099 | — |
| 12-06 | 65,694,029 | 56,235,264 | 85.6% | 1002 | — |
| 12-07 | 37,170,288 | 32,609,728 | 87.7% | 538 | 7.8% |
| 12-08 | 33,025,957 | 16,964,928 | 51.4% | 482 | 40.3% |
| 12-09 | 11,104,181 | 5,444,096 | 49.0% | 164 | 37.2% |

12-08 起零命中开始**成片聚类**（连续 5–11 次请求全 0），不是零星冷启动：

```
12-07 零命中连续段: 1×(29次) 2×(5次) 3×(1次)
12-08 零命中连续段: 1×10 3×5 5×5 7×5 9×3 11×1 …
```

## 证据链

### 1｜网关自己的 trace 说得很清楚（`GET /v1/magpie/trace`）

```
group auto-hy4flash-free : routing=rotate, affinity="",
  members = [workbuddy/hy4flash-free, workbuddy-ai/hy4flash-free,
             opencode-zen-free/hy4-flash-free, workbuddy/hy4flash]
group auto-agnes-3.0-flash: routing=order
```

SinoCode 的请求在 trace 里表现为：

```
session=None  affinity={turn:1, within:null, kept:null, why:"new-turn"}
```

而同一台机器上 agnes（`order`）的请求是：

```
affinity={kept:true, why:"turn"/"cache"}
```

`why` 只有 `first / new-turn / turn / cache` 四种；`rotate` 组的请求永远落在
`new-turn`，`kept` 恒为 null —— 即**没有任何亲和性**。

### 2｜受控探针：同前缀四次请求，命中率 0% vs 99.9%

（同一份 59k token 的固定正文，连续 4 次，`max_tokens=4`）

| 模型 | 组 routing | 第 1 次 | 第 2–4 次 cached | 命中率 |
|---|---|---:|---:|---:|
| `auto/hy4flash-free` | rotate（4 成员） | 0 | 0 / 0 / 0 | **0%** |
| `workbuddy/hy4flash-free` | 单成员（不经过组） | 0 | 42,944 / 43,060 | **99.7%** |
| `agnes/agnes-3.0-flash` | order（3 key） | 0 | 60,928 / 60,971 | **99.9%** |

另有一个直接证据：**完全相同的请求体**在 rotate 组上返回的 `prompt_tokens`
是 54,064 / 54,499 / 54,064 / 54,064 —— 同一文本被不同 tokenizer 计数，说明
四次请求落到了不同上游实例。

### 3｜账本与服务端逐请求记录对得上

`GET /v1/magpie/usage/requests` 里，今天两个会话的 254 条记录：

- 上游分布：`workbuddy` 186 / `workbuddy-ai` 58 / `opencode-zen-free` 10；
- 相邻请求换上游 96 次；
- 命中率按上游：workbuddy 60.4%、workbuddy-ai 74.0%、opencode-zen-free 31.2%；
- 零命中段与「刚换过上游」的段重合，命中段的 `in` 很小（几百 token）而
  `cache_read` 是整块 65k/81k —— 典型「同一上游同一前缀」的形态。

### 4｜`prompt_cache_key` 在 magpie 上无效（为什么上一轮优化没效果）

magpie 识别会话身份的请求头是 `x-session-id` / `x-magpie-session` /
`x-conversation-id` / `x-opencode-session`（实测只有这些能在 trace 里带上
`session=`）；**它不读 OpenAI 的 `prompt_cache_key`**。

即使带上 `x-session-id`，`rotate` 组的 `affinity.why` 仍是 `new-turn`、
`kept=null`（实测）；亲和性只在 `order` 组生效。所以：

- v1.0.638/1.0.640 的「每会话稳定 `prompt_cache_key`」「会话路由粘性」
  对**直连 OpenAI / 支持该字段的网关**有效，对本地 magpie 的 rotate 组无效；
- 这不是回归，而是**优化项与真实网关能力不匹配**；之前不显眼，是因为
  12-07 组内轮转面小（命中 87.7%），12-08 扩了成员后结构性下滑。

## 修复（推荐顺序）

1. **把 magpie 里 `auto/hy4flash-free` 组的 routing 从 `rotate` 改成 `order`。**
   保留全部成员（仍可故障转移），但同一会话稳定走同一上游，命中率应回到 90%+。
   这是最彻底的修法，代价是组内账号的用量不再均摊。
2. 不想动网关配置：在 SinoCode 里直接指定组内的单个成员模型，例如把
   `[general] default_model` 从 `magpie/auto/hy4flash-free` 改为
   `magpie/workbuddy/hy4flash-free`（该名字已在本机 `available_models` 里）。
   实测单成员命中 99.7%。
3. 或换用本身就是 `order` 的组：`auto/agnes-3.0-flash`（历史 92.9%）。

> 注意：`~/.sinocode/config.toml` 由运行中的 GUI 持有，改完需重启应用；
> 本次审计未直接改写用户配置，改动建议与依据都在本文档。
> 复核方法：改后连续两轮会话看仪表盘，或重跑本文的探针
> （同前缀 4 次，看第二次起 `prompt_tokens_details.cached_tokens`）。

## 代码侧同日完成的配套改动

- 守卫提示改为**一次性投递**（见 CHANGELOG）：历史里不再积累「尚未修改任何文件」
  这类过期断言，模型不会逐轮复读，也就不会把同一段上下文反复送进网关。
- `job_list` / `job_output` 轮询不再计入低产出/打转/重复签名：等长编译时不再
  每 5–10 秒构造一次请求，直接减少请求数（每个请求都是一次可能 miss 的抽样）。
- 提示词精简（`DEFAULT_SYSTEM_PROMPT` 与 `edit_file` schema 去重）：greeting
  基线本地估算 8681 → 8485 token（静态 4965→4833、工具 3202→3138；
  静态段 +153 是同日新增的两条 `run_command` 指南），零命中时少付的输入
  token 也随之下降。
