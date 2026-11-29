# SinoCode 工作会话运行时问题分析 — 2026-11-29 21:08+

> 分析对象：`session_202611292108397500000`（21:08:39–21:42:50，154 条 assistant 消息、
> 167 次工具调用、约 2037 万子代理 token）。该会话的任务是「全面检查项目找 bug 并修复」，
> 其产物见 `docs/bug-audit-2026-11-29.md`。本文分析的是**会话过程本身暴露的工作方式问题**，
> 与产品 bug 审计分开记录。

## 一、问题分类与证据

### A. 重复总结 / todo 反复重写（核心问题，已修）

**现象**：会话末尾（21:41:42）模型已给出完整 `<summary-start>` 总结，却被 Goal Gate
拒绝（「todo 清单仍有 7 项待完成 + 13 项进行中」）；随后系统一次性把 30 条已标
`completed` 的 todo 全部退回 `in_progress`，模型只能再次逐条重写 todo、重复收尾。

**根因**（`crates/sinocode-core/src/agent/review.rs::has_verification_evidence`）：
模型在 todo 的 `verify` 字段写的是**复合命令**，例如
`grep -c "update_check" a.ts && grep -c "current_version" a.ts`、
`cargo fmt --all -- --check && echo FMT_OK`；而校验用 `cmd.contains(verify)` 要求
历史 `run_command` 的 command 字段**完整包含整条 verify 串**。执行器实际按分段跑，
历史里只有 `cargo fmt --all -- --check` 单条，永远不包含带 `&& echo` 的长串 →
所有带 verify 的 todo 被判「无验证证据」→ 批量退回 → 重复总结。

**修复**：`verification_matches` 按 shell 分隔符（`&&`/`;`/`|`/换行）把 verify 拆成
子命令，去掉 `echo`/`true`/`cd` 纯标记段，任一核心片段有成功工具结果即算验证通过；
仍只做精确子串匹配，不引入模糊关键词，避免误判。补 2 条回归测试
（`test_todo_verify_accepts_compound_command_core`、`test_todo_verify_rejects_echo_only_fragment`）。

### B. 工具结果被误删后恢复（历史问题，安全网已生效，噪声提示待优化）

**现象**：会话出现 3 次「该结果曾被历史修复误删，已从本地完整结果存储恢复」注入。

**根因**：`repair_unpaired_tool_calls`（`step_infer.rs`）第 2 步的严格顺序检查里，
任何非 tool 消息（含引擎自己注入的 system/user_injected 提示）都会清空活跃
`tool_call_id` 集合，导致紧随其后的真实 `tool_result` 被当「孤立」删除，随后由
`tool_result_store` 恢复并注入噪声说明。结果没丢（安全网有效），但每次都给模型
塞一条解释性消息，增加噪声和 token。

**处置**：本次不改。属于已有安全网覆盖的历史行为，改动涉及核心消息管道且
2500+ 单测，独立立项更稳妥（见「后续建议」）。

### C. 长命令反复被判「卡死」并转后台（提示契约不足，已纳入本轮修复）

**现象**：21:22–21:41 间 `cargo check`/`cargo test` 连续 3 次被判「连续无输出/静默」
自动转后台，最多同时存在 6 个 cargo 进程抢 `target/.cargo-build-lock`，模型又手动
`taskkill` 清理，浪费大量轮次。

**根因**：`run_command` 的空闲超时转后台（默认 180s，不杀进程）是**有意设计**
（见 `executor/run_command.rs:700+`、`config.rs:2088`），但首轮装载提示和后台回执
只说明「可查看日志 / 查存活 / 终止进程」，没有明确写「不要重复发起同类命令，
用 `read_tool_result` 或日志取回」。模型据此连续重发 `cargo check` 并手动
`taskkill`，造成多进程抢 `target/.cargo-build-lock`。

**修复方向**：在延迟工具的首轮装载提示里补一条紧凑禁令——后台命令启动后不要
重复发起同类命令，应读取日志或 `read_tool_result` 等待自动完成；AGENTS.md 的分层
验证约定仍保留，避免 core 改动触发全量编译互锁。

### D. 工具参数校验失败（系统性问题，已纳入本轮修复）

**现象与证据**：

- `create_goal`（`call_0d4328b5cf2f43b68d07f1c7`）传 `success_criteria/type`，
  缺必填 `description`；随后用正确字段重试成功。
- `write_file`（`call_58310773afeb4f93b2654ce0`）只传 `file_path`，缺 `content`；
  随后补内容重试成功。
- `update_goal`（`call_c18fe537453748c98e645af2`）报「当前没有目标；请先用
  `create_goal` 创建」。
- `update_goal` 还把 `criteria` 传成 JSON 字符串数组文本（schema 要 array），
  原实现 `as_array()` 会静默忽略这些成功条件。

**根因**：

1. 延迟工具的完整 schema 不在 Tier1；装载提示只随成功结果或执行器失败结果返回，
   核心层前置参数闸门（`step_decide.rs` / `stream_inference.rs`）直接拦截坏参数时
   拿不到这份提示，模型首次调用只能猜字段。
2. 现有参数归一散落在 executor 入口，且未覆盖目标工具；`create_goal` 的
   `success_criteria` / 目标描述别名、`criteria` 字符串数组文本都无人处理。
3. `write_file` schema 把 `file_path` 描述成「必填」但 `required` 只列 `content`，
   前置回执反而把 `file_path` 标成可选，反馈自相矛盾。
4. GUI 每轮重建 `AgentLoop` 时显式目标只存在于历史工具调用里，
   `update_goal` 因看不到内存中的 `GoalCondition` 而失败；`/goal clear` 之后
   又可能被历史里的旧 `create_goal` 复活，因此恢复必须按时间顺序判定。

