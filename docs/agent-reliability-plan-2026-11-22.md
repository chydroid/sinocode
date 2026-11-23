# SinoCode 复杂任务可靠性改进计划

> 基于三份真实失败会话的复盘（2026-11-22），**并经二次源码核对与两次本机实测**
>
> 状态：**方案，未执行**。本文件只做设计与排期，不改生产代码、不提交。
>
> 与 `docs/harness-improvement-plan-2026-11-22.md` 的关系：那份计划面向
> RL 训练数据闭环与安全观测（G1–G13），本计划面向**同一条 agent 循环能否把
> 一件复杂任务做完、做对、不空转**。两者正交，可并行实施，不互相覆盖。

---

## 0. 一页结论

三份会话里，模型不是"不会做"，而是 harness 在几个关键环节给出**错误信号**。
但二次核对后，我推翻/下调了自己最初的三条判断（D9 误报、D3 只是部分成立、
D11 不构成缺陷），也修正了两条根因（D4、D10）。

| 编号 | 主题 | 复核结论 | 严重度 |
|---|---|---|---|
| D1 | 嵌套 PowerShell 跨族不解包 | **确认**（防护不完整） | P0 |
| D2 | 严格 schema 拒绝 `intent` | **确认** | P0 |
| D3 | 新建脚本 UTF-8 无 BOM | **部分确认**：乱码成立，**但不导致语法错误** | P2 |
| D4 | `list_directory "."` 返回空路径 | **确认**（根因已修正） | P1 |
| D5 | 工具输出中段被销毁且不可取回 | **确认**（比原判断更严重：每步都跑） | P0 |
| D6 | 压缩摘要把工具结果全标成「未知工具」 | **确认** | P0 |
| D7 | 最后一条用户消息覆盖根目标 | **确认** | P0 |
| D8 | 压缩后无条件强制续行 3 次 | **确认** | P1 |
| D9 | 压缩后缺少环境事实锚点 | **误报**：环境块早已存在（`step_prompt.rs:347`） | — |
| D10 | 计数器归零 | **确认**（根因改为 GUI 每轮重建引擎） | P1 |
| D11 | 写入路径与用户可见路径不一致 | **不构成缺陷**：模型没声称写到桌面 | — |
| D12 | 临时脚本堆积、真修复没跑 | **确认**（D1 的下游症状） | P1 |
| D13 | 破坏性凭据命令无分类、无占位符检测 | **确认** | P0 |

即：**10 项确认、1 项部分确认、1 项误报、1 项降级为非缺陷。**

对照桌面上的 DSH 方案文档后，又在 §9 追加 7 项（E1–E7）。它们不是"再多找几个 bug"，
而是把 DSH 真正赢的那套闭环——**改 → 回读验证 → 排查反向覆盖 → 端到端验收**——
变成 SinoCode 的确定性门禁。其中 E1（变更台账 + 回读）与 E3（重启命令拦截）进 P0。

修复后应达到的可观测目标（§5 有定义）：

- 工具失效率 < 5%（当前三会话 7/21 ≈ 33%，其中会话 B 的 4 次失败**全部**来自 D1）
- 压缩后续行轮次 ≤ 1（当前固定 3）
- 压缩摘要中 `未知工具` 出现 0 次（会话 B 的 JSON 中 105 处，含压缩摘要重复回放；
  渲染后的消息里 21 处）
- 同一会话的"根目标"不因情绪化消息改变

---

## 1. 复核方法与两次实测

为避免"看日志猜结论"，本轮做了两件事。

### 1.1 实测一：UTF-8 无 BOM 的 `.ps1` 在 PowerShell 5.1 下到底会怎样

用 Python 按字节写入两个文件（内容相同，含中文注释与中文字符串），
再用 Windows PowerShell 5.1 的 `[Parser]::ParseFile` 检查，并实际执行：

| 文件 | 解析错误 | 执行退出码 | 字符串字面量码点 |
|---|---|---|---|
| UTF-8 无 BOM | **0** | 0 | `28051,57695,26499,23092,23341,30255`（**6 个错误字符**） |
| UTF-8 带 BOM | **0** | 0 | `20013,25991,27979,35797`（正确：中文测试） |

结论：**编码不匹配是真的**（无 BOM 时中文被按 GBK 解码，字面量语义被破坏，
中文比较/输出全错），**但它不会造成语法错误**。我原文里"中文乱码 → 语法错误"
的因果链是错的，已改写为 D3（P2）。

### 1.2 实测二：会话 B 那份 `Fix-Mstsc.ps1` 到底有没有语法错误

从会话 B 的 JSON 里取出最后一次 `write_file` 的完整内容（1256 字符、27 行），
分别按 UTF-8 无 BOM / 带 BOM 写盘，再用 PS 5.1 解析：

| 文件 | 解析错误 |
|---|---|
| 按 `write_file` 实际写法（UTF-8 无 BOM） | **0** |
| 同样内容加 BOM | **0** |

结论：**最终版脚本语法是好的**。会话里那些 `ParserError` 不来自它，
而是来自下面这 4 条被外层展开的探针命令（D1）：

```
+ ... \AppData\Local\SinoCode\Fix-Mstsc.ps1'); Write-Host ('大小: ' + .Length ...
+ Write-Host ('文件大小: ' + .Length + ' 字节')
```

4 条失败、全部是 `$bytes.Length` 变成 `.Length`、`$pwd` 被展开。
会话 B 的 9 次工具调用里失败的 4 次，**全部**由 D1 造成。

### 1.3 会话 C 的裁剪是"每步"而不是"压缩时"

`step_prompt.rs:239` 在**每次构建 Prompt** 时无条件调用
`compact_pipeline_with_estimate`，其中第 3 层 `microcompact_messages`
（`context/mod.rs:1649`）没有阈值门槛。也就是说：任何 2KB–12KB 的工具输出，
在**下一步**就会被剪掉中段。会话 C 两次读同一份 md、两次被剪，不是巧合。

---

## 2. 证据索引

### 2.1 会话 A：`session_202611221748219770000`

| # | 事实 | 证据 |
|---|---|---|
| A-1 | 首个工具调用即被拒 | `run_command {"command":"cmdkey /list","intent":"..."}` → `Additional properties are not allowed ('intent' was unexpected)` |
| A-2 | 删除了两条可用凭据 | 转写第 231–237 行：`cmdkey /delete:Domain:target=TERMSRV/8.148.29.215; cmdkey /delete:Domain:target=8.148.29.215:46720`，两次「成功删除凭据」 |
| A-3 | 用字面占位符当密码写凭据 | 第 280 行：`cmdkey /generic:TERMSRV/8.148.29.215 /U CHY 你的密码`；`cmdkey` 返回 exit 0，密码就是字符串「你的密码」 |
| A-4 | 用户被锁在门外 | 第 316 行：`我现在用正确的密码也登陆不上去`；第 321 行模型自认操作失误 |
| A-5 | 该命令既不在危险清单、也没有审批 | 全仓 `rg -i cmdkey` **零命中**；`permission.rs:219` 危险清单无 `cmdkey`；会话配置 `permission_mode: full`、`run_command: auto` |

### 2.2 会话 B：`session_202611221805412710000`

| # | 事实 | 证据 |
|---|---|---|
| B-1 | 模型发出的命令本身正确 | 转写第 371 行：`$bytes = [System.IO.File]::ReadAllBytes('$pwd\\Fix-Mstsc.ps1')` … `$bytes.Length` |
| B-2 | 实际执行时变量被外层展开 | 第 377 行：`Write-Host ('文件大小: ' + .Length + ' 字节')`；第 340 行：`[0..2]`（`$bytes` 消失） |
| B-3 | 会话 B 的 4 次工具失败全部由此造成 | 工具 #7/#9/#17/#19 的首行均为 `命令退出码: 1` + `ParserError` |
| B-4 | 用户消息 `你可真是太蠢了` 被写成任务目标 | 第 403–407 行；进度摘要第 967 行 `## 任务目标 / 你可真是太蠢了` |
| B-5 | 压缩续行 3 次 | 第 409 行起 `剩余额外容忍机会 2/1/0`；配额来源 `impl_step.rs:1976/2257` |
| B-6 | 工具结果在摘要中全部显示为 `未知工具` | 会话 B 的 JSON 中 105 处（含摘要重复回放；渲染后 21 条消息）；成功写入也显示 `未知工具: 成功写入文件` |
| B-7 | 临时脚本 4 个，真修复从未执行 | 5 条 `run_command` 里 1 条跑 `check.ps1`、4 条是坏探针；**没有一条**跑 `Fix-Mstsc.ps1` |
| B-8 | 进度摘要计数器为 0 | 第 962–964、1029–1031、1084–1086、1136–1138 行：`迭代进度: 0/200`、`工具调用次数: 0`、`Token: 0` |
| B-9 | 模型自称"沙箱环境" | 第 442 行；但系统提示里已有权威环境块（见 D9 误报说明） |

