# CnCoder 环境路径文档工具 + 安装类工具 (install_skill / install_plugin / install_mcp)

## Context（背景与目标）

上次会话（v1.0.228 分析）暴露深层问题：一个"从 GitHub 安装 skill"的简单任务，因模型不掌握 CnCoder 的路径约定，凭空捏造不存在的 `.cncodeskills` 路径，28 轮反复探测失败，45 轮烧掉 245 万 prompt tokens 仍未完成任务。

根因之一是**缺少权威的"环境路径"信息来源**与**专门的安装工具**——模型只能靠 `web_fetch` + `run_command git clone` + 反复 `list_directory` 去猜目录结构，极易走弯路并陷入幻觉路径循环。

本计划新增四个工具，让模型遇到"环境在哪 / 如何安装 skill / plugin / MCP"类任务时能一次命中，避免走弯路、烧 token：

1. `environment_paths` —— 只读返回 CnCoder 全部权威路径（程序位置、配置、skills/plugins/agents 目录、MCP 配置、会话/日志）。
2. `install_skill` —— 把 skill 从本地目录或 Git 仓库安装到正确位置。
3. `install_plugin` —— 把 plugin 安装到正确位置。
4. `install_mcp` —— 把 MCP server 配置写入 GUI 读取的 `mcp_servers.json`。

已确认取舍：路径文档用**新增 `environment_paths` 工具**；安装默认**全局 `~/.cncoder/...`，支持 `scope=project`**；MCP **沿用 GUI 的 `mcp_servers.json`**。

## 现状关键信息（复用现有能力）

- 工具注册：`crates/cncoder-tools/src/registry.rs` 的 `register_builtin_tools()`（约 L397 起），每个工具 `Tool::new(name, desc, ToolCategory, RiskLevel).with_parameters(json!({...})).with_parallelizable(...).with_timeout(...)`。
- 执行入口：`crates/cncoder-tools/src/executor.rs` 的 `execute` 内 `match args.tool_name` 分发（现状在 L3408 附近，`"env_info" => execute_env_info(...)`、`"load_skill" => execute_load_skill(...)` 等）。
- 已有实现可参考：`execute_env_info`（L13786）、`execute_load_skill`（L14018，依赖注入的 skill_loader，只加载不安装）。
- `ToolContext`（types.rs L1023）有 `working_dir`（绝对路径字符串）、`plan_mode`、`permission_mode`、`timeout_ms` 等。
- `env_info` 现有输出不含 CnCoder 自身路径 —— 正是要补齐的点。
- 目录约定（已核实）：
  - 全局 skills：`~/.cncoder/skills/`（优先），`~/.claude/skills/` 兜底（`cncoder-plugins/src/compat.rs` `load_global_skills` L894-908）。
  - 项目 skills：`{working_dir}/.cncoder/skills/`、`{working_dir}/.claude/skills/`。
  - skill 结构：目录名 = skill 名，内含 `SKILL.md`（可能在根或在 `skills/<name>/SKILL.md` 嵌套）。
  - 全局 agents：`~/.cncoder/agents/`、`~/.claude/agents/`（`subagents.rs` L198-218）。
- 配置：全局 `~/.cncoder/config.toml`、项目 `{wd}/.cncoder/config.toml`（`cncoder-core/src/config.rs` L320-373）。数据目录 `~/.cncoder`（`storage.rs` `cncoder_dir()` L20）。
- MCP 静态配置：GUI 存于 `dirs::config_dir()/mcp_servers.json`（`gui/src-tauri/src/lib.rs` L9177-9181），格式为 `McpServerConfig[]`，每项 `{name, command, args: Vec<String>, env: HashMap<String,String>}`（`cncoder-tools/src/mcp.rs` L72-81，已 Serialize/Deserialize）。运行时客户端由 GUI 注入 `mcp_clients`，`list_mcp_servers` 只列已连接的。
- 依赖：`cncoder-tools` 已含 `dirs`、`tokio`、`reqwest`、`regex`；可用 `dirs::home_dir()`、`dirs::config_dir()`、`std::env::current_exe()`；无 git2 库，git 仓库用系统 `git` 命令（`command_no_window`）执行。

## 实现方案

### 1) 新增 `environment_paths` 工具
新增执行函数 `execute_environment_paths(_args, context)`，返回一段**权威路径文档文本**（供模型直接读取，无需再探查）：

- 程序入口：`std::env::current_exe()`（若可获取）
- 全局数据目录：`~/.cncoder`（`dirs::home_dir()`）；全局配置：`~/.cncoder/config.toml`；项目配置：`{working_dir}/.cncoder/config.toml`
- 全局 skills：`~/.cncoder/skills/`（及 `~/.claude/skills/`）；项目 skills：`{working_dir}/.cncoder/skills/`
- 全局 plugins：`~/.cncoder/plugins/`（及 `~/.claude/plugins/`）；项目 plugins：`{working_dir}/.cncoder/plugins/`
- 全局 agents：`~/.cncoder/agents/`
- 会话/日志：`~/.cncoder/sessions`、`~/.cncoder/logs`、`~/.cncoder/checkpoints`
- MCP 配置：`{dirs::config_dir()}/mcp_servers.json`；运行中 MCP 服务器用 `list_mcp_servers` 查看
- 工作目录、操作系统/架构
- 末尾提示：安装 skill/plugin/MCP 直接调用 `install_skill` / `install_plugin` / `install_mcp`，勿手动臆造路径

