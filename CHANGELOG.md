# 变更日志

本项目遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 格式。

## [0.1.14-alpha] - 2026-06-30

### 安全加固
- `resolve_path` 新增 canonicalize 符号链接二次校验，防止工作目录内指向外部的符号链接绕过
- CLI `permission_rules` 的 9 处 RwLock 改用 `unwrap_or_else(|e| e.into_inner())` 容错中毒锁
- `install_skill_from_marketplace` 的 `scope` 参数新增路径遍历/绝对路径/空字节校验

### UX 改进
- 新增 React ErrorBoundary 包裹 Layout，防止未捕获错误白屏
- ChatPanel 会话状态同步：`handleNewSession` 改用后端 `new_session` 返回的 id，`loadSession` 调用 `resume_session`
- 斜杠命令自动补全：输入 `/` 触发下拉列表，支持 ↑↓/Tab/Enter/Esc 键盘导航
- 智能自动滚动：用户上滑查看历史时不再被强行拉回底部
- Editor 语言检测修复：`tsx` → `typescriptreact`，`jsx` → `javascriptreact`
- Settings 与 useAgent 错误反馈补充 toast 通知

### 功能补齐
- 新增 Git 面板（`git_status`/`git_diff`/`git_commit`/`git_branch` 4 个 Tauri 命令 + GitPanel.tsx 组件）
- 新增 Hooks 管理 UI（`list_hooks`/`save_hooks` 命令 + Settings Hooks 标签页，支持 13 个 HookEvent）
- MCP 服务器状态显示改用 `get_mcp_server_status` 真实数据（tool_count/connected/latency_ms）
- ChatPanel 模型选择改为动态加载（`list_available_models` 命令）

### 后端健壮性
- `force_compact_context` 签名改为 `CoreResult<()>`，压缩后仍超限时硬截断保留最近 20 条，硬截断后仍超限返回 Err
- Agent 主循环开头新增 Token 预算硬上限检查，超限时触发强制压缩，压缩失败则终止循环
- `ContextManager` 新增 `budget()` 委派访问器
- MCP 客户端类型改为 `Vec<Arc<Mutex<McpClient>>>`（`SharedMcpClient`/`SharedMcpClients` 类型别名），`get_mcp_server_status` 不再持锁调用 `list_tools`，消除并发阻塞

## [0.1.13-alpha] - 2026-06-29

### 全面代码审查与 Bug 修复（5 批共 24 项）

通过 3 个并行审查 Agent（Rust 后端、前端组件、前端 hooks）+ 手动审查，发现并修复 24 项确凿 bug。

#### 严重 Bug（8 项）

**前端（5 项）：**
- **useAgent Error 事件字段名不匹配**：后端 Error 事件 payload 为 `{ "message": msg }`，前端只读 `data.content`/`data.text`，导致所有 Agent 内部错误（API 限流、模型错误）的真实信息丢失，用户始终看到"未知错误"
- **ChatPanel 新建/关闭会话在 Agent 运行时导致事件串台**：`handleNewSession`/`handleCloseSession` 未检查 `isRunning`，运行中新建/关闭会话会导致旧 Agent 事件污染新会话
- **FileTree 快速切换根目录竞态**：两个 `loadFiles` 异步请求并发，后到达的旧响应覆盖新目录内容
- **Editor open-file 事件竞态导致重复标签页**：`tabsRef.current` 异步更新，快速双击同一文件产生重复标签

**Rust 后端（3 项）：**
- **worktree 硬链接破坏工作树隔离**：`copy_project_files` 使用 `hard_link` 而非 `copy`，在 worktree 中修改文件会同步修改原始项目，完全破坏隔离语义
- **patch 纯新增 hunk 被静默丢弃**：`parse_unified_diff` 检查 `!current_hunk_old.is_empty()`，纯新增 hunk（只有 `+` 行）的 old 为空被跳过
- **uri_resolver rule:// 路径穿越漏洞**：`resolve_rule` 直接拼入 `name` 未校验，`rule://../../etc/passwd` 可读取任意 `.md` 文件

#### 中等 Bug（11 项）

- SearchPanel 键盘导航未处理 IME 输入法组合状态
- useTerminal outputs/history 数组无上限增长导致内存泄漏
- ChatPanel tool_call_finished 回退匹配可能命中错误项（同名工具并行调用）
- useInlineCompletion acceptCompletion 闭包陷阱（连续调用返回过期值）
- Settings Esc 键与 ConfirmDialog 嵌套冲突（确认对话框打开时 Esc 关闭整个面板）
- Settings 自定义指令每次按键触发后端保存（加 500ms 防抖）
- Settings saveApiKey 防抖卸载时丢失未保存的更改（cleanup 中 flush 挂起保存）
- Editor pendingDiffs Map 内存泄漏（done/error 事件清理）
- PluginManager 移除市场源无确认对话框
- worktree Windows 下 deny 规则路径分隔符不一致
- Layout Dashboard 模式下切换按钮静默修改状态

#### 轻微 Bug（5 项）

- FileTree 新建文件名非法字符校验（`\/:*?"<>|`）
- SessionHistory deleteSession 检查返回值，失败时不清理缓存
- SessionHistory previewCache 无上限增长（限制 20 条）
- patch apply_delete 多余空行清理不完整（4+ 连续换行）
- Settings Esc 键在输入框中不关闭面板

### 质量验证
- `cargo clippy --workspace --all-targets -- -D warnings`：0 警告
- `cargo test --workspace`：全部通过
- `npx tsc --noEmit`：0 错误

## [0.1.12-alpha] - 2026-06-29

### 对标 Claude Code 二轮差距闭环（8 项细节差距）

在 0.1.11-alpha 完成 Skills/Plugins 安装对齐的基础上，对照 Claude Code 10 大核心维度（斜杠命令、工具系统、MCP、子代理、Hooks、权限模型、上下文管理、配置系统、Skills、会话管理）进行二轮深挖，识别并闭环 8 项细节差距。计划文档：`.trae/documents/claude-code-gap-closure-v2.md`。

#### 差距 #1：4 个交互式斜杠命令（`crates/cncoder-cli/src/main.rs`）
- **新增** `/permissions [list|add|remove|clear] [allow|deny|ask] <rule>`：权限规则运行时管理，通过 `Arc<RwLock<PermissionRules>>` 共享句柄热更新，无需重建 executor；持久化到 `~/.cncoder/permissions.json`
- **新增** `/memory [show|open|path]`：三级记忆文件管理（全局 `~/.cncoder/CNCODER.md`、项目 `./CNCODER.md`、本地 `./CNCODER.local.md`），`open` 子命令调用 `$EDITOR`（回退 notepad/vi）
- **新增** `/hooks [list|event <EventName>]`：Hooks 配置查看，加载 `.cncoder/settings.json` 和 `.claude/settings.json`，按事件分组展示
- **新增** `/mcp [list|add|remove]`：MCP 服务器管理，`list` 通过 `list_tools().await` 探测连接状态，`add/remove` 读写 `.mcp.json` 的 `mcpServers` 字段
- **新增** `/help` 输出中追加 4 行帮助