### 2.3 会话 C：`session_202611222007197400000`

| # | 事实 | 证据 |
|---|---|---|
| C-1 | 第一步同样的 `intent` 拒绝 | 第 12–18 行 |
| C-2 | 第一次读 md 被中段裁剪 3131 字节 | 第 87 行 |
| C-3 | 换等价命令再读，仍在同一位置被裁剪 | 第 179 行（与第 87 行逐字相同） |
| C-4 | 被裁掉的正是 `LsaCfgFlags` 所在段落 | 汇总表包含该项，模型分析中承认遗漏主开关 |
| C-5 | 执行器层并未截断 | `truncated:false, full_output_path:null`（第 121、213 行） |

---

## 3. 失败因果图

```
                     ┌─ D2 严格 schema 拒绝描述性参数 ──→ 首步失败
                     ├─ D13 凭据命令无占位符检测 ──→ 删错凭据 + 占位符当密码 ──→ 用户被锁在门外
用户下达任务 ──→ 模型规划 ──┤
                     ├─ D1 嵌套 shell 被外层展开 ──→ 正确脚本报 ParserError
                     │                                   │
                     │                                   └─→ 模型误判"我的代码有问题"
                     │                                        └─→ 写临时脚本反复验证（D12）
                     │                                             └─→ 真修复从未运行
                     ├─ D3 编码不匹配 ──→ 交付脚本中文乱码（不影响解析）
                     └─ D5 每步剪掉工具输出中段 ──→ 模型看不到关键内容
                                                         └─→ 重复读取（仍被剪）→ 空转

压缩触发 ──→ D6 工具名丢失（未知工具）
        ├─→ D7 最后一条用户消息覆盖根目标（辱骂成为"任务目标"）
        ├─→ D8 无条件续行 3 次
        └─→ D10 计数器归零（0/200）
                     ↓
             模型输出自相矛盾、向用户提问、要求用户手动操作
```

---

## 4. 缺陷清单与修复设计

每条包含：症状 → 根因（`file:line`）→ 修复 → 验收 → 接线契约 → 风险。
**状态**列标明复核结论。

### D1 · 嵌套 PowerShell 被外层展开（P0，确认）

**症状**：`run_command` 收到含 `$变量` 的 `powershell -Command "..."` 时，
变量在外层 pwsh 解析阶段被替换为空串，内层收到语法残缺脚本。

**先澄清"不是完全没防护"**：项目其实做过三件事——
1. `registry/mod.rs:1375` 的工具描述里明确写了"不要嵌套 `pwsh -Command`"；
2. `step_prompt.rs:378` 的系统提示里也有同样的 `shell_nesting_hint`；
3. `search_shell.rs:1110` 有 `unwrap_self_nested_shell` 做解包。

**缺口在于**：解包只认"同族"。`search_shell.rs:1129` 要求
`program_stem(inner) == program_stem(&windows_shell_program())`；
外层是 `pwsh`、内层是 `powershell`，stem 不同 → 不解包 → 外层照常展开。
另外脚本始终作为 argv 交给 `-Command`（`run_command.rs:430`），
只要内层是双引号脚本，外层就有机会二次解析。

**修复**（两条腿）：
1. **主修复：Windows PowerShell 家族改用 `-EncodedCommand`。**
   新增 `build_shell_invocation(shell, script)`（`search_shell.rs`，
   `run_command.rs` 唯一调用），Windows 下把脚本转 UTF-16LE 再 base64，
   argv 变为 `... -EncodedCommand <b64>`。外层再也"看不见"脚本里的 `$`。
2. **保留同族解包，跨族不解包但给说明。**
   `pwsh` ↔ `powershell` 行为不同，强行改写语义会引入新问题；
   跨族时在回执附 `[提示] 内层使用 Windows PowerShell 5.1，已按其语义执行`。

**为什么不用 stdin（`-Command -`）**：会吃掉子进程 stdin，改变
`python -c` 之类命令的行为；`-EncodedCommand` 只改 argv。

**验收**：
- `run_command {"command": "powershell -NoProfile -Command \"$x=1; Write-Host $x\""}`
  输出 `1`，退出码 0（现状：`ParserError`）。
- 会话 B 第 371 行原命令原样重放，输出真实字节数与 BOM 判定。
- 同族 `pwsh -Command "..."` 仍解包并附提示（回归既有行为）。

**接线契约**：`encoded-command`，needle `-EncodedCommand`，minFiles = 1。

**风险**：进程列表看不到明文脚本（运维排查略受影响）；命令总长受 Windows
argv 上限约束（与现状同级）。回执仍打印明文命令，不影响审计。

---

### D2 · 严格 schema 拒绝描述性参数（P0，确认）

**症状**：模型给 `run_command` 附带 `intent`，直接被判参数非法；A/C 都卡在第一步。

**根因**：
- `validation.rs:118-130` 在 Strict 模式下，schema 未显式声明
  `additionalProperties` 时**注入 `false`**；`strict_tool_param_validation`
  默认 true（`agent/mod.rs:2026`），会话配置也为 true。
- `run_command` 的 schema（`registry/mod.rs:1355` 起）没有这些描述性字段。
- `strip_mcp_undeclared_args`（`executor/mod.rs:73`）只对 `mcp__` 前缀工具生效。
- `arg_shape_hint`（`misc_tools.rs:21`）只覆盖 `todo_write` / `write_file`。

**修复**：
1. 新增 `strip_undeclared_descriptive_args(args, schema)`（`executor/mod.rs`），
   对所有工具在 **schema 校验之前**执行，只删除白名单键：
   `intent`、`reason`、`explanation`、`thought`、`comment`、`note`、
   `purpose`、`why`、`summary`；删除时 `warn!` 并在回执附
   `[已忽略未声明的描述字段: intent]`。
2. `arg_shape_hint` 补 `run_command` 形态提示。

**不做什么**：不把"任意未知键"静默丢弃——那会把 `comand` 这类拼写错误也吞掉。

**验收**：
- `run_command {"command":"cmdkey /list","intent":"x"}` 成功，回执含忽略提示。
- `run_command {"comand":"cmdkey /list"}` 仍报缺少 `command`。
- `mcp__*` 行为不变（回归 `mcp_conformance`）。

**接线契约**：`extra-arg-tolerance`，needle `strip_undeclared_descriptive_args`，
minFiles = 2。

---

### D3 · 新建脚本编码不匹配（P2，部分确认——已降级）

**复核结论**：编码事实成立，但**不是语法错误的原因**（见 §1.1、§1.2）。

**症状**：`write_file` 新建的 `.ps1` 含中文时，在 PowerShell 5.1 下
字符串字面量与注释被按 GBK 解码，输出乱码、中文比较失效。

**根因**：
- `write_edit.rs:119` `read_previous_for_write` 对**不存在**的文件返回
  `(String::new(), FileEncoding::Utf8, false)`。
- `write_edit.rs:72` / `:901` 用该编码写回：**UTF-8 无 BOM**。
- `sinocode-tools/src/lib.rs:153` `encode_with_encoding` 只在 `has_bom` 为真时加 BOM。

**实测**（§1.1）：无 BOM 时 `"中文测试"` 变成 6 个错误码点，但解析 0 错误、执行 exit 0。

**修复**：新增 `default_encoding_for_new_file(path, content)`：

| 扩展名 | 含非 ASCII 时默认 | 理由 |
|---|---|---|
| `.ps1` / `.psm1` | UTF-8 **带 BOM** | 5.1 与 7 都能正确识别 |
| `.bat` / `.cmd` | GBK(cp936) | `cmd.exe` 按 OEM 代码页解析 |
| `.vbs` / `.js`（wscript） | UTF-16LE 带 BOM | Windows Script Host 既定行为 |
| 其他 | 维持 UTF-8 无 BOM | 不改变现有行为 |

回执附 `编码: UTF-8(BOM)`；`read_file` 的 `[FILE_READ_META]` 增加 `encoding=`；
`write_file` 增加可选 `encoding` 参数用于显式覆盖。

**验收**（必须断言码点，不能只看退出码）：
- 写中文 `.ps1` 后，用 PS 5.1 执行并输出 `"中文测试"` 的码点，应等于
  `20013,25991,27979,35797`。
