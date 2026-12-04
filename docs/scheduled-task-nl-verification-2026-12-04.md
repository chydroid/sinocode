# 定时任务「自然语言创建」四入口实测（2026-12-04）

验证目标：用户说一句「帮我在 30 秒后新建一个会话，并启动一个开发任务：开发一个简单的网页模板」，
各入口是否能真的把任务建起来、到点触发、并完成任务本身。

被测二进制：本机工作区现编 `1.0.627`
（`target-gnu-cli/x86_64-pc-windows-gnu/release/sinocode.exe`，`--version` 回显 1.0.627）。
测试项目目录均在 `.box-agent-scratch/nl-sched/` 下，任务表在每轮前恢复为空表。

## 一、结论表

| 入口 | 自然语言建任务 | 到点触发 | 「新建会话」语义 | 判定 |
|---|---|---|---|---|
| REPL（`--repl`） | ✅ 模型读 Skill 后调 `sinocode schedule once` | ✅ `runs=1`，产出三件套 | ❌ 载荷在当前会话执行 | 部分可用 |
| TUI（`--tui`） | ✅ 同上（`once_5`） | ✅ `runs=1` | ❌ 载荷在当前会话执行 | 部分可用 |
| GUI（安装版 1.0.626） | ⚠ 代码路径具备，实测受阻 | ⚠ 代码路径具备 | ❌ 载荷投递给当前窗口会话 | 未实测，且有 PATH 风险 |
| 渠道消息（飞书/钉钉/企微/QQ/ClawBot 入站） | ❌ headless/RPC 侧无 Skill 元数据、无调度器 | ❌ 触发后不回到渠道会话 | ❌ 无「新建会话」能力 | 不可用 |

## 二、REPL：跑通（含首次失败与根因）

第一次按自然语言发送后，模型**确实**读了 `skill://scheduled-tasks`，但随后执行
`sinocode schedule ...` 报「unrecognized subcommand 'schedule'」，转而用
`Start-Sleep 30` + 后台进程的近似方案。根因不是模型的错：

- 该会话由 `1.0.627` 的 exe 启动，但 `run_command` 里裸写的 `sinocode` 命中了
  PATH 上的 `D:\ProgramFiles\sinocode.exe`（**1.0.617**）。
- `schedule` 子命令由 `dafa151c`（v1.0.624）才引入；1.0.617 没有。
- 证据：`sinocode --version` → `1.0.617`；`sinocode schedule --help` → 不认识该子命令。

把 `1.0.627` 目录前置到 PATH 后重测，走通：

```
已添加一次性任务 once_5
⏰ 定时任务 once_5 触发：新建一个会话，开发一个简单的网页模板
```

- 任务表落盘 `~/.sinocode/scheduled_tasks.json`：`id=once_5`、`run_count=1`、
  `last_run=2026-12-04T12:20:39.371525300+00:00`（`created_at` 为 30 秒前）。
- 触发后产物真实存在：`proj/index.html`(4190B)、`styles.css`(5532B)、`script.js`(848B)。

## 三、TUI：跑通，但暴露「任务已存在」判定问题

TUI 用 ConPTY（`pywinpty`）驱动，`--tui --yes`。第二次在**空任务表**上重测：

- 模型读取 `skill://scheduled-tasks`，执行
  `sinocode schedule once --name "网页模板开发" --delay-secs 30 --command "..."`，返回 `once_5`。
- 再执行 `sinocode schedule list` 复核；随后 `Start-Sleep 35` 后再次 list，
  得到 `next_run=None, runs=1`，确认到点执行。
- 产物存在：`proj-tui2/`（这一轮模型在触发后继续开发）。

第一次 TUI 测试时任务表里还留着 REPL 的 `once_5`，模型据此判断「任务已存在」，
没有新建任务——这属于测试环境未隔离，不是能力缺陷；但它说明任务表是跨入口共享的
（设计如此），复测必须清空。

## 四、GUI：代码路径具备，但实测受阻且存在 PATH 风险

- 接线证据：`gui/src-tauri/src/commands/chat.rs:523` `agent.set_scheduler(state.scheduler.clone())`；
  `chat.rs:791-792` 注入 `skill_metadata_summary()`；`gui/src-tauri/src/lib.rs:955-1000`
  起常驻 `SchedulerRunner::start_dynamic_hosted`。
