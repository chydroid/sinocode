---
name: scheduled-tasks
description: 用户要求创建、修改、列出或取消定时任务时使用。自然语言如“每天早上 9 点推送 AI 新闻”“每 30 分钟检查一次 CI”“取消那个定时任务”。前提：SinoCode 应用需保持打开；休眠期间错过的周期只补跑一次。
version: 1.0.0
tags:
  - scheduling
  - automation
  - workflow
author: SinoCode
triggers:
  - 定时任务
  - 定时
  - 计划任务
  - 每天几点
  - 每周几
  - 每隔多久
  - 循环任务
  - 取消定时任务
  - 查看定时任务
disable-model-invocation: false
argument-hint: "自然语言描述要创建或管理的定时任务"
---

# 定时任务技能

用本技能把用户的自然语言请求转换成 SinoCode 用户级定时任务。任务保存在
`~/.sinocode/scheduled_tasks.json`，GUI / TUI / REPL 共享；到点由当前持有触发宿主锁
的已打开进程执行。应用关闭时不会执行；休眠后错过的周期只补跑一次，不堆叠。

## 安全边界（先读）

- 默认拒绝短于 5 秒的 interval。`1s`~`4s` 会在 GUI 中持续发送消息，已明确禁止。
- 到点载荷如果是会结束会话的命令（如 `/quit`、`/exit`），TUI/REPL 会跳过，不要创建这类任务。
- 不要把密钥、令牌、隐私数据写进任务名、命令或提示词。
- 用户没有明确要求时只创建一个任务，不要批量创建。

## 自然语言到调度表达式

调度表达式使用本地时间。cron 五个字段依次是：**分 时 日 月 星期**。

- `每天 9:00` → `0 9 * * *`
- `工作日早上 9:00` → `0 9 * * 1-5`
- `每周一 9:30` → `30 9 * * 1`
- `每 5 分钟` → `*/5 * * * *` 或 `5m`
- `每小时` → `0 * * * *` 或 `1h`
- `30 秒后执行一次` → `delay_secs: 30`

## 三端创建方式（优先使用宿主原生命令）

### 第 0 步（硬性第一步，不许跳过）：探测 CLI 能力

**你本轮的第一个工具调用必须是这条探测命令**，不是创建任务，也不是开始写提示词。
PATH 上的 `sinocode` 可能来自 GUI 安装包或旧版覆盖安装，**不一定**带 `schedule`
子命令；不探测就创建，等于用一个未经核实的假设去改用户的任务表。

```bash
sinocode schedule --help
```

**只探测一次**：这条命令每轮只调用一次，无论输出是什么都不要再次调用
`--help` / `schedule add --help` / `list` 去「再确认」CLI 是否存在。探测通过后
直接进入创建；重复探测会被系统的「只读重读打转」检测拦截，白白浪费工具调用和时间。

按输出分三种情况处理：

| 输出 | 含义 | 你必须做的事 |
|---|---|---|
| 含 `add` / `loop` / `once` / `list` | CLI 可用（≥ 1.0.624） | 继续「模型实际创建」 |
| `unrecognized subcommand 'schedule'` | 旧版 CLI | 停下来告诉用户，不要创建 |
| `command not found` / 路径不存在 | 没有 CLI | 停下来告诉用户，不要创建 |

明确禁止的兜底方案：`Start-Sleep`、`schtasks`、后台进程、写一个 `.bat` 延时脚本。
它们不持久化、不跨重启、不出现在 GUI 任务面板，用户会以为任务建好了，到点什么都没有。

旧版/缺失时的标准回复（照抄骨架，把括号内容换成实测输出）：

> 当前 PATH 上的 sinocode（{路径}，版本 {版本}）没有 schedule 子命令（需要 ≥ 1.0.624）。
> 我没有创建任务。可以：① 升级 CLI 后重试；② 把新版 sinocode.exe 的绝对路径给我，我用它创建。

只有探测输出确认 `add/loop/once/list` 都在时，才允许进入下一步。

### 模型实际创建（无需新增工具）

当你（模型）已经拿到用户明确的时间/频率与载荷、且第 0 步探测通过时，用已有的
`run_command` 工具调用 `sinocode schedule ...` 直接写入共享任务表；不要只给用户
命令让他自己敲。

