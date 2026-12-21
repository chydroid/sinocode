# 会话效率复盘与提升：reasoning_content 回放膨胀（2026-12-21 09:53 会话）

## 结论（先行）

- **取证对象**：`C:\Users\CY\.sinocode\sessions\session_202612210938279400000.jsonl`，首条时间戳
  `2026-12-21T01:53:43Z` = 本地 **09:53:43**。任务是一个简单的 TUI 修复（插话回显气泡应锚定在
  插入位置、随输出上移，而非钉在对话区最底）。
- **第一轮实测**：09:53:43 → 10:23:48，**1805 秒（30 分 05 秒）**，71 次迭代、111 次工具调用
  （`read_file` 61 / `search_files` 28 / `edit_file` 12 / `run_command` 10），助手消息 71 + 工具结果 118
  = **189 步**（与用户所述「185 步」同量级）。
- **代码侧根因（已修复）**：OpenAI 兼容请求把**每一条历史助手消息的 `reasoning_content` 原样回传**。
  第一轮历史思考累计 **579,101 字符**，占消息体积 **70%+**，把上下文推过压缩阈值 → 触发压缩 →
  压缩省略早期工具结果 → 模型**重复读取已读文件**（50 对重叠读取、27 对完全相同）。
  修复后该轮上下文峰值从 ~224K token 降到 ~72K（阈值 200K），**两次压缩都不会发生**，
  由压缩诱发的重复读取随之消失。
- **模型侧 / 环境侧（不在本次代码修复范围）**：单轮超长思考输出、探索策略、冷编译耗时，见 §6。

## 1. 取证方法

直接读会话 JSONL（只读取证，不改原始记录），用脚本重建事件流：
`target/session-analysis/{scan_structure,analyze_rounds,quantify,validate_fix}.py`。
按 `messages`（追加）/ `replace`（按下标替换）/ `reset`（整段重建=压缩）顺序还原历史，
用 `meta.iteration_count` 对齐迭代，用 `timestamp_secs` 计算耗时。

## 2. 第一轮耗时分解

| 时段 | 事件 | 耗时 | 性质 |
|---|---|---|---|
| 09:53:47–10:08:51 | 迭代 1–26：纯探索（搜索+读 `tui.rs`/`chat_doc.rs`/测试），未写一行 | ~15 min | 模型侧探索策略 + 超长思考 |
| 10:09:15 | **压缩 #1**（`reset`@line473）：早期工具结果替换为省略占位 | — | 代码侧（上下文膨胀诱发） |
| 10:09:17–10:10:05 | 迭代 27–35：**重读已读过的 ~13 个区间** | ~50 s+推理 | 代码侧（压缩省略→重读） |
| 10:10:11–10:12:56 | 首个 `edit_file`（6 处编辑）耗时 **165 s** | 165 s | 环境侧：`auto_test_after_edit` 冷 `cargo check -p` |
| 10:13:00 | `edit_file` 失败：`old_str` 匹配 2 处不唯一（line512） | — | 模型侧参数 |
| 10:14:44 | `cargo test --lib` 失败：该包无 lib target（line564，工具已给形态提示） | — | 模型侧命令 |
| 10:14:46–10:19:32 | `cargo test` 冷编译 **4 m 45 s**（test profile 全量重编 ratatui 等） | 288 s | 环境侧：test profile 冷缓存 |
| 10:19:32 | **压缩 #2**（`reset`@line567） | — | 代码侧 |
| 10:19:35–10:23:48 | 迭代 55–71：再次重读 + 补回归测试 + 验证 + 总结 | ~4 min | 含压缩后重读 |

## 3. 根因链（代码侧）

1. **请求层回放历史思考**：`crates/sinocode-models/src/provider/openai.rs` 的
   `openai_one_message`（旧 line463–466）对**任何**带 `reasoning_content` 的助手消息都写入请求体。
   `build_request_body`（line240）为 `chat`/`chat_stream` 共用，故两条发送路径都回放。
2. **计量层把思考计入上下文**：`token_counter.rs:483`（`count_chat_message_tokens`）与
   `context/mod.rs:2131`（`estimate_one_message_tokens`）都把 `reasoning_content` 计入 token。
   压缩触发判定 `step_prompt.rs:167`（`current_context_token_estimate`）→ `estimate_context_tokens`
   （`token_counter.rs:503`）优先用**真实 usage 锚点**（`step_infer.rs:763/1321` 每轮从 API usage 重建），
   锚点反映的正是「含思考回放」的真实请求体积。
3. **压缩省略工具结果**：阈值 200K（用户配置）被推过后，`context/mod.rs:4556` 把保留段里较早的
   大型工具结果替换为 `[早期工具结果已省略…]` 占位（`TAIL_TOOL_RESULT_SHRINK_CHARS=3000`，line4546）。
4. **模型重读**：占位丢失了文件内容，模型为写编辑不得不重新 `read_file` 已读区间。
   既有止损只在「纯思考停滞」时剥离思考（`heuristics.rs:505 strip_stalled_reasoning`），
   以及 pressure≥2（≥70% 使用率）才剥离（CHANGELOG 1.0.6xx「snip_compact pressure≥2 strip reasoning」）——
   **都太晚**：推进轮（带工具调用）的思考一路回放累积，直到压缩发生。

