# SinoCode

> 🚀 **SinoCode** — 中国人的编码神器
>
> AI 开发框架，支持 GUI 与 CLI 双界面，兼容 Claude Code 插件生态与 MCP 协议。

🟢 **Stable** | 当前版本 `1.0.569`

## 主要特性

- **多模型适配**：OpenAI / Anthropic / DeepSeek / 通义千问 / 智谱 / 文心 / MiMo / Ollama / LM Studio / 自定义 OpenAI & Anthropic 端点；支持国内模型开箱即用
- **Agent Loop 状态机**：分层上下文压缩、检查点/回退、超时熔断、自动重试与指数退避；工具完成后的检查/审计/封顶统一走单一共享实现（`finalize_tool_call`），串行与并行路径不再有两套逻辑
- **`script` 沙箱脚本**：在受限沙箱内**批量调用其他工具并自行过滤结果**，只有摘要进入模型上下文——N 次调用的模型可见 token 从 O(N × 输出大小) 降为 O(1)，大输出不再先灌满上下文再被截断
- **工具系统**：7 个核心内置工具（文件读写编辑 / 双模式搜索 / 命令执行 / 任务清单）每轮都携带完整 schema；另有 7 个**低频按需加载**工具（`script` / `web_search` / `web_fetch` / `read_tool_result` / 会话历史 / 子代理）—— 平时只在系统提示词留一行索引，模型按名字调用时当场装载，不占每轮输入 token；`sinocode tools` 可列出实时清单
- **@ 引用上下文**：`@file:path` / `@symbol:name` / `@docs:keyword` / `@url:url`，进入上下文前自动展开
- **精确 Token 计数**：词级别 BPE 模拟，ASCII 按词分组、CJK 每字符 1.5 token
- **安全沙箱**：域名白名单（防 SSRF）、路径防穿越、命令白名单、文件系统隔离与审计日志；**沙箱工具调用回调与模型直调完全相同的权限/审批入口**，不存在旁路
- **插件生态**：兼容 Claude Code 的 Skills / Hooks / Subagents / Slash Commands（`.claude/`、`.mcp.json`、`AGENTS.md`）
- **子代理系统**：支持多批并行与 3 层嵌套派生，每个子代理拥有独立上下文、MCP 实例和权限
- **MCP 健康检查**：调用 MCP 工具前自动检查服务器可用性，避免无效调用
- **原子批量编辑**：`multi_edit` 重构，支持先定位后应用的安全编辑策略
- **GUI 消息队列**：发送队列支持排队消息，停止功能独立至标签右键菜单
- **补充消息 steering**：Agent 运行中可连续发多条补充消息，在任务内安全点实时 follow-up，输入框上方面板显示排队中/已发送状态
- **会话持久化**：JSON 权威源 + SQLite 元数据索引，支持断线重连与跨会话历史
- **CLI**：TUI 全屏交互、Headless 模式（CI/CD）、MCP Server 模式、rustyline Tab 补全
- **GUI 桌面应用**：Tauri + React + Monaco Editor，含文件树、Diff 审查、终端、内联补全、会话历史
- **Dreaming 引擎**：空闲时从会话中自动提取长期记忆

### 内置工具一览

`script` 之外的主要工具（完整实时清单见 `sinocode tools`）：

| 类别 | 工具 |
|------|------|
| 文件系统（核心） | `read_file`（大文件可分段读）、`write_file`、`edit_file`、`search_files`（文件名 glob / 内容 ripgrep 双模式）、`list_directory` |
| 命令执行（核心） | `run_command`（支持后台运行与超时转后台；后台命令回执会给出 OS PID 与输出日志路径，查进度用 `read_file` 读日志，终止用 `taskkill` / `kill`） |
| 项目管理（核心） | `todo_write` |
| 网络（按需加载） | `web_search`、`web_fetch` |
| 结果恢复（按需加载） | `read_tool_result`（按 `tool_call_id` 分页读取被截断/压缩前的完整结果） |
| 沙箱脚本（按需加载） | `script` |
| 会话 / 子代理（按需加载） | `list_sessions`、`read_session_history`、`run_subagents_parallel` |

> 标注「按需加载」的工具默认不携带完整 schema，仅在系统提示词的 `<deferred_tools>` 索引里留一行说明；模型直接按名字调用时由执行器当场装载并立即执行，之后照常可用。这样每轮输入 token 从约 9300 降到约 6000。

> 工具结果超长时会被封顶（512KB 硬上限），但完整原文仍保留在本地，
> 可用 `read_tool_result` 分页取回，不必重跑原工具。

### `script` 沙箱脚本用法

```rhai
// 批量读取多个文件，只把摘要交给模型
let a = tools.invoke("read_file", "{\"path\":\"a.txt\"}");
let b = tools.invoke("read_file", "{\"path\":\"b.txt\"}");

// 第二轮才可读结果（脚本跑两轮：先登记，后取结果）
if tools.result(a).contains("重要") {
    sink.text_line(tools.result(a));
}
```

要点：

- `tools.invoke(name, args_json)` **只登记、不执行**，返回序号；真实结果在
  第二轮用 `tools.result(i)` 读，`tools.ok(i)` 判断成功与否。
  `args_json` 必须是合法 JSON **对象**（如 `{"path":"a.txt"}`），不是裸字符串。
- 输出必须写 `sink.text(...)` / `sink.text_line(...)`（**必须带 `sink.` 前缀**）。
- 沙箱内**没有**文件系统、网络、进程、环境变量、时间、随机数——能力全部来自
  显式注入的白名单函数。
- `tools.invoke` 回调的是**与模型直调完全相同的执行入口**，权限与审批链完整生效。
- 脚本**不能递归调用自身**（会导致资源上限失效）。该限制由白名单与
  按调用链计数的深度计数器**双重**保障。
