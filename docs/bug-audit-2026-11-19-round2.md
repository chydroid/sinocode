# Bug 审计报告 — 2026-11-19（第二轮）

## 1. 范围与方法

**目标**：全面检查仓库，找出 bug / 潜在 bug 并详细记录；只对**能证明是 bug** 的项实施修复。

**避让**：上一轮（`docs/bug-audit-2026-11-19.md`）已审区域不重复审计，即
`agent/*`、MCP 栈、`context/*`、`session_store/*`、`state_machine.rs`、`truncate.rs`、
`server/handlers/*`、`tools/executor/*`、`workspace_trust.rs`、`session_context.rs`，
以及最近 6 个提交改动过的文件（`completer.rs`、`interactive.rs`、`tui/keymap.rs`、
`updater.rs`、`router.rs`、`permission.rs` 生产段等）。

**本轮实际覆盖**（此前未审或仅浅审）：

| 区域 | 文件 |
|---|---|
| plugins 命令/技能/子代理模板 | `commands.rs`、`subagents.rs`、`skills.rs` |
| plugins hook 条件求值 | `hooks/mod.rs`（glob / if 条件 / stdout 载荷）、`compat.rs` 加载路径 |
| plugins 市场与依赖解析 | `marketplace.rs`、`resolution.rs`、`runtime.rs`、`catalog.rs` |
| sandbox | `guard.rs`、`audit.rs`、`os_sandbox.rs`、`permission.rs` 路径归一段 |
| watchdog | `main.rs`（全文） |
| models | `provider_doctor.rs`、`provider/transport.rs`、切片/整型模式全扫 |
| CLI | `tui_edit.rs`、`formatter.rs`、`syntax_highlight.rs`、`slash/mod.rs` 切片点 |
| tools 权限规则 | `types.rs` 的 `matches_rule` / `glob_match_impl` |
| GUI | `utils/chatTransformers.ts` 字符串操作模式扫描 |

**判定标准**（四选一才算 bug，与上一轮一致）：可触发 panic / UB；结果数据错误；
安全边界可被绕过；行为与注释契约明确相反。

**铁律**：每个确认的 bug 都先写回归测试并**实跑失败**，再修复转绿。
预判失败的一律撤销，不得留下「声称有 bug 但实测通过」的记录。

---

## 2. 已确认并修复的 bug

### BUG-A 自定义命令模板 `$` 分支未校验 `${` 前缀 → 渲染 panic

- **位置**：`crates/sinocode-plugins/src/commands.rs:242`（`expand_parameters`）
- **根因**：`$` 之后依次试 `$ARGUMENTS` / `$@` / `${...}` / `$N`。第三个分支的条件
  只是 `template[i..].find('}')` —— **只判「本段后面还有 `}`」，没判下一个字符是不是 `{`**。
  命中后直接取 `&template[i + 2..i + rel_end]`（注释写「跳过 `${`」，但从未验证）：
  - `$x}`：`rel_end = 1`，区间 `[i+2 .. i+1]` → 起点越过终点；
  - `$}`：`rel_end = 0`，区间 `[i+2 .. i]` → 同上；
  - `$中}`：`i+2` 落在「中」的第 2 字节 → 不在字符边界。
- **可达性**（已核实生产调用点）：
  - `cli/src/repl/setup.rs:162` → `load_all_custom_commands(&project_dir)`；
  - `cli/src/slash/mod.rs:1877` → `custom_cmd.render_prompt(args)`。
  - 模板来自 `.sinocode/commands/*.md` 与 `.claude/commands/*.md`（项目级 + 用户级），
    是**用户/第三方插件包自由编写的文本**。含 shell 片段（`echo $HOME}`）、
    JS 模板串或中文混排 `$中}` 的命令文件都会命中。
- **复现**：`commands::tests::dollar_without_brace_is_preserved_even_with_later_brace`
  —— 修复前实跑 panic：`byte range starts at 2 but ends at 1`（commands.rs:243）。
- **与契约相反**：函数文档明写「其余 `$` 开头的内容原样保留（不吞用户的字面美元符）」，
  实现却让这类输入崩溃。
- **修复**：分支条件改为 `bytes.get(i + 1) == Some(&b'{')`，先确认 `${` 再找 `}`；
  `${` 未闭合时按既有语义保留 `$` 并从 `{` 继续扫描。
