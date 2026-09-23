# CnCoder 全面 Bug 审查与修复记录

> 起始版本：v1.0.8（2026-08-03 已发布）
> 审查方式：6 轮串行，每轮聚焦不同模块/主题。bug 必须反复确认为真 bug 再修复。
> 发版策略：6 轮全部完成后统一更新版本号、CHANGELOG、提交 gitee、构建 EXE。

## 审查范围与高频风险区域

- unwrap / expect / panic 高危调用
- UTF-8 字节切片（字符串切片越界、`.len()` 用作字符数）
- async 取消 / 超时 / 资源泄漏 / 并发竞态
- 错误处理吞没（`let _ =`、`.ok()` 丢弃、空 catch）
- Tauri 命令边界校验
- Windows 子进程 CREATE_NO_WINDOW
- 路径处理（相对路径、符号链接、穿越）
- 整数溢出 / 除零 / 数组越界

---

## 第 1 轮：核心库 + 工具执行器 + Tauri 命令边界

### 确认并修复的 bug

#### BUG-1.1: `glob_match` 在 pattern=`*` 时 panic [已修复]
- **文件**：[background_indexer.rs](file:///e:/develop/cncoder/crates/cncoder-codegraph/src/background_indexer.rs#L575-L597)
- **根因**：`if pattern.starts_with('*') && pattern.ends_with('*')` 分支中 `&pattern[1..pattern.len() - 1]`，当 pattern 为单字符 `*` 时，`pattern.len() - 1 = 0`，`&pattern[1..0]` 起始大于结束导致 panic。
- **触发条件**：用户配置 `ignore_patterns` 含 `*`（虽然不常见，但是合理的 glob 通配符）。
- **严重性**：Medium（防御性修复，默认配置不触发）
- **修复**：显式处理 `pattern == "*"` 返回 true；为 `starts_with('*') && ends_with('*')` 分支增加 `pattern.len() >= 2` 守卫。补充测试用例覆盖 `*`、`**` 边界。

#### BUG-1.2: `detect_python_interpreter` / `detect_node_interpreter` 在 Windows 闪窗 [已修复]
- **文件**：[executor.rs](file:///e:/develop/cncoder/crates/cncoder-tools/src/executor.rs#L6277-L6330)
- **根因**：v1.0.8 修复了 `code_validation.rs` 14 处子进程的 `CREATE_NO_WINDOW`，但遗漏了 `executor.rs` 中 `detect_python_interpreter`（L6282）和 `detect_node_interpreter`（L6305）的 `std::process::Command::new(cmd).arg("--version").status()` 调用。首次执行 `run_python`/`run_javascript` 时探测解释器会闪现控制台窗口。
- **触发条件**：Windows 上首次调用 `run_python` 或 `run_javascript` 工具。
- **严重性**：Medium（违反 project_memory 约束 "Windows 子进程必须设 CREATE_NO_WINDOW"）
- **修复**：为两处 `std::process::Command` 增加 `#[cfg(target_os = "windows")] command.creation_flags(0x08000000)`。

#### BUG-1.3: `overnight.rs` 用字节切片 `&result[..200]` 导致中文 panic [已修复]
- **文件**：[overnight.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/overnight.rs#L1334-L1346)
- **根因**：注释写"只取前 200 字符作为摘要"，但实际用 `&result[..200]` 字节切片。`result` 是任务完成输出，含中文/emoji 时第 200 字节可能落在多字节 UTF-8 字符中间，触发 `byte index is not a char boundary` panic。
- **触发条件**：夜间任务结果含中文/emoji 且长度 > 200 字节。
- **严重性**：High（用户场景常见，会崩溃夜间报告生成）
- **修复**：改用 `result.chars().take(200).collect()` 按字符切片，符合注释意图。

### 排查后确认非 bug（避免误改）

- **`permission.rs` `extract_base_command` 硬编码切片**（L799-805）：`&trimmed[7..]` 等都是 ASCII 前缀（`cmd /c `、`powershell -command ` 等），`starts_with` 已保证长度，安全。
- **`subagents.rs:156` / `skills.rs:151` / `config_import.rs:37` / `compat.rs:430` / `commands.rs:143` 的 `&content[3..]`**：跳过 `---` frontmatter 分隔符，3 字节 ASCII，`starts_with("---")` 保证长度，安全。
- **`hashline.rs:79` `&line[1..]`**：有 `is_char_boundary` 检查和长度守卫，安全。
- **`code_review.rs:322` `&after_start[4..]`**：跳过 `json\n` 前缀，4 字节 ASCII，`starts_with` 保证，安全。
- **`render_core.rs:467-475` `&line[2..]` 等**：markdown 标题前缀 `# ` 等，ASCII，`starts_with` 保证，安全。
- **`server/main.rs:103` `&header[7..]`**：`Bearer ` 前缀，7 字节 ASCII，`starts_with` 保证，安全。
- **`agent_checkpoint.rs:216,284`、`prompt_cache.rs`、`tool_cache.rs` 的 `&hash[..8]` / `&id[..16]`**：hash/id 为 UUID 或 hex 字符串，纯 ASCII，安全。
- **`conversation_export.rs:585` `&session_id[..8]`**：有 `len() > 8` 守卫；session_id 为 ASCII 标识符，安全。
- **`lib.rs:653,7732` panic**：SQLite 内存数据库初始化失败兜底、AppState::new 故意诊断 panic，合理。
- **`executor.rs:13244` panic**：测试代码中的断言，合理。
- **`validate_path_within_root`**（lib.rs:5739）：实现健壮，拒绝 `..` 组件、canonicalize 后 `starts_with` 检查（组件级，非字节前缀）、处理绝对/相对路径与 must_exist 分支，无路径穿越漏洞。
- **`execute_run_command`**：有命令白名单（含复合命令拆分）、危险命令黑名单、timeout、cancellation_token、进程树隔离（Job Object）、`decode_output` 多编码解码，实现完善。
- **`execute_read_file`**：二进制检测（null 字节）、UTF-8 严格解码、`max_file_read_size` 截断、`safe_truncate` 处理字符边界，安全。
- **前端 `JSON.parse`**（ChatPanel.tsx:708,1025 / Editor.tsx:157 / usePlugins.ts:171 / Settings.tsx:2955）：全部有 try-catch 保护。

### 待后续轮次复查项

- **lib.rs:1419 `tokio::task::spawn` / 1608 `tokio::spawn`**：均在 `send_message` 这个 async tauri command 中，处于 Tauri runtime 上下文，不会 panic。但违反 project_memory 约束 "Tauri async tasks 必须用 tauri::async_runtime::spawn"。字段类型为 `tokio::task::JoinHandle`，替换需同步改字段类型，风险较高。在 async tauri command 中两者行为等价，非功能 bug，留到后续轮次评估。
- **`marketplace.rs:255` `if url.contains("..")`**：会拒绝合法 URL 如 `https://example.com/foo..bar`，但 GitHub 不允许仓库名含 `..`，实际影响小。留到后续轮次评估。

---

## 第 2 轮：plugins/sandbox/models/cli 模块（进行中）

### 确认并修复的 bug

#### BUG-2.1: `os_sandbox.rs` `execute_in_sandbox` Windows 路径未设 CREATE_NO_WINDOW [已修复]
- **文件**：[os_sandbox.rs](file:///e:/develop/cncoder/crates/cncoder-sandbox/src/os_sandbox.rs#L556-L569)
- **根因**：`execute_in_sandbox` 在 `#[cfg(target_os = "windows")]` 分支（L170 起）中创建子进程（L557）时未设置 `CREATE_NO_WINDOW`，而同文件的 `execute_directly`（L622-631）正确设置了。当用户启用 OS 沙箱时，Windows 上执行命令会闪现控制台窗口。
- **触发条件**：Windows + 启用 OS 沙箱 + 执行任意命令。
- **严重性**：Medium（违反 project_memory 约束，与 v1.0.8 修复同类问题但遗漏此处）
- **修复**：将 `Command::new(command).args(...).spawn()` 链改为先创建 `mut sandbox_cmd`，调用 `sandbox_cmd.creation_flags(0x08000000)` 再 spawn。trait 已在文件作用域内（execute_directly 已用），无需额外 use。

### 第2轮剩余审查结果（无新真 bug）

逐一验证候选后均确认为非 bug：

- **cncoder-plugins (marketplace/hooks/runtime)**：无真 bug。
  - `git_clone_with_timeout` 用 `.args(args).arg(dest)` 直接传参，无 shell 注入；`validate_git_url` 拒绝 `-` 前缀/`..`/`file://`；`validate_branch` 拒绝 `-`/`..`/`\`/`/`。
  - 所有 Windows 子进程经 `tokio_command_no_window`/`std_command_no_window` 包装（L32-46），CREATE_NO_WINDOW 已设。
  - hooks.rs L635/651/759 `tokio::spawn` 在 HookManager 通用方法中（非 Tauri command 上下文），合理。
  - runtime.rs L465 `skill.scripts[0]` 有 `!scripts.is_empty()` 守卫。
  - marketplace.rs:500 `last().unwrap()` 在 `push` 之后，安全。
  - 所有生产路径 unwrap 均有前置守卫；其余 unwrap 在 `#[cfg(test)]`。

- **cncoder-models (provider/router/failover)**：无真 bug。
  - provider.rs `parse_http_date` L1115 检查 `parts.len() >= 5`，L1134 检查 `time_parts.len() == 3`，索引安全。
  - provider.rs:1664 `tools.len() - 1` 在 `iter().enumerate().map` 闭包内，空 Vec 不执行闭包，安全。
  - provider.rs:2644/2968 `candidates[0]` 前有 `is_empty()` 检查。
  - attempt_tracker.rs 所有除法（L139-142/L150-153/L200-204）有除零守卫。
  - provider_doctor.rs:274-281 `sorted.first/last` 前有 `is_empty()` 检查；L315-319/L538-541 除法有守卫。
  - embedding.rs:127 `idx = h % dim` 保证索引安全；L747-751 除法有守卫。
  - provider_activity.rs:270/371 `expect/unwrap` 前有 `ensure_loaded()` 保证 `Some`。

- **cncoder-cli (tui/updater/main)**：无真 bug。
  - tui.rs:538-548 `tool_calls[index]` 前有 `while len <= index { push }` 扩展，安全。
  - tui.rs:1296 `(input_area.width as usize).max(1)` 兜底除零。
  - updater.rs 版本解析用 `.ok()?` + `.unwrap_or(0)`；SHA256 校验用 `?` 传播错误。
  - main.rs:1525/1548 `unwrap_or_else(|e| e.into_inner())` 标准中毒恢复。
  - main.rs:3410 `expect` 前有 `entry().or_insert_with` 保证键存在；L5525 `expect` 前有 `starts_with` 保证。
  - 所有其余 unwrap 在 `#[cfg(test)]`。

- **cncoder-sandbox (approval_queue/guard/permission)**：无真 bug。
  - approval_queue 用 `std::sync::Mutex`，所有方法同步无 `.await`，无跨 await 持锁。
  - `lock_queue` (L291-293) 用 `unwrap_or_else(|e| e.into_inner())` 中毒恢复（CONC-BUG-008 已修复）。
  - 所有 unwrap 在 `#[cfg(test)]`（guard.rs:232+/approval_queue.rs:342+/audit.rs:368+/os_sandbox.rs:672+/permission.rs:935+）。

---

## 第 3 轮：前端组件审查

### 审查结果：无新真 bug

逐一验证候选后均确认为非 bug：

- **FileTree.tsx / GitPanel.tsx**：无真 bug。树形递归与 git 状态解析均有 null 守卫。
- **ChatPanel.tsx**：无真 bug。
  - L1098-1104 事件流处理：`sliceStart = Math.max(0, ...)` 保证非负，`absoluteLength <= processedEventCountRef.current` 早返回保证有新事件。
  - L1252-1253 `detectAtReference` 返回 `RefDetection | null`，有 `if (!detection) return` 守卫。
  - L1454-1457 同上，有 `if (!detection) { setRefOpen(false) } else if` 守卫。
  - L1572-1573 `remaining[0]` 前有 `remaining.length > 0` 守卫。
  - L1325 `inputHistory[historyNavIndexRef.current]` 前有 `inputHistory.length > 0` 守卫。
  - L1334 索引在 `[0, length-1]` 范围内。
  - 所有 `textareaRef.current.xxx` 在 `if (textareaRef.current)` 块内。
  - L1427 `split(/\s/)[0]` 总返回至少一个元素。
- **Editor.tsx**：无真 bug。L838-839 `editor.getSelection()` 有 `!selection` 守卫；L843 `editor.getModel()` 有 `!model` 守卫；L857 `word?.word` 用可选链。
- **chatTransformers.ts**：无真 bug。L103-113 用 `items.keys()` 保证索引有效，`lastToolCallIdx !== undefined` 守卫。
- **DiffViewer.tsx**：无真 bug。L480 `result[0]` 前有 `result.length > 0` 守卫；L755 `status[0]` 空字符串返回 undefined 走 default 分支。
- **Layout.tsx**：无真 bug。L365 `sorted[0]` 前有 `sorted.length === 0 return` 守卫。
- **PluginManager.tsx**：无真 bug。L255 `sources[0]` 前有 `sources.length > 0` 守卫。
- **Dashboard.tsx**：无真 bug。L285 `topTools[0].count` 前有 `topTools.length > 0` 守卫，除数用 `maxToolCount` 兜底。

---

## 第 4 轮：codegraph 与 session 存储

### 确认并修复的 bug

#### BUG-4.1: `compact_log` 写入器在失败后永久不可用 + 并发数据丢失 [已修复]
- **文件**：[session_log.rs](file:///e:/develop/cncoder/crates/cncoder-core/src/session_log.rs#L272-L362)
- **根因**：`compact_log` 存在两个关联问题：
  1. **写入器永久损坏**：`take()` 后若 `std::fs::write` 或 `std::fs::rename` 失败，函数直接返回 `Err`，写入器留在 `None` 状态。后续所有 `append()` 调用永久失败，返回 "日志写入器不可用（可能在 compact_log 期间）"。
  2. **并发数据丢失**：`replay()` 在未持有写入器锁的情况下调用。若并发 `append()` 在 `replay()` 与 `take()` 之间写入新条目，这些条目不在 `entries` 中，文件被 rename 后永久丢失。
- **触发条件**：
  1. 压缩过程中 `std::fs::write` 或 `rename` 失败（磁盘满、权限、Windows 文件锁）。
  2. 多线程/异步任务并发调用 `append()` 与 `compact_log()`。
- **严重性**：High（数据丢失 + 永久故障）
- **修复**：
  - 持有写入器锁贯穿整个 `compact_log` 过程，并发 `append()` 阻塞等待而非失败。
  - 压缩前先 `flush` 确保 BufWriter 缓冲数据落盘。
  - 无论 `write`+`rename` 是否成功，都尝试重新打开文件恢复写入器（失败时原始文件仍完好）。
  - 用 `and_then` 链式处理 `write`→`rename`，简化错误路径。

### 排查后确认非 bug（避免误改）

- **session_store.rs**：无真 bug。
  - `get_write_lock`/`remove_write_lock` 用 `unwrap_or_else(into_inner)` 中毒恢复。
  - `save`/`save_data` 在 `drop(_guard)` 后检查 `Arc::strong_count(&lock) == 2` 移除锁条目，逻辑正确。
  - `atomic_write` 用 `File::create` + `sync_all` + `rename`，崩溃安全。
  - `load` 主文件解析失败时回退 `.bak`，best-effort 覆盖主文件，失败仅 warn。
  - `session_file_path` 验证 UUID 格式，防路径遍历。
  - `delete` 清理 write_locks + session_metrics/effort/search/file_activity/decision_journal/ambient/attempt_tracker，防内存泄漏。
  - 所有 unwrap 在 `#[cfg(test)]`。
- **session_store_sqlite.rs**：无真 bug。
  - 所有 `Mutex::lock` 用 `unwrap_or_else(into_inner)` 中毒恢复。
  - `parse_status` 优先 serde JSON 解析，回退 Debug 格式，覆盖所有 SessionStatus 变体。
  - `list_all` 解析失败的行跳过（warn），不中断整体查询。
  - `message_count.max(0) as usize` 处理负值 i64。
  - 所有 unwrap 在 `#[cfg(test)]`。
- **session_metrics.rs**：无真 bug。
  - `prune_samples`/`forget_inactive` 用 `checked_sub` 避免 Instant 纪元 panic。
  - `lock_registry` 用 `unwrap_or_else(into_inner)` 中毒恢复。
  - `reg.as_mut().unwrap()` 在 `ensure_init()` 之后，安全。
  - 所有 unwrap 在 `#[cfg(test)]`。
- **session_effort.rs**：无真 bug。
  - `OnceLock` + `unwrap_or_else(into_inner)` 中毒恢复。
  - 所有 unwrap 在 `#[cfg(test)]`。
- **conversation_export.rs**：无真 bug。
  - `regex_replace_blocks`/`regex_replace_inline` 用 ASCII marker（``` ` ```、`*`），`find` 返回的字节位置在 char 边界上，`replace_range` 安全。
  - `regex_replace_inline` 用 `chars().collect()` 按字符操作，无 UTF-8 切片风险。
  - `generate_filename` 的 `&session_id[..8]` 有 `len() > 8` 守卫，session_id 为 ASCII。
  - `html_escape` 转义完整（& < > " '）。
  - `result.len() > 2000` 用字节长度而非字符数，但仅影响显示（非 panic），注释说"字符"为措辞不精确，非 bug。
- **codegraph 模块**（第4轮前半段已审查）：无新真 bug。
  - `resolver.rs` `pick_best_candidate` 在访问 `candidates[0]` 前有 `is_empty()` 检查。
  - `traversal.rs` BFS/DFS/callers/callees 算法正确，无越界。
  - `context/index.rs`、`context/formatter.rs` 无字节切片或越界风险。
  - `sync/watcher.rs`、`sync/sync_engine.rs` debounce 和 pending 管理正确。

---

## 第 5 轮：server 与并发竞态复查

### 审查结果：无新真 bug

> 注：项目结构中无 `cncoder-core/src/server/` 子目录，"server" 范畴按文件实际职责重新解读为 gateway.rs / scheduler.rs / agent.rs / agent_runtime.rs / swarm.rs / subagent.rs / overnight.rs，以及 gui/src-tauri/src/lib.rs（Tauri 命令服务端）。

逐一验证候选后均确认为非 bug：

- **gateway.rs**：无真 bug。纯同步数据模型（`std::sync::Mutex`、`OnceLock`），无 async/spawn/await。L996 `expect("Gateway 管理器尚未初始化")` 是 init-once 模式合理用法。所有 unwrap 在 `#[cfg(test)]`。

- **agent.rs 并发与锁**：无真 bug。
  - 5 处 `hook_manager.read().await` 跨 await 持有读锁（L2556/2954/2979/6141/10378）：均为 RwLock 读锁，注释 R12-DEEP-008 明确说明"多个并发调用可同时读取，仅在 hook 注册/注销（低频）时短暂阻塞"，且作用域限制在 `execute_hooks` 调用块内。安全。
  - L2623 `guard.lock().await` 跨 `guard_operation().await`：tokio::sync::Mutex 设计用途，串行化沙箱守卫审计状态，正确。
  - L3181/4322/12111/12132：短暂持锁提取数据后立即释放（克隆 Arc / 调用同步方法），无跨 await 持锁。
  - L12142/12179 MCP 调用与重启：L12168/L12176 显式 `drop(client)` 后再 spawn 重启任务；spawn 内部用 `tokio::time::timeout(10s, ...)` 防止 health_check 挂起。正确。
  - L10742 keepalive 心跳 spawn：独立 task，cancellation_token 触发时自动退出，不阻塞主循环。正确。
  - 75 处 unwrap/expect + 5 处 panic! 全部位于 L12742 `#[cfg(test)]` 之后的测试代码中。

- **agent_runtime.rs**：无真 bug。
  - 10 处 `metrics.lock().await`（tokio::sync::Mutex）：每处都在同步块内修改/克隆 HashMap/字段，无跨 await 持锁（用 `drop(metrics)` 显式释放后再 emit 事件）。
  - L478-485 嵌套 `phase_start.lock()`（std::sync::Mutex）于 `metrics.lock().await` 内：两个锁之间无 `.await`，且 phase_start 仅在此处访问，无死锁风险。`.expect("phase_start mutex poisoned")` 与项目其他位置 `unwrap_or_else(into_inner)` 风格略不一致，但 phase_start 私有且仅 transition_phase 访问，单 agent 单 runtime 实例下不会中毒，非真 bug。

- **scheduler.rs**：无真 bug。
  - `Arc<std::sync::Mutex<TaskScheduler>>` 通过 `check_due_tasks`（同步函数）访问，锁不跨 await。
  - L483 `tokio::spawn` 调度循环：在 `start_with_interval` async 方法中，处于 Tauri/tokio runtime 上下文，安全。
  - L522 `unwrap_or_else(into_inner)` 中毒恢复。

- **edit_transaction.rs**：无真 bug。所有 `transactions.lock().await` 仅在同步 HashMap 操作期间持有，无跨 await。

- **swarm.rs / plan_dag.rs / mission.rs / parallelism_budget.rs / tool_cooldown.rs / startup_profile.rs / soft_interrupt.rs / persistent_memory.rs / dev_data.rs**：无真 bug。均为同步 `REGISTRY.lock()` 模式（`unwrap_or_else(into_inner)` 中毒恢复），无 async/spawn/await。

- **prompt_cache.rs / event_bus.rs / session_*.rs**：无真 bug。同步锁不跨 await，中毒恢复一致。

- **overnight.rs**：无真 bug。
  - L1534/1889 `tokio::spawn`：在 `OvernightManager::start`（sync `pub fn`）中调用。该函数无生产代码调用方（grep 全项目无 `overnight.*start` 外部调用，未在 Tauri/CLI 命令中暴露），目前为未启用功能。即便启用，调用方应在 async 上下文中调用（与 `spawn_session_backup_pruning_task` 同模式）。
  - L1908 `global_overnight_manager().lock().unwrap_or_else(into_inner)` 中毒恢复正确。

- **checkpoint.rs**：无真 bug。L758 `create_checkpoint_background`（sync `pub fn`）的 `tokio::spawn` 在 agent loop async 上下文中调用（agent.rs:9371），安全。

- **config_watcher.rs**：无真 bug。L167 `tokio::spawn` 在 `new`（sync）中调用，但 `new` 由 setup 钩子/block_on async 上下文调用，安全。debounce + reload 循环正确处理通道关闭。

- **session_store.rs**：无真 bug。L469 `spawn_backup_prune_task`（sync `pub fn`）由 `AppState::new`（在 `tauri::async_runtime::block_on` 内，gui/src-tauri/lib.rs:671）调用，block_on 期间全局 runtime handle 已设，`tokio::spawn` 安全。L1508/1591 在 `#[tokio::test]`。

- **subagent.rs**：无真 bug。L2371/2374/2418 全部在 `#[tokio::test]`。

- **cncoder-tools/executor.rs**：无真 bug。
  - L1397/2388/2426 MCP 重启与 stdout/stderr 读取 spawn：正确 `drop(client)` 后 spawn，或 spawn 内独立锁（stderr_buf 与 processes 锁无嵌套关系）。
  - L2500/2565 后台进程状态检查 spawn：spawn 是为了"避免在此 await"（注释明示），spawn 内锁的 stderr_buf 与外层 processes 锁无嵌套，无死锁。
  - L16236/16342 在 `#[tokio::test]`。

- **cncoder-tools/batch.rs / codegraph_tools.rs / mcp.rs / process_tree.rs / lib.rs**：无真 bug。
  - batch.rs:474 并行批量执行用 Semaphore 限流，标准模式。
  - codegraph_tools.rs 全部 `tokio::task::spawn_blocking`（同步 I/O 卸载）。
  - mcp.rs:1849 watchdog 用 `try_lock()` 避免阻塞，cancellation_token 优雅退出。

- **gui/src-tauri/src/lib.rs（Tauri 命令服务端）**：无真 bug。
  - L1419 `tokio::task::spawn`（CodeGraph 索引）+ L1608 `tokio::spawn`（send_message）：均在 `#[tauri::command] async fn` 内，处于 Tauri runtime 上下文，与 `tauri::async_runtime::spawn` 行为等价。字段类型为 `tokio::task::JoinHandle`，替换需同步改字段类型，风险高且无功能收益，非 bug（与第1轮评估一致）。
  - L741/7753/7831 `tauri::async_runtime::spawn`：在同步 setup 钩子 / 窗口关闭回调（非 runtime guard 上下文）中正确使用 `tauri::async_runtime::spawn` 而非 `tokio::spawn`，注释 L7713/7749/7831 明示"直接调用 tokio::spawn 会 panic"。此为 v1.0.8 之前已修复的 CONC-BUG，当前正确。
  - L2180-2228 取消流程：先 `cancel_token.cancel()`（优雅退出 WaitingApproval），再 `handle.abort()`（兜底强制取消），再清除 approval_tx，最后显式 emit "done" 事件（因 abort 后 tokio::join! 后续代码不执行）。顺序与逻辑正确。
  - L1102 `send_lock.try_lock()` 防并发 send_message 竞态，失败则入队 pending_messages。正确。
  - L5199/5317/5384/5462 `agent_handle.write().await` 配合 `send_lock` 串行化 agent 启动。正确。
  - L735/820 `config_watcher.lock().unwrap_or_else(into_inner)` 中毒恢复。
  - L6837-6845 MCP 状态检查：全局锁短暂持有（仅克隆 Arc），释放后逐个 `client_arc.lock().await` 调用 `list_tools`（不阻塞其他 MCP 服务器）。符合 project_memory 约束"get_mcp_server_status must not hold locks when calling list_tools"。

---

## 第 6 轮：前端虚拟化滚动重复/重叠修复（v1.0.379）

### 确认并修复的 bug

#### BUG-6.1: `task_summary` 键随索引漂移导致滚动时内容重复/重叠 [已修复]
- **文件**：[chatTransformers.ts](file:///e:/develop/cocoder/gui/src/utils/chatTransformers.ts)
- **根因**：`getItemId` 对 `task_summary` 用 `summary-${index}` 作为 Virtuoso `computeItemKey`。当用户向上滚动加载历史消息时，新条目整体前置，所有已有条目的绝对索引前移，`task_summary` 的 key 随之漂移。由于：
  1. 去重逻辑是 per-batch/per-turn（`appendEvents`/`rebuildDisplayItemsFromEvents`/`finalizeFinishedTurn` 各自检查本批/本轮），不是全局去重，因此列表中可以存在**多个** `task_summary`；
  2. 所有 `task_summary` 内容完全相同（`{ type: "task_summary" }`），内容 hash 无法区分；
  3. `index` 前移后 key 变化 → Virtuoso 无法将旧 DOM 节点匹配到新条目 → 节点复用错乱 → 滚动时内容重复出现、遮挡真正该显示的内容。
- **触发条件**：会话有多个已完成轮次（多个 `task_summary`）+ 用户向上滚动加载历史消息。
- **严重性**：High（用户直接感知的功能缺陷，与 commit 1ddb427 修复的 `process_collapse` 滚动重复同类）
- **修复**：
  - `ChatDisplayItem` 的 `task_summary` 变体增加可选 `id?: number` 字段；
  - 模块级计数器 `taskSummaryIdCounter` + 导出 `getTaskSummaryId()`，在 3 个创建点（`rebuildDisplayItemsFromEvents` L778、`appendEvents` L1143、`finalizeFinishedTurn` L1470）分配稳定唯一 id；
  - `getItemId` 的 `task_summary` 分支改为 `summary-${item.id ?? index}`，key 与位置解耦；
  - `ChatPanel.tsx` 的 `MessageItem` memo 比较器补充 `prevProps.index === nextProps.index`，防止索引前移后 `isFirstAfterUser` 等派生 prop 陈旧化。

### 排查后确认非 bug（避免误改）

- **`process_collapse` 的 `getItemId`**：已改为内容派生 key（commit 1ddb427），且 `collapseCompletedProcesses` 在 v1.0.345 禁用，不存在该类型条目，不受影响。
- **`user` / `assistant` 的 key**：已用 timestamp + content hash，与位置解耦，稳定。
- **`tool_call` / `ask_user` 的 key**：用 `call_id`，天然稳定。
- **`summaryIndices` / `ordinal` 计算**：`summaryIndices.indexOf(index)` 在索引前移后仍返回正确的轮次序号（相对顺序不变），`snapshotKey` 跨渲染稳定。

---

## 后续轮次（待执行）

- 第6轮：全项目复查与收尾发版（更新版本号到 1.0.9、CHANGELOG、提交 gitee、构建 EXE）

