# CnCoder

> 🚀 **CnCoder** - 中国人的编码神器
>
> AI 开发框架，支持 GUI 和 CLI 双界面，完全兼容 Claude Code 插件生态与 MCP 协议。

## 项目状态

🟡 **Alpha** | 版本 `0.1.112`

核心引擎已稳定，覆盖 Agent Loop、上下文管理、工具系统、安全沙箱、插件生态与桌面 GUI。v0.1.73 完成剩余架构级改造（3 项 Medium）：CircuitBreaker 状态持久化、工具取消信号传递、配置热加载 ConfigWatcher。v0.1.74 针对 v0.1.73 三项改造进行深度完整性提升（G1-G9 共 9 项）。v0.1.75 进行二次全面代码审计，修复 13 项 High 级缺陷，覆盖并发安全（write_locks 内存泄漏、mutex poisoning 级联 panic）、状态一致性（force_compact_context summary/system_msgs 顺序颠倒、SubagentManager 硬编码 agent_type）、参数注入（execute_git_push remote、execute_symlink target_path）、阻塞式资源回收（StdioMcpClient::drop 阻塞 async executor）、React 时序反模式（acceptDiff 先 setTabs 后读 ref）等场景。新增 codegraph 5 处多操作写入事务包裹、agent_running RAII 守卫、apply_replacements 按行号精准替换。v0.1.76 完成 codegraph 事务原子性完整修复：为 6 个批量方法提取 `_inner` 私有变体，`with_transaction` 闭包内调用 `_inner` 版本，彻底解决 SQLite 嵌套事务限制。v0.1.77 进行三次全面代码审计，修复 6 项缺陷：codegraph 事务回滚日志可观测性、死代码清理、GUI 锁 poisoning 恢复、config_watcher 测试一致性、SIGTERM handler 优雅降级、config provider_type 内层 match panic 改为返回错误。v0.1.78 通过运行时日志分析修复 3 项功能缺陷：健康检查 token 浪费（自适应间隔 + 页面可见性感知）、空工具名防护（模型返回空 tool_name 时报错而非触发 ToolNotFound）、tool_calls 消息序列不配对修复（连续失败 break 前为剩余 tool_calls 补占位 tool_result，避免 DeepSeek API 400 错误）。v0.1.79 进一步简化健康检查为仅启动时检查一次，修复 run_single 空响应静默成功和 max_iterations 耗尽误报成功两个缺陷。详见 [CHANGELOG.md](CHANGELOG.md)。

## 主要特性