- **影响**：一条构造/粘贴的命令模板即可让 `/xxx` 命令渲染崩溃（REPL 热路径）。

### BUG-B hook `if` 条件用 `rfind(')')` 可回退到 `(` 之前 → 切片 panic

- **位置**：`crates/sinocode-plugins/src/hooks/mod.rs:2019`（`hook_passes_if_condition`）
- **根因**：`open = condition.find('(')`、`close = condition.rfind(')')`，两者**独立取值**，
  没有约束 `close > open`。随后 `condition[open + 1..close]`：
  当右括号出现在左括号之前（`)Bash(`、`Bash)git push(`），`close < open + 1`，
  区间起点越过终点直接 panic。
- **可达性**（已核实生产调用点）：
  - `hooks/mod.rs:957`（`execute_hooks`）与 `hooks/mod.rs:1072`（另一条执行路径）；
  - 条件来源 `compat.rs:803,908`：第三方插件 `hooks/hooks.json` 的 `if` 字段
    （Claude Code 嵌套格式，如 claude-security 官方包），**用户可自由编写**。
- **复现**：`hooks::tests::malformed_if_condition_does_not_panic`
  —— 修复前实跑 panic：`byte range starts at 6 but ends at 0`（hooks/mod.rs:2023）。
- **与契约相反**：函数文档明写「条件中没有括号或缺少工具名时视为满足（保持向后兼容）」，
  即畸形条件应降级而非崩溃。
- **修复**：改为在 `condition[open + 1..]` 内 `find(')')` 再折算绝对下标，
  保证 `close > open`；找不到右括号时沿用既有「视为满足」分支。
- **影响**：一个畸形 `if` 条件的插件即可让每次工具调用的 hook 求值崩溃。

### BUG-C Context 编辑策略按 `line.len() + 1` 累加行偏移 → CRLF 文件替换错位

- **位置**：`crates/sinocode-core/src/structured_edit.rs:456-464`（`find_matches_context`）
- **根因**：用 `content.lines()` 取行文本后，按 `l.len() + 1` 累加求字节偏移。
  `str::lines()` 会把 `\r\n` **整体**剥掉，CRLF 文件每行实际占 `len + 2` 字节，
  于是第 n 行的计算起点比真实起点**前移 n 字节**；`end` 同理再 `- 1`。
  结果区间既不含完整锚点，又会切进上一行正文。
- **可达性**：`EditStrategy::Context` 是公开策略（`lib.rs:291-293` 导出
  `StructuredEditor` / `EditStrategy`），`apply_search_replace` /
  `apply_insert_after` / `apply_delete` 都经 `find_matches` 分派到它。
  Windows 上源码普遍是 CRLF（本仓库 git 也提示 `LF will be replaced by CRLF`），
  属**默认环境即触发**的数据错误，不是边缘输入。
- **复现**：`structured_edit::tests::context_strategy_offsets_are_correct_on_crlf`
  —— 修复前实跑失败：
  ```
  left: "\r\ngamma\r\nde"
  right: "gamma\r\ndelta"
  ```
  即区间落在 `"alpha\r\nbeta\r\ngamma\r\ndelta\r\n"` 的错误位置，
  `apply_replacements` 会把 `beta` 行尾与 `delta` 截断后一起替换掉——**静默损坏文件内容**。
- **修复**：先按「行文本长度 + 其后实际换行符宽度（`\r\n` 记 2、`\n` 记 1、末行无换行记 0）」
  预计算 `line_starts`，区间取 `line_starts[i] .. line_starts[last] + line[last].len()`。
  LF / CRLF / 末行无换行三种形态统一精确，且不再依赖 `- 1` 这种脆弱修正。
- **影响**：Context 策略在 CRLF 文件上的替换会写坏文件（比 panic 更隐蔽，
  因为 `success = true` 照常返回）。附带修掉末行无换行时 `end` 多算 1 字节的偏差。

### BUG-D Distill 模式长度下界为 0 时 `windows(0)` panic（守卫恒假）

- **位置**：`crates/sinocode-core/src/distill.rs:210-217`（`DistillEngine::analyze`）
- **根因**：循环 `for n in min_pattern_length..=max_pattern_length`，内部守卫是
  `if tool_names.len() < n { continue; }`。当 `min_pattern_length == 0` 时，
  `len() < 0` 对 `usize` **恒假**，守卫完全失效，随后 `tool_names.windows(0)` 直接 panic
  （标准库明确要求 `size != 0`）。这是「用变量做阈值时 0 值反转守卫语义」的典型陷。