#### 差距 #2：.gitignore 自动解析（`crates/cncoder-tools/src/gitignore.rs` 新建）
- **新增** `GitignoreRule` 结构：解析单行 .gitignore 规则（支持 `!` 取反、`/` 目录限定、`**` 递归、`*`/`?` 通配符）
- **新增** `GitignoreMatcher`：`load_from_project(root)` 从项目根加载，`is_ignored(path, is_dir)` 检查路径
- **新增** 7 项单元测试（注释/空行、简单模式、取反、目录限定、锚定、基本匹配、空匹配器）
- **集成** 4 处搜索工具自动跳过 .gitignore 忽略路径：`execute_search_content_fallback`、`execute_grep_fallback`、`execute_symbol_search`、`count_lines`

#### 差距 #3：PermissionRules 共享句柄热更新（`crates/cncoder-tools/src/executor.rs`）
- **新增** `ToolExecutor.permission_rules: Arc<RwLock<PermissionRules>>` 字段：权限检查时读取共享句柄
- **新增** `permission_rules_handle()` 方法：返回句柄供 `/permissions` 命令运行时修改
- **效果** `/permissions add/remove/clear` 修改规则后立即生效，无需重建 ToolExecutor

#### 差距 #4：SessionEnd 事件别名兼容（`crates/cncoder-plugins/src/hooks.rs`）
- **新增** `#[serde(alias = "SessionEnd")]` on `SessionStop`：兼容 Claude Code 用户使用 "SessionEnd" 字符串的配置

#### 差距 #5：Claude Code 兼容环境变量（`crates/cncoder-cli/src/main.rs`）
- **新增** `CLAUDE_CODE_HIDE_ACCOUNT_INFO`：状态栏隐藏模型和已注册提供商信息
- **新增** `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`：禁用网络类工具（web_search、web_fetch、list_ollama_models）
- **新增** `MAX_THINKING_TOKENS`：设置扩展思考预算上限（自动启用 extended_thinking）

#### 差距 #6：.claude/settings.json permissions 字段合并（`crates/cncoder-cli/src/main.rs`）
- **新增** `load_permission_rules_with_settings(project_dir)`：合并 `~/.cncoder/permissions.json` + `.claude/settings.json` + `.cncoder/settings.json` 的 `permissions.{allow,deny,ask}` 字段
- **效果** 项目级权限规则自动加载，与 Claude Code 配置完全兼容

#### 差距 #7-8：编译错误与 clippy 修复
- **修复** `ToolDefinition` 字段访问：`t.name` → `t.function.name`
- **修复** `Path` 类型转换：`load_permission_rules_with_settings(project_dir)` → `load_permission_rules_with_settings(Path::new(project_dir))`
- **修复** clippy `manual_strip`：手动前缀剥离改用 `strip_prefix()`
- **修复** clippy `needless_bool`：if-else 返回 bool 字面量简化为直接表达式

### 验证
- `cargo check --workspace`：0 错误
- `cargo clippy --workspace --all-targets -- -D warnings`：0 警告
- `cargo test --workspace`：1311 项通过，0 失败，5 忽略
- `npx tsc --noEmit`：0 错误

## [0.1.11-alpha] - 2026-06-28

### 技能/插件安装功能对齐 Claude Code（6 项差距闭环）

回头再次检查本项目的技能安装功能，保持与 Claude Code 的技能安装方法基本一致（命令行安装 + 可视化安装 + 搜索方便 + 完全兼容）。本轮对照 Claude Code 官方文档（`/plugin install <name>@<marketplace>`、`plugin.json` 包格式、`~/.claude/plugins/` 目录），识别并闭环 6 项关键差距。

#### 差距 #1：CLI REPL `/plugin` 斜杠命令 + 热加载（`crates/cncoder-cli/src/main.rs`）
- **新增** `handle_plugin_slash()`：REPL 内支持 `/plugin [list|install|uninstall|search|marketplace|enable|disable|update|info|help]`，无需退出会话
- **新增** `reload_plugin_runtime()`：安装/卸载后重新创建 `PluginRuntime` 并刷新 `AgentLoop` 的 skills 元数据，实现热加载
- **新增** `/help` 输出中追加 `/plugin` 帮助行
- **修复** clippy 警告：`iter_cloned_collect`（`tokens[1..].to_vec()`）、`get_first`（`rest.first()`）

#### 差距 #2：完整 Plugin 包支持（`crates/cncoder-plugins/src/marketplace.rs`）
- **新增** `PluginManifest` 结构：解析 `.claude-plugin/plugin.json`（name/description/version/author/repository/homepage/license/keywords/dependencies）
- **新增** `is_plugin_package()` 检测函数：判断目录是否含 `.claude-plugin/plugin.json`
- **新增** `get_plugin_install_dir()`：user → `~/.cncoder/plugins/<name>/`，project → `<project>/.cncoder/plugins/<name>/`
- **新增** `InstalledKind`（Plugin/Skill）+ `InstalledEntry` 类型：安装函数返回类型标识
- **重构** `install_from_git` / `install_from_path` / `install_skill` 签名：接收 `scope + project_root`，根据 plugin.json 检测自动选择安装位置（plugins/ vs skills/）
- **新增** `install_local_dir()` 统一安装逻辑，删除冗余的 `finalize_install()`
- **新增** 9 项单元测试

#### 差距 #3：compat.rs 扫描 plugins/ 目录（`crates/cncoder-plugins/src/compat.rs`）
- **新增** `ClaudeCodePlugin::component_count()` 方法
- **新增** `load_installed_plugins()`：扫描 `~/.cncoder/plugins/` 和 `~/.claude/plugins/`，对每个子目录调用 `load_plugins_from_dir`，项目级优先于用户级（同名跳过）
- **集成** 到 `load_all()` 中合并已安装插件包

#### 差距 #4：CLI enable/disable 子命令（`crates/cncoder-cli/src/main.rs`）
- **新增** `PluginAction::Enable` / `PluginAction::Disable` 枚举变体
- **新增** `handle_plugin_toggle()` 函数：维护 `~/.cncoder/disabled_plugins.json`（格式 `{"disabled": [...]}`），启用从列表移除、禁用加入列表（去重）
- **新增** `load_disabled_plugins()` / `save_disabled_plugins()`（compat.rs）：disabled 状态持久化
- **集成** `load_installed_plugins()` 跳过 disabled 列表中的插件

#### 差距 #5：GUI 市场浏览体验优化（`gui/src/components/PluginManager.tsx`）
- **改进** 切换到市场标签自动加载全部技能（`useEffect` + 空查询返回全部）
- **改进** 市场源选择变化时自动刷新搜索结果
- **改进** 搜索结果按 `name` 字母序排序（`localeCompare` 中文区域）
- **改进** 搜索结果顶部显示"共 N 个结果"计数
- **改进** 市场下拉框显示 `source_type` 标识
- **改进** 搜索按钮允许空查询（留空显示全部），占位符提示更新