- **多模型适配**：OpenAI / Anthropic / DeepSeek / 通义千问 / 智谱 / 文心 / MiMo / Ollama / LM Studio / 自定义 OpenAI & Anthropic 端点；自动探测 Ollama 本地模型与视觉能力
- **Agent Loop 状态机**：4 层上下文压缩管线、检查点/回退、连续超时熔断、自动重试与指数退避
- **工具系统**：60+ 内置工具（read/write/edit/grep/glob/bash/git_add/git_commit/git_blame/insert_at_line/replace_lines/undo_edit/multi_edit/syntax_aware_edit/watch_files/run_python/run_javascript/list_available_tools/list_mcp_servers 等）+ MCP 客户端 + BM25 工具检索
- **Git 写操作工具**：`git_add` 暂存文件、`git_commit` 提交暂存更改、`git_blame` 查看文件 blame 信息（路径验证防穿越，解析 --line-porcelain 输出为结构化数据）
- **行级编辑工具**：`insert_at_line` 按行号插入（自动检测行尾风格）、`replace_lines` 替换行范围、`undo_edit` LLM 可直接调用撤销栈
- **批量与语法感知编辑**：`multi_edit` 单文件多次查找替换（原子性：全部成功或全部失败）、`syntax_aware_edit` 支持 rename_symbol 词边界检测 / add_import 智能插入 / remove_unused 启发式清理
- **代码执行工具**：`run_python` / `run_javascript` 直接执行代码（自动检测解释器、临时文件执行、超时控制、输出截断）
- **@ 引用上下文系统**：支持 `@file:path` / `@symbol:name` / `@docs:keyword` / `@url:url` 引用语法，用户消息进入上下文前自动展开（跳过代码块中的 @，防邮箱误匹配）
- **精确 Token 计数**：`token_counter.rs` 词级别 BPE 模拟计数器，ASCII 按词分组、CJK 每字符 1.5 token、标点/符号每个 1 token，所有调用点统一委托
- **上下文智能选择**：`context_selector.rs` 基于关键词重叠度 + TF-IDF 简化版 + 位置权重的贪心选择算法，中英文混合关键词提取（英文分词 + 中文 bigram + 停用词过滤）
- **文件监听工具**：`watch_files` 使用 notify 实时监听文件系统变更，事件去重（1 秒窗口）与分类（created/modified/removed/renamed）
- **Repository Map（符号地图）**：借鉴 Aider，自动扫描项目符号树（函数/类/结构体），为模型提供全局上下文导航
- **多文件原子编辑事务**：借鉴 Cline，`EditTransactionManager` 支持 begin/commit/rollback 事务语义，跨多文件编辑可整体回滚
- **后台调度器**：`SchedulerRunner` 支持 cron / interval 定时任务，独立 tokio 任务运行，可热停止
- **增强 Web Fetch**：HTML→Markdown 自动转换（标题/代码块/链接/图片/列表/引用/强调）、format 参数（markdown/text/raw）、max_length 截断、重定向检测、SSRF 防护
- **Ollama 能力探测**：`list_ollama_models` 工具调用 `/api/tags` 列出本地模型，检测视觉模型关键字
- **安全沙箱**：域名白名单（防 SSRF）、路径归一化（防穿越）、命令白名单、文件系统隔离、审计日志、macOS seatbelt
- **插件生态**：兼容 Claude Code 的 Skills / Hooks / Subagents / Slash Commands，支持 `.claude/skills/`、`.claude/commands/`、`.mcp.json`、`AGENTS.md`
- **会话持久化**：JSON 权威源 + SQLite 元数据索引，支持断线重连（SSE `Last-Event-ID`）、`--resume last`、跨会话历史
- **CLI 体验**：rustyline Tab 补全、TUI 全屏交互、Headless 模式（CI/CD）、MCP Server 模式
- **GUI 桌面应用**：Tauri + React 18 + Monaco Editor，含文件树、Diff 审查、终端、内联补全、会话历史、检查点 Diff 查看器（三栏布局：检查点列表 + 文件列表 + patch 渲染，支持回滚）
- **Dreaming 引擎**：空闲时自动从会话中提取长期记忆，去重入库

## 快速开始

### 前置依赖

- Rust toolchain（stable，见 [rust-toolchain.toml](rust-toolchain.toml)）
- Node.js 18+ 与 npm（仅 GUI 需要）

### 构建

```bash
# 克隆仓库
git clone https://github.com/cncoder-community/cncoder.git
cd cncoder

# 构建 CLI 与所有 crate
cargo build --workspace

# 构建 GUI（前端 + Tauri 后端）
cd gui && npm install && npm run tauri build
```

### 运行

```bash
# CLI 交互模式
cargo run -p cncoder-cli

# CLI 单次执行（Headless）
cargo run -p cncoder-cli -- -p "解释 src/main.rs"

# CLI 恢复上次会话
cargo run -p cncoder-cli -- --resume last

# GUI 开发模式
cd gui && npm run tauri dev
```

### 测试

```bash
# 全部 Rust 测试
cargo test --workspace --lib

# Lint（严格模式）
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查
cd gui && npx tsc --noEmit
```

## 项目结构

```
cncoder/
├── crates/
│   ├── cncoder-core/       # 核心引擎：Agent Loop、上下文、会话、记忆、调度
│   ├── cncoder-models/     # 模型抽象层：多 provider 适配、effort 路由
│   ├── cncoder-tools/      # 工具系统：内置工具、MCP 客户端、工具检索
│   ├── cncoder-sandbox/    # 安全沙箱：权限、隔离、审计
│   ├── cncoder-plugins/    # 插件系统：Skills/Hooks/Subagents/Commands
│   ├── cncoder-cli/        # CLI：TUI、Headless、补全、MCP Server
│   └── cncoder-server/     # 本地 HTTP 服务：供 GUI 调用
├── gui/
│   ├── src/                # React 前端
│   └── src-tauri/          # Tauri Rust 后端
├── scripts/                # 辅助脚本
├── tests/                  # 场景测试
├── CHANGELOG.md
└── Cargo.toml              # Workspace 根配置
```