- **可达性**：`DistillConfig` 带 `#[derive(Serialize, Deserialize)]` 且由
  `lib.rs:200` 公开导出，`DistillEngine::new(config)` 也是 `pub`——字段无任何校验，
  外部（配置反序列化 / SDK 调用方）传 0 即可触发；`Default` 的 2 只是默认值，不是不变量。
- **复现**：`distill::tests::test_analyze_zero_min_pattern_length_does_not_panic`
  —— 修复前实跑 panic（distill.rs:214:42，`windows` 的 size 断言）。
- **修复**：循环下界取 `self.config.min_pattern_length.max(1)`。长度 0 的模式本身无意义
  （空工具序列不构成工作流），按 1 生效既消除 panic 又不改变任何合法配置的行为。
- **影响**：一份 `min_pattern_length: 0` 的配置就能让技能提炼流程崩溃。

---

## 3. 修复计划与执行顺序

| 顺序 | 项 | 理由 |
|---|---|---|
| 1 | BUG-A | 用户模板可控，REPL 热路径，直接 panic |
| 2 | BUG-B | 第三方插件配置可控，每次工具调用都过，直接 panic |
| 3 | BUG-C | Windows 默认 CRLF 即触发，静默写坏文件（数据错误比崩溃更难发现） |
| 4 | BUG-D | 公开可反序列化配置传 0 即 panic，且守卫写法本身具误导性 |

每项均为「改一处 + 一条修复前必失败的回归测试 + 定向 `cargo test`」，
完成后统一跑全量门禁。**状态：四项均已实施并验证通过。**

---

## 4. 预判被实测证伪的候选（重要：不算 bug，未修）

审计中曾怀疑 `hooks/mod.rs:1978` 的 `glob_match` 有两处缺陷，**写了用例实跑后均通过**，
据此撤销结论，并把用例改写为「行为锁定」而非「缺陷回归」：

1. **「中间段只取首个命中、无回溯会漏匹配」** —— 证伪。
   末段走 `rest.ends_with(part)`，只要文本以末段结尾，中间段取首个命中即成立；
   `*a*b*` vs `xayabz`、`*ab*cd*` vs `ab-x-ab-cd` 实测均正确命中。
2. **「`*b` 的空首段被 `continue` 跳过，末段落进子串查找分支」** —— 证伪。
   `index == parts.len() - 1` 的判断**先于** `else`，末段仍走 `ends_with`；
   `*b` vs `xyzb` 命中、vs `xybzz` 不命中，`a*` 前后缀语义同样正确。

保留的两条用例（`glob_match_middle_segments_are_anchored_by_last_part`、
`glob_match_two_segment_patterns_anchor_correctly`）已在注释里注明「非缺陷回归」，
防止后人误读为「这里曾有 bug」。

> 教训：`parts` 下标分派 + `continue` 的组合看起来可疑，但分支优先级决定了实际语义。
> **不实测不下结论**，否则会把正确代码改坏，或在文档里留下假 bug 记录。

---

## 5. 本轮复核、未发现 bug 的点

