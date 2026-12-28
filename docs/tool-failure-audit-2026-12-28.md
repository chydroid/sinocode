# SinoCode 2026-12-28 工具调用失败审计与根因修复记录

## 1. 审计范围与方法

- 会话存储：`C:\Users\CY\.sinocode\sessions\*.jsonl`。
- 2026-12-28 当天有实际工作消息（含 `replace` 覆盖记录）的会话共 **3 个**（另有 1 个启动后即退出）：
  - `session_202612271410466360000`（`E:\develop\fastapi-php`，跨午夜）；
  - `session_202612271932166460000`（`D:\cq\LFM2[20250822]`，跨午夜长会话）；
  - `session_202612281450099320000`（`E:\develop\fastapi-php`）。
- 共提取当天工具调用 **1839 次**（`run_command` 1213、`edit_file` 267、`read_file` 263、`todo_write` 60、`search_files` 32、子代理/回读各数次），按 `tool_call_id` 全量配对结果并回放 JSONL 事件流核对索引。

## 2. 失败分布概览

| 类别 | 数量 | 归因 |
|---|---|---|
| `run_command` 非零退出（退出码 1/2/101/255/128） | ~70 | 绝大多数为业务侧真实结果（grep 无命中、PHP/逆向临时脚本自身的 `struct.error`/`ValueError`/变量未定义、cargo 测试/clippy 未过、GitHub API 限流或门禁未绿），非执行器故障。 |
| `run_command` 前台超时自动转后台 | 6 | 设计机制（`timeout_ms` 到点不杀进程、转后台继续跑），非失败。 |
| `edit_file` 参数/匹配失败 | 9 | 6 次 `old_str` 未命中（其中 1 次由并发 `cargo fmt` 重排导致）、2 次 `old_str == new_str`、1 次混传 `edits[]` 与顶层 `old_str/new_str`（内容完全相同却被硬报错）、1 次空 `old_str` 占位调用。 |
| `read_file` 文件不存在 | 6 | **SinoCode 调度缺陷**：模型同一轮发 `run_command`（生成目标 `.txt`）+ `read_file`（读该文件），`read_file` 被排进并发组先跑，文件尚未生成。 |
| 工具结果彻底缺失（NO_RESULT） | 2 | **SinoCode 核心缺陷**：`edit_file_44/45` 被 `step_execute` 误判停跳过、未产出 `tool_result`；随后 `repair_unpaired_tool_calls` 补入的占位又因 JSONL 镜像 diff 缺陷在落盘时丢失。 |

## 3. 根因与修复（四处 SinoCode 本体缺陷）

### 根因 A：误判停跳过整层工具且不补 `tool_result`（P0）

- **代码**：`crates/sinocode-core/src/agent/async_tools/impl_step.rs`
- **机制**：
  1. 层循环顶部守护写成 `self.state.identical_failure.count > stall_baseline`。`count` 在同签名失败**第 1 次**就会从 0 变 1（硬停阈值是 `IDENTICAL_FAILURE_HARD_STOP = 5`），导致首个工具普通失败后，后续层全部不同参数的 `edit_file` 被直接 `break` 跳过，且不写 `tool_result`。
  2. 内层 `LimitReached => break`（并发、串行两处）同样只跳出循环，不给剩余调用补 `tool_result`（CLI `process_tool_calls` 有 `skip_tool_calls`，GUI 主路径 `step_execute` 反而漏了）。
  3. 并发分支若触发 `LimitReached`，整组工具已执行完但 break 会丢弃剩余已完成的 `finalize` 结果。
- **实证**：12:50:05 同批 7 个调用中 `edit_file_42` 未命中（`count` 0→1），`edit_file_44/45` 被静默跳过；下一轮模型明确说“上批有 3 个写入结果未确认……且命令与编辑并行执行了”。
- **修复**：
  - 守护条件改回真正的 `self.tool_failure_limit_reached()`（外加既有 `consecutive_tool_failures` 判断）；
  - 并发批内触发 `LimitReached` 仍继续 `finalize` 交付全部已执行结果，仅停止后续串行与后续层；
  - 新增 `settle_unanswered_tool_calls`：离开 `step_execute` 的统一出口（正常结束、权限挂起、ask_user）统一扫描本轮 `tool_calls`，除待审批挂起项外，缺失结果的优先从 `tool_result_store` 回填真实结果，否则写入明确“未执行”占位，确保每个 `tool_call` 恰有一条 `tool` 结果；
  - 通过 `defer_failure_limit_notice` 延迟 `push_tool_failure_limit_notice` 到补齐之后，防止 `system` 提示插在 `tool` 批次中间。

