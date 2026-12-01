# 消息渠道连接层对比：SinoCode vs DSH（deepseek-harness）

> 目的：逐项对比各渠道连接实现，全面借鉴 DSH 的连接细节，消除"连接不上"风险。
> 参考：DSH `D:\develop\sinocode-ref\deepseek-harness\vendor\im\adapter-lark` + `adapter-qq`；
> SinoCode `gui/src-tauri/src/{feishu.rs,qq.rs,channel_connectors.rs,message_channels.rs}`。
> 日期：2026-12-01

## 一、飞书（adapter-lark vs feishu.rs）

| 维度 | DSH 做法 | SinoCode 做法 | 差距 | 建议 |
|---|---|---|---|---|
| 网关 URL 获取 | `POST /callback/ws/endpoint` 拿 wss URL + serviceId + PingInterval（ws.ts:290-315） | SDK 内部托管，SinoCode 不接触 | 无差异（SDK 封装） | 无需改 |
| 握手时序 | socket open → `bot.initialize()`（取 token + 学 selfId）→ 起心跳 → 挂监听（ws.ts:324-326） | SDK 内部，`ws_client.start()`（feishu.rs:280-296） | 无差异 | 无需改 |
| Token | single-flight 刷新；过期前 30min 窗口；刷新失败但旧 token 仍 live 则继续用旧 token（token.ts:109-153） | SDK 内部托管 tenant_access_token | 无差异 | 无需改 |
| 心跳 | 周期发 ping；send 抛错才 close(3000) 触发重连（ws.ts:333-348） | SDK 内部 | 无差异 | 无需改 |
| **首连失败重试** | core `reconnect`：初次受 retryTimes 限制，建立后无限 lazy 重试（core/ws.ts:52-65） | **`start_ws` 返回 Err 仅 `error!` 日志，无重试**（feishu.rs:124-126） | **高：网络抖动/凭证延迟就绪时连接永久丢失** | **加退避重试循环** |
| 重连退避 | 两段：首连 5s×6 次，建立后 60s 无限（core/ws.ts:14-16） | 交 SDK `auto_reconnect(true)` | SDK 内部实现，SinoCode 不可控 | 首连失败时自建重试兜底 |
| 状态上报 | `Status` 枚举 OFFLINE/ONLINE/CONNECT/DISCONNECT/RECONNECT，变化触发 `login-updated` 事件 | **无状态枚举、无 emit，前端不可见**（feishu.rs 全文无 emit） | 中：用户"连不上"时前端无信号 | **加状态枚举 + emit 事件** |
| 出站 | uuid 幂等去重；retryable/rate-limit 最多 3 次退避重试（send.ts, core/bot.ts:814-847） | `uuid: Uuid::new_v4()` 去重；**无重试、无速率限制**（feishu.rs:330-334） | 中：临时故障发送即失败 | 加有限重试 |
| 配置热重载 | reload 先 stop 旧 controller，新 controller 建立后校验身份防旧 start 复活（core/ws.ts:39-44） | stop_ws + spawn start_ws，**无互斥**（feishu.rs:116-129） | 低：ConfigWatcher 串行，实际概率低 | 可加串行锁 |

## 二、QQ（adapter-qq vs qq.rs）