| 位置 | 结论 | 关键复核点 |
|---|---|---|
| `plugins/subagents.rs:145,156-161` | 无 bug | `render_prompt` 用 `str::replace`；frontmatter 切片由 `starts_with("---\n")` + `find("\n---")` 保证边界 |
| `plugins/skills.rs:191,197` | 无 bug | 同上，`end + 4` 对应 ASCII `\n---` |
| `plugins/commands.rs:399-404` | 无 bug | `parse_frontmatter` 的 `[3..]` 由 `---\n` 前缀保证 |
| `plugins/marketplace.rs:2188,2305` | 无 bug | `segments[0]` 前有 `len() < 2` 早退；`next().unwrap()` 前有 `len() == 1` |
| `plugins/runtime.rs:840` | 无 bug | `scripts[0]` 由 `!skill.scripts.is_empty()` 守卫 |
| `plugins/catalog.rs:683` | 无 bug | 该切片在 `#[cfg(test)]` 内，非生产路径 |
| `sandbox/audit.rs:262-288` | 无 bug | `flush` 先 `mem::take` 取走 batch 再 await，`MutexGuard` 不跨 await；写失败原序回填队首不丢证据 |
| `sandbox/guard.rs:73-237` | 无 bug | 硬拒先于分级；`take_once_grant` 只覆盖可询问类拒绝，破坏性命令仍硬拒；Queued 在同步流程按拒绝处理（偏安全） |
| `sandbox/permission.rs:322-398` | 无 bug | `normalize_path` 折叠 `..` 前调用方已拒 `..`；`path_starts_with_ci` 逐组件比且强制 Prefix/RootDir 一致（跨盘绕过已修） |
| `sandbox/permission.rs:431-468` | 无 bug | 受保护文件三策略均为精确/组件/后缀匹配，目录型条目去尾斜杠 |
| `sandbox/permission.rs:1022-1050` | 无 bug | `extract_base_command` 的 `[7..]`/`[11..]`/`[20..]`/`[24..]` 全由 ASCII `starts_with` 保证边界 |
| `watchdog/main.rs`（全文） | 无 bug | FFI 句柄成功/失败路径均配对 `CloseHandle`；`GetLastError` 在 `CloseHandle` 前取；`uptime_secs` 用 `saturating_sub` |
| `models/provider_doctor.rs:288-315` | 无 bug | `history.is_empty()` 早退；p95/p99 索引 `.min(len - 1)` 夹紧；均值除法分母非零 |
| `models/provider/transport.rs:933` | 无 bug | 该切片在 `#[cfg(test)] mod sse_buffer_tests` 内 |
| `tools/types.rs:1152-1186` | 无 bug | `glob_match_impl` 是标准星号回溯算法，`star_t` 单调递增不会死循环；deny 优先级最高 |
| `cli/tui_edit.rs:159-186,366-388` | 无 bug | `cursor.min(text.len())` + `rfind/find('\n')` 保证边界；`marker_at` 全程用 `get(..)` 而非裸切片 |
| `cli/formatter.rs:262,470` | 无 bug | `leading_spaces` 返回 ASCII 空格数；`ordered_head` 的 `i` 由 `is_ascii_digit` 推进 |
| `cli/syntax_highlight.rs:1091-1125` | 无 bug | `<!--`/`-->` 均 ASCII，`start + 4` / `end + 3` 偏移安全 |
| `cli/slash/mod.rs:1499` | 无 bug | `end_quote` 由 `find('"')` 得出，ASCII 边界 |
| `gui/utils/chatTransformers.ts` | 无 bug | 全为 `slice(0, N)` / `slice(-N)` 形态，JS 语义下越界自动夹紧，无 panic 面 |

---

## 6. 观察项（未达「确认是 bug」标准，本轮不修）

1. **`glob_match` 两份实现语义不一致**：`plugins/hooks/mod.rs:1978` 只支持 `*`；
   `tools/types.rs:1152` 额外支持 `?` 与 `prefix:*`。同一条 `Bash(git ?ush)` 规则
   在 hook 条件里按字面 `?` 匹配、在权限规则里按单字符通配匹配。两者服务不同配置面
   （hook `if` vs 权限 allow/deny），**当前没有证据表明有用户依赖二者一致**，
   统一属行为变更，需独立立项。
2. **`hook_passes_if_condition` 对畸形条件一律「视为满足」**：`)Bash(` 这类条件
   现在不再 panic，但会让 hook 无条件执行。方向上「多执行一次 hook」比「静默跳过」
   更安全（deny 类 hook 不会被绕过），且与既有文档契约一致，故不改语义。
3. **`AuditLogger::log` 的 `recent_entries` 驱逐与 pending 队列独立**：
   `max_entries` 驱逐只影响内存查询视图，落盘走独立 pending 队列，注释已声明该设计。
   高频写入下内存视图可能不含最旧条目，但磁盘证据链完整，非 bug。
4. **`provider_doctor` 的错误率用延迟样本数近似总请求数**：注释已显式声明是「近似」。
   若某 provider 只有错误没有成功样本，分母 = 错误数，错误率恒 100%。属统计口径
   选择而非实现错误，改口径需产品决策。

---

## 7. 补审区域（同轮追加，均无 bug）