## CLI 命令速查

| 子命令 | 说明 |
|--------|------|
| `config` | 配置管理（模型、API Key、权限等） |
| `plugin` | 插件管理（Skills / MCP / Commands） |
| `session` | 会话管理（list / preview / delete / export） |
| `doctor` | 环境诊断 |
| `models` | 列出可用模型 |
| `tools` | 列出已注册工具 |
| `version` | 版本信息 |
| `completions <shell>` | 生成 Shell 补全脚本 |

交互模式下支持 35+ 内置斜杠命令（`/help` 查看），并兼容 `.claude/commands/*.md` 自定义命令。

## 兼容性

- **Claude Code**：兼容 `.claude/skills/<name>/SKILL.md`、`.claude/commands/*.md`、`.claude/hooks/hooks.json`、`AGENTS.md`
- **MCP**：兼容 `.mcp.json`（`mcpServers` 字段）与 `.cncoder/mcp.json`；可作为 MCP Server 通过 stdio 暴露工具
- **模型 API**：兼容 OpenAI / Anthropic 协议；本地模型通过 Ollama / LM Studio 接入

## 质量指标（0.1.16）

- **测试**：1318 tests passed / 0 failed / 5 ignored（含 persistent_memory / context_rebuilder / goal_evaluator / compose_mode / distill / task_tree / max_mode / agent_mode / slash_commands / doom_loop 检测 / 多档位检查点 / PluginManifest / is_plugin_package / get_plugin_install_dir / gitignore 解析）
- **工具总数**：60+ 个内置工具
- **Clippy**：0 警告（`-D warnings` 严格模式，含 `--all-targets`）
- **TypeScript**：`tsc --noEmit` 无错误
- **版本一致性**：9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.16
- **对标 Claude Code 二轮差距闭环（0.1.12-alpha 新增）**：
  - **4 个交互式斜杠命令**：`/permissions`（权限规则运行时热更新，`Arc<RwLock<PermissionRules>>` 共享句柄）、`/memory`（三级记忆文件管理）、`/hooks`（Hooks 配置查看）、`/mcp`（MCP 服务器管理，`list_tools().await` 探测连接）
  - **.gitignore 自动解析**：`GitignoreMatcher` 解析项目 .gitignore（支持 `!` 取反、`/` 目录、`**` 递归、`*`/`?` 通配符），4 处搜索工具自动跳过忽略路径
  - **PermissionRules 共享句柄热更新**：`/permissions` 修改规则后立即生效，无需重建 ToolExecutor
  - **SessionEnd 事件别名**：`#[serde(alias = "SessionEnd")]` 兼容 Claude Code 配置
  - **Claude Code 兼容环境变量**：`CLAUDE_CODE_HIDE_ACCOUNT_INFO`、`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`、`MAX_THINKING_TOKENS`
  - **.claude/settings.json permissions 合并**：自动加载 `.claude/settings.json` 和 `.cncoder/settings.json` 的 `permissions.{allow,deny,ask}` 字段
- **技能/插件安装对齐 Claude Code（0.1.11-alpha）**：
  - **CLI REPL `/plugin` 斜杠命令**：支持 list/install/uninstall/search/marketplace/enable/disable/update/info/help，安装后热加载（`reload_plugin_runtime`）
  - **完整 Plugin 包支持**：`PluginManifest` 解析 `.claude-plugin/plugin.json`，`is_plugin_package` 检测，`get_plugin_install_dir` 分离安装目录（plugins/ vs skills/）
  - **plugins/ 目录扫描**：`load_installed_plugins` 扫描 `~/.cncoder/plugins/` 和 `~/.claude/plugins/`，项目级优先于用户级
  - **enable/disable 持久化**：`disabled_plugins.json` 记录禁用列表，加载时跳过
  - **GUI 市场浏览优化**：打开即加载全部、结果排序计数、市场源 source_type 标识
