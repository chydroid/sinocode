# 输入缓存命中率审计与修复（2026-12-08）

## 范围与方法

- 对象：SinoCode 的 **LLM 输入 prompt cache**（Anthropic `cache_control`、
  OpenAI 兼容协议自动前缀缓存），不是构建缓存。
- 基线：HEAD `8fa8d97f` / v1.0.637。
- 证据：`~/.sinocode/usage` 61 天逐请求账本（1,770,925,423 输入 token，
  整体命中率 72.2%）+ 全仓只读审计（系统提示词分层、provider 发送层、
  请求投影、子代理链路、cache_tracker 诊断）。

## 账本关键证据

按模型聚合（近 61 天）：

| 模型 | 输入 token | 命中率 | 零命中请求占比 |
|---|---:|---:|---:|
| `auto/deepseek-v4.1-flash` | 367,640,224 | 45.6% | 43% |
| `agnes-3.0-flash` | 280,120,308 | 92.9% | 3% |
| `raccoon/sn-qwen4-max-p` | 110,206,486 | 70.5% | 1% |
| `auto/hy4flash-free` | 106,985,540 | 87.7% | 8% |
| `deepseek-v4.1-flash`（直连） | 42,722,687 | 92.6% | 4% |

会话级证据：`session_202612032226399130000` 在
`auto/deepseek-v4.1-flash` 上 231 次请求**全部零命中**，同一会话的
`dots3-note-prev` 却有 89%+ 命中率。0 命中呈**成片聚类**（23 段连续零命中，
最长 55 次请求），同前缀请求命中率在 0%↔95% 间跳变——指向网关侧缓存亲和
缺失/上游轮换，而非提示词前缀字节抖动。

## 已修复的可归因缺口

### 1. OpenAI 兼容网关默认不发会话缓存路由键（最高收益）

`resolve_prompt_cache_key` 的 `auto` 档此前仅对 `base_url` 含 `openai.com`
的端点发送 `prompt_cache_key`。v1.0.561 接好的「每会话稳定键」在 Magpie /
workbuddy / 聚合网关上**从未到达 wire**——生产主路径几乎全走这些网关。

修复（`openai.rs`）：

- `auto` 改为「有键即发」，新增 `prompt_cache_key_ok: AtomicBool` 探测标志；
- 400 响应时移除 `prompt_cache_key` 重试一次，成功后永久降级（复用
  `stream_options_ok` 同款机制）；
- `chat()` 与 `chat_stream()` 两条发送路径同口径，`disabled` 仍从不发。

### 2. 子代理每轮推理冷启动

子代理 `ChatRequest` 从不设置 `prompt_cache_key`，每个子代理 5~20 轮推理
全部落在不同缓存区。修复：

- `SubagentManager` 增加内部可变的 `prompt_cache_key` 字段；
- 父代理派发前注入 `AgentLoop::prompt_cache_key()`；
- `derive_with_router` 与并行 worker 继承该键；
- 进程隔离 Fork 路径保持 `None`（前缀字节本身稳定，自动前缀缓存仍命中）。

### 3. 动态内容改写历史中段字节

三条发送链路中，历史中部的运行时 system 提示（重复工具自纠偏、低产出收敛
等逐轮出现/消失内容）此前原位降级为 user 文本块（Anthropic）或前置进相邻
user turn（OpenAI/Gemini），改写该点之后的历史字节。

修复：三条链路统一把这些中段 system 提取出来并入动态后缀，重定位到末条
user（本来每轮就变化）。另外 Anthropic/Gemini 的动态后缀定位从
`rposition(role=="user")` 改为「仅末条是 user 才追加，否则新增 user」，
避免尾部是 assistant 时命中更早的稳定历史消息。

`cache_tracker::prefix_hashes_for_cache_visible` 同步排除中段 system，
与线上真实前缀对齐，消除逐轮假阳性 divergence。

## 代码侧无法消除的边界

- 网关上游实例轮换：同前缀 0%↔95% 跳变（账本实测）。
- 中途切模型/切 provider 条目：缓存命名空间独立（CHANGELOG v1.0.578 记录）。
- 压缩 / rewind / 会话恢复冷启动：前缀合法重置。

## 验证

- 新增回归：网关 400 探测降级（auto/enabled/disabled × 探测标志）、
  三条协议的中段 system 重定位与历史字节稳定、缓存追踪器中段 system 过滤、
  子代理缓存键继承。
- `cargo fmt --all -- --check` / `cargo check --workspace --all-targets` /
  `cargo clippy --workspace --all-targets -D warnings` /
  `cargo test --workspace --no-fail-fast` /
  `cargo test -p sinocode-tools --test mcp_conformance` /
  `pwsh scripts/check-wiring.ps1`（157 契约 + 4 发布链 + 零引用棘轮）/
  `cargo metadata --locked` / GUI `npm run typecheck` + `npm run test`（726 passed）
  全绿。

## 后续观察

发布后用 TUI/REPL 的 `缓存命中 N%` 展示（v1.0.635 落地）和
`~/.sinocode/usage` 账本复核 `auto/*` 路由组命中率是否随路由键生效而提升。
若某网关首次请求因不认识 `prompt_cache_key` 返回 400，日志会出现
「已适配提供商的缓存路由键限制」，此后自动停发，不会有持续失败往返。