- **跨调用传数据**用 `store`：

  ```rhai
  store.set("files", ["a.txt", "b.txt"]);   // 本次或后续调用可读
  let list = store.load("files");          // 缺失键返回 ()，用 `== ()` 判断
  store.remove("files");                   // 删除
  store.keys();                            // 列出全部键
  ```

  `store` 是**会话级**的，且**仅在脚本成功时提交** —— 脚本中途失败则写入丢弃，
  不会污染后续调用。它会持久化到 `~/.sinocode/script_store.json`，
  故进程重启后仍可继续「分批读同一批文件」这类跨轮次的用法。
  适合分批处理大目录时在多次脚本之间传递目标清单。
- 脚本对同一工具的多次调用**不受 Doom Loop 检测限制**
  （那项机制针对的是「Agent 无进展空转」，而脚本里的重复调用是模型显式编排）。
  权限、审批、路径沙箱、命令白名单等约束全部照常生效。
- **调用顺序严格等于脚本里的书写顺序**：连续只读调用会并发执行以提速，
  但任何有副作用的调用（写文件、跑命令）都会独占执行，
  不会与前后的调用颠倒先后。
- 整次 script 调用（含所有工具执行）受 `timeout_ms` **总预算**约束，
  而不只是脚本求值阶段。预算耗尽时会中止剩余调用，但**已完成的结果仍会回填**
  给脚本，同时结果里带 `budget_exhausted` 标记 —— 不会静默丢数据。
- 另受操作数、调用栈深度、数组/字符串大小与输出预算多重限制。


## 快速开始

### 前置依赖

- Rust toolchain（stable，见 [rust-toolchain.toml](rust-toolchain.toml)）
- Node.js 18+ 与 npm（仅 GUI 需要）

### 从源码构建

```bash
git clone https://gitee.com/chydroid/sinocode.git
cd sinocode

# CLI 与所有 crate
cargo build --workspace

# GUI（前端 + Tauri 后端），产物在 target/release/bundle/
cd gui && npm install && npm run tauri build
```

### 运行

```bash
# CLI 交互模式
cargo run -p sinocode-cli

# CLI 单次执行（Headless）
cargo run -p sinocode-cli -- -p "解释 src/main.rs"

# 恢复上次会话
cargo run -p sinocode-cli -- --resume last

# GUI 开发模式
cd gui && npm run tauri dev
```

### 安装包

每个稳定版本会发布 `SinoCode_<version>_x64-setup.exe` 安装包，可从 [Releases](https://gitee.com/chydroid/sinocode/releases) 页下载安装。

### 测试

```bash
# 全部 Rust 测试
cargo test --workspace --lib

# Lint（严格模式）
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查
cd gui && npx tsc --noEmit
```

## CLI 命令速查

| 子命令 | 说明 |
|--------|------|
| `config` | 配置管理（模型、API Key、权限等） |
| `plugin` | 插件管理（Skills / MCP / Commands） |
| `session` | 会话管理（list / search 跨会话语义检索 / delete / export / import / tree / verify） |
| `doctor` | 环境诊断 |
| `models` | 列出可用模型 |
| `tools` | 列出已注册工具 |
| `version` | 版本信息 |
| `completions <shell>` | 生成 Shell 补全脚本 |

交互模式支持 40+ 内置斜杠命令（`/help` 查看完整列表），并兼容 `.claude/commands/*.md` 自定义命令。

## 从 CnCoder 升级

本项目原名 **CnCoder**，2026-10 更名为 SinoCode。升级步骤：

1. **先卸载旧版 CnCoder**：控制面板 →「CnCoder」→ 卸载，卸载时**不要勾选**「不保留本地用户数据」。
   新版安装到 `%LOCALAPPDATA%\SinoCode\sinocode-gui.exe`，Windows 会把它当作另一个应用
   （NSIS 卸载注册键按产品名生成），**不会**原地覆盖旧版，旧版不卸载就会两份并存。
2. **再安装新版**。首次启动时自动完成一次性迁移，内容原样保留、不删除任何文件：
   - `~\.cncoder\` → `~\.sinocode\`（配置、聊天记录、skills、plugins、用量账本等）
   - `%APPDATA%\cncoder\` → `%APPDATA%\sinocode\`（日志、用户级 MCP 配置）
   - 项目内 `.cncoder\` → `.sinocode\`，指令文件 `CNCODER.md` → `SINOCODE.md`
   - 环境变量 `CNCODER_*` 自动回落到同名 `SINOCODE_*`（新名已显式设置时以新名为准）
3. **迁移后不要再启动旧版 `cncoder-gui.exe`**：它会发现 `~\.cncoder` 不存在而新建一个空目录，
   导致数据分叉成两份。

Tauri identifier 保留为 `com.cncoder.app`，因此 WebView2 用户数据（`%LOCALAPPDATA%\com.cncoder.app\`）
与 Windows 通知 AUMID 不变，登录态和缓存不丢。

## 兼容性

- **Claude Code**：兼容 `.claude/skills/<name>/SKILL.md`、`.claude/commands/*.md`、`.claude/hooks/hooks.json`、`AGENTS.md`
- **MCP**：兼容 `.mcp.json`（`mcpServers` 字段）与 `.sinocode/mcp.json`；可作为 MCP Server 通过 stdio 暴露工具
- **模型 API**：兼容 OpenAI / Anthropic 协议；本地模型通过 Ollama / LM Studio 接入

## 文档

- [变更历史](CHANGELOG.md) — 各版本更新记录
- [script 工具设计方案](docs/plan-script-tool.md) — 设计取舍、两阶段反向控制流、踩坑与归因更正记录

## 许可证

[Apache License 2.0](LICENSE)