**性质**：`step_decide.rs:123-125` 的教学式回执本身方向正确，但「列出字段名」
不能替代「首轮可见的参数形状 + 确定性的别名归一 + 状态恢复」。会话中的
`run_command` 退出码 1 另属真实命令失败（格式化/检查未通过），不是工具参数错误。

**修复方向**：新增共享 `tool_args_normalized`，在核心层参数闸门与流式检测之前
复用；`sinocode-tools` 提供统一 `normalize_tool_args`，覆盖 `write_file` 空内容
判断、`create_goal` 常见别名、`criteria` 字符串数组解析，并在只给
`success_criteria` 时用第一条用户自述条件补 `description`（不凭空编造）；目标工具入口同步归一；
`write_file` schema 的 `required` 改为 `content` + `file_path`；延迟工具首轮失败
反馈附紧凑参数形态；从 `create_goal` 历史恢复显式目标状态，但 clear 之后的旧目标不再恢复。

### E. 目标状态跨轮丢失（已纳入本轮修复）

**现象**：会话 21:09 成功 `create_goal`，21:41 的 `update_goal` 却报「当前没有目标」。

**根因**：GUI 每轮重建 `AgentLoop`，`root_goal` 可从真实用户消息派生，
但 `GoalCondition` 只存在于 `GoalEvaluator` 内存；前置工具拦截不经过 executor，
目标工具入口此前没有从历史恢复。

**修复方向**：在 `execute_goal_tool` 入口调用 `restore_goal_condition_from_history()`，
只恢复由 `create_goal` 产生的 Custom 目标，不覆盖宿主显式设置，也不改变
`/goal clear` 语义（clear 之后的旧 create 不再复活）；同时把 stringified `criteria`
归一成数组，避免条件被静默丢弃。

### F. 其它观察（非 bug）

- **78 条仅 tool_call 无文本的 assistant 消息**：模型只发工具调用时 `content` 为空，
  属正常，不是空转。
- **7 次 `read_tool_result` 分页读取**：子代理结果被压缩（每页 4000 字符）后按需取回，
  属正常；会话中曾出现「结果被历史修复误删恢复」提示，但已从 store 无损取回。
- **重复工具结果**（48 组）：由会话镜像的 `replace`/`reset` 记录与 `messages` 记录并存
  造成（`jsonl_mirror.rs`），是持久化格式特性，不是运行时重复执行。
- **会话标题乱码**：`Get-Content` 默认编码渲染 UTF-8 中文所致，文件本身正确
  （`session` 记录 title 为合法中文），非数据损坏。

## 二、本次执行的修复

| 文件 | 改动 | 验证 |
|---|---|---|
| `crates/sinocode-core/src/agent/review.rs` | `has_verification_evidence` 支持复合 verify 命令拆分匹配；新增 `verification_matches`/`collapse_whitespace` | `cargo test -p sinocode-core --lib`：2589 passed（含 2 条新增） |
| `crates/sinocode-core/src/agent/tests/part1.rs` | 新增 2 条回归测试（复合命令接受、纯 echo 拒绝） | 全绿 |
| `crates/sinocode-tools/src/executor/*` | 统一 `normalize_tool_args`：`write_file` 仅给 `file_path` 时补空内容，`create_goal` 常见别名映射、`criteria` 字符串数组解析与缺描述兜底 | `cargo test -p sinocode-tools --lib`：790 passed / 1 ignored |
| `crates/sinocode-tools/src/registry/mod.rs` | 修正 `write_file` schema 的 `required` 与描述一致性；延迟工具首轮装载提示补充后台命令禁令 | 全量 `cargo check` / `clippy` 通过 |
| `crates/sinocode-core/src/agent/*` | 参数闸门复用共享归一；首轮失败反馈附紧凑参数形态；`update_goal` 从历史恢复目标且 clear 后不复活 | `cargo test -p sinocode-core --lib`：2593 passed |
| `crates/sinocode-core/src/agent/tests/*` | D/E 类失败形态的回归测试 + verify 重复失败防护 | 全绿 |

## 三、验证结果

- `cargo fmt --all -- --check` ✅
- `cargo check --workspace --all-targets` ✅
- `cargo clippy --workspace --all-targets -- -D warnings` ✅
- `cargo test -p sinocode-core --lib` ✅（2593 passed）
- `cargo test -p sinocode-tools --lib` ✅（790 passed / 1 ignored）
- `cargo test -p sinocode-tools --test mcp_conformance` ✅（1 passed）
- `pwsh ./scripts/check-wiring.ps1` ✅（139/139，零引用棘轮无新增）
- `cargo metadata --locked --format-version 1` ✅（exit 0）
- `cd gui && npm run typecheck` ✅ / `npm run test` ✅（621 passed）/ `npm run test:e2e` ✅（7 passed）

> 注：`cargo test --workspace` 一次因 `rustc` OOM（多个 crate 并发编译，
> `STATUS_STACK_BUFFER_OVERRUN`）失败，属本机内存/并发环境问题；已按 AGENTS.md
> 分层验证要求逐 crate 跑通，覆盖全部改动。`cargo check --workspace --all-targets`
> 与 `clippy --workspace` 均通过，编译层面无遗漏。

## 四、后续建议

1. **B 类噪声**：`repair_unpaired_tool_calls` 第 2 步应对 `is_agent_injected_user_message`
   放行（不打断活跃 tool_call_id 集合），从根上避免「误删→恢复」噪声。需独立立项 +
   全量回归。
2. **Goal Gate**：`verify` 字段的 schema 描述可提示「写核心命令，不要加 `&& echo` 等
   纯标记」，从源头减少复合命令失配。