## 4. 量化证据（validate_fix.py）

重建每次压缩前的历史体积，按 ~3.5 字符/token 估算（含 system/tools ~15K 开销、图片 1600/张）：

| 压缩点 | 迭代 | 思考字符 | 其它字符 | 思考占比 | 含回放估算 | 去回放估算 | 阈值 |
|---|---|---|---|---|---|---|---|
| line473 | 25 | 530,444 | 194,693 | **73%** | **~224K（超阈值→压缩）** | ~72K（远低于阈值） | 200K |
| line567 | 54 | 340,528 | 146,804 | **70%** | ~154K+（真实锚点/校准更高） | ~57K | 200K |

**去掉思考回放后，两处上下文都远低于 200K 阈值，压缩不会触发**；压缩不触发 → 工具结果不被省略 →
集中出现在压缩后的重复读取（迭代 27–35、55–63）消失。第一轮 50 对重叠读取中 27 对是 100% 完全相同区间。

## 5. 提升方案与实施

**改动（唯一代码点）**：`openai.rs::openai_one_message`（现 line463–480）——
OpenAI 兼容协议下，**只有「纯思考轮」**（assistant、无工具调用、无可见正文）才回传 `reasoning_content`；
**已落地的推进轮**（带 `tool_calls` 或可见正文）一律不回传。

为什么这样切：
- 推进轮的结论已固化在 `tool_calls` / 正文 / 工具结果里，回传历史思考只是把旧方案原样喂回，
  纯膨胀；DeepSeek 等协议本就约定 `reasoning_content` **仅作输出、不得进入输入**。
- 纯思考轮保留思考，维持既有停滞恢复（`strip_stalled_reasoning` / think-only 守卫）的连续性。
- **前缀缓存安全**：每条消息「推进/纯思考」属性创建即固定，推进轮跨轮统一省略 → 历史字节跨轮稳定，
  不击穿前缀缓存（与项目对前缀缓存稳定性的要求一致）。
- **不动 Anthropic**：`anthropic.rs::convert_messages` 另行回放带签名的 thinking 块，多轮工具签名校验不受影响。
- **不动持久化/展示**：`ChatMessage` 自定义 `Serialize` 仍输出 `reasoning_content`（会话/回看/导出保留思考）；
  改的只是发往模型的协议投影。`self.messages` 不变，停滞检测照常读历史思考。
- **不动压缩阈值/常量**：不触碰 CHANGELOG 记录的事故阈值，风险面最小。

**回归测试**（`provider/tests.rs`，4 条）：
`test_openai_omits_reasoning_for_tool_call_turn`、`test_openai_omits_reasoning_for_visible_content_turn`、
`test_openai_keeps_reasoning_for_pure_thinking_turn`、`test_openai_progress_reasoning_omission_is_prefix_stable`。

## 6. 验证

环境：本机 GNU host（`stable-x86_64-pc-windows-gnu`），需 WinLibs mingw64（`dlltool`/`as`）在 PATH。

- `cargo check -p sinocode-models --all-targets`：通过（25.4 s）。
- `cargo clippy -p sinocode-models --all-targets -- -D warnings`：**exit 0，零告警**。
- `cargo test -p sinocode-models --lib test_openai`：10/10 通过（含 4 条新回归 + 6 条既有，无回归）。
- `cargo test -p sinocode-models --lib`：**464/464 通过**。
- `rustfmt --edition 2021 --check`（仅本次两文件）：exit 0。
- `pwsh ./scripts/check-wiring.ps1`：接线契约 200/0 失败、发布链 6/0、零引用 28=基线 28，**门禁通过**。

改动面：`openai.rs` +20/-3、`provider/tests.rs` +86，仅本次两文件（`git status` 复核）。

## 7. 不在本次范围（模型侧 / 环境侧，按用户要求不强行代码化）

- **单轮超长思考输出**（单轮 reasoning 达 75K 字符、`effort=low`/`budget_tokens=4000` 下仍长思考）：
  模型侧行为，代码不干预其输出长度。
- **探索策略**（迭代 1–26 纯探索才动手）、`old_str` 不唯一、`cargo test --lib` 误用：模型侧。
- **冷编译耗时**：`cargo test` test profile 全量冷编 288 s、首个 `edit_file` 触发冷 `cargo check -p` 165 s
  （`post_edit.rs:466 run_tests_for_file`，`auto_test_after_edit=true`）。属 target 缓存/profile 的环境成本，
  项目已用「`cargo check -p` 而非全量 test」「分层验证」优化过，非代码缺陷，本次不改其语义。

## 8. 预期收益

- 该简单任务第一轮**不再触发两次压缩**，消除压缩诱发的 ~20 次重复读取迭代（约 4–6 分钟、数十步），
  步数从 ~189 回落到 ~150 量级。
- 每轮请求体显著变小（去掉占体积 70%+ 的历史思考）→ 预填延迟与 token 成本下降。
- 长会话普遍受益：思考不再无限累积占用窗口，压缩频率下降，工具结果被省略/重读的概率下降。