| 位置 | 结论 | 关键复核点 |
|---|---|---|
| `models/embedding.rs:67-80,129` | 无 bug | `LocalEmbedder::new` 已对 `dim == 0` 兜底为 `EMBEDDING_DIM`（R13-DEEP-002），`h % dim` 不会零除 |
| `models/embedding.rs:420-424` | 无 bug | `seq_len == 0` 早退返回零向量，后续张量构造与 pooling 不会空索引 |
| `models/embedding.rs:447-493` | 无 bug | `result[0]` 由 ONNX `run` 成功保证至少一个输出；3D 分支 `dim = self.dim.min(out_dim)`、2D 分支 `copy_len = out_dim.min(self.dim)` 双向 clamp，越界 panic 已被前轮修掉 |
| `models/auth.rs:650-656` | 无 bug | `truncate_body` 用 `char_indices().nth(MAX)` 取字节下标，多字节安全 |
| `models/auth.rs:695-699` | 无 bug | `chunk[..n]` 的 `n` 来自 `read` 返回值且 `n == 0` 先 break，恒 ≤ 缓冲区长度 |
| `cli/tui.rs:2049-2050` | 无 bug | `history.remove(0)` 前有 `len() > HISTORY_LIMIT`，必非空 |
| `cli/tui.rs:2178-2182` | 无 bug | `candidates[0]` 前有 `is_empty()` 早退 |
| `cli/tui.rs:2814-2822` | 无 bug | `search_matches[0]` 前有 `matches.is_empty()` 早退 |
| `cli/tui.rs:2963-2973` | 无 bug | `search_step` 先 `n == 0` 早退，`next` 由 `% n` 夹紧，`+ n - 1` 不下溢 |
| `cli/tui.rs:3082-3169` | 无 bug | picker 数字跳转全部 `num >= 1 && num <= n` 双端校验后才 `- 1` |
| `cli/tui.rs:3807-3824` | 无 bug | `stream_tool_preview[index]` 前先 `while len() <= index` 补齐占位 |
| `plugins/wasm_manifest.rs` | 无 bug | 生产段无裸切片/索引；全部 `unwrap`/`expect` 均在 `#[cfg(test)]` 内 |
| `plugins/sdk_wasm.rs`（全文） | 无 bug | Engine 用 `OnceLock` 单次初始化；epoch deadline 5s 限时；trap 在工具路径 fail-closed、非工具路径 Silent；WASI 空配置无预开目录；`ProviderRequest/Response` 不折叠不派发（与 `docs/sdk.md` §4 一致） |
| `plugins/sdk.rs:450-493,586` | 无 bug | ToolResult 折叠只经 `apply_tool_result_patch` 白名单回写；deny 按 Observer 忽略；扩展 panic 被 `catch_unwind` 兜住不抹结果 |
| `plugins/hooks/mod.rs:543-586` | 无 bug | `TOOL_RESULT_PATCH_KEYS` 是唯一权威源，身份/计时/`structured_content`/`terminate` 不可改；`is_error` 同步改 `success` 保持一致 |
| `core/log_redact.rs:90-144` | 无 bug | scheme/`?`/终止符位置全部来自 `find`，切片边界安全；终止符刻意不含 `>` 保证脱敏幂等 |
| `core/stream_rules.rs:193-274` | 无 bug | `scan_start` 经 `align_to_char_boundary` 回退；`last_match_end` 封住 OVERLAP 回绕防重复计数 |
| `core/session_search.rs:325-344` | 无 bug | `shrank` 时先 `clear_session` 再从 0 重建，`messages[start..]` 的 `start ≤ len` 恒成立 |
| `core/context_reference.rs:676-685` | 无 bug | `safe_truncate` 逐字节回退到字符边界 |
| `core/structured_edit.rs:353-405,768-795` | 无 bug | Exact/Fuzzy 已按匹配末尾推进（非重叠），`map_normalized_to_raw` 全程 `char_indices` 字节偏移 |
| `cli/tui/wrap.rs:65-125` | 无 bug | `width == 0` 早退；`rest.remove(0)` 由 `first().is_some_and` 守卫；断点下标取自 `cur.len() - 1` 必非空 |
| `cli/tui/selection.rs:41-161` | 无 bug | 选区先归一化，`row_cols` 用 `saturating_sub`，`slice_cols` 按字符起始列判定不做字节切片 |
| `cli/tui/session_tree.rs:88,105-111` | 无 bug | 空列表早退 + `clamp(0, len - 1)`，`len ≥ 1` 时才减一 |
| `cli/tui/wheel.rs:51-79` | 无 bug | `saturating_sub` 求间隔，`clamp(1.0, MAX)` 后再 `floor`，`carry` 不会变负 |
| `cli/tui/render.rs:1339-1352,1404-1426` | 无 bug | `max_rows` 有 `.max(1)` 兜底（注释已记录 B-1 下溢修复）；`clip_display_width` 对 `max == 0` 单独早退 |
| `cli/tui/keymap.rs:392-437` | 无 bug | 修饰键用 `strip_prefix` 循环剥离，单字符分支先验 `chars().count() == 1` |
| `cli/tui/chat_doc.rs:64-75,280` | 无 bug | 空 query 早退；spinner 帧数组是编译期常量非空，取模安全 |
| `gui/utils/summary.ts:110-131` | 无 bug | `idx < 0` 早退后才 slice |
| `gui/utils/refAutocomplete.ts:39-89` | 无 bug | `atIdx` 由正则 `index` + ASCII `@` 判定得出，无越界 |
| `gui/utils/toolRegistry.ts:91-99` | 无 bug | `Number.isFinite && > 0` 双校验后才参与运算，NaN/负值走默认 |