- **集成验证（0.1.10-alpha）**：
  - 11 个 Tauri 命令注册到 `invoke_handler`（memory_list/search/add/delete、task_tree_list/add/toggle_status、mode_get/set/history、slash_commands_list）
  - `send_message` 入口集成 slash 命令解析 + AgentMode 系统提示段注入 + PersistentMemory 上下文注入
  - TaskTree 新增 `find_mut` 方法支持可变查找
- **细粒度借鉴 MiMo-Code（0.1.10-alpha）**：
  - **System-reminder 防乐观停止**：自主循环中注入"继续工作"提醒（`build_autonomous_loop_reminder`），防止 Agent 在任务未完成时提前停止
  - **Doom Loop 检测**：`ToolExecutor` 记录最近 12 次工具调用，相同工具+参数重复达到阈值（默认 3 次）时拒绝执行并返回 `PermissionDenied`
  - **多档位增量检查点**：`decide_checkpoint` 在 20%/45%/70% 三档触发（首档全量保存，后续增量更新易变区段），替代原 95% 延迟压缩策略，避免 lost-in-the-middle 能力退化
  - **FTS5 相对分数阈值**：`PersistentMemoryStore::search` 保留分数 ≥ 最高分 15% 的结果，适应不同规模语料库（小语料不漏检，大语料不噪声）
- **新增模块（0.1.9-alpha 借鉴 MiMo-Code）**：
  - `persistent_memory.rs` — SQLite FTS5 全文检索 + Markdown 双层存储
  - `context_rebuilder.rs` — 自动检查点 + 上下文重建 + 预算注入
  - `goal_evaluator.rs` — 目标/停止条件评估 + LLM Judge
  - `compose_mode.rs` — specs-driven 6 阶段开发工作流（Spec → Plan → Execute → Review → Verify → Merge）
  - `distill.rs` — n-gram 工作流发现 + 技能提炼引擎
  - `task_tree.rs` — 树形任务跟踪（层级 ID + 完成传播）
  - `max_mode.rs` — 并行 best-of-N 推理 + Judge 多维评分
  - `agent_mode.rs` — 多 Agent 模式状态机（Build/Plan/Compose/Review/Debug）
- **GUI 新增**：MemoryPanel（持久化记忆管理）+ TaskTreeView（树形任务可视化）
- **Slash 命令**：扩展至 16 个（新增 /memory /tasks /mode /max /distill /compose /goal）

详见 [CHANGELOG.md](CHANGELOG.md)。

## 开发路线图

| 阶段 | 状态 | 目标 |
|------|------|------|
| Phase 0 | ✅ 完成 | 项目骨架与核心引擎 |
| Phase 1 | ✅ 完成 | CLI MVP + 35+ 斜杠命令 |
| Phase 2 | ✅ 完成 | CLI 增强（TUI、补全、Headless） |
| Phase 3 | ✅ 完成 | GUI MVP（Tauri 桌面应用） |
| Phase 4 | ✅ 完成 | 6 轮 Bug 修复 + 6 轮 Code Agent 能力补齐（Repo Map / 原子编辑事务 / 调度器 / Web Fetch / Ollama 探测 / GUI DiffViewer） |
| Phase 5 | ✅ 完成 | 第二轮 10 轮能力补齐（Git 写操作 / 行级编辑 / 代码执行 / @ 引用 / Token 计数 / 文件监听 / 上下文智能选择 / multi_edit / 语法感知编辑 / MCP 工具发现） |
| Phase 6 | ✅ 完成 | 第三轮 10 轮借鉴 MiMo-Code 改进（持久化记忆 / 上下文重建 / 目标评估 / Compose 工作流 / Distill 技能提炼 / 树形任务 / Max Mode / 多 Agent 模式 / GUI 增强 / Slash 命令扩展） |
| Phase 7 | 🟡 进行中 | 稳定性打磨、生态兼容、性能优化（含 0.1.10-alpha 集成验证 + 4 项细粒度借鉴 MiMo-Code 改进 + 0.1.11-alpha 技能/插件安装对齐 Claude Code + 0.1.12-alpha 二轮 8 项细节差距闭环） |
| Phase 8 | ⏳ 待定 | 正式发布 |

## 许可证

Apache License 2.0