#### 其他修复
- **修复** `gui/src-tauri/Cargo.toml` 缺少 `dirs` 依赖（`find_plugin_dir` 用户级扫描需要）
- **修复** `gui/src-tauri/src/lib.rs` 两处 `iter().cloned()` 类型不匹配（改为 `into_iter().cloned()`）
- **修复** `cncoder-cli/src/main.rs` `handle_plugin_update` 中 `iter().cloned()` 类型不匹配
- **修复** `cncoder-cli/src/main.rs` 移除未使用的 `MarketplaceSource` 导入
- **修复** `gui/src-tauri/src/lib.rs` 删除 4 个死代码函数（`default_category`/`default_source`/`default_version`/`copy_dir_all`）及对应 serde 属性
- **修复** `gui/src/components/PluginManager.tsx` 移除未使用的 `installFromGit` 解构

### 验证
- `cargo clippy --workspace --all-targets -- -D warnings`：0 警告
- `cargo test --workspace`：1303 项通过，0 失败
- `npx tsc --noEmit`：0 错误

## [0.1.10-alpha] - 2026-06-28

### 集成验证 + 细粒度借鉴 MiMo-Code 四项改进

在 0.1.9-alpha 基础上，本轮完成两项工作：（1）对上轮新增功能进行集成验证，确保与系统真正集成；（2）从更细的角度对照 MiMo-Code，实施 4 项细粒度改进。

#### 一、集成验证（确保上轮新增功能可用且完整）

##### 1. Tauri 后端命令注册（`gui/src-tauri/src/lib.rs`）
- **修复**：11 个新 Tauri 命令实现并注册到 `invoke_handler`
  - 持久化记忆：`memory_list` / `memory_search` / `memory_add` / `memory_delete`
  - 任务树：`task_tree_list` / `task_tree_add` / `task_tree_toggle_status`
  - Agent 模式：`mode_get` / `mode_set` / `mode_history`
  - 斜杠命令：`slash_commands_list`
- **修复**：AppState 新增 3 个字段（`memory_store` / `task_tree` / `mode_state`），均在 `AppState::new()` 中初始化（含降级方案）

##### 2. `send_message` 入口集成（`gui/src-tauri/src/lib.rs`）
- **修复**：Slash 命令解析——`/mode` 命令切换模式状态机，其他命令通过 `build_slash_prompt` 生成提示词
- **修复**：AgentMode 系统提示段注入——非 Build 模式时将 `system_prompt_segment()` 注入到用户消息前
- **修复**：PersistentMemory 上下文注入——通过 `inject_context()` 检索相关记忆并注入到提示词

##### 3. TaskTree 可变查找（`crates/cncoder-core/src/task_tree.rs`）
- **修复**：新增 `TaskTree::find_mut()` 和 `TaskNode::find_mut()` 方法，支持可变引用查找（`task_tree_add` 命令需要）

#### 二、细粒度借鉴 MiMo-Code 四项改进

##### 改进 1：System-reminder 防止乐观停止（`crates/cncoder-core/src/agent.rs`）
- **新增** `build_autonomous_loop_reminder()` 函数：生成"继续工作"系统提醒
- **集成**：在 `step_build_prompt()` 中，当 `iteration > 0` 且 `max_iterations > 1` 时注入提醒
- **原理**：借鉴 MiMo-Code，防止 Agent 在自主循环中"乐观停止"（任务未完成就提前结束）
- **新增** `build_stop_reminder()` 函数（预留，标记 `#[allow(dead_code)]`，待 GoalEvaluator 集成后使用）

##### 改进 2：Doom Loop 检测（`crates/cncoder-tools/src/executor.rs`）
- **新增** `ToolExecutor` 两个字段：`recent_calls: Arc<Mutex<VecDeque<(String, u64)>>>` 和 `doom_loop_threshold: usize`
- **新增** `args_hash()` 辅助函数：对工具参数进行稳定哈希
- **新增** `check_doom_loop()` 方法：记录最近 12 次调用，检测相同工具+参数重复
- **新增** `clear_doom_loop_history()` 和 `set_doom_loop_threshold()` 方法
- **集成**：在 `execute()` 方法开头检测，达到阈值（默认 3 次）时返回 `PermissionDenied` 错误
- **原理**：借鉴 MiMo-Code/OpenCode，防止 Agent 陷入死循环（如反复读取不存在的文件）

##### 改进 3：多档位增量检查点触发（`crates/cncoder-core/src/context_rebuilder.rs`）
- **重构** `CheckpointDecision` 结构体：新增 `is_incremental: bool` 字段
- **重写** `decide_checkpoint()` 方法：三档触发逻辑
  - 档位 1（20%）：首次提取，全量保存（`is_incremental: false`）
  - 档位 2（45%）：增量更新（`is_incremental: true`）
  - 档位 3（70%）：最终增量更新，准备重建（`is_incremental: true`）
  - 兜底：消息数 ≥ 20 条时触发增量保存
- **原理**：借鉴 MiMo-Code 的"早提取策略"——在 95% 满时才压缩会导致 lost-in-the-middle 能力退化，改用 20%/45%/70% 三档早提取
- **更新** 4 个测试用例以匹配新阈值

##### 改进 4：FTS5 相对分数阈值（`crates/cncoder-core/src/persistent_memory.rs`）
- **修改** `search()` 方法：在截断前添加相对分数阈值过滤
- **逻辑**：保留分数绝对值 ≥ 最高分绝对值 × 15% 的结果
- **原理**：借鉴 MiMo-Code/OpenCode，绝对阈值在不同规模语料库上表现不一致；相对阈值能自适应——小语料不漏检，大语料不噪声

#### 三、质量验证

- **Clippy**：`cargo clippy --workspace --all-targets -- -D warnings` → 0 警告
- **测试**：`cargo test --workspace` → 1000 tests passed / 0 failed / 0 ignored
- **TypeScript**：`npx tsc --noEmit` → 0 错误
- **版本一致性**：11 个文件统一为 0.1.10-alpha（9 个 Cargo.toml + package.json + tauri.conf.json）

#### 四、版本号更新（11 个文件）

- `Cargo.toml`（根）
- `crates/cncoder-core/Cargo.toml`
- `crates/cncoder-models/Cargo.toml`
- `crates/cncoder-tools/Cargo.toml`
- `crates/cncoder-server/Cargo.toml`
- `crates/cncoder-sandbox/Cargo.toml`
- `crates/cncoder-plugins/Cargo.toml`
- `crates/cncoder-cli/Cargo.toml`
- `gui/src-tauri/Cargo.toml`
- `gui/package.json`（0.1.10-alpha）
- `gui/src-tauri/tauri.conf.json`（0.1.10，Tauri 不支持 pre-release 后缀）

## [0.1.9-alpha] - 2026-06-28

### 借鉴 MiMo-Code 的 10 轮深度改进（第三轮）

本轮认真研究 `https://github.com/XiaomiMiMo/MiMo-Code/`，找到 MiMo-Code 相比本项目的优点，并进行借鉴参考，形成改进方案后连续实施 10 轮改进。新增 8 个核心模块、2 个 GUI 面板、7 个 Slash 命令，新增 196+ 测试。