| 维度 | DSH 做法 | SinoCode 做法 | 差距 | 建议 |
|---|---|---|---|---|
| 网关 URL | 每次连接 `GET /gateway` 不缓存（api.ts:409-411, ws.ts:169-173） | `GET /gateway` 每次连接取（qq.rs:294-310） | 无差异 | 无需改 |
| 握手时序 | HELLO→IDENTIFY/RESUME→READY/RESUMED（ws.ts:262-277, 300-311） | 同序：HELLO 后有 session_id 发 RESUME 否则 IDENTIFY（qq.rs:338-364） | 无差异 | 无需改 |
| Token | single-flight；过期前 60s 刷新；刷新失败回退旧 token；invalidate 由 401 触发（token.ts） | single-flight 持锁刷新；提前 60s；刷新失败返回 Err（qq.rs:209-262） | 低：刷新失败无旧 token 回退 | 可加回退 |
| **心跳 miss 判定** | **ACK 超时：发心跳后 `acked=false`，未在下次心跳前收到 ACK 即 close(3000) 断连重连**（ws.ts:222-238） | **只发不收，HEARTBEAT_ACK 空处理，无 miss 计数、无超时断开**（qq.rs:382, 400-408） | **高：半开连接假死，事件流永久静默** | **加 ACK 超时检测 + 主动断开** |
| **退避策略** | 固定 5s×6 次 → 60s 无限（core/ws.ts:52-65） | 指数 2s→60s 封顶，**无抖动、无最大次数**（qq.rs:268-283） | 中：重连风暴无随机化 | **加抖动** |
| 会话恢复 | READY 存 session_id；seq 仅 receive 成功后推进；RESUME 失败 dropSession 回退 IDENTIFY（ws.ts:248-303, 349-352） | READY 回写 session_id；seq 处理后推进；INVALID_SESSION/RECONNECT return Err 由外层重连（qq.rs:371-391） | 低：RESUME 失败无同会话回退，靠重连隐式处理 | 可接受 |
| **配置保存** | — | **`set_config` match 无 `qq_enabled/qq_app_id/qq_app_secret` 分支**（config.rs:1783），前端 `void invoke()` 吞错，配置永不持久化，QQ 桥永远无法通过 UI 启用 | **高：QQ 功能完全不可用** | **补 qq_* 分支** |
| 状态上报 | `Status` 枚举 + `login-updated` 事件 | **无状态枚举、无 emit**（qq.rs 全文无 emit） | 中：前端不可见 | **加状态枚举 + emit 事件** |
| 出站 | 被动回复 msg_seq 幂等；40054005 去重；reused 报 unknown（passive.ts, send.ts） | 被动回复 msg_seq 从 2 递增；40054005 视为成功（qq.rs:540-582） | 无差异 | 无需改 |

## 三、钉钉 / 企微 / ClawBot / Webhook

| 维度 | DSH 做法（通用） | SinoCode 做法 | 差距 | 建议 |
|---|---|---|---|---|
| **钉钉首连/重连** | 重连退避两段（5s×6→60s 无限） | SDK 内部 loop，固定 3s/10s 无抖动（client.rs:87-99）；`client.start()` Err 仅 `error!`，**status.dingtalk 仍 true**（channel_connectors.rs:163-165） | 中：断线后前端仍显示"已连接" | **start 退出时回写 status=false + emit** |
| **企微重连** | 指数退避 | 固定 30s 间隔 `connect()`，无指数退避（channel_connectors.rs:232-242） | 中：持续不可达时每 30s 无效连接 | **加指数退避** |
| **ClawBot** | 游标持久化 | `events_from_cursor(None)` 每次从头，重启重复处理（channel_connectors.rs:317）；AuthSessionExpired→break 无重连 | 低-中 | 可加游标持久化 |
| **Webhook 出站** | retryable 失败最多 3 次退避重试 | **单次 POST 失败即放弃，仅 warn**（message_channels.rs:124-126） | 中：通知可能丢失 | **加有限重试** |
| 状态上报 | 状态枚举 + 事件 | 仅 ClawBot 有 `clawbot-login-result`；钉钉/企微无连接状态事件 | 中 | **加状态事件** |
| 配置热重载 | reload 先停旧连接再建新连接 | dingtalk/wecom/clawbot 无热重载（state.rs:751-787 仅 feishu/qq） | 低-中 | 可补 |

## 四、修复优先级（按"连接不上"风险排序）

1. **QQ 配置无法保存**（config.rs）——QQ 桥永远无法启用，功能完全不可用。
2. **飞书首连失败无重试**（feishu.rs）——网络抖动即永久断连。
3. **QQ 心跳无 miss 判定**（qq.rs）——半开连接假死，无主动恢复。
4. **QQ 退避无抖动**（qq.rs）——重连风暴。
5. **两桥状态对前端不可见**（feishu.rs/qq.rs）——用户无法感知连接死活。
6. **钉钉 start 退出状态不回写**（channel_connectors.rs）——前端误报"已连接"。
7. **企微重连无退避**（channel_connectors.rs）——无效连接循环。
8. **Webhook 出站无重试**（message_channels.rs）——通知丢失。

以上第 1-8 项均已在本会话代码修复中处理，每项附接线测试。
