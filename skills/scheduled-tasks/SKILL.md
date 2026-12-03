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

### 模型实际创建（无需新增工具）

当你（模型）已经拿到用户明确的时间/频率与载荷时，用已有的 `run_command` 工具调用
`sinocode schedule ...` 直接写入共享任务表；不要只给用户命令让他自己敲。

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
如果你无法调用 `run_command` 或宿主命令/面板，就明确告诉用户在哪个界面创建，不要假装已创建。

## 推荐回复流程

1. 确认三要素：**时间/频率**、**载荷**、**一次还是重复**。
2. 若用户已经说清楚（例如“每天早上 9 点推送 AI 新闻”），用 `run_command` 执行 `sinocode schedule add ...` 完成创建，并提醒应用需保持打开。
3. 若信息不足，只问缺失项，例如“推送内容具体是什么？需要工作日还是每天？”。
4. 回复中明确写出最终任务表达式和载荷，方便用户核对。