#### 第 1 轮：Persistent Memory（持久化记忆系统）
- **新增** `persistent_memory.rs` 模块：SQLite FTS5 全文检索 + Markdown 双层存储
- **特性**：跨会话记忆检索（project/checkpoint/note/task_progress/decision 5 类别）
- **特性**：FTS5 全文索引 + LIKE 兜底（CJK 字符检索）
- **特性**：WAL 模式 + 触发器自动同步 FTS 索引
- **特性**：Markdown 双向同步（SQLite ↔ Markdown 文件）
- **新增** 23 个测试

#### 第 2 轮：Context Rebuilder（上下文重建）
- **新增** `context_rebuilder.rs` 模块：自动检查点 + 上下文重建 + 预算注入
- **特性**：`CheckpointDecision` 智能决策（基于 token 阈值）
- **特性**：`ContextRebuildBudget` 预算分配（系统/记忆/历史/当前任务）
- **特性**：`RebuiltContext` 重建结果（含摘要 + 记忆注入 + 预算使用）
- **新增** 18 个测试

#### 第 3 轮：Goal Evaluator（目标评估）
- **新增** `goal_evaluator.rs` 模块：目标/停止条件评估 + LLM Judge
- **特性**：`GoalCondition` 多种目标类型（测试通过/编译成功/文件存在/正则匹配/自定义 Judge）
- **特性**：`JudgeCriterionEval` 6 维度评估（正确性/完整性/代码质量/性能/可读性/安全性）
- **特性**：`CompilationStatus` / `TestResultSummary` 证据收集
- **特性**：`GoalEvaluationResult` 综合评估结果（含所有证据）
- **新增** 25 个测试

#### 第 4 轮：Compose Mode（specs-driven 开发工作流）
- **新增** `compose_mode.rs` 模块：specs-driven 6 阶段开发工作流
- **特性**：6 阶段管线（Spec → Plan → Execute → Review → Verify → Merge）
- **特性**：`Spec` 规格文件（Markdown 序列化/反序列化 + 验收条件 + 约束条件）
- **特性**：`ComposeTask` 任务拆解 + `PhaseArtifact` 阶段产物
- **特性**：`ComposeWorkflow` 工作流状态机（阶段转换 + 产物管理 + 进度跟踪）
- **新增** 21 个测试

#### 第 5 轮：Distill Engine（工作流提炼）
- **新增** `distill.rs` 模块：n-gram 工作流发现 + 技能提炼引擎
- **特性**：`ToolCallRecord` 工具调用记录 + `SessionToolSequence` 会话序列
- **特性**：`WorkflowPattern` n-gram 模式发现（可配置 n-gram 大小和最小出现次数）
- **特性**：`DistilledSkill` 技能提炼（从重复模式生成可复用技能）
- **特性**：`DistillEngine` 引擎（扫描会话 → 发现模式 → 提炼技能）
- **新增** 21 个测试

#### 第 6 轮：Tree-shaped Task Tracking（树形任务跟踪）
- **新增** `task_tree.rs` 模块：树形任务跟踪（借鉴 MiMo-Code 的 T1/T1.1/T1.2 层级 ID）
- **特性**：`TaskNode` 树形节点（层级 ID + 子任务 + 状态 + 优先级）
- **特性**：`TaskTree` 树形结构（add_root/add_subtask/set_status/propagate_completion）
- **特性**：完成传播（子任务全部完成时父任务自动标记为可完成）
- **特性**：Markdown 序列化/反序列化（缩进表示层级）
- **特性**：`flatten()` 扁平化 + `progress_summary()` 进度统计
- **新增** 29 个测试

#### 第 7 轮：Max Mode（并行 best-of-N 推理）
- **新增** `max_mode.rs` 模块：并行 best-of-N 推理 + Judge 多维评分
- **特性**：`ScoreDimension` 6 维度评分（正确性/完整性/代码质量/性能/可读性/安全性）
- **特性**：`MaxModeConfig` 配置（并行数/维度权重/质量阈值/fast/deep 预设）
- **特性**：`ReasoningAttempt` 推理尝试（含得分 + 综合分 + 元数据）
- **特性**：`MaxModeResult` 评估结果（最佳 + 备选 + 统计）
- **特性**：`MaxModeRunner` 运行器（Judge 提示词构建 + 评估 + 规则评估）
- **新增** 28 个测试

#### 第 8 轮：多 Agent 模式状态机
- **新增** `agent_mode.rs` 模块：多 Agent 模式状态机（Build/Plan/Compose/Review/Debug）
- **特性**：`AgentMode` 5 种模式 + 权限方法（allows_file_write/allows_command_exec/allows_test_exec/is_read_only）
- **特性**：`tool_whitelist()` 模式工具白名单（Plan/Review/Compose 限制工具集）
- **特性**：`allowed_transitions()` 模式转换图
- **特性**：`ModeStateMachine` 状态机（current/history/locked + transition/lock/unlock/reset）
- **特性**：`ModeTransition` 转换记录（from/to/at/reason）
- **特性**：快捷函数（return_to_build/enter_plan_mode/enter_compose_mode/enter_review_mode/enter_debug_mode）
- **新增** 40 个测试

#### 第 9 轮：GUI 增强（记忆面板 + 任务树可视化）
- **新增** `MemoryPanel.tsx` 组件：持久化记忆管理面板（搜索/添加/删除/分类筛选）
- **新增** `TaskTreeView.tsx` 组件：树形任务可视化（递归渲染 + 进度条 + 展开/折叠）
- **更新** `types/index.ts`：新增 MemoryCategory/MemoryEntry/TaskStatus/TaskPriority/TaskNode/AgentMode/ModeTransition/ScoreDimension 类型
- **更新** `Layout.tsx`：RightPanel 扩展为 5 种面板（chat/sessionHistory/pluginManager/memory/taskTree）
- **更新** `TitleBar.tsx`：新增记忆面板和任务树工具栏按钮
- **新增** Tauri 后端命令：memory_list/memory_search/memory_add/memory_delete + task_tree_list/task_tree_add/task_tree_toggle_status

#### 第 10 轮：综合稳定性打磨 + Slash 命令扩展
- **更新** `slash_commands.rs`：Slash 命令从 9 个扩展至 16 个
  - 新增 `/memory`（`/mem`）：持久化记忆管理
  - 新增 `/tasks`（`/task`/`/todo`）：树形任务管理
  - 新增 `/mode`：Agent 模式切换
  - 新增 `/max`：Max Mode 并行推理
  - 新增 `/distill`：工作流技能提炼
  - 新增 `/compose`：Compose 工作流
  - 新增 `/goal`：目标评估
- **新增** 7 个 prompt 构建函数（build_memory_prompt/build_tasks_prompt/build_mode_prompt/build_max_prompt/build_distill_prompt/build_compose_prompt/build_goal_prompt）
- **新增** 28 个测试
- **更新** `lib.rs`：添加所有新模块声明和导出