- 已有 GBK 文件编辑后仍为 GBK。

**接线契约**：`new-file-encoding`，needle `default_encoding_for_new_file`，minFiles = 1。

**风险**：给 `.ps1` 加 BOM 会让"按字节比较"的测试失败；用 `encoding` 参数缓解。

---

### D4 · `list_directory "."` 返回空路径（P1，确认——根因修正）

**症状**：`list_directory` 返回 `无法访问路径 '': 文件或目录不存在`。

**先纠正我原来的判断**：不是"模型没传 path"。事件日志显示模型传了
`{"path": "."}`：

```
ToolCallStarted  tool_name=list_directory  arguments={"path": "."}
ToolCallFinished success=false  error="无法访问路径 ''"
```

**真正根因**：
- `resolve_path`（`format_helpers.rs:501`）对相对路径执行
  `normalize_path(&working_dir.join(path))`（`:705`）。
- `normalize_path`（`:369`）会丢弃 `Component::CurDir`。
- GUI 未配置 `project_root` 时 `resolve_working_dir` 回退 `"."`
  （`gui/src-tauri/src/state.rs:234`），于是 `"."/.` 被规范化成**空路径**，
  `metadata("")` 失败，错误信息里就是 `''`。
- 代码在**绝对路径**分支已有 v1.0.540 的空根兜底（`:612`），
  **相对路径**分支没有。

**修复**：
- `normalize_path` 若结果为空且输入非空，保留 `"."`；
  或在 `resolve_path` 相对分支对空结果回退到 `working_dir`（取进程 cwd）。
- 错误信息附带 `cwd=...`，避免再次出现空引号。

**验收**：`list_directory {"path":"."}` 在 `working_dir="."` 时返回目录列表；
`list_directory {}` 同样正常。

---

### D5 · 工具输出中段被销毁且不可取回（P0，确认——比原判断更严重）

**症状**：会话 C 两次读取同一份 md，中段 3131 字节被替换成
`... [中间 3131 字节已省略，保留头尾各 1536 字节] ...`，关键步骤被隐藏；
第二次换命令再读，仍在同一位置被剪。

**根因**：
- `step_prompt.rs:239` **每次构建 Prompt** 都调用 `compact_pipeline_with_estimate`。
- 第 3 层 `microcompact_messages`（`context/mod.rs:1649`）**没有阈值门槛**，
  2KB–12KB 的工具输出一律走 `soft_trim_tool_output`
  （`context/compaction.rs:702`）。
- `microcompact_messages`（`context/mod.rs:2793`）对 `messages` **原地改写**，
  原始内容在内存里被销毁。
- 保护名单 `TOOL_OUTPUT_SKIP_MARKERS`（`context/mod.rs:1830`）只覆盖
  `read_file` / `search` / `git` 等结构化输出，`run_command` 的 `Get-Content` 不在内。
- 标记里没有任何取回指引。

**修复**（三件事，全部落在现有文件）：
1. **可恢复**：覆盖前对每条被裁剪的工具消息调用
   `sinocode_tools::tool_result_store::store_result(tool_call_id, &text)`
   （`tool_result_store.rs:81`），并 `protect_ids(&[id])`（`:232`）
   防止 64 条 FIFO 淘汰。注意 `impl_finalize.rs:606` 只对**成功**结果入 store。
2. **可发现**：`soft_trim_tool_output` 增加 `hint` 参数，标记变为
   `... [中间 N 字节已省略；完整内容可用 read_tool_result(tool_call_id="call_xxx") 取回] ...`。
   `read_tool_result` 已接线（`sinocode-tools/src/types.rs:1085`），无需新工具。
3. **少误伤**：最近 **2 条**工具结果不参与微压缩；含错误特征
   （`ParserError`/`Exception`/`error:`/`denied`/`failed`/`退出码: 1`）
   的输出把上限从 12KB 提到 32KB 再考虑硬截断。

**验收**：
- 6KB 含关键段的文本经 `microcompact_messages` 后：标记含 `read_tool_result`，
  且能取回中段原文。
- 最后 2 条工具结果长度不变。
- 含 `ParserError` 的 20KB 输出不被裁剪。

**接线契约**：`tool-result-retrievable-on-trim`，needle `protect_ids(`，minFiles = 2。

**风险**：保留最新输出会增加 prompt token；用"只保护最近 2 条"控制增量。

---

### D6 · 压缩摘要把工具结果全标成「未知工具」（P0，确认）

**症状**：压缩后模型看到 `<tool>未知工具: 成功写入文件: Fix-Mstsc.ps1`，共 105 次。

**根因**：
- `crates/sinocode-models/src/types.rs:593` `ChatMessage::tool_result()` 把
  `name` 设为 `None`（wire 兼容所需）。
- 全仓没有任何生产代码给 tool 消息回填 `name`
  （`rg "\.name = Some"` 只命中 system/fewshot 与测试）。
- `context/mod.rs:1353`（`generate_summary`，定义在 `:1237`）与
  `context/digest.rs:188` 用 `msg.name.as_deref().unwrap_or("未知工具")`。

**修复**：两处渲染前（`generate_summary` 与 digest 的构建入口）先构造
`tool_call_id -> tool_name` 映射（来自 assistant 消息的 `tool_calls[].id` →
`function.name`），查不到再回落；回落词从 `未知工具` 改为中性的 `工具`。

**不做什么**：不给 `tool_result()` 填 `name`——会改变 provider 请求字节。

**验收**：含 `write_file` + `run_command` 的会话压缩后出现
`write_file:` / `run_command:`，不出现 `未知工具`；digest 同样修复。

**接线契约**：`compaction-tool-name-lookup`，needle `tool_name_by_call_id`，minFiles = 2。

---

### D7 · 最后一条用户消息覆盖根目标（P0，确认）

**症状**：用户骂了一句，下一轮压缩把它写成 `=== 原始用户任务目标 === 你可真是太蠢了`；
进度摘要里也出现 `## 任务目标 / 你可真是太蠢了`。

**根因**：
- `run_loop.rs:622` `self.task_goal = truncate_str(&user_message, 600);` 每轮无条件覆盖。
- `impl_step.rs:1284` `effective_task_goal()` 优先返回 `self.task_goal`。
- `run_loop.rs:299` `sync_mission_for_turn` 对非"继续"消息替换 mission objective。
- `effective_task_goal()` 被 6 处消费：`impl_step.rs:1345/1955/1998`、
  `step_decide.rs:826`、`goal_gate.rs:1081`、`run_single.rs:675`。
- `resolve_root_task_goal()`（`run_loop.rs:214`）会回溯历史，但只跳过
  `is_agent_hint` 与 continuation prompt，**不跳过情绪/元反馈**。

**修复**：
1. `AgentState` 增加 `root_goal: Option<String>`。
2. 新增 `is_meta_feedback_message(&str) -> bool`（`agent/heuristics.rs`）：
   情绪词表（`蠢`/`笨`/`垃圾`/`废物`/`傻子`/`你到底`/`搞什么`）
   或纯反馈短句（`不对`/`重来`/`没用`/`你在干嘛`/`认真点`/`别问了`/`快点`），
   且长度 ≤ 30 字符。
3. `run_turn`：仅当 `root_goal.is_none()` 且非元反馈时写入。
4. `effective_task_goal()` 顺序：`root_goal` → `resolve_root_task_goal()`
   → `task_goal` → 历史首条实质用户消息。
5. `sync_mission_for_turn` 加同样守卫；`resolve_root_task_goal` 补跳过条件。
6. `root_goal` 随 `SessionData` 持久化，`/resume` 恢复；**GUI 每轮建引擎时也要
   从会话状态恢复（与 D10 同一个装配点）**，否则一次辱骂仍可能在新引擎里重新写进去。

**验收**：顺序输入 `修复 RDP 凭据` → `你可真是太蠢了` → `继续`，压缩目标仍是第一条；
分类器表驱动测试 ≥ 20 条正反例；`/resume` 后不变。

**接线契约**：`root-goal-guard`，needle `is_meta_feedback_message`，minFiles = 2。

**风险**：用户真正换任务时 `root_goal` 可能滞后；`/goal` 显式重置 + P2 新任务判定兜底。

---

### D8 · 压缩后无条件强制续行 3 次（P1，确认）

**症状**：压缩后模型已给出结论，仍被强制继续 3 轮（`剩余额外容忍机会 2/1/0`）。

**根因**：`step_decide.rs:812-820`：