```bash
sinocode schedule add --name "AI新闻" --cron "0 9 * * *" --command "推送AI相关新闻摘要"
sinocode schedule loop --name "CI巡检" --interval 30m --command "检查 CI 状态"
sinocode schedule once --name "提醒" --delay-secs 60 --command "提醒我休息"
sinocode schedule list
sinocode schedule remove --id <ID>
sinocode schedule toggle --id <ID>
```

若 `sinocode` 不在 PATH，告诉用户 CLI 可执行文件路径，不要假装已创建。

### GUI

优先打开「定时任务」面板，点「新建任务」，按表单填写。若必须在回复里指导用户，
说明：

- 「按计划执行（Cron）」填五字段表达式，如 `0 9 * * 1-5`。
- 「固定间隔」填 `30m` / `1h` 等，最小 `5s`。
- 「一次性延迟」填秒数。
- 载荷可以是 `/review` 这样的斜杠命令，也可以是一段提示词。

### TUI

在输入框执行：

```text
/schedule "0 9 * * 1-5" 推送AI相关新闻摘要
/schedule "*/5 * * * *" 检查 CI 状态
/loop 30m 检查 CI 状态
/schedule list
/schedule remove <ID>
/schedule toggle <ID>
```

注意 `/schedule` 后面必须跟引号包裹的 cron 表达式；`/loop` 用 `s/m/h/d` 间隔。

### REPL

在提示符执行：

```text
/schedule "0 9 * * 1-5" 推送AI相关新闻摘要
/loop 30m 检查 CI 状态
/tasks
```

REPL 只有在应用打开且进入空闲检查时才推进任务。

## 模型工具可用性

本版本**没有常驻的 schedule_* 工具**。通过 `run_command` 调用 `sinocode schedule`。
不要调用或臆造 `schedule_create` /
`schedule_edit` / `schedule_list` / `schedule_view` / `schedule_cancel`。

## 「新建会话」怎么表达

用户要求「X 秒后新建一个会话再做 Y」时，**用 `--new-session` 这个开关**，
不要在载荷正文里写「新建会话」四个字——那只是一句普通提示词，宿主不会因此换会话。

```bash
sinocode schedule once --name "网页模板" --delay-secs 30   --command "开发一个简单的网页模板" --new-session
```

宿主行为（已实现，不必让用户手工 `/new`）：

- REPL：到点先清空当前对话与上下文快照，再执行载荷；
- TUI：先入队一条 `/new`，再入队载荷（FIFO 保证顺序）；
- GUI：前端收到触发事件后先调 `new_session`，再发载荷；
- 渠道：重置该渠道的会话 ID，下一条走新建渠道会话。

不加 `--new-session` 时保持旧行为：载荷接着当前会话跑。

若宿主是 headless/RPC（无交互界面、无本地任务表推进端），明确告诉用户
「定时任务需要 GUI/TUI/REPL 之一保持打开才会到点执行」，不要假装已经安排好。

## 推荐回复流程

1. **先跑第 0 步探测**（`sinocode schedule --help`），未通过就停在说明，不创建。
2. 确认三要素：**时间/频率**、**载荷**、**一次还是重复**。
3. 若用户已经说清楚（例如“每天早上 9 点推送 AI 新闻”），用 `run_command` 执行
   `sinocode schedule add ...` 完成创建，并提醒应用需保持打开。
4. 创建后立刻跑**一次** `sinocode schedule list` 复核任务确实在表里（命令返回 0 不等于写盘成功）；复核完成不要再重复 `list` / `help`。
5. 若信息不足，只问缺失项，例如“推送内容具体是什么？需要工作日还是每天？”。
6. 回复中明确写出最终任务表达式和载荷，方便用户核对。

## 渠道场景追加参数

若载荷来自消息渠道（入站消息前缀形如 `[渠道消息·feishu]`），创建时**必须**带上
`--channel <该渠道名>`；否则任务到点会在 GUI 窗口里执行，用户在自己的聊天窗口
里看不到任何结果。

```bash
sinocode schedule once --name "提醒" --delay-secs 60 --command "提醒我喝水" --channel clawbot
```

可用渠道名：`feishu` / `dingtalk` / `wecom` / `qq` / `clawbot`（写错会被拒绝并提示）。

用户要求「X 秒后新建一个会话再做 Y」时，加 `--new-session`：宿主会在到点先开一个
干净会话，再执行载荷；不加则接着当前会话跑。