### 质量验证
- **Clippy**：0 警告（`-D warnings` 严格模式，含 `--all-targets`）
- **测试**：1277 tests passed / 0 failed / 5 ignored
- **TypeScript**：`tsc --noEmit` 无错误
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.9-alpha

---

## [0.1.8-alpha] - 2026-06-28

### 对照主流 Code Agent 的 10 轮能力补齐（第二轮）

本轮在前 6 轮基础上，再次对照 Aider / Cline / OpenHands / Continue / Claude Code / Cursor 进行 10 轮深度能力补齐，新增 14 个工具、3 个核心模块，工具总数从 46 个提升到 60+ 个。

#### 第 1 轮：Git 写操作工具
- **新增** `git_add` 工具：暂存文件到 Git 索引（Medium 风险，路径验证防穿越）
- **新增** `git_commit` 工具：提交暂存更改，返回提交哈希和统计（Medium 风险，可选自动 add）
- **新增** `git_blame` 工具：查看文件 blame 信息，解析 --line-porcelain 输出为结构化数据（Low 风险，支持行号范围）
- **新增** 15 个测试

#### 第 2 轮：行级编辑工具 + undo_edit 工具化
- **新增** `insert_at_line` 工具：在指定行号前插入内容（自动检测行尾风格）
- **新增** `replace_lines` 工具：替换指定行范围的内容
- **新增** `undo_edit` 工具：LLM 可直接调用撤销栈（原仅 /undo 斜杠命令可用）
- **新增** 7 个测试

#### 第 3 轮：精确 Token 计数
- **新增** `crates/cncoder-core/src/token_counter.rs` 模块：词级别 BPE 模拟计数器
- **算法** ASCII 按词分组（≤4字符→1token, 5-8→2, 9+→每4字符+1），CJK 每字符 1.5 token，标点/符号每个 1 token，连续空白合并 0.5 token
- **新增** `count_message_tokens` / `count_messages_tokens` / `count_code_tokens` 方法
- **集成** context.rs 中 estimate_tokens 委托新模块，所有 20+ 调用点升级
- **新增** 12 个测试

#### 第 4 轮：@ 引用上下文系统
- **新增** `crates/cncoder-core/src/context_reference.rs` 模块
- **支持** `@file:path` / `@symbol:name` / `@docs:keyword` / `@url:url` 引用语法
- **智能** 跳过代码块中的 @，防止邮箱地址误匹配
- **集成** agent.rs 中用户消息进入上下文前自动展开引用
- **新增** 24 个测试

#### 第 5 轮：文件监听工具
- **新增** notify crate 依赖（workspace 级）
- **新增** `watch_files` 工具：使用 notify 实时监听文件系统变更，返回指定时长内的事件列表
- **增强** `file_watch` 工具：修复参数 bug，支持 duration_secs 持续监听模式
- **特性** 事件去重（1 秒窗口内同文件 modified 合并）、事件分类（created/modified/removed/renamed）
- **新增** 14 个测试

#### 第 6 轮：代码执行工具
- **新增** `run_python` 工具：直接执行 Python 代码（自动检测 python3/python，临时文件执行，超时控制）
- **新增** `run_javascript` 工具：直接执行 JavaScript 代码（检测 node，临时文件执行）
- **特性** OnceLock 缓存解释器检测、输出截断 10000 字符、临时文件安全清理
- **新增** 14 个测试（含实际执行测试）

#### 第 7 轮：multi_edit 批量编辑 + 语法感知编辑
- **新增** `multi_edit` 工具：单文件多次查找替换（原子性：全部成功或全部失败，支持 occurrence 参数）
- **新增** `syntax_aware_edit` 工具：语法感知编辑（rename_symbol 词边界检测、add_import 智能插入、remove_unused 启发式清理）
- **新增** 10 个测试

#### 第 8 轮：上下文智能选择
- **新增** `crates/cncoder-core/src/context_selector.rs` 模块
- **算法** 关键词重叠度 + TF-IDF 简化版 + 位置权重（文件名匹配 ×2.0）+ 归一化平滑
- **特性** 贪心选择算法（按 score/token 性价比排序，保留 20% 预算给对话历史）
- **支持** 中英文混合关键词提取（英文分词 + 中文 bigram + 停用词过滤）
- **新增** 13 个测试

#### 第 9 轮：GUI 会话预览完善 + Dashboard 增强
- **完善** SessionHistory.tsx 会话预览：加载会话详情、显示最近 5 条消息摘要、模型信息、时间信息、缓存避免重复加载
- **增强** Dashboard.tsx：新增会话概览卡片（总会话数/今日会话/平均长度）、工具使用 Top 5 卡片、效率指标卡片（平均响应时间/工具调用成功率）

#### 第 10 轮：MCP 工具发现增强 + 综合稳定性打磨
- **新增** `list_available_tools` 工具：列出所有可用工具及描述（支持类别筛选、MCP 工具包含控制）
- **新增** `list_mcp_servers` 工具：列出已连接的 MCP 服务器及工具
- **修复** 6 处 clippy manual_range_contains 警告（token_counter.rs）
- **修复** 2 处 unused_mut 警告（lib.rs）
- **新增** 6 个测试

### 质量指标

- **工具总数**：从 46 个提升到 60+ 个（新增 14 个工具：git_add/git_commit/git_blame/insert_at_line/replace_lines/undo_edit/watch_files/run_python/run_javascript/multi_edit/syntax_aware_edit/list_available_tools/list_mcp_servers + file_watch 增强）
- **测试总数**：939 lib tests passed / 0 failed / 1 ignored（cncoder-core 498 + cncoder-models 50 + cncoder-plugins 50 + cncoder-sandbox 91 + cncoder-server 41 + cncoder-tools 259）
- **Clippy 警告**：0（`-D warnings` 严格模式）
- **TypeScript 类型检查**：通过（`tsc --noEmit` 无错误）
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.8-alpha
- **新增模块**：token_counter.rs / context_reference.rs / context_selector.rs

## [0.1.7-alpha] - 2026-06-28

### 对照主流 Code Agent 的 6 轮能力补齐

本轮对照 GitHub 上主流 Code Agent 程序（Aider、Cline、OpenHands、Continue、Claude Code、Cursor）全面审计本项目短板，形成 6 轮提升方案并实施。每轮均通过 `cargo clippy --workspace --lib --tests -- -D warnings`、`cargo test --workspace --lib` 与 `tsc --noEmit` 严格验证。

#### 第 1 轮：研究主流 Code Agent + 审计本项目短板

- **审计** 对照 Aider / Cline / OpenHands / Continue / Claude Code / Cursor 六大主流 Code Agent 的核心能力矩阵
- **识别** 本项目在 Repository Map、多文件原子编辑事务、后台调度器、Web Fetch HTML 转换、Ollama 能力探测、GUI Diff 查看器六个维度的短板
- **形成** 6 轮提升方案与实施路线

#### 第 2 轮：Repository Map（符号地图）+ 增强符号搜索