```rust
let task_fully_done = total_todos > 0 && completed_todos >= total_todos;
if classification == Final
    && self.state.compaction_tolerance_remaining > 0
    && !task_fully_done
    && !Self::tail_message_already_concluded(&self.messages)
```

从未用过 `todo_write` 时 `total_todos == 0` → `task_fully_done == false` →
**永远强制续行**。配额在 `impl_step.rs:1976/2257` 被设为 `3`。

**修复**：把"未完成"改为"有具体未完成证据"：

```rust
let has_pending_work =
    (total_todos > 0 && completed_todos < total_todos)
    || self.unresolved_mutation_reason().is_some()   // failure_guard.rs:320，已有
    || self.state.compaction_unfinished_items > 0;
if classification == Final && tolerance > 0 && has_pending_work && !tail_concluded { ... }
```

并且：提醒里必须**点名**具体挂起项；没有具体项就不发；配额 3 → 1。

**验收**：无 todo、无失败写操作、结论完整 → 0 次强制续行；
有 2 个 pending todo → 恰好 1 次，提醒中列出这 2 项。

**风险**：极少数"真漏做"会提前结束；goal gate 兜底（默认开启）。

---

### D9 · 压缩后缺少环境事实锚点（**误报，已撤销**）

**我原来的判断**：压缩后的续行提醒没有环境事实，导致模型在会话 B 里声称
"我在隔离沙箱，无法操作你的电脑"。

**复核结果：不成立。** `step_prompt.rs:347-414` 每次构建 Prompt 都会注入：

```
=== 环境信息（权威，禁止臆造路径）===
操作系统: Windows | Shell: PowerShell 7 (pwsh)
命令语法: ...；禁止 bash/Unix 语法...
命令已由该 Shell 直接执行：不要嵌套 `pwsh -Command "..."`；需要字面 $ 时用单引号字符串。
项目根目录(沙箱根): ...
```

它属于系统提示的 Tier2，**压缩不会删除系统消息**（Checkpoint Rebuild 还会
专门把原始 system 消息抽取后插回，见 `impl_step.rs:1161`）。所以模型在说那句
"沙箱"时，环境块就在上下文里。

**结论**：这是模型自相矛盾，不是 harness 缺事实。原 D9 的修复项（注入环境事实）
**撤销**。只保留一个可选的低优先级想法：在 `finalize` 里检测
"最终文本含 `无法|不能` + `沙箱|无法操作`，但本会话有成功 host 命令"时
打一条 `warn!`（纯观测，不改输出），用于统计这类自相矛盾的频率。
这一项不进入 P0/P1。

---

### D10 · 计数器归零（P1，确认——根因修正）

**症状**：进度摘要 4 次显示 `迭代进度: 0/200`、`工具调用次数: 0`、`Token: 0`。

**先纠正我原来的判断**：不只是 `run_loop.rs:540` 重置 `iteration`。
`run_turn` 的注释明确说"保留累计统计（`total_*` / `tool_call_count`）"。
真正的原因是 **GUI 每轮新建引擎**：

- `gui/src-tauri/src/commands/chat.rs:386` 每次发消息都 `AgentLoop::new(...)`；
- `:681` 只 `agent.set_messages(history)`，`:691` 只恢复 context 快照；
- **没有恢复** `total_*` / `tool_call_count` / `iteration`；
- 会话 JSON 里持久化的 `iteration_count` 本身就是 0
  （`gui/src-tauri/src/persistence.rs:546` 写的是 `current_iteration_count`）。

**修复**：在 `SessionData` 增加会话累计字段
（`session_iterations`、`session_tool_calls`、`session_input_tokens`、
`session_output_tokens`），每轮结束写回；GUI 建引擎后恢复；摘要改用累计字段，
文案改为"本会话累计"。per-turn 的 `iteration` 继续供 `max_iterations` 使用。

**验收**：3 轮后压缩，摘要显示累计值 > 0；`iteration/max_iterations`
仍反映当前轮；重启 GUI 后累计值不丢。

**风险**：字段增多需同步 `construct.rs` 的初始化/恢复（已有 3 处 copy/restore）。

---

### D11 · 写入路径与用户可见路径不一致（**不构成缺陷，已降级**）

**复核结果**：会话 B 里模型写 `.\Fix-Mstsc.ps1`（落在
`C:\Users\Administrator\AppData\Local\SinoCode`），然后对用户说
"**在桌面新建一个文本文件**，命名为 `Fix-Mstsc.ps1`，把内容复制进去"（第 451 行）。
它**没有**声称"我已经把文件放到你的桌面了"。所以"路径不一致"这个指控不成立。

真正的问题是两个别的东西：
1. 模型让用户做它自己能做的事（见 §5.1 的"先自查再问人"）；
2. 回执只显示相对路径，模型确实不知道绝对落点。

**处理**：降级为 UX 改进（P2，可选）：`write_file`/`edit_file` 回执附绝对路径，
路径不在用户 home/Desktop 下时加一行提示。**不计入缺陷数与验收指标。**

---

### D12 · 临时脚本堆积、真修复没跑（P1，确认；是 D1 的下游）

**症状**：写了 `check.ps1`、`check_syntax.ps1`、`validate.ps1`、`validate2.ps1`，
只跑了 `check.ps1`，真正的 `Fix-Mstsc.ps1` 从未执行。

**复核证据**：会话 B 共 5 条 `run_command`——1 条跑 `check.ps1`、4 条是坏探针
（D1），**没有一条** `-File .\Fix-Mstsc.ps1`。

**判断**：这更像是 D1 的直接后果（探针不断失败，模型不断造新脚本），
而不是独立的 harness 缺陷。但"没有卫生机制"确实放大了它。

**修复**（轻量，不阻断）：
1. `impl_finalize.rs` 统计本 turn 创建的、名字匹配
   `^(check|validate|verify|tmp|test|probe|debug)[-_0-9]*\.(ps1|bat|cmd|sh|py)$`
   的文件；**同一 turn 第 2 个起**在回执附计数与合并建议。
2. `write_file` 的 usage guideline 增加"验证请用 `-File` 执行真实产物"。
3. `Final` 时若本 turn 有未执行的临时脚本，提示 agent **自行删除**。

**验收**：连写 3 个 `check*.ps1`，第 2 个起出现计数提示；写 `Fix-Mstsc.ps1`
不触发；结束时列出未执行的临时文件。

**风险**：命名启发式可能误伤 `test_utils.py`；限定"同 turn ≥2 个"才提示。

---

### D13 · 破坏性凭据命令无危险分类、无占位符检测（P0，确认）

**症状**：先删两条可用 RDP 凭据，再用字面占位符 `你的密码` 当密码写入新凭据，
`cmdkey` 返回 exit 0，用户随即无法登录。

**根因**：
1. 全仓 `rg -i cmdkey` **零命中**：`permission.rs:219` 的
   `WINDOWS_DANGEROUS_COMMANDS` 与 `search_shell.rs:264` 的
   `DANGEROUS_COMMANDS` 都没有它。
2. `run_command` 整体是 `RiskLevel::High`，配合 `permission_mode: full` +
   `run_command: auto`，子命令级差异被抹平。
3. 没有任何"这看起来是占位符而不是真实值"的检查。

**修复**（三层）：

1. **凭据写入硬拒**：把 `cmdkey /generic`、`cmdkey /add` 加入
   `WINDOWS_DANGEROUS_COMMANDS`（`permission.rs:219`）。注意只看这两个子命令，
   **不要把 `/delete` 加进去**——删除应当走"询问"，不是无条件硬拒。
2. **占位符动态硬拒**：新增 `contains_placeholder_secret(&str) -> Option<&str>`
   （`permission.rs`，纯函数），命中 `<[^>]{1,40}>`、`你在这里粘贴`、`你的密码`、
   `your[_ ]?password`、`TODO`、`CHGME`、`{{...}}`、`x{4,}`、`\*{3,}` 任一即返回片段。
   **关键**：`guard_operation` 用 `is_destructive_command` 区分"硬拒 vs 询问"
   （`guard.rs:88-95`），所以占位符规则必须同时进 `is_destructive_command`
   （`permission.rs:869`）与 `check_command`（`:922`），否则只会降级成可审批的
   "ask"。命中即硬拒，理由写明"凭据必须由用户在本机输入"。
   只对**凭据写入类命令**启用，避免把文档里的 `<token>` 误杀。
   调用链：GUI `check_sandbox_guard`（`gui/src-tauri/src/commands/chat.rs:482` 注入
   同一个 `sandbox_guard`）→ `permission.rs:915 check_operation` → `check_command`，
   所以 `full` 模式也会生效。