- 到点投递走 `process-queued-message`，前端 `ChatPanel.tsx:766` 收到后调用
  `agent.sendMessage` ——**发到当前窗口会话**，不是新会话。
- 本次桌面自动化能力不可用（`ensure_cua_ready` 返回 `COMPUTER_USE_UNAVAILABLE`），
  未能对安装版 GUI 做端到端点击验证。
- 风险：GUI 安装包只随附 `sinocode-gui.exe` / `sinocode-watchdog.exe` / `rg.exe`
  （`gui/src-tauri/tauri.conf.json` 的 `resources`），**不含 CLI**。
  因此 GUI 里模型执行 `sinocode schedule ...` 只能命中用户 PATH 上碰巧存在的版本；
  若命中的是 1.0.617 这类旧版，就会重演 REPL 第一次的失败。

## 五、渠道消息：不可用（三处独立缺口）

1. **headless/RPC 无 Skill 元数据**。`crates/sinocode-cli/src/headless.rs:312` 构造
   `EngineSpec` 时没有 `.with_skills_metadata(...)`，而 GUI/REPL/TUI 都有。
   后果：headless 会话里模型不知道 `scheduled-tasks` 这个 Skill 存在，
   实测它的结论是「无新建会话工具，改为 Start-Sleep 30」。
2. **headless/RPC 无调度器**。全仓 `set_scheduler` 只有 REPL（`repl/setup.rs:108`、
   `repl/controls.rs:126`）与 GUI（`chat.rs:523`）两处调用；headless/RPC 的
   `build_engine` 没有 `.with_scheduler(...)`，即便写入共享任务表，该进程也不会触发。
3. **渠道回合无「新建会话」语义**。`gui/src-tauri/src/commands/session.rs:992-1010`
   的 `channel_session_id` 只在消息文本含「新建会话」时重置，下一次消息复用/新建；
   但定时任务到点后走的是 `process-queued-message` → 前端当前会话，
   不经过渠道会话路由。也就是说，在渠道里建的任务到点后会在 GUI 窗口里跑，
   不会回到渠道，也不会新建渠道会话。

## 六、修复实施结果（2026-12-04 本轮已完成）

四项按建议顺序全部落地，逐项附可验证证据。

### 1. Skill 探测步骤（`skills/scheduled-tasks/SKILL.md`）

新增「第 0 步（硬性第一步，不许跳过）」：先跑 `sinocode schedule --help`，按输出三
分（可用 / 旧版 / 无 CLI），并**明令禁止** `Start-Sleep`、`schtasks`、后台进程等
不可持久化的兜底方案。另附渠道/新建会话参数说明与「创建后必须 list 复核」。

- 编入方式：`PluginRuntime` 用 `include_str!` 打包，随二进制分发；
  `grep -a "第 0 步：先确认 CLI 支持 schedule" target-gnu-cli/.../sinocode.exe` 命中 1 处。
- 实测：模型确实读取了 `skill://scheduled-tasks`（工具调用日志可见）。
- **未完全达标**：两次实测中模型仍直接创建而未先跑探测（软约束对模型不够硬）。
  代码层兜底见第 2 项——GUI 场景不再是猜测。

### 2. GUI 随包 CLI（`tauri.conf.json` + `lib.rs` + `.sinocode/nsis_build.ps1`）

- `bundle.resources` 增加 `cli-sidecar/sinocode.exe -> resources/bin/sinocode.exe`。
- 构建脚本在 tauri build 前把 `target-gnu-cli/.../release/sinocode.exe` 拷入
  `gui/src-tauri/cli-sidecar/`（该目录已 gitignore，不入库）。
- `lib.rs::install_bundled_cli_on_path()` 在 `run()` 早期把该目录前置到进程 PATH，
  子进程（Git Bash / PowerShell）继承，`run_command` 里的裸 `sinocode` 命中同版本。
- 单测：`bundled_cli_path_tests::prefix_path_prepends_once_and_ignores_case`、
  `find_bundled_cli_prefers_sibling_resources_bin`（含「重复不叠加」「向父级查找」
  两个边界）。

### 3. headless/RPC 能力对齐（`crates/sinocode-cli/src/headless.rs`）