所有路径基于 `dirs::home_dir()`/`dirs::config_dir()`/`context.working_dir` 拼接，跨平台（统一用正斜杠展示）。

### 2) 新增 `install_skill {source, scope?}` 工具
- `source`：Git 仓库 URL（`http(s)://`、`git@`、以 `.git` 结尾）或本地目录/文件路径。
- `scope`：`global`（默认）→ 目标 `~/.cncoder/skills/<name>/`；`project` → 目标 `{working_dir}/.cncoder/skills/<name>/`。
- 流程：
  1. 若为 git URL → 用系统 `git clone --depth 1 <source> <tmp>` 克隆到临时目录；否则把 source 当作本地目录。
  2. 在源里定位 SKILL.md：根目录 `SKILL.md`；否则在 `<src>/skills/*/SKILL.md` 里找第一个。
  3. `skill_name`：优先取 SKILL.md frontmatter 的 `name`，否则取 SKILL.md 所在目录名。
  4. 目标已存在：直接返回"已安装于 <path>"；否则复制 skill 根目录全部内容到目标。
  5. 校验目标下存在 `SKILL.md`，返回安装位置 + 名称；git clone 的临时目录事后清理。
- 输出明确说明该 skill 现已对所有项目（global）或当前项目（project）生效。

### 3) 新增 `install_plugin {source, scope?}` 工具
- 与 `install_skill` 同构：source 支持 git URL / 本地目录，scope 同前。
- 目标：global → `~/.cncoder/plugins/<name>/`；project → `{working_dir}/.cncoder/plugins/<name>/`。
- 校验：源目录包含 `SKILL.md` 或 `README.md` 或 `rules` 等插件组件之一。
- 返回安装位置与名称。

### 4) 新增 `install_mcp {name, command, args?, env?}` 工具
- 解析参数；`args` 为数组、`env` 为对象（都可选）。
- 目标文件：`dirs::config_dir()/mcp_servers.json`（与 GUI 一致）。
- 读现有 JSON 数组；若已含同名 server：
  - 默认返回提示"已存在同名 server（<path>），未覆盖；如需更新请先移除或改名"；
  - 简单起见不静默覆盖（避免破坏 GUI 运行状态）。
- 否则追加 `{name, command, args, env}` 后原子写回（先用 `write_file_for_patch`/临时文件+rename 原子写，若可用）。
- 返回 mcp 配置文件路径、server 总数，并提示：需要重启 GUI/重新连接后生效。

### 注册与分发（registry.rs / executor.rs）
- `registry.rs` `register_builtin_tools()` 增加 4 个 `Tool::new(...)` 条目（分类：`environment_paths` → `ToolCategory::System`；`install_skill/install_plugin/install_mcp` → `ToolCategory::ProjectManagement`，风险 `Low`/`Low`/`Low`），补充中英文参数 schema 与 `description`。
- `executor.rs` `execute` 的 `match` 增加 4 个分支：`"environment_paths" => execute_environment_paths(...)`，`"install_skill" => execute_install_skill(...)`，`"install_plugin" => execute_install_plugin(...)`，`"install_mcp" => execute_install_mcp(...)`。
- 新建模块 `crates/cncoder-tools/src/install.rs` 承载安装/路径辅助逻辑（git clone、递归复制、SKILL.md 定位、mcp_servers.json 读写），在 `lib.rs` 声明模块，避免 executor.rs 继续膨胀。`execute_*` 薄包装调用 install.rs 的函数。

## 待改动文件

- `crates/cncoder-tools/src/registry.rs` —— 注册 4 个新工具
- `crates/cncoder-tools/src/executor.rs` —— dispatch 新增 4 分支 + 4 个 `execute_*` 薄包装 + `environment_paths` 输出组装
- `crates/cncoder-tools/src/install.rs`（新增）—— 安装/Git/路径/MCP 配置逻辑 + 单元测试
- `crates/cncoder-tools/src/lib.rs` —— 声明 `mod install;`

## 验证

1. `cargo check -p cncoder-tools` 编译通过。
2. `cargo test -p cncoder-tools --lib install` 新增单元测试通过：
   - `environment_paths` 输出包含 `skills`、`plugins`、`config.toml`、`mcp_servers.json`、`sessions` 等关键字。
   - `install_mcp` 在 `std::env::temp_dir()` 写一份 json，能被按 `McpServerConfig` 反序列化读回，且同名不覆盖。
   - `install_skill` 用一临时 fixture 目录（内含 `SKILL.md`）安装到临时目标目录，校验 `SKILL.md` 被复制到位、返回包含正确安装路径。
3. 全量 `cargo test -p cncoder-tools --lib` 与 `cargo check --workspace` 无回归。
4. 手动（CLI）：调用 `environment_paths` 查看输出；用本地临时 skill 目录调用 `install_skill scope=project` 验证落点。