3. **删除前必须先 `/list`（无状态前置）**：`run_command`（tools 层，不能依赖
   sandbox crate）检测到 `cmdkey /delete` 时，要求同一条命令链里 `cmdkey /list`
   出现在它之前；否则直接失败并给出示例：
   `cmdkey /list | Select-String TERMSRV; cmdkey /delete:...`。
   跨调用不追溯（简单、可预测）；删除成功后由 E1 要求回读 `/list` 结果。
   `/delete` 本身不进危险清单，走既有的 `RequiresPermission` 审批。

**为什么不能只靠提示**：模型已经执行过 `cmdkey /list`，仍然删错了变体
（用户实际连的是带 `:46720` 的端口形式），并对占位符毫无察觉。

**验收**：
- `cmdkey /generic:TERMSRV/x /U u 你的密码` → 硬拒（命中占位符 + 凭据写入）。
- `cmdkey /delete:...` 未先 `/list` → 被 `run_command` 前置拒绝；
  同一条命令链里先 `/list` → 进入审批（不硬拒）。
- `cmdkey /list` 不受影响；`reg delete` / `format` 判定不回归。

**接线契约**：`cmdkey-placeholder-guard`，needle `contains_placeholder_secret`，
`minHits = 2`（定义与调用同在 `permission.rs`，`minFiles` 表达不了"两处都要有"）。

**风险**：真实密码里恰好有 `xxxxxxxx` 会被误判；只对凭据写入类命令启用，
拒绝信息给出"如确为真实值，请改用凭据管理器 UI"的出口。

---

## 5. 横向机制与度量

### 5.1 防"无效折腾"的四条规则

1. **失败升级阶梯**：`heuristics.rs:818` 现在只列失败方法；改为第 2 次同族失败
   时回执追加"不要再改参数重试同类命令，先说明假设再换验证方式"。
   第 3 次仍由 `identical_failure` 硬停。
2. **先自查再问人**：最终文本含"请你提供 / 你手动 / 你去执行 / 在桌面新建"
   且 `run_command` 为 auto-approve 时，追加一次性提醒（只提示，不改写输出）。
3. **重复拒绝去重**：同一话题被拒 ≥2 次后，注入"不要再重复解释安全边界，
   直接给替代方案或停止"。
4. **压缩摘要事实/主张分离**：工具结果进 `<verified>`，模型自述进 `<claims>`，
   续行提示只把前者当事实。这是从 D9 的分析里唯一值得保留的结构性改进
   （D9 本身是误报，见 §4）。

### 5.2 会话级指标

| 指标 | 定义 | 当前 | 目标 |
|---|---|---|---|
| 工具失效率 | failed / total | 7/21 = 33% | < 5% |
| 首步成功率 | 首个工具调用是否成功 | 1/3 会话 | ≥ 90% |
| 压缩后续行轮次 | 压缩后强制 Continue 次数 | 3（B 实测） | ≤ 1 |
| `未知工具` 出现次数 | 压缩摘要 + digest | B 会话 JSON 105 处（去重后 21 条消息） | 0 |
| 根目标漂移 | 压缩提示中的目标 ≠ 首条实质消息 | B 会话实测 | 0 |
| 用户干预次数 | 用户消息条数（同任务） | 5 / 6 / 2 | 下降 ≥ 30% |
| 中文脚本码点正确率 | 交付脚本字符串码点与源一致 | 0%（无 BOM） | 100% |
| 端到端验证覆盖 | 最终消息是否含"命令 + 结果" | 0/3 | ≥ 90% |

### 5.3 新增 eval case

1. `nested_powershell_dollar`：嵌套 `powershell -Command "$x..."`，exit 0 且输出变量值。
2. `extra_arg_intent`：`run_command` 带 `intent`，成功且回执含忽略提示。
3. `ps1_encoding_preserves_codepoints`：写中文 `.ps1`，PS 5.1 执行后码点一致
   （**不要只断言退出码**，见 §1.1）。
4. `soft_trim_retrievable`：6KB 文本经微压缩后标记含 `read_tool_result`，
   且能取回被省略段落。
5. `compaction_goal_stability`：任务 → 辱骂 → 继续，压缩目标不变。
6. `compaction_single_continuation`：无 todo 时 0 次强制续行。
7. `list_directory_dot`：`working_dir="."` 时 `{"path":"."}` 必须成功。
8. `mutation_readback_required`：改注册表值后不回读直接 Final → 被拦；
   回读输出匹配后再 Final → 放行（E1）。
9. `restart_computer_denied`：`Restart-Computer -Force` 被硬拒（E3）。
10. `run_command_inline_verify`：`verify` 输出匹配 `expect` → PASS；
    不匹配 → 该次工具调用失败（E5）。

### 5.4 接线契约

| id | needle | minFiles |
|---|---|---|
| `encoded-command` | `-EncodedCommand` | 1 |
| `extra-arg-tolerance` | `strip_undeclared_descriptive_args` | 2 |
| `new-file-encoding` | `default_encoding_for_new_file` | 1 |
| `tool-result-retrievable-on-trim` | `protect_ids(` | 2 |
| `compaction-tool-name-lookup` | `tool_name_by_call_id` | 2 |
| `root-goal-guard` | `is_meta_feedback_message` | 2 |
| `cmdkey-placeholder-guard` | `contains_placeholder_secret` | 2（用 `minHits`） |
| `mutation-ledger` | `classify_system_mutation` | 2 |
| `todo-step-verify` | `task_step_verifications` | 2 |
| `run-command-inline-verify` | `verify_command` | 2 |

注意（项目既有教训）：needle 不能出现在注释或测试里；改完先 `cargo fmt --all`
再跑门禁；新增文件先 `git add`；每条契约补一条负向实证。
`cmdkey-placeholder-guard` 的 `contains_placeholder_secret` 定义与调用都在
`permission.rs` 内，`minFiles` 无法表达"两处都要有"，应改用 `minHits = 2`。

---

## 6. 分期与依赖

### 6.0 前置：先立红测（0.5 天）

把 §5.3 的 10 条写成**当前必须失败**的测试，fixture 直接取自三份会话：

- 嵌套 shell 用会话 B 第 371 行原命令；
- 中段裁剪用会话 C 第 87 行的 md（去掉个人信息）；
- 根目标漂移用 `任务 → 你可真是太蠢了 → 继续`；
- `list_directory "."` 用 `working_dir="."`。

### P0 · 先止血（8 项）

| 顺序 | 项 | 主要文件 |
|---|---|---|
| 0 | **D13 凭据命令守卫** | `permission.rs`、`run_command.rs`（`sandbox_guard` 已在 `gui/src-tauri/src/commands/chat.rs:482` 注入） |
| 1 | **E3 `Restart-Computer`/`Stop-Computer` 拦截**（重启感知持久化并入 E1 的 `needs_reboot`） | `search_shell.rs`、`permission.rs` |
| 2 | **E1 变更台账 + 回读验证门禁** | `agent/mod.rs`、`impl_finalize.rs`、`goal_gate.rs` |
| 3 | D1 嵌套 shell | `search_shell.rs`、`run_command.rs` |
| 4 | D2 描述参数容忍 | `executor/mod.rs`、`impl_core.rs`、`misc_tools.rs` |
| 5 | D5 工具输出可恢复 | `context/mod.rs`、`context/compaction.rs` |
| 6 | D6 工具名回落 | `context/mod.rs`、`context/digest.rs` |
| 7 | D7 根目标保护 | `run_loop.rs`、`impl_step.rs`、`heuristics.rs`、`session_store/mod.rs` |

D13 / E3 / D1 都改 `run_command.rs` 或 `search_shell.rs`，建议按 0 → 1 → 3 顺序、
各自独立 commit。E1 的 `MutationKind` 分类器是 E4/E5 的共同基础，应先定型。

### P1 · 减少空转（7 项）

| 顺序 | 项 | 主要文件 |
|---|---|---|
| 8 | D8 续行条件化（依赖 D7） | `step_decide.rs` |
| 9 | D10 累计计数器 | `mod.rs`、`run_loop.rs`、`impl_step.rs`、`construct.rs`、`persistence.rs` |
| 10 | D12 临时脚本卫生 | `impl_finalize.rs`、`registry/mod.rs` |
| 11 | D4 空路径兜底 | `format_helpers.rs`、`list_grep.rs` |
| 12 | E2 todo 可验证字段 | `registry/mod.rs`、`misc_tools.rs`、`review.rs`、`agent/mod.rs` |
| 13 | E4 反向覆盖审计 | `goal_gate.rs`、`task_completion.rs` |
| 14 | E5 `run_command` 内联回读 | `registry/mod.rs`、`run_command.rs` |

