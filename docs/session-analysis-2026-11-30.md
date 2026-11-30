# 会话复盘：2026-11-30 09:38 状态栏空格任务（113 轮空转 + 假完成）

证据源：`C:\Users\CY\.sinocode\sessions\session_202611300938284540000.jsonl`
（260 行；末态 `status=Completed`、`iteration_count=113`；assistant 消息 113 条、
tool 消息 117 条、工具调用 117 次）。可检索转写：`%TEMP%\opencode\sess_1130.txt`。

## 1. 用户任务与实际结果

用户任务只有两处文案改动：状态栏第三项 `Code` 与 `Ctrl+P` 之间加空格、
`FULL/RECOMMENDED` 与 `Shift+Tab` 之间加空格，`CodeCtrl+P：Plan` 改为 `Code Ctrl+P切换`。

实际：113 轮推理、约 12 分钟、117 次工具调用；会话以 `Completed` 结束，
但最后一个测试 `status_bar_drops_decor_before_context_on_medium_width` 仍为 FAILED
（断言 `/hotkeys键位` 与实际渲染 `/hotkeys 键位` 不一致），最终答复宣称已完成。

## 2. 问题清单与分类

### A. 工具反馈层（信息在工具链路上被丢掉）

| # | 问题 | 证据 | 根因 |
|---|---|---|---|
| A1 | `run_command` 的 `verify` 失败只回「内联验证失败…建议: 未知错误」，stdout/stderr 全丢 | L27/L33 | `apply_inline_verify` 把真实输出放在 `content`，但 AgentLoop 失败回执只用 `error` 生成模型可见文本，`build_tool_failure_content` 不看 `content` |
| A2 | 三条错误命令形态反复出现：`--lib`（包无 lib target）、`cargo clean --tests`、`--test <用例名>` | L29/L72/L246 | 工具只把 cargo 原始报错回传，没有「正确形态」诊断，模型靠猜 |
| A3 | `edit_file` 失败后自动回读整文件（最多 2000 行），淹没真正的差异诊断 | L22/L111/L128/L203 及随后的自动回读 | `build_tool_failure_content` 在已有「最接近位置 + 差异行」时仍整文件回读 |

### B. 门禁 / 收尾层（失败没有被算作失败）

| # | 问题 | 证据 | 根因 |
|---|---|---|---|
| B1 | `run_command` 非 0 退出码仍返回 `success=true`（退出码只在结构化契约里），任何"完成"门禁都读不到失败 | `run_command.rs:395` / `:955` | 工具设计如此；引擎没有把 `exit_code` 转成收尾判据 |
| B2 | Goal Gate 只查 todo / 用户编号覆盖 / 总结长度，不查"最近一次验证是否通过"，强总结标签可直接放行 | `goal_gate.rs:564–659` | 缺少验证成败记账与对应拦截规则 |
| B3 | `goal_judge_before_stop: true` 仍未拦住假完成 | 会话末态 | judge 是模型判断，无法替代确定性的退出码检查 |

### C. 推理行为层（模型自身反复做无效动作）

| # | 问题 | 证据 | 根因 |
|---|---|---|---|
| C1 | 测试辅助函数 `squeezed()` 去除**所有**空白，而断言要求保留真实 ASCII 空格，命令永远不可能通过 | `render_tests.rs:146`、L31–L220 | 读断言时不核对辅助函数语义，反复改源码而非改断言口径 |
| C2 | 同一区域（render.rs 378–430）被重复读取约 8 次；同一条 `search_files` 正则连续发两遍 | L20 及后续 | 没有"本轮已读"去重反馈，模型凭记忆重试 |
| C3 | 至少 10 次原样重跑同一条失败测试；中间产生 4 个坏 helper 变体（错判 ASCII 空格、`切 换`、E0277/E0308） | L33–L229 | 每次失败只看到「不相符」，没有定位到断言与辅助函数的契约冲突 |
| C4 | 结论漂移："源码已加空格、测试仍失败"反复出现；中英文混排、含「继续推进/收尾」空话 | 全文 | 没有强制引用 `文件:行号` 与失败输出的关系 |

### D. 会话控制层

| # | 问题 | 证据 | 根因 |
|---|---|---|---|
| D1 | 中途出现 `reset` + 2 次 `replace`（历史被重写），折叠摘要里仍沿用错误结论"源码已改，只差类型修复" | JSONL L220 `typ=reset`、L231/L249 `typ=replace` | 压缩/重置后旧的错误假设被带入新上下文，导致重复同样错误 |

## 3. 已实施的修复（按问题编号对应）