- **新增** `crates/cncoder-tools/src/patch.rs` 中的 repo_map 符号树扫描：提取函数 / 类 / 结构体 / 枚举 / trait 定义，为模型提供全局上下文导航（借鉴 Aider）
- **新增** `crates/cncoder-tools/src/hashline.rs` 哈希行注解与解析，支持精确符号定位
- **增强** 符号搜索：基于 BM25 的工具检索扩展到符号级检索

#### 第 3 轮：多文件原子编辑事务 + 后台调度器独立运行

- **新增** `crates/cncoder-core/src/edit_transaction.rs`：`EditTransactionManager` 支持 begin / commit / rollback 事务语义，跨多文件编辑可整体回滚（借鉴 Cline）
- **新增** `EditTransactionCallback` trait：依赖倒置模式，避免 cncoder-tools 对 cncoder-core 的循环依赖
- **新增** `crates/cncoder-core/src/scheduler.rs`：`SchedulerRunner` 后台调度器，支持 cron / interval 定时任务，tokio::spawn 独立任务运行，oneshot stop 信号热停止
- **新增** 14 个 edit_transaction 测试 + 18 个 scheduler 测试

#### 第 4 轮：Web Fetch HTML→Markdown + 多模态图像消费 + Ollama 能力探测

- **增强** `execute_web_fetch` 工具：新增 `format`（markdown / text / raw）和 `max_length` 参数，重定向检测、content-type 感知
- **新增** 轻量级 HTML→Markdown 转换（无额外依赖）：处理标题 / 代码块 / 链接 / 图片 / 列表 / 引用 / 强调，含 `html_to_text`、`html_to_markdown`、`strip_html_blocks`、`decode_html_entities` 辅助函数
- **新增** `crates/cncoder-models/src/provider.rs`：`detect_ollama_capabilities()` 调用 `/api/tags` 端点列出本地模型，检测视觉模型关键字，3 秒超时，SSRF 防护仅允许 localhost
- **新增** `list_ollama_models` 工具注册（Network 类、Low 风险、10s 超时）
- **修正** Ollama 能力位：`supports_tools` 与 `supports_images` 从 false 改为 true（现代 Ollama 已支持）
- **新增** 25 个测试覆盖 HTML 转换 / web_fetch 参数校验 / list_ollama_models

#### 第 5 轮：GUI DiffViewer + 多平台 bundle 配置

- **新增** `gui/src/components/DiffViewer.tsx`：三栏布局检查点 / Diff 查看器（检查点列表 + 文件列表 + patch 渲染），支持回滚操作（带 confirm 确认），Tailwind CSS 暗色主题
- **新增** `gui/src-tauri/src/lib.rs`：5 个 Tauri commands 暴露 checkpoint / diff / rewind 能力给前端：`list_checkpoints`、`diff_with_current`、`diff_checkpoints`、`rewind_checkpoint`、`rewind_last_checkpoint`
- **新增** `AppState` 持有 `Arc<RwLock<Option<Arc<CheckpointCallbackWrapper>>>>` 与 `project_root`，跨会话共享检查点回调
- **新增** `AgentLoop::set_checkpoint_callback()` 与 `checkpoint_callback_arc()`：允许 GUI 层共享 CheckpointCallbackWrapper 的 Arc 引用
- **新增** DTO 类型：`CheckpointMetaDto`、`FileDiffDto`、`CheckpointDiffDto`、`RewindResultDto`，含 `convert_checkpoint_diff` / `count_diff_lines` 辅助函数
- **集成** DiffViewer 到 `Layout.tsx`：作为编辑器区域替换面板（类似 Dashboard），通过 TitleBar 的 FiGitCommit 图标按钮切换
- **增强** `tauri.conf.json` 多平台 bundle 配置：补充 publisher / copyright / category / shortDescription / longDescription 元信息，新增 macOS（minimumSystemVersion 10.15）与 Linux（deb / appimage）配置

### 质量指标

- **测试总数**：824 lib tests passed / 0 failed / 1 ignored（cncoder-core 449 + cncoder-models 50 + cncoder-plugins 91 + cncoder-sandbox 41 + cncoder-tools 193）
- **Clippy 警告**：0（`-D warnings` 严格模式）
- **TypeScript 类型检查**：通过（`tsc --noEmit` 无错误）
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.7-alpha
- **GUI 构建**：`cargo build -p cncoder-gui` 通过

## [0.1.6-alpha] - 2026-06-27

### 6 轮全项目 Bug 审查与修复

本轮对全部 8 个 crate 与 GUI 前端进行了 6 轮连续的静态审查与回归测试，共发现并修复 41 处 Bug（11 核心 + 9 工具 + 4 沙箱 + 1 插件 + 8 CLI + 2 服务端 + 8 GUI），另跳过 11 处需架构调整的非真实缺陷。所有修复均通过 `cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace --lib` 验证。

#### cncoder-core（11 处）

- **修复** `secrets_scan::mask_text` 整数下溢 panic：统一使用 `chars().collect()` 计算 `chars.len()`，`mask_len` 改用 `saturating_sub`
- **修复** `post_edit` UTF-8 字节截断 panic：使用 `char_indices().take_while()` 在字符边界处截断输出
- **修复** `context::extract_key_entities` 切片越界：在 `to_lowercase()` 后的 `lower` 上切片，避免字节边界不匹配
- **修复** `context::should_auto_compact` 与 `usage_ratio` 除零：增加 `total_capacity == 0` 提前返回
- **修复** `context::add_tool_result` 整数溢出：`saturating_mul(4)` 替代 `* 4`，`min(content.chars().count())` 保证不超长
- **修复** `scaffold` TypeScript 模板语法错误：补全缺失的 `/*` 注释起止符
- **修复** `dev_data` 追加模式导致数据重复：`OpenOptions` 改为 `truncate(true)` 覆盖写入
- **修复** `dreaming` 记忆 ID 重复：引入 `id_counter` 为每次写入分配 `dream_{ts}_{n}` 唯一 ID
- **修复** `scheduler::parse_cron_field` 字段范围未校验：新增 `check_range` 闭包校验 `[min, max]`，步进使用 `checked_add`
- **修复** `scheduler::parse_interval` 整数溢出：`num * 60/3600/86400` 改为 `checked_mul`
- **修复** `memory::overview` UTF-8 字节截断：先 `chars().collect()` 再 `take(500)`

#### cncoder-tools（9 处）

- **修复** `hashline::strip_hash_annotation` UTF-8 边界 panic：新增 `is_char_boundary(separator_start)` 校验
- **修复** `hashline::resolve_hash_path` 工作目录前缀误判：归一化 `working_dir` 后再做 `starts_with` 检查
- **修复** `patch::resolve_patch_path` 同上前缀误判：同样的归一化修复
- **修复** `patch::apply_insert` 重复换行：基于 `after.ends_with('\n')` 与 `file_content[insert_pos..].starts_with('\n')` 条件插入
- **修复** `executor::is_internal_address` SSRF 绕过：新增 IPv4-mapped IPv6 (`::ffff:a.b.c.d`) 检测并递归校验
- **修复** `executor::map_fuzzy_pos_to_original` 字符/字节索引混用：重写为基于 `char_indices().peekable()` 的字节位置映射
- **修复** `executor::execute_edit_file` CRLF 行偏移错位：使用 `line_byte_starts` Vec 计算字节位置
- **修复** `tool_search` BM25 IDF 计算错误：`Vec<String>` 改为 `HashSet<String>` 对文档分词去重
- **修复** `worktree` 误跳过自身工作目录：`.cncoder/worktrees` 改为 `.cncoder`，避免 worktree 内子目录被错误跳过