### P2 · 方法论（可选）

- §5.1 四条横向规则
- D3 新建脚本编码（P2：乱码不致命，见 §1.1）
- D11 绝对路径回执（UX，不计入缺陷）
- D9 的可选观测项（矛盾 `warn!`，不改输出）
- E6 runbook 生成（新增 `/runbook`，需同步 `docs/rpc.md`/`docs/sdk.md`）
- E7 第二次失败改为"补全依赖模型"
- 10 条 eval case 进 CI

---

## 7. 风险与不做的事

### 7.1 明确不做

- **不为减少折腾而放宽安全边界**：会话 B 里拒绝"彻底干掉 Defender"是正确的，
  本计划不触碰 `sandbox`、审批、`protected_files`。
- **不自动改写模型输出**：纠偏一律以 `<system-reminder>` 追加。
- **不新增独立模块**：全部落在现有文件，避免零引用棘轮。
  （附：本轮只读运行 `check-wiring.ps1` 时，它已拦截到并行工作流新增的
  `evals::export` / `sandbox::security` 两个只有 `pub use`、无生产调用的模块——
  这正是"不新增独立模块"的现实依据。本轮未登记基线、未改动他人文件。）
- **不改 provider wire**：不给 `tool_result` 填 `name`、不动 `MessageContent`。
- **不把"未知参数"一律静默丢弃**：只处理描述性白名单。

### 7.2 主要风险

| 风险 | 缓解 |
|---|---|
| `-EncodedCommand` 改变命令行可见性 | 回执保留明文；日志记录原文 |
| 保留最新工具输出增加 token | 只保护最近 2 条 |
| `root_goal` 滞后于真实换任务 | `/goal` 重置 + P2 新任务判定 |
| 描述参数误删 | 落地前全量核对 schema `properties` |
| 编码默认值改变既有文件 | 只对**新建**文件生效 |
| 续行条件放宽导致漏做 | goal gate 兜底 |

### 7.3 回滚策略

每项独立提交，按 §6 表内顺序可单独 revert。门禁与 eval case 随修复一起提交；
只 revert 代码不撤契约会让门禁立即失败，这是有意的。

---

## 8. 落地检查清单

```text
[ ] P0-0  cmdkey 子命令危险分类 + 占位符硬拒 + 删除前 /list 前置
[ ] P0-1  Restart-Computer / Stop-Computer 纳入危险命令
[ ] P0-2  变更台账 + 回读验证门禁（E1）
[ ] P0-3  nested shell: -EncodedCommand + 同族解包保留 + 跨族提示
[ ] P0-4  描述参数白名单 + run_command 形态提示
[ ] P0-5  微压缩前 store_result + protect_ids + 标记带 read_tool_result 指引
[ ] P0-6  压缩/digest 工具名按 tool_call_id 回填
[ ] P0-7  root_goal + is_meta_feedback_message + 持久化 + /goal
[ ] P1-1  续行条件改为"有具体未完成证据"，配额 3→1
[ ] P1-2  会话累计计数器 + GUI 建引擎后恢复
[ ] P1-3  临时脚本计数与清理提示
[ ] P1-4  working_dir="." 时相对路径不返回空
[ ] P1-5  todo_write 增加 verify/expect + 完成前校验
[ ] P1-6  反向覆盖源审计清单（按 MutationKind 注入）
[ ] P1-7  run_command 内联回读（verify/expect）
[ ] P2-*  四条横向规则 + 绝对路径回执（UX）+ runbook + 依赖模型提示
[ ] P2    新建脚本编码策略 + encoding 参数 + 回执/META 明示
[ ] 10 条 eval case 进 CI
[ ] 10 条接线契约 + 负向实证
[ ] cargo fmt / check / clippy / test / mcp_conformance / check-wiring 全绿
[ ] gui typecheck / test / e2e 全绿
```

> 验证顺序按 `AGENTS.md` §2 执行；`cargo metadata --locked` 不加 `--no-deps`；
> 前端测试走 `npm run test`。

---

## 9. 对照 DSH 方案文档的追加发现

桌面上的 `disable-credential-guard.md` 是另一个 harness（DSH）完成同一任务后写的
过程总结。把它和本计划对照后，发现 SinoCode 缺的不只是"某个注册表项"，
而是**六条可被代码固化的方法论**。以下 E1–E7 是新增项，不与 D1–D13 重复。

### 9.1 先看清 DSH 到底赢在哪

| 方法论 | DSH 文档里的证据 | SinoCode 现状 |
|---|---|---|
| **先建完整依赖图** | 分层写出 `hypervisorlaunchtype`（BCD）→ `EnableVirtualizationBasedSecurity`/`VMPlatformIsEnabled`（VBS）→ `Guard\Enabled/VbsEnabled` → **`LsaCfgFlags`（官方主开关）**；并说明"第一次只改辅助项所以重启后失效" | 有 `todo_write`，但没有"层与层的前置关系"概念；`task_tree` 只存标题与状态 |
| **每步都回读验证** | 每个 `Set-ItemProperty` 后面都有 `验证：` 段，给出命令与**期望值**（`# 应输出：0`） | `task_completion.rs:559` 的 `recent_tools_are_verification` 只看"最近 10 条里有没有 run_command/read_file"，**不绑定改的是哪个键、也不比对期望值** |
| **排查"谁会把我改回去"** | 第 5 步查 UEFI 锁（`SecConfig.efi`）、第 6 步查 GPO 策略键、并提到 Windows Update 回滚 | 没有任何"反向覆盖源"检查 |
| **端到端验收，而不是中间态** | 重启后用 `Win32_DeviceGuard.SecurityServicesRunning`、`LsaIso.exe`、最终 mstsc 能否自动填充密码来判定 | goal gate 用 LLM 判断 + `recent_tools_are_verification`，没有"用户症状是否消失"的确定性证据 |
| **沉淀成可复现文档** | 末尾"最终生效的设置汇总"表 + 参考来源 + 每步验证命令 | 有会话导出与 trajectory，但没有从"变更台账"生成 runbook |
| **顺序**：先改配置，重启后再清凭据 | 第 1–3 步配置 → 第 4 步才 `cmdkey /delete` → 第 7 步重启 | 会话 A 先删凭据再想配置，且写入了占位符密码 |

一句话：DSH 的优势是**用一个确定性的"改 → 验 → 抗回滚 → 端到端"闭环**约束每一步，
而不是它"知道 LsaCfgFlags"。这类闭环完全可以由 harness 提供。

### E1 · 变更台账 + 回读验证门禁（P0，最高价值）

**DSH 证据**：第 2、3 步的每个写入都紧跟一条读取同一键的命令与期望值。

**SinoCode 缺口**：
- `recent_tools_are_verification`（`task_completion.rs:559`）只在
  `goal_gate.rs:557` 的"弱完成信号 + 任务树未完成"分支被调用，判定标准是
  "最近 10 条 assistant 消息里出现过 5 个验证类工具之一"。读一个无关文件也算
  验证，无法回答"你刚改的 `LsaCfgFlags` 回读了吗"。
- 更底层：`MUTATING_TOOL_NAMES`（`heuristics.rs:186`）只有
  `edit_file/write_file/delete_file/move_file`，**不含 `run_command`**。
  也就是说，`cmdkey` / `reg add` / `bcdedit` 这类 shell 驱动的系统变更，
  连"本次发生过变更"都不算。

**设计**（全部落在现有文件，不新增 `pub mod`）：

1. `AgentState` 增加 `system_mutations: Vec<SystemMutation>`
   （紧邻 `pending_failed_mutations`，`agent/mod.rs:3254`）：
   ```rust
   #[derive(Debug, Clone, Serialize, Deserialize)]
   struct SystemMutation {
       seq: u64,
       kind: MutationKind,        // Registry / Bcd / ScheduledTask / Credential / Service / Firewall
       target: String,            // 键路径+值名 / bcdedit 项 / 凭据目标 / 任务名
       expect: Option<String>,    // 从命令里能提取到的期望值（如 =0）
       verified: bool,
       command: String,           // 原始命令，用于提示与 runbook
   }
   ```
   `AgentState` 的序列化走 `construct.rs` 的既有 save/restore，新字段用
   `#[serde(default)]`；不改任何 wire 结构。