### 根因 B：JSONL 会话镜像增量同步只比末尾哈希，中间插入导致丢消息+重复追加（P0）

- **代码**：`crates/sinocode-core/src/session_store/jsonl_mirror.rs`
- **机制**：原增量判断只比较旧边界 `count - 1` 的哈希 `last_hash`。当 `repair_unpaired_tool_calls` 在 assistant 后中间插入 2 条占位消息（68→70 条）时，下标 `count-1`（68）从原来的 `run_command_48` 变成了后移的 `edit_file_46`，镜像误判为“末尾消息更新”：发出 `replace index=68`（写入 `46`）+ `messages from=69`（重复写入 `47/48`），**彻底漏掉新插入的 `44/45`**。磁盘 JSONL 与内存从此不一致。
- **修复**：`MirrorState` / `MirrorScan` 维护完整 `msg_hashes: Vec<u64>`，找出第一个不同哈希下标 `first_diff`：仅当仅最后一条变化（`first_diff == values.len()-1 && state.count == values.len()`）时写单条 `Replace`；任何前缀差异（中间插入/非末尾改写）写 `Reset`（全量当前消息快照），保证回放与内存逐条一致。

### 根因 C：DAG 依赖推断对 `run_command` 无屏障感知，读写/格式化与编辑并发踩踏（P1）

- **代码**：`crates/sinocode-tools/src/partition.rs`（`infer_dependencies`）
- **机制**：`get_tool_target("run_command")` 返回整条命令字符串，与 `edit_file/read_file` 的文件路径永远不相等。于是：
  - `python ... > w1_detail.txt` 与 `read_file(w1_detail.txt)` 被放进同一批，`read_file` 在并发组先跑，报“文件不存在”（12 秒前的重读还报错也源于类似并发/外层调度顺序）；
  - `cargo fmt` 与 `edit_file` 同层时，`run_command` 在串行组、并发组在其前先跑完（或串行组内乱序执行），格式化器改写文件导致 `old_str` 失配。
- **修复**：将 `run_command` 设为执行屏障：它依赖其之前所有非命令工具；其后的所有工具依赖最近的 `run_command`。连续 `run_command` 之间不互加层（由串行组顺序执行）。

### 根因 D：`edit_file` 对完全重复的顶层参数报错（P2）

- **代码**：`crates/sinocode-tools/src/executor/write_edit.rs`（`parse_edit_requests`）
- **机制**：模型同时传了顶层 `old_str/new_str` 和 `edits: [{old_str, new_str}]`，且两处内容**逐字相同**，原逻辑一律报 `InvalidArguments` 白耗一轮。
- **修复**：若顶层提供的 `old_str`/`new_str` 与 `edits[0]` 对应字段逐字一致（未提供的视为通配），静默忽略冗余顶层参数执行 `edits`；只有内容真正冲突时才报错。原有“不同内容混用拒绝”测试继续通过。

## 4. 非 SinoCode 本体的失败说明（不修）

- 35 次 `python_traceback`：模型内联 Python 取证脚本自身的越界/类型错误（如 `unpack_from` 越界、`int('2**2')`），stderr 回传完整，属正常纠错反馈。
- 6 次 `old_str` 未命中：均有明确的过期提示、最接近位置建议或自动回读最新文件内容（`edit_file` 的自动救援机制正常工作）。
- GitHub `release-gate` 失败/等待超时：被审项目自身 CI 未绿或 GitHub API 请求受限，门禁如实拦截，非 SinoCode 误报。

## 5. 验证记录

- 新增回归测试：
  - `step_execute_does_not_skip_later_layers_on_first_identical_failure`
  - `step_execute_hard_stop_backfills_remaining_tools_before_system_notice`
  - `test_mirror_sync_middle_insertion_keeps_exact_order`
  - `test_infer_dependencies_run_command_is_barrier_for_reads`
  - `test_infer_dependencies_run_command_waits_for_edits`
  - `test_edit_file_redundant_identical_top_level_args_accepted`
- 检查结果：
  - `rustfmt --check`（本次修改文件）通过；
  - `cargo clippy -p sinocode-tools --all-targets -- -D warnings` 通过；
  - `cargo clippy -p sinocode-core --lib --tests -- -D warnings` 通过；
  - `cargo test -p sinocode-tools --lib`：929 passed / 0 failed（1 ignored）；
  - `cargo test -p sinocode-core --lib -- session_store:: agent::tests::part1:: agent::tests::part3::`：482 passed / 0 failed；
  - `pwsh ./scripts/check-wiring.ps1`：接线契约 243、事件契约 16、零引用棘轮 28 项全部 0 失败。