- `AgentCore` 新增 `skills_metadata` 与 `scheduler` 两个字段，`assemble()` 填充；
- `run_turn` 的 `EngineSpec` 接 `.with_skills_metadata(..)`（空串不注入）与
  `.with_scheduler(..)`（只做登记端，不 tick）。
- 效果：渠道/无人值守会话里模型能看到 `scheduled-tasks` Skill 并写入共享任务表；
  到点执行仍由持触发宿主锁的 GUI/TUI/REPL 负责（不在 headless 里伪造执行端）。

### 4. 「新建会话」与渠道回发（core + 四个宿主）

- `ScheduledTask` 新增 `new_session`、`channel` 两个字段，均 `#[serde(default)]`；
  旧任务表可加载，语义退化为历史默认（不丢任务）。
- `SchedulerEvent::TaskTriggered` 携带同名字段；`tick` 原样传出。
- 创建入口：`add_*_task_ex(... new_session)`；`set_task_channel(id, channel)` 打标；
  CLI `schedule add/loop/once` 新增 `--channel` 与 `--new-session`（未知渠道名被拒绝）。
- 宿主落地：
  - REPL：`reset_conversation_for_new_session()` 先清会话再执行载荷；
  - TUI：先入队 `/new` 再入队载荷（FIFO 保证顺序）；
  - GUI：前端收到 `process-queued-message` 且 `new_session=true` 时先调
    `new_session` 再发载荷；
  - 渠道：`run_channel_scheduled_task()` 用渠道会话视图执行并回发原渠道。
- 回归测试：`test_task_flags_survive_persist_and_tick`（core，含旧表兼容）、
  `due_task_with_new_session_flag_resets_conversation_first`、
  `due_task_without_flag_keeps_conversation`（REPL）、
  `triggered_task_enqueues_executable_payloads_and_blocks_quit`（TUI）。
- 端到端实测（REPL）：任务表 `new_session=true` 的任务到点输出
  `🆕 定时任务 once_5：已新建会话，接下来在本会话执行载荷`，随后执行载荷。

### 附带修复：REPL 缺 `/new`

实测发现 REPL 的 `/new` 一直是「未知命令」（只有 TUI 实现），这也是「到点新建会话」
在 REPL 无法落地的前置缺口。已补 `/new` / `/fresh` 分支，并把 `/clear` 的重置逻辑
抽成共用的 `reset_conversation()`。

### 接线门禁（`scripts/check-wiring.ps1`）

新增 4 条契约，防止上述接线被静默删除（152 → 156 项，0 失败）：

| id | needle | 作用 |
|---|---|---|
| `schedule-new-session-flag` | `new_session: task.new_session` | 字段必须随触发事件传出 |
| `schedule-new-session-host` | `reset_conversation_for_new_session` | REPL 必须真正重置 |
| `schedule-channel-host` | `run_channel_scheduled_task` | 渠道任务回渠道执行 |
| `gui-bundled-cli-path` | `install_bundled_cli_on_path` | 随包 CLI 前置 PATH |

负向自检：把 `new_session: task.new_session` 改成 `false` 后脚本立即报
`>= 2 次` 不足（实测 1 次），恢复后回到 0 失败。

### 验证汇总

- `cargo check -p sinocode-core --lib`、`cargo check -p sinocode-cli --all-targets`、
  `cargo check --all-targets`（gui/src-tauri）全部通过；
- `cargo test -p sinocode-core --lib scheduler`（35 passed）；
- `cargo test -p sinocode-cli --bin sinocode`（656 passed / 1 ignored）；
- `cargo test --lib`（gui/src-tauri，122 passed）；
- `cargo clippy -p sinocode-core -p sinocode-cli --all-targets -- -D warnings`、
  `cargo clippy --lib --tests -- -D warnings`（gui）零告警；
- `npm run typecheck`、`npm run test`（713 passed / 1 skipped）；
- `pwsh scripts/check-wiring.ps1`（156 项，0 失败）。

## 七、验证边界

- GUI 端到端未测（桌面自动化不可用），仅核对代码接线。
- 渠道侧未接真实飞书/钉钉/企微账号（当前配置 `feishu_enabled=false`、
  `dingtalk_enabled=false`、`wecom_enabled=false`、`clawbot_credentials` 为空），
  结论基于 headless 等价路径 + 代码证据。
- 测试结束后任务表已恢复为空表 `{"version":1,"tasks":[],"next_task_seq":4}`。