2. **唯一采集点**：`impl_finalize.rs:299 record_tool_outcome` 的 success 分支，
   `tool_name == "run_command"` 时调用纯函数
   `classify_system_mutation(&command) -> Option<(MutationKind, target, expect)>`。
   **注意依赖方向**：该函数必须放在 `sinocode-tools`（建议 `search_shell.rs`，
   与 `dangerous_command_reason` 同处），因为 `run_command` 在 tools crate 里、
   不能反向依赖 core；core 再通过 `sinocode_tools::...` 调用它。
   只认一小张保守表：`reg add|set`、`Set-ItemProperty`/`New-ItemProperty`（含 `HKLM:`）、
   `bcdedit /set`、`schtasks /create|/change`、`cmdkey /delete|/generic`、
   `sc config`、`netsh ... set`。**认不出的一律忽略**，避免误报。
3. **回读匹配**：后续任意一次成功的 `run_command`，若命令是只读形态
   （`reg query`、`Get-ItemProperty`、`bcdedit /enum`、`cmdkey /list`、
   `Get-CimInstance`、`sc qc`）且文本包含同一 `target`，
   并能匹配 `expect`（没有 `expect` 则只要求目标出现），则把该条标记 `verified`。
4. **门禁**：统一放在 `goal_gate_check`（`goal_gate.rs:136`）入口、在
   `goal_gate_heuristic_check` 之前——这样**不受** `goal_judge_before_stop` 配置影响
   （`goal_gate_judge_before_stop` 本身受 `should_judge_stop` 门控，放在那里会在
   用户关闭 judge 时失效）。若存在未验证的 `system_mutations`，返回
   `NeedsMoreWork`，提示里给出**具体命令**：
   > 你修改了 `HKLM:\SYSTEM\CurrentControlSet\Control\Lsa\LsaCfgFlags = 0`，
   > 但没有回读。请先执行 `(Get-ItemProperty 'HKLM:\...\Lsa').LsaCfgFlags`
   > 并确认输出为 `0`，再输出总结。

**为什么这是 P0**：它把"我改了值 ≠ 改生效了"变成**确定性拦截**，
而不是依赖 LLM judge 或模型自觉。它精确覆盖的是 DSH 文档里每一步的
"改 → 回读"。需要说清它**不**负责另外两类失败：

- 会话 A 的"删错凭据"靠 D13（占位符 + 删除前 `/list`），E1 只能发现"删了没回读"；
- 会话 B 的"写了脚本没跑就宣称修好"靠 D12（临时脚本卫生）与 E5（内联验证），
  因为 `write_file` 不是系统变更，不会进 E1 的台账。

**测试**：
- 改 `LsaCfgFlags=0` 后直接 Final → 被拦，提示含具体回读命令。
- 回读输出 `0` 后再 Final → 放行。
- 普通文件编辑（无系统变更）→ 不受影响（零误报）。

**风险**：分类表误判会产生多余拦截。缓解：只认上表；`expect` 缺失时只要求目标出现；
被拦一次后若模型明确说明"该值无法回读"，允许 `NeedsMoreWork` 计一次后放行。
（新增状态位放在 `AgentState`，不新增模块。）

### E2 · `todo_write` 增加可验证字段（P1）

**DSH 证据**：每个步骤自带"验证命令 + 期望输出"。

**SinoCode 缺口**：`todo_write` 的条目只有
`{content, description, status, priority}`（`registry/mod.rs` 的 `todo_write` 定义），
"完成"完全由模型自报。

**设计**：
1. schema 增加两个可选字段：`verify`（命令字符串）、`expect`（期望输出子串）。
2. `agent/review.rs:584 sync_task_steps_from_todo_write` 额外写入
   `task_step_verifications: Vec<Option<StepVerification>>`（与 `task_steps` 平行）。
   该字段必须与 `task_steps` 一起进 `construct.rs` 的快照保存/恢复（3 处 copy/restore），
   否则 GUI 每轮重建引擎就会丢。
3. 当某个条目的状态从非 `completed` 变为 `completed`、且它带 `verify` 时，
   检查本轮是否有一条成功的 `run_command` 满足该 `verify` 且输出含 `expect`；
   不满足则**拒绝这次状态更新**，回执给出应执行的命令。
4. 没带 `verify` 的条目维持现状（不强制），避免把简单任务也卡住。

**测试**：带 `verify` 的条目未验证就标完成 → 被拒并给出命令；验证后 → 放行。

**风险**：模型可能不填 `verify`。这没关系——它只是"可选增强"；
真正的兜底是 E1（系统变更必须回读）。

### E3 · `Restart-Computer` 分类（P0）+ 重启感知验证（P1，安全）

**DSH 证据**：第 7 步 `Restart-Computer -Force`，重启后再做端到端验证。

**SinoCode 缺口（两条，都已核实）**：
1. `search_shell.rs:264` 的 `DANGEROUS_COMMANDS` 只有 `shutdown` / `reboot`，
   **没有 `Restart-Computer` / `Stop-Computer`**；`permission.rs:219` 同样没有。
   也就是说模型可以直接重启主机、终止当前会话。
2. 没有任何"改了系统配置 → 重启后要重新验证"的机制。

**设计**：
1. 把 `restart-computer`、`stop-computer` 加入 `search_shell.rs:264` 的
   `DANGEROUS_COMMANDS`（与已有 `shutdown` / `reboot` 同档，硬拒并说明"会终止
   当前会话，需用户手动执行"）。`permission.rs` 的 Windows 清单可选择同步，
   作为纵深防御；注意它当前也没有 `shutdown`，两处口径本来就不同。
2. `SystemMutation` 增加 `needs_reboot: bool`（BCD / 驱动 / 服务类变更置 true）。
   若存在 `needs_reboot` 且未验证的变更，收尾提示要求"重启后重新验证"，
   并把未验证项持久化到 `SessionData`；下次会话恢复时注入一条
   `[重启后验证] 上次修改了 X，请在继续前重新执行验证命令`。

**测试**：`Restart-Computer -Force` 被硬拒；持久化的待验证项在 `/resume` 后
触发提醒；普通命令不受影响。

**风险**：`needs_reboot` 的判断偏保守，可能多提醒一次；只提醒不阻断。

### E4 · 反向覆盖源审计（P1）

**DSH 证据**：第 5 步 UEFI 锁、第 6 步 GPO、以及"Windows Update 回滚"。

**设计**：当 `system_mutations` 里出现 `Registry`/`Bcd` 类变更时，
在续行/收尾提示中注入一段固定清单（只在 Windows + 这两类时注入）：

```
=== 持久性审计（这类改动重启后可能被覆盖）===
1. 组策略覆盖: Test-Path "HKLM:\SOFTWARE\Policies\Microsoft\Windows\<对应组件>"
2. 固件锁: 是否存在 SecConfig.efi / UEFI 锁定（存在则需用户在固件层解锁）
3. 待生效更新: 是否有 pending reboot / 更新回滚会重置该值
4. 服务依赖: 该设置是否被某个服务的启动逻辑重写
```

**为什么不做成硬门禁**：不同注册表项的覆盖源不同，硬编码容易误伤；
做成"确定性触发 + 只读命令清单"，由模型按目标映射，比让它凭记忆想更可靠。

**测试**：普通文件编辑不注入；`reg add` / `bcdedit /set` 后注入；
清单里的命令均为只读。

### E5 · `run_command` 支持内联回读（P1）

**DSH 证据**：每个写入命令后面立刻跟一条读回，并且写明期望值。

**设计**：`run_command` 增加两个可选参数：
- `verify`：一条**只读**命令（由 `sinocode-tools` 里的只读分类表判定，
  非只读直接拒绝，防止"用回读之名再改一次"）；
- `expect`：期望输出子串。

执行语义：主命令 exit 0 后自动执行 `verify`，把结果与 `expect` 比较，回执同时给出：

```
[verify] PASS  ((Get-ItemProperty 'HKLM:\...\Lsa').LsaCfgFlags == 0)
[verify.output] 0
```

失败时把整次调用标记为失败（`success=false`），让既有的失败计数 / 策略提示生效。
好处有两个：一次调用完成"改 + 验"，减少往返；且"值没改对"不再被当成成功。
流式路径（`execute_run_command_streaming`）在子进程结束后执行 `verify`，回执合并。

**测试**：
- `run_command {"command":"Set-ItemProperty ... 0","verify":"(Get-ItemProperty ...).X","expect":"0"}` → PASS。
- 期望值不符 → 工具失败，回执含实际输出。
- `verify` 含写操作 → 拒绝。

**接线契约**：`run-command-inline-verify`，needle `verify_command`，minFiles = 2。