### 7.1 第三批补审（server / tools 非 executor / core 剩余，均无 bug）

| 位置 | 结论 | 关键复核点 |
|---|---|---|
| `server/main.rs:66,72,107` | 无 bug | Origin 主机/端口拆分均由 `find('/')`/`rfind(':')` 得出；`header[7..]` 由 ASCII `Bearer ` 前缀保证 |
| `tools/html_utils.rs:159,215` | 无 bug | 实体切片两端由 `&`/`;` 字节定位；标题判定前有 `name.len() == 2` |
| `tools/uri_resolver.rs:126,275,361` | 无 bug | `://`、`/` 分隔符均 ASCII，偏移由 `find`/`rfind` 得出 |
| `tools/lazy_user_mcp.rs:434` | 无 bug | `to_lowercase()` 对 ASCII 保字节偏移，`idx + 7` 对应 `bearer ` |
| `tools/types.rs:995` | 无 bug | `pos` 来自 `find('(')`，ASCII 边界 |
| `tools/script/host.rs:645` | 无 bug | `MAX_CONCURRENT_CALLS = 8` 是编译期常量，不可能为 0 |
| `core/on_demand_mcp.rs:475` | 无 bug | 尾部比较有 `header_buf.len() >= 4` 守卫 |
| `core/secrets_scan.rs:231` | 无 bug | `chars.len() <= 12` 早退，且已统一用字符计数而非字节长度 |
| `core/session_entry_log.rs:782` | 无 bug | `checked_sub(1)` + `filter(!messages.is_empty())` 双重守卫 |
| `core/session.rs:541,585` | 无 bug | `push` 后 `len ≥ 1`；redo 前有 `is_empty()` 判定 |
| `core/max_mode.rs:487,497,500` | 无 bug | `scored.is_empty()` 已早退（R13-OMN-001），方差另有 `len <= 1` 分支 |
| `core/max_mode.rs:687,703,715` | 无 bug | 均值有 `non_empty.is_empty()` 分支；其余为 f64 除法（零除得 NaN 不 panic）且结果仅用于评分 |
| `core/memory_graph.rs:557`、`dreaming.rs:322`、`agent_loop_improvements.rs:161` | 无 bug | 均有 `is_empty()` 早退或默认值分支 |
| `core/ambient.rs:95`、`overnight.rs:601` | 无 bug | `powi` 结果经 `.min(max)` 夹紧，f64→u64 是饱和转换，不会 panic |
| `core/parallelism_budget.rs:333` | 无 bug | `concurrent == 0` 已显式早退 |
| `core/agent/task_completion.rs:22` | 无 bug | `find_tag_ci` 的 needle 全为非空常量或 `format!("<{tag}")` |
| `core/session_store/mod.rs:1385` | 无 bug | `tail.is_empty()` 已 `continue`，`keys.len() ≥ 1` |
| `core/checkpoint.rs:1460` | 无 bug | `step_by(2)` 是常量（全仓唯一 `step_by` 调用） |
| `core/agent_loop_improvements.rs:117` | 无 bug | `pop_front()` 返回 `Option`，`max_history == 0` 也不 panic |
| `core/session_context.rs:305-319` | 无 bug | `n == 0` 跳过、`len() < n` 早退、`is_char_boundary(n)` 显式校验 |

**仍未覆盖（建议下轮）**：`plugins/sdk_wasm.rs` 的 WASM 宿主内存边界（`extension-wasm`
默认关闭，需开 feature 才能实跑）；GUI 组件层（`ChatPanel`、会话树展示）需结合 e2e 断言。