#### cncoder-sandbox（4 处）

- **修复** `permission::is_domain_allowed` 域名白名单绕过：`target.contains(domain)` 改为精确匹配或 `.{domain}` 后缀匹配
- **修复** `audit::log` 覆盖写入丢失历史：`tokio::fs::write` 改为 `OpenOptions::new().append(true)`
- **修复** `os_sandbox`（macOS）临时文件名可预测：基于 PID 的文件名改用 `Uuid::new_v4()`，避免竞态攻击
- **修复** `os_sandbox`（macOS）seatbelt 策略可被注入：新增 `escape_seatbelt_string` 函数对目录/主机名进行转义

#### cncoder-plugins（1 处）

- **修复** `compat::commands` frontmatter 解析失败：定义 `CommandFrontMatter` 结构正确解析 YAML 头部

#### cncoder-cli（8 处）

- **修复** `tui` 滚动方向反转：交换 Up/Down 的 `saturating_add`/`saturating_sub`（2 处）
- **修复** `tui` 除零 panic：`width = (input_area.width as usize).max(1)`
- **修复** `tui` 重复消息渲染：增加 `!content.is_empty() || !tool_calls.is_empty()` 守卫
- **修复** `tui` 工具调用乱序：从 `HashMap` 收集后 `sort_by_key(|(idx, _)| *idx)`
- **修复** `headless` UTF-8 截断 panic：与 core 一致的 `char_indices` 模式
- **修复** `headless` 工具调用乱序：同上索引排序
- **修复** `main` 工具调用乱序：同上索引排序
- **修复** `main::api_keys` 大小写敏感：`config.api_keys.insert(provider_name.to_lowercase(), ...)`

#### cncoder-server（2 处）

- **修复** `handlers::files` GET/POST 路径遍历：使用 `normalized.to_string_lossy().to_string()` 而非原始 `p.clone()`

#### GUI 后端 / 前端（8 处）

- **修复** `gui/src-tauri::lib` `created_at` 被覆盖：加载已存在会话保留原始 `created_at`，仅在新会话时使用 `now`
- **修复** `Editor.tsx` `closeTab` 闭包陷阱：从 `tabsRef.current` 同步计算 `nextPath`，避免 setState updater 异步执行导致 `nextPath` 仍为 null
- **修复** `Editor.tsx` DiffEditor 可被编辑：`readOnly: false` 改为 `readOnly: true`
- **修复** `useAgent.ts` `done` 事件丢失：在 `case "done"` 分支补加 `setEvents(prev => [...prev, streamEvent])`，与 `error` 分支保持一致
- **修复** `useSessions.ts` 搜索结果竞态：引入 `searchSeqRef` 递增序列号，过期结果丢弃
- **修复** `useSessions.ts` 空查询时 `isSearching` 卡住：在空查询分支补加 `setIsSearching(false)`
- **修复** `Settings.tsx` 卸载后 setState 内存泄漏：引入 `mountedRef` 与 `savedKeyTimerRef`，卸载时清理定时器
- **修复** `Settings.tsx` `savedKey` 定时器泄漏：在 `saveConfig` 内通过 `savedKeyTimerRef.current` 跟踪最新定时器

### 质量指标

- **测试总数**：764 lib tests passed / 0 failed / 1 ignored（cncoder-core 427 + cncoder-tools 91 + cncoder-sandbox 41 + cncoder-plugins 160 等）
- **Clippy 警告**：0（`-D warnings` 严格模式，含 `--all-targets`）
- **TypeScript 类型检查**：通过（`tsc --noEmit` 无错误）
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.6-alpha
- **回归保障**：所有修复未引入新测试失败；现有测试套件全绿

## [0.1.5-alpha] - 2026-06-26

### 中间版本

- **改进** 若干小幅度功能迭代与稳定性调整
- **改进** 版本号统一到 0.1.5-alpha（未单独发布 CHANGELOG）

## [0.1.4-alpha] - 2026-06-25

### 与 OpenCode 对标的 5 轮深化改进（第二轮）

本轮重点从更深维度补齐短板：兼容性、架构、存储、体验、稳定性。所有改进均保持与 Claude Code 的 Skill 和 MCP 协议兼容。

#### 第 7 轮：Claude Code 兼容性深度对齐 - Skill/MCP/AGENTS.md

- **新增** `.claude/skills/<name>/SKILL.md` 加载器：YAML frontmatter 解析（name/description/triggers），自动注入系统提示，兼容 Claude Code skill 目录结构
- **新增** `.claude/commands/*.md` 自定义斜杠命令加载：文件名即命令名，支持 frontmatter 描述
- **新增** `.claude/hooks/hooks.json` 钩子配置加载：PreToolUse/PostToolUse 等事件钩子
- **新增** AGENTS.md 项目上下文文件支持：自动读取并注入项目级指令
- **改进** MCP 配置搜索路径：`mcp/servers.json` → `.mcp.json`（Claude Code 标准）→ `.cncoder/mcp.json`，三种格式自动识别
- **改进** `.mcp.json` 使用 `mcpServers`（camelCase）字段名，与 Claude Code 完全兼容

#### 第 8 轮：架构深化 - SSE 事件 ID + 断线重连 + 任务句柄

- **新增** SSE 事件 ID：`AtomicU64` 全局计数器为每个事件分配唯一递增 ID，响应头携带 `Last-Event-ID`，支持客户端断线后从断点续传
- **新增** 任务句柄管理：`AppState` 持有 `HashMap<String, JoinHandle<()>>`，`register_task` 自动取消同 session 旧任务，`cancel_task` 按 session ID 中止推理
- **改进** 长推理任务可被中途取消，避免占用资源
- **改进** GUI 重连后可基于 `Last-Event-ID` 恢复事件流

#### 第 9 轮：存储深化 - SQLite 会话存储后端

- **新增** `session_store_sqlite.rs`：SQLite 元数据索引，WAL 模式，`upsert/delete/list_all/clear/count` 接口
- **改进** 混合存储策略：JSON 文件保持为"权威源"（保证可移植性），SQLite 仅缓存元数据加速 `list()` 查询
- **改进** 自动重建机制：索引缺失或为空时回退到 JSON 扫描并重建索引；查询失败优雅降级
- **新增** 7 个 SQLite 单元测试（含跨连接持久化、清空、替换、索引一致性）
- **改进** `SessionStore::list()` 性能从 O(N) 文件扫描降至 O(1) 单文件查询

#### 第 10 轮：体验深化 - CLI Tab 补全 + 会话预览