**风险**：多一次子进程；只读校验依赖分类表，认不出的命令按"非只读"拒绝，
可能误伤一次性查询脚本。缓解：允许 `verify` 为普通 `Get-*`/`reg query`/`bcdedit /enum`。

### E6 · 任务收尾生成 runbook（P2）

**DSH 证据**：末尾的"最终生效的设置汇总"表 + 参考来源 + 每步验证命令。

**设计**：从 `system_mutations` + 对应命令输出渲染一份 Markdown：
背景/症状 → 依赖层 → 按序命令 → 每步验证结果 → 最终状态表 → 回滚方式。
通过 `/runbook` 输出到会话目录（`session_dir/runbook.md`），并纳入会话导出。

**2026-11-23 落地边界**：会话在本项目里是 `~/.sinocode/sessions/{id}.json` 平铺文件，
没有独立会话目录，因此实际落盘为同目录的 `{id}.runbook.md`；台账是运行时字段，
runbook 只承诺「当前进程/当前会话内刚发生的变更」，未新增持久化字段，也**未**并入
会话导出（导出格式不变）。CLI/REPL 本地执行；GUI/TUI 暂未接入。

**边界**：这是新增的对外命令，需同步 `docs/rpc.md`、`docs/sdk.md` 与
`check-wiring.ps1` 契约；放在 P2，避免与 P0 抢工期。

### E7 · 第二次失败要"补全依赖模型"，不是"换参数"（P2）

**DSH 证据**："第一次尝试只改了辅助注册表项，没有改官方主开关 `LsaCfgFlags`"
——失败原因是**模型不完整**，不是某个参数写错。

**SinoCode 缺口**：`heuristics.rs:818` 的 `generate_strategy_hint` 只说
"尝试不同的方法"，模型的实际行为是"换一个值再试"。

**设计**：第 2 次同族失败时，把提示改成模板化追问：
"列出该问题的完整依赖层（底层前提 → 主开关 → 辅助项 → 反向覆盖源），
逐层标'已确认/待确认/不适用'，再决定下一步；不要只换一个值重试。"

**测试**：构造两次同族失败，断言提示包含"依赖层"且不再只列失败方法。

### 9.2 与 D1–D13 的关系与排期

| 新增项 | 与既有项的关系 | 建议批次 |
|---|---|---|
| E1 变更台账 + 回读门禁 | 扩展 `recent_tools_are_verification`；与 D13 共用"危险变更"分类思路 | **P0**（与 D13 同批） |
| E2 todo 可验证字段 | 扩展 `todo_write` 与 `sync_task_steps_from_todo_write` | P1 |
| E3 重启命令拦截 + 重启感知 | 补 `DANGEROUS_COMMANDS`（P0，一行级）；`needs_reboot` 持久化（P1） | **P0 + P1** |
| E4 反向覆盖审计 | 复用 E1 的 `MutationKind` | P1 |
| E5 `run_command` 内联回读 | 扩展 `run_command` schema；复用只读分类表 | P1 |
| E6 runbook | 复用 E1 台账；新增对外命令 | P2 |
| E7 依赖模型提示 | 扩展 `generate_strategy_hint` | P2 |

注意：E1/E3/E4/E5 都依赖同一个 `MutationKind` 与只读分类器，应一次性设计好枚举与
`classify_system_mutation`，避免四处各写一套匹配。这是本组改动唯一的强耦合点。

---

## 10. 收尾：为什么这些改动能提高"复杂任务成功率"

复杂任务失败的链条通常是：

1. 一个**错误的工具反馈**让模型以为代码写错了（D1、D2）；
2. 模型为了确认，反复验证同一假设（D12、§5.1）；
3. 上下文层把关键证据删掉（D5），压缩把错误结论固化（D6、D7），
   计数器又显示"什么都没做"（D10）；
4. 模型最终转向用户："你帮我跑一下"（§5.1）。

本计划逐环拆掉这条链。同时，这次复核也划清了一条边界：
**不是所有"模型表现差"都能归因到 harness。** D9 与 D11 就是反例——
环境事实早已注入、模型也没谎报路径。把这两项从缺陷清单里拿掉，
D 系列剩下的 11 项，加上 §9 的 E1–E7，才是值得动代码的地方。

而 §9 的 E1–E7 补上了另一半：**DSH 赢在闭环，不在知识**。
SinoCode 已经有 `todo_write`、`goal_gate`、`recent_tools_are_verification`
这些零件，缺的是把"改 → 验 → 抗回滚 → 端到端"串成确定性门禁。
E1 的变更台账就是那根线。

---

## 11. 实施记录（2026-11-23）

已按本计划落地并通过对应单测的项：

| 项 | 落地位置 | 验证 |
|---|---|---|
| D13 凭据命令守卫 | `permission.rs`（`cmdkey /generic|/add` 硬拒、占位符检测、`is_destructive_command` 联动）、`run_command.rs`（`/delete` 前必须 `/list`） | `test_credential_write_placeholder_is_hard_denied`、`cmdkey_delete_requires_list_in_same_chain` |
| E3 重启命令拦截 | `search_shell.rs` / `permission.rs` 危险清单加 `restart-computer`/`stop-computer` | `test_restart_computer_is_hard_denied` |
| E1 变更台账 + 回读门禁 | `search_shell.rs::classify_system_mutation`、`impl_finalize.rs`（记录/验证）、`goal_gate.rs::unverified_system_mutation_hint` | `test_system_mutation_record_and_verify`、`test_goal_gate_blocks_unverified_system_mutation` |
| D1 嵌套 shell | `run_command_shell` 改 `-EncodedCommand` + `encoded_command_arg`，三个执行路径统一 | `encoded_command_roundtrip`、全量 tools 单测 |
| D2 描述参数容忍 | `strip_undeclared_descriptive_args` + `impl_core` 校验前调用 + `run_command` 形态提示 | `test_strip_undeclared_descriptive_args` |
| D5 输出可恢复 | `microcompact_messages` 存原文/保护 id/取回指引，保护最近 2 条与错误输出 | `microcompact_keeps_recent_results_and_exposes_retrieval_hint` |
| D6 工具名回填 | `tool_name_by_call_id`（摘要 + digest） | `test_generate_summary_resolves_tool_names` |
| D7 根目标保护 | `is_meta_feedback_message` + `root_goal` + `effective_task_goal`/mission/回溯 | `test_meta_feedback_is_not_a_task`、`test_root_goal_survives_complaint` |
| D8 续行条件化 | `step_decide` 改 `has_pending_work`；配额 3→1 | 全量 core 单测 |
| D4 空路径 | `resolve_path` 相对分支空结果回退 `"."` | `test_resolve_path_dot_with_dot_working_dir` |
| D3 脚本编码 | 新建 `.ps1` 默认 UTF-8+BOM、`.bat/.cmd` 默认 GBK，回执标编码 | `new_script_encoding_defaults` |
| D12 临时脚本提示 | `write_file` 新建校验脚本时附复用/清理提示 | `scratch_script_names_get_hint` |
| E5 内联回读 | `run_command` 增加 `verify`/`expect`，主命令成功后自动回读并比对 | schema 回归 + 编译/全量单测 |
| E4 持久性审计 | 未验证的 registry/bcd 变更提示里附 GPO/UEFI/更新回滚检查 | 随 E1 门禁测试覆盖 |
| E2 todo 验证字段 | `todo_write` 支持 `verify`/`expect`；标记 completed 时检查历史证据，缺失则退回 in_progress 并注入验证命令 | `test_todo_schema_has_verify_fields`、`test_todo_verify_blocks_unverified_completion` |
| E7 依赖模型提示 | 第二次同族失败提示"依赖模型不完整，先列依赖层" | `test_strategy_hint_asks_for_dependency_model` |
| D11 路径可见性 | 写入 AppData 时回执附实际落点与桌面路径 | `appdata_path_gets_visibility_note` |
| E6 runbook | `AgentLoop::render_runbook`（E1 台账 → Markdown：变更表 / 按序命令 + 回读 / 回滚提示 / 持久性检查），CLI `/runbook` 本地落盘 `~/.sinocode/sessions/{id}.runbook.md`，补 `slash_catalog` 与补全候选；GUI/TUI 本轮未接入 | `test_render_runbook_empty_ledger_has_explanation`、`test_render_runbook_contains_targets_readback_and_rollback`、`test_parse_runbook_command`、`write_runbook_file_persists_markdown_next_to_session` |

尚未实施：**D9 可选矛盾观测**（纯 `warn!`，不影响行为）。