---

## 8. 全量门禁结果（2026-11-19 实跑）

| 门禁 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过（exit 0） |
| `cargo check --workspace --all-targets` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，零告警 |
| `cargo test --workspace` | 全绿 |
| `cargo test -p sinocode-tools --test mcp_conformance` | 1 passed |
| `pwsh ./scripts/check-wiring.ps1` | 64 条契约 0 失败；扫描 394 个 Rust 源文件，零引用棘轮 29/29 无新增 |
| `cargo metadata --locked --format-version 1` | 通过（完整解析，未加 `--no-deps`） |
| `cd gui && npm run typecheck` | 通过 |
| `cd gui && npm run test` | 37 文件 / 476 passed / 1 skipped |
| `cd gui && npm run test:e2e` | 5 passed |

定向测试证据：

```
修复前：commands::tests::dollar_without_brace_is_preserved_even_with_later_brace
        → panicked at commands.rs:243: byte range starts at 2 but ends at 1
修复后：cargo test -p sinocode-plugins --lib commands::   → 14 passed

修复前：hooks::tests::malformed_if_condition_does_not_panic
        → panicked at hooks/mod.rs:2023: byte range starts at 6 but ends at 0
修复后：cargo test -p sinocode-plugins --lib              → 280 passed

修复前：structured_edit::tests::context_strategy_offsets_are_correct_on_crlf
        → left: "\r\ngamma\r\nde" / right: "gamma\r\ndelta"
修复后：cargo test -p sinocode-core --lib structured_edit → 全绿

修复前：distill::tests::test_analyze_zero_min_pattern_length_does_not_panic
        → panicked at distill.rs:214:42（windows 的 size 断言）
修复后：cargo test -p sinocode-core --lib distill::   → 22 passed
```

> 中途 workspace 编译两次因**他人并行改动**中断（`router.rs` 引用不存在的 `cfg`、
> `CachedCatalog::empty` 未定义），均由其作者自行修好后复跑通过，非本轮缺陷。
> 最终 `cargo test --workspace` 全部套件 0 failed。

> 中途 clippy 曾因新增 doc 注释的列表续行报 `doc_lazy_continuation`，
> 已把注释改写为无列表形式后重跑通过（不是代码缺陷）。

---

## 9. 改动文件清单

| 文件 | 改动 |
|---|---|
| `crates/sinocode-plugins/src/commands.rs` | BUG-A 修复（`${` 前缀校验）+ 1 条回归测试 |
| `crates/sinocode-plugins/src/hooks/mod.rs` | BUG-B 修复（右括号取 `open` 之后首个） |
| `crates/sinocode-plugins/src/hooks/tests.rs` | 1 条 panic 回归测试 + 2 条 glob 行为锁定用例 |
| `crates/sinocode-core/src/structured_edit.rs` | BUG-C 修复（按实际换行符宽度预计算 `line_starts`）+ 1 条 CRLF 回归测试 |
| `crates/sinocode-core/src/distill.rs` | BUG-D 修复（循环下界 `.max(1)`）+ 1 条零长度回归测试 |

本轮开始时工作树干净（HEAD `8dc1a1c4`）。收尾时工作树另有 **7 个非本轮改动**的文件
（`cli/tui/commands.rs`、`agent/memory_accessors.rs`、`agent/step_infer.rs`、
`agent/tests/part2.rs`、`provider/multi_key.rs`、`provider/openai.rs`、
`provider/transport.rs`、`router.rs`、`CHANGELOG.md`、`scripts/check-wiring.ps1`），
属其他 Agent 并行工作。**本轮只应提交上表 4 个文件 + 本文档**，禁止 `git add -A`。

---

## 10. 结论

- 本轮独立确认并修复 **4 个 bug**：3 个 panic 类（BUG-A/B 由**用户/第三方可控文本**触发，
  BUG-D 由**公开可反序列化配置的 0 值**触发）+ 1 个静默数据损坏类
  （BUG-C，Windows 默认 CRLF 即触发）。每个都有修复前实跑失败、修复后转绿的回归测试。
- **2 个预判候选被实测证伪**，已撤销结论并把用例标注为行为锁定，未改动正确的生产代码。
- 另复核 20+ 处高风险写法确认无 bug，记录 4 项观察项（均未达修复标准）。
- 全量门禁（Rust + 前端 + e2e）全部通过。