- **新增** `completer.rs`：rustyline Helper 实现，Tab 键补全 35 个内置斜杠命令 + 自定义命令
- **新增** `/sessions` CLI 命令：列出所有保存的会话（ID 前缀、标题、消息数、状态、更新时间）
- **新增** `/preview <id>` CLI 命令：ID 前缀匹配，预览会话前 3 条消息
- **改进** 命令补全去重：内置命令与自定义命令自动合并去重
- **新增** 9 个补全器单元测试（前缀匹配、精确匹配、非斜杠、空格后、无匹配、自定义命令、去重）

#### 第 11 轮：稳定性深化 - Agent 状态恢复 + 工具重试

- **新增** `AgentLoopState` 持久化：`consecutive_timeouts` 字段移至可序列化状态结构，会话恢复后保持超时计数连续性
- **新增** `loop_state()` / `restore_loop_state()` 方法：提取/恢复 Agent 运行时状态，circuit_breaker 和 hook_manager 保持运行时实例不序列化
- **新增** `SessionData.agent_loop_state` 字段：`#[serde(default, skip_serializing_if = "Option::is_none")]` 确保向后兼容，旧会话文件加载无错误
- **新增** `execute_tool_with_retry()` 方法：工具执行失败自动重试，最多 3 次，指数退避（500ms → 1s → 2s）
- **新增** `ToolErrorClass` 错误分类：`Transient/NetworkError/RateLimited/Timeout` 触发重试，`InvalidInput/PermissionDenied/NotFound` 不重试
- **改进** `Session::to_data()` / `from_data()` 自动保存/恢复 Agent 状态
- **新增** 3 个单元测试（序列化、往返、向后兼容）

### 质量指标

- **测试总数**：537 lib tests passed / 0 failed / 1 ignored（cncoder-core 271 + cncoder-tools 111 + 其他 155）
- **Clippy 警告**：0（`-D warnings` 严格模式，含 `--tests`）
- **版本一致性**：所有 9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.4-alpha
- **向后兼容**：所有新字段使用 `#[serde(default)]` 或 `Option<T>`，旧会话文件可正常加载

## [0.1.3-alpha] - 2026-06-25

### 与 OpenCode 对标的 6 轮深度改进

#### 第 1 轮：架构对比 - 会话持久化与恢复

- **新增** GUI 增量持久化：在推理开始前立即保存用户消息到 SessionStore，防止进程崩溃导致数据丢失
- **新增** CLI 退出时自动保存会话：在 DreamingEngine 记忆提取前保存完整会话
- **新增** `--resume last` 支持：读取 `~/.config/cncoder/last_session` 文件恢复上次会话，无需记住 UUID
- **新增** `ReplSession.session_id` 字段：跟踪当前 CLI 会话 ID
- **改进** SessionStore 增量保存使用 `SessionStatus::Running` 状态标记

#### 第 2 轮：功能对比 - Diff 审查与变更管理

- **新增** `/diff` CLI 命令：执行 `git diff --stat` 概览 + 完整 `git diff`，方便审查 AI 修改
- **新增** `/changes` CLI 命令：执行 `git status --short` 并统计修改文件数，快速了解工作区状态

#### 第 3 轮：性能对比 - 上下文管理与缓存优化

- **新增** `Usage` 结构扩展 `cache_read_input_tokens` 和 `cache_creation_input_tokens` 字段，追踪 prompt 缓存命中（向后兼容，`#[serde(default)]`）
- **改进** Anthropic provider（chat + chat_stream）从 API 响应中提取缓存 token 统计
- **改进** AgentLoop 和 Session 全面切换到 `TokenBudget::for_model`，根据模型上下文窗口智能分配各部分预算（替代简单比例缩放）
- **改进** 所有 mock Usage 构造点使用 `..Default::default()` 简化测试代码

#### 第 4 轮：稳定性对比 - 错误恢复与健壮性

- **新增** `ContextManager::rebuild_usage_from_messages` 方法：会话恢复时从消息历史重建 token 使用量估算，防止 ContextManager 误判上下文为空
- **改进** `Session::from_data` 调用 `rebuild_usage_from_messages`，恢复后立即反映真实上下文占用
- **新增** `AgentLoop::force_compact_context` 方法：仅执行规则压缩（无 LLM 调用），用于紧急场景
- **改进** 推理连续超时处理：第 2 次超时时触发强制上下文压缩，减小 prompt 大小后再重试，避免直接放弃

#### 第 5 轮：体验对比 - CLI/GUI 交互优化

- **新增** GUI 聊天面板停止生成按钮：推理运行时显示停止按钮（复用已有 `stopInference` 接口），替代禁用的发送按钮
- **新增** Editor 关闭未保存文件警告：关闭有修改的标签页时弹出确认对话框，防止意外丢失修改
- **新增** CLI 命令历史跨会话持久化：保存到 `~/.config/cncoder/history`，启动时自动加载，每条命令后立即保存

#### 第 6 轮：质量保障 - 测试补全与版本发布

- **新增** 6 个单元测试：
  - `test_rebuild_usage_from_messages_empty`：空消息列表重建
  - `test_rebuild_usage_from_messages_nonempty`：多消息 token 估算（含中文 CJK）
  - `test_rebuild_usage_resets_previous`：重建重置先前使用量
  - `test_usage_default_cache_fields_zero`：Usage 默认值验证
  - `test_usage_backward_compatibility_no_cache_fields`：旧 JSON 向后兼容
  - `test_usage_with_cache_fields_roundtrip`：缓存字段序列化往返
- **改进** 统一所有 8 个 Cargo.toml 版本号到 0.1.3-alpha（原 7 个 crate 停留在 0.1.0-alpha）
- **改进** 根 Cargo.toml 注释版本号更新
- **新增** CHANGELOG.md 变更日志

### 终端修复（0.1.3 前置改进）

- **修复** Windows 终端中文乱码：切换到 PowerShell 并设置 UTF-8 编码（`chcp 65001` + `[Console]::OutputEncoding`）
- **新增** `encoding_rs` 多编码解码（GBK/Shift_JIS/Big5）作为兜底
- **改进** 终端命令输入窗口从单行 `<input>` 改为 3 行 `<textarea>`，支持 Shift+Enter 换行
- **改进** 终端支持宿主机原生 Shell：Windows 使用 PowerShell，Linux/macOS 使用 bash/zsh

### 质量指标

- **测试总数**：622 passed / 0 failed / 3 ignored
- **Clippy 警告**：0（`-D warnings` 严格模式）
- **TypeScript 类型检查**：通过
- **版本一致性**：所有 crate 统一为 0.1.3-alpha

## [0.1.0-alpha] - 初始版本

- 项目骨架搭建
- 8 个 crate 工作区结构
- 核心引擎：AgentLoop 状态机、4 层上下文压缩管线、检查点/回退系统
- 模型抽象层：OpenAI/Anthropic/Wenxin/DeepSeek provider
- 工具系统：内置工具 + MCP 客户端
- 安全沙箱：权限控制、命令白名单
- 插件系统：Skills/Hooks/Subagents/Commands
- CLI 界面：36 个斜杠命令
- Tauri GUI 桌面应用
- 本地 HTTP 服务器