1. **B1 + B2**：`AgentLoop` 新增 `last_verification_failed` 内存标记；`record_verification_outcome`
   从 `ToolExecutionResult.details.exit_code` 读取真实退出码，只对 `cargo test/check/clippy/build`、
   `npm test`、`pytest` 等验证类命令记账（`rg` 无匹配返回 1 不误判）。Goal Gate 强、弱两条
   完成分支都加入拦截：验证失败且此后无成功同类命令 → `NeedsMoreWork`；仍保留
   `gate_block_repeat_without_progress` 闩锁防复读。
   - `crates/sinocode-core/src/agent/{mod.rs,construct.rs,heuristics.rs,goal_gate.rs}`
   - `crates/sinocode-core/src/agent/async_tools/impl_finalize.rs`
2. **A1**：`apply_inline_verify` 失败时把 verify 输出尾部写进 `error`；`shape_tool_result_content`
   失败时把 `raw_content`（真实 stdout/stderr）附到回执；`ToolErrorClass` 把「内联验证失败」
   归为 `Persistent` 并给出可操作 hint。
   - `crates/sinocode-tools/src/executor/run_command.rs`
   - `crates/sinocode-core/src/agent/{mod.rs,async_tools/impl_finalize.rs}`
3. **A2**：`run_command` 结果追加定向的「命令形态提示」，直接告诉模型正确写法。
   - `crates/sinocode-tools/src/executor/run_command.rs::command_form_hint`
4. **A3**：已有「最接近位置」诊断时不再整文件自动回读。
   - `crates/sinocode-core/src/agent/async_tools/impl_finalize.rs::build_tool_failure_content`
5. **C1（本任务的真实根因）**：测试断言 `/hotkeys键位` 改为 `/hotkeys 键位`；
   移除 render.rs 里为"让空格显形"而误加的 ` mode_text` 前导空格（空格由 hint 段提供）。
   - `crates/sinocode-cli/src/tui/render.rs`、`render_tests.rs`
6. **附带修复（复核时发现的既有失败）**：`test_write_file_missing_content_error_teaches_correct_shape`
   稳定失败——`normalize_write_file_args` 对任何缺 `content` 的对象都注入 `content: ""`，
   连 `{"file_path","intent"}` 也被静默建成空文件，使 schema 的 `required: [content]`
   与 v1.0.511 的「正确形态」教学文案同时失效。按 CHANGELOG v1.0.610 记录的意图
   （「只传了 file_path 才推断空文件」）收窄：夹带未知字段时交回 schema 报错教学。
   - `crates/sinocode-tools/src/executor/list_grep.rs:838`
   - 回归断言 `crates/sinocode-tools/src/executor/tests/part3.rs`

 7. **15:54 会话（L263–L324）的重复空转与总结漂移**：
    - A：`read_file` 重叠窗口提示（阈值 3、重叠 ≥50%、写操作推进世代重置），补上
      `find_readonly_churn` 阈值 6 与合法分块读之间的空档；
      `heuristics::{parse_read_range, ranges_overlap_half}` + `shape_tool_result_content`。
    - B：`todo_write` 回执由 core 补权威全量进度快照，并识别逐字重复的清单提交；
      根治 `misc_tools.rs` 注释里记录的"连写 8 次"事故。
    - C/D/E：Goal Gate 总结 sanity——校验 `文件:行号` 引用、拦未验证猜测、
      中文用户配纯英文总结。
    - `crates/sinocode-core/src/agent/{heuristics.rs,goal_gate.rs,mod.rs,construct.rs,
      async_tools/impl_finalize.rs,tests/part1.rs,tests/mod.rs}`
 8. **todo_write 字符串化数组**：`normalize_todo_write_args` 早退导致
    `"todos": "[{...}]"` 被 coerce 包成 `["[{...}]"]` 并报 `/todos/0 not object`。
    现先解析字符串再归一（最多三层，裸文本仍交 schema），保留 merge；
    `crates/sinocode-tools/src/executor/list_grep.rs`。

## 4. 验证

- `cargo test -p sinocode-cli --bin sinocode`（617 passed）
- `cargo test -p sinocode-core --lib`（2605 passed）
- `cargo test -p sinocode-tools`（全绿，含 mcp_conformance）
- `cargo fmt --all -- --check`、`cargo clippy -p sinocode-core/-p sinocode-tools/-p sinocode-cli --all-targets -- -D warnings`
- `pwsh ./scripts/check-wiring.ps1`

## 5. 仍需跟进（未实施）

- D1：`reset`/压缩摘要应保留"本轮失败工具输出原文"，不能只留结论性摘要。
- B1 的后台路径：`apply_async_completion` 拿不到原始命令文本，后台 `cargo test` 失败暂不进门禁。
- 产品层：待重启生效时通知 agent"用户可能仍在跑旧版本"（用户 15:54 说"没完成"的真实诱因）。
