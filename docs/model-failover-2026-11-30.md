# 复盘：2026-11-30 21:53 之后模型在多个提供商之间反复切换

证据源：

- 会话 `C:\Users\CY\.sinocode\sessions\session_202611302132447890000.jsonl`
- 用量账本 `C:\Users\CY\.sinocode\usage\2026-11-30.jsonl`（`ts` 为毫秒，`source` 为会话 id）
- 应用日志 `C:\Users\CY\AppData\Roaming\sinocode\logs\app_2026-W49.log`（带 `Z`，UTC）

## 1. 现象

用户 21:53 发起任务，期间看到「模型不可用」，于是手动换模型，但换完仍然不可用；
观察到的实际发出模型按时间顺序为：

```
workbuddy-ai/gpt-6.2-sol
workbuddy-ai/gpt-6.2-sol
magpie/workbuddy-ai/gpt-6.2-sol   ← 污染前缀
workbuddy-ai/gpt-6.2-sol
claude-haiku-5-5 ×2
auto/hy4flash ×3
baidu/ernie-5.5-flash-preview:free
auto/hy4flash ×2
loomy/deepseek-v4-flash-1017      ← 恢复
```

会话全文检索 `模型已切换` / `自动切换` / `当前不可用` / `冷却` 均为 0 次命中，
即整段切换对用户完全静默；`超时` 9 次、`失败` 60 次、`429` 3 次、`401` 1 次。

## 2. 精确时间线

| 本地时间 | 事件 |
|---|---|
| 21:53:12 | 用户发出指令 |
| 21:53:29 | 首轮 assistant 响应 |
| 21:55:52 | `todo_write` |
| 21:57:56 | 下一次推理请求开始 |
| 22:02:39 | 流式 163s 超时 + 非流式回退 120s 全部耗尽，报「路由推理超时（120秒）」 |
| 22:02:47 | 用户「继续」 |
| 22:03:50 起 | 用量账本开始出现 `claude-haiku-5-5` → `auto/hy4flash` → `ernie` → `deepseek` 跳变 |

日志对应行（UTC `14:02:39.838316Z` = 本地 22:02:39）：

```
ERROR sinocode_core::agent::run_loop: Inferring 步骤失败: 内部错误: 路由推理超时（120秒）
```

超时预算为 `max(inference_timeout_secs=120, thinking_only_timeout_secs=163) = 163s`，
随后非流式回退再 120s，与 `21:57:56 + 163s + 120s ≈ 22:02:39` 精确吻合。
这次超时就是**提供商级冷却的真实起点**。

同一时段另有一条独立故障：`14:06:59.257545Z` 子代理执行 `exec` 报
「工具 'exec' 不在子代理的允许列表中」。

## 3. 根因

**提供商级冷却被误判成「模型不存在」，导致每轮都走回退链；冷却到期又切回原模型，
形成来回横跳。用户换同一家提供商的模型自然无效。**

调用链：

1. 提供商连续失败 → `provider_health` 对该**提供商**整体进入冷却。
2. `find_provider_for_model` 在冷却期把该提供商从候选池剔除，于是它的**任何模型**
   都查不到归属，返回「不在任何已注册提供商的可用模型列表中」。
3. `route()` 把这个错误当成「用户所选模型不存在」，回退到 `auto_select` 链。
4. 冷却到期后同一模型又查得到，`route()` 切回；再次超时再次冷却 —— 循环。

用户手动切到同家模型时，第 2 步判定的仍是同一句错误，所以「切了也不行」。

附带两个放大器：

- **两次选路不一致**：`route()` 选 A，`chat_with_model` 因 `providers` 是 HashMap
  再按随机顺序选 B，请求实际落点与提示不一致，且跨进程漂移（不同网关 prompt cache
  命名空间独立，每次改派都是冷启动）。
- **模型名污染**：冷却降级把 `provider/model` 整串当模型名发 API
  （`magpie/auto/hy4flash` → 404），下一轮归一又变回裸名，凭空多出一次真实切换。

## 4. 修复

| 修复点 | 位置 |
|---|---|
| 显式选择豁免冷却（`find_provider_for_model_with_policy`） | `crates/sinocode-models/src/router.rs:760` |
| 显式选择钉住提供商，失败如实报错不静默改派 | `router.rs:1552` / `:1579` |
| `user_override_is_explicit`：自动恢复不继承显式特权 | `router.rs:248`、`:569`、`:580`、`:594` |
| 自动选路遇「全部冷却」直接报冷却中，不再降级返回 | `router.rs:820` 起 |
| `route()` 与第二次选路统一分层 + 名称排序 | `router.rs:690`（`claim_tier` / `sort_claiming_candidates`） |
| 冷却降级剥前缀、`available_models` 去重、默认模型归一 | `router.rs`、`provider_config.rs` |
| 删除请求前的误报「模型已切换」，只保留响应后真实回退提示 | `crates/sinocode-core/src/agent/step_infer.rs` |
| `/model`、`/config set` 同步 router override（非推理路径一致） | `crates/sinocode-cli/src/tui/commands.rs:896` |
| `exec`/`execute` 工具别名，修子代理允许列表报错 | `crates/sinocode-tools/src/types.rs` |

回归测试：`router::` 73 项（含 `test_auto_recovery_override_is_not_explicit_selection`、
`test_clone_preserves_override_explicitness`、`test_restore_user_override_keeps_auto_recovery_semantics`、
`route_and_chat_agree_on_tiered_candidate_order`、`chat_with_model_picks_claiming_provider_deterministically`、
`stream_for_model_candidates_are_deterministically_ordered`）、
`tui::tests::model_command_syncs_router_override_for_non_inference_paths`。

## 5. 有意保留的口径

- 带前缀的显式选择失败时**如实报错**，不静默降级到别的网关。
- `/resume` 只切换项目根目录，不恢复会话当时的模型（现有行为，本次未改）。
