<p align="center">
  <img src="resources/brand/app-icon.png" alt="SinoCode 机器人图标：圆顶头、两侧耳罩、两枚青色眼睛与琥珀色嘴，下方两条短腿" width="150" />
</p>

<h1 align="center">SinoCode</h1>

<p align="center">
  <strong>🚀 快、稳、强</strong><br />
  AI 开发框架，有 GUI 与 CLI（包含TUI/REPL） 三种开发界面，兼容 Claude Code 插件生态与 MCP 协议
</p>

<p align="center">
  <a href="README.md">English documentation</a>
</p>

🟢 **Stable** | 当前版本 `1.0.717`

## 为什么选择 SinoCode

**一个自包含二进制 —— 不是 Electron、不内嵌 Chromium。** 2026-12-14 在 Windows x64 上 `cargo build --release` 实测：

| 产物 | 体积 | 说明 |
| --- | --- | --- |
| `sinocode.exe` | **30.5 MiB** | 完整 CLI：TUI + REPL + Headless + RPC + MCP Server |
| `sino.exe` | 0.3 MiB | 短别名启动器 |
| GUI 主程序 | 44.6 MiB | Tauri 外壳，复用系统 WebView2 |
| Rust 源码 | 约 41.1 万行 | 10 个 workspace crate |
| 测试 | 约 5,700 个 Rust 测试 + 约 800 个前端用例 | 单元 / 集成 / e2e |

- **安装小、启动快**：完整 CLI 就是一个约 30MB 的可执行文件，启动只是普通进程拉起；主流 Electron 桌面 AI 应用安装包普遍 150–600MB，每次启动还要付 Chromium 冷启动成本。
- **占用内存小**：CLI 不内嵌任何浏览器内核；GUI 复用 Windows 自带的 WebView2，而不是自带一份 Chromium。
- **能力全在进程内**：模型适配、工具执行、沙箱、会话存储、MCP 客户端/服务端与 Agent Loop 全在一个二进制里，没有需要单独安装或看护的 sidecar。
- **小而深**：41 万行 Rust、约 5,700 个测试，配合严格的接线契约门禁（`check-wiring.ps1`，177 条）与可复现依赖校验，让大表面积也能保持诚实。

## 主要特性

- **多模型适配**：OpenAI / Anthropic / DeepSeek / 通义千问 / 智谱 / 文心 / MiMo / Ollama / LM Studio / 自定义 OpenAI & Anthropic 端点；支持国内模型开箱即用。
- **Agent Loop 状态机**：分层上下文压缩、检查点/回退、超时熔断、自动重试与指数退避；工具完成后的检查/审计/封顶统一走单一共享实现（`finalize_tool_call`），串行与并行路径不再有两套逻辑
- **`script` 沙箱脚本**：在受限沙箱内**批量调用其他工具并自行过滤结果**，只有摘要进入模型上下文——N 次调用的模型可见 token 从 O(N × 输出大小) 降为 O(1)，大输出不再先灌满上下文再被截断
- **工具系统**：6 个核心内置工具（`read_file` / `edit_file` / `search_files` / `run_command` / `run_subagents_parallel` / `todo_write`）每轮携带完整 schema；另有 32 个**低频按需加载**工具（`script` / `web_search` / `web_fetch` / `read_tool_result` / `list_directory` / 会话历史 / 记忆 / 子代理控制 / `goal_*` 目标 / `job_*` 后台作业 / `terminal_*` 终端 / `worktree_*` 工作树 / `ask_user` / `read_attachment` / MCP 资源）—— 平时只在系统提示词留一行索引，模型按名字调用时当场装载，不占每轮输入 token；`edit_file` 已收编为 `edit_file` 的别名（全文覆盖用 `content` 参数；`edit_file` 调用经 `resolve_tool_name` 自动归一到 `edit_file`）；`sinocode tools` 列出常驻工具集
- **@ 引用上下文**：`@file:path` / `@folder:dir` / `@symbol:name` / `@docs:keyword` / `@url:url` / `@skill:name` / `@session:id前缀`，进入上下文前自动展开（会话引用有字节预算、只读、按不可信历史包装）
- **精确 Token 计数**：词级别 BPE 模拟，ASCII 按词分组、CJK 每字符 1.5 token
- **图片卸载**：请求只内联最近 4 张 / 2MB 图片，旧图自动移出上下文并存入内容寻址附件仓库（占位符带 id，可用 `read_attachment` 取回原图），含图长会话不再被旧图撑爆 token
- **安全沙箱**：域名白名单（防 SSRF）、路径防穿越、命令白名单、文件系统隔离与审计日志；**沙箱工具调用回调与模型直调同一套权限判定入口**，不存在旁路（需用户审批的工具在脚本内直接拒绝，不静默执行）
- **插件生态**：兼容 Claude Code 的 Skills / Hooks / Subagents / Slash Commands（`.claude/`、`.mcp.json`、`AGENTS.md`）
- **子代理系统**：支持多批并行与 3 层嵌套派生，每个子代理拥有独立上下文、MCP 实例和权限
- **MCP 健康检查**：调用 MCP 工具前自动检查服务器可用性，避免无效调用
- **原子批量编辑**：`edit_file` 支持 `edits[]` 批量，每条都对原文件定位校验、必须唯一不重叠，全部通过后一次性原子写盘
- **GUI 消息队列**：Agent 运行时发送的消息会排队并按序补发；手动停止按钮可中止当前推理，标签右键菜单可归档本对话及其左侧全部对话
- **补充消息 steering**：Agent 运行中可连续发多条补充消息，在任务内安全点实时 follow-up，输入框上方面板显示排队中/已发送状态
- **会话持久化**：JSON 权威源 + SQLite 元数据索引，支持断线重连与跨会话历史
- **CLI**：TUI 全屏交互、Headless 模式（CI/CD）、MCP Server 模式、rustyline Tab 补全
- **GUI 桌面应用**：Tauri + React + Monaco Editor，含文件树、Diff 审查、终端、内联补全、会话历史
- **Dreaming 引擎**：会话结束时自动提取长期记忆

### 内置工具一览

`script` 之外的主要工具（`sinocode tools` 列出常驻工具集，延迟池索引在系统提示词里）：

| 类别 | 工具 |
|------|------|
| 文件系统（核心） | `read_file`（大文件可分段读）、`edit_file`（查找替换；全文覆盖用 `content` 参数；`edits[]` 批量原子写）、`search_files`（文件名 glob / 内容 ripgrep 双模式） |
| 命令执行（核心） | `run_command`（支持后台运行与超时转后台；后台命令回执会给出 OS PID 与输出日志路径，查进度用 `job_list` / `job_output` 或 `read_file` 读日志，终止用 `job_kill`） |
| 项目管理（核心） | `todo_write` |
| 子代理派发（核心） | `run_subagents_parallel`（并行派发 explore / general / plan 子代理） |
| 文件系统（按需加载） | `list_directory` |
| 网络（按需加载） | `web_search`、`web_fetch` |
| 结果恢复（按需加载） | `read_tool_result`（按 `tool_call_id` 分页读取被截断/压缩前的完整结果） |
| 后台作业（按需加载） | `job_list`、`job_output`、`job_kill`（列出/读取/终止后台命令，`job_kill` 回收整个进程树） |
| 附件恢复（按需加载） | `read_attachment`（按 64 位 id 取回被图片卸载移出上下文的原图） |
| 子代理控制（按需加载） | `list_agents`、`send_message`、`wait_agent`、`interrupt_agent`（列表/追加指令/等待/中断，内联模式支持消息） |
| 目标管理（按需加载） | `create_goal`、`get_goal`、`update_goal`（与 `/goal`、Goal Gate 共用同一份目标状态） |
| 沙箱脚本（按需加载） | `script` |
| 会话（按需加载） | `list_sessions`、`read_session_history` |
| 记忆（按需加载） | `memory_save`、`memory_search` |
| 终端（按需加载） | `terminal_open`、`terminal_send`、`terminal_read`、`terminal_signal`、`terminal_list`、`terminal_close` |
| 工作树（按需加载） | `enter_worktree`、`exit_worktree`、`worktree_list` |
| 交互（按需加载） | `ask_user` |
| MCP 资源（按需加载） | `list_mcp_resources`、`read_mcp_resource` |

> 标注「按需加载」的工具默认不携带完整 schema，仅在系统提示词的 `<deferred_tools>` 索引里留一行说明；模型直接按名字调用时由执行器当场装载并立即执行，之后照常可用。该机制在 v1.0.440 上线时把每轮输入 token 从约 9300 降到约 6000。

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
  `args_json` 必须是合法 JSON —— 通常就是该工具的参数对象（如 `{"path":"a.txt"}`），不是未加引号的裸字符串。
- 输出必须写 `sink.text(...)` / `sink.text_line(...)`（**必须带 `sink.` 前缀**）。
- 沙箱内**没有**文件系统、网络、进程、环境变量、时间、随机数——能力全部来自
  显式注入的白名单函数。
- `tools.invoke` 回调的是**与模型直调相同的执行入口**，权限判定、路径沙箱、命令
  白名单照常生效。但**审批条不在脚本内**：若某工具按当前权限模式需要用户确认
  （如 `strict` 模式或关掉「低风险自动放行」时的 `edit_file`），脚本内会**直接
  拒绝**并提示改在主对话中发起该工具，不会不审批就执行。
- 脚本**不能递归调用自身**（会导致资源上限失效）。该限制由白名单与
  按调用链计数的深度计数器**双重**保障。
- **跨调用传数据**用 `store`：

  ```rhai
  store.set("files", ["a.txt", "b.txt"]);   // 本次或后续调用可读
  let list = store.load("files");          // 缺失键返回 ()，用 `== ()` 判断
  store.remove("files");                   // 删除
  store.keys();                            // 列出全部键
  ```

  `store` 是**项目级**的（按工作目录隔离，不同项目互不覆盖），且**仅在脚本成功时
  提交** —— 脚本中途失败则写入丢弃，不会污染后续调用。CLI / GUI / headless / rpc /
  server 五个入口均启用持久化，落盘到 `~/.sinocode/script_store/<项目指纹>.json`，
  故进程重启后仍可继续「分批读同一批文件」这类跨轮次的用法。
  适合分批处理大目录时在多次脚本之间传递目标清单。
  边界如实说明：同一项目内的**会话级隔离尚未实现**；同进程内的子代理**共享**主执行器的
  项目级 store（克隆同一个 `Arc`），写入会持久化；只有独立进程的 `subagent-worker`
  以内存态起步。
- 脚本对同一工具的多次调用**不算 Doom Loop**
  （那项机制针对的是「Agent 无进展空转」，而脚本里的重复调用是模型显式编排）；
  有副作用调用的串行段仍受执行器自身的同参去重保护。
  权限、路径沙箱、命令白名单等约束全部照常生效；需用户审批的工具按上面一条处理
  （脚本内直接拒绝，不静默执行）。
- **调用顺序严格等于脚本里的书写顺序**：连续只读调用会并发执行以提速，
  但任何有副作用的调用（写文件、跑命令）都会独占执行，
  不会与前后的调用颠倒先后。
- 整次 script 调用（含所有工具执行）受 `timeout_ms` **总预算**约束，
  而不只是脚本求值阶段。预算耗尽时会中止剩余调用，但**已完成的结果仍会回填**
  给脚本，同时结果里带 `budget_exhausted` 标记 —— 不会静默丢数据。
  `tools.grep_lines` 的流式扫描也按同一 deadline 提前停扫，并回报 `timed_out=true`
  （此时 `count` 只是部分统计，不是总数）。
- 另受操作数、调用栈深度、数组/字符串大小与输出预算多重限制。操作数额度是
  **整次调用累计**的（默认 800 万），不会被多趟重放放大。
- 输出超预算时只保留首尾，**中间字节直接丢弃且事后取不回来** ——
  需要全量数据请在脚本内先聚合再输出。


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
# CLI 交互模式（默认进入 TUI，`--repl` 进入经典 REPL）
cargo run -p sinocode-cli

# sino 是同一 TUI 入口的短命令
cargo run -p sinocode-cli --bin sino

# CLI 单次执行（Headless）
cargo run -p sinocode-cli -- -p "解释 src/main.rs"

# 恢复上次会话（在 REPL 中重新打开）
cargo run -p sinocode-cli -- --resume last

# GUI 开发模式
cd gui && npm run tauri dev
```

### 安装包

每个稳定版本的安装包统一发布在 [GitHub Releases](https://github.com/chydroid/sinocode/releases) —— 由 GitHub Actions 在每个 tag 上用 MSVC 工具链构建：Linux（amd64）与 macOS（amd64 / arm64）的 tar.gz、Windows CLI（`sinocode-windows-amd64.exe.zip`）、`SinoCode_<version>_x64-setup.exe` NSIS 安装包，以及 `SHA256SUMS.txt`。

Gitee 仓库仅同步源码与 tag，不再上传 release 安装包（国内下载源后续另行提供）。

CLI 发行包包含 `sinocode.exe`（Unix 为 `sinocode`）与短命令 `sino.exe`（Unix 为 `sino`）；两者无参数启动均进入 TUI。

### 测试

```bash
# 全部 Rust 测试
cargo test --workspace

# Lint（严格模式）
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查
cd gui && npm run typecheck
```

## CLI 命令速查

| 子命令 | 说明 |
|--------|------|
| `config` | 配置管理（模型、API Key、权限等） |
| `provider` | Provider 管理（新增 / 删除 / 修改 / 启用 / 停用） |
| `plugin` | 插件管理（Skills / MCP / Commands） |
| `session` | 会话管理（list / search 跨会话语义检索 / delete / export / import / tree / verify / trajectory） |
| `schedule` | 定时任务管理（由 Skill 经 `run_command` 驱动） |
| `trace` | Token 轨迹查看（需 `SINOCODE_TRACE_FULL=1`） |
| `eval` | 评测 harness（含 `canary` 冒烟集） |
| `doctor` | 环境诊断 |
| `hotkeys` | 查看生效的 TUI 键位表（含覆盖来源与冲突诊断） |
| `models` | 列出可用模型 |
| `tools` | 列出常驻工具集 |
| `version` | 版本信息 |
| `help` | 命令帮助 |
| `completions <shell>` | 生成 Shell 补全脚本 |

交互模式支持 40+ 内置斜杠命令（`/help` 查看完整列表），并兼容 `.claude/commands/*.md` 自定义命令。

## 旧版数据迁移

旧产品名称下的用户数据会在首次启动时自动迁移，无需手工操作。Tauri / WebView2 应用标识符刻意保持不变，以保留登录态与缓存。更名历史见 [CHANGELOG.md](CHANGELOG.md)。

## 兼容性

- **Claude Code**：兼容 `.claude/skills/<name>/SKILL.md`、`.claude/commands/*.md`、`.claude/hooks/hooks.json`、`AGENTS.md`
- **MCP**：兼容 `.mcp.json`（`mcpServers` 字段）与 `.sinocode/mcp.json`；可作为 MCP Server 通过 stdio 暴露工具
- **模型 API**：兼容 OpenAI / Anthropic 协议；本地模型通过 Ollama / LM Studio 接入

## 文档

- [变更历史](CHANGELOG.md) — 各版本更新记录
- [品牌资产](resources/brand/brand-mark.svg) — 机器人图标的矢量源；[gen_brand.py](resources/brand/gen_brand.py) 是唯一几何源，改图标请改它再重新生成全套产物（终端网格 / PNG / SVG / 桌面图标）
- [JSON 输出契约](docs/json.md) — `--output-format` 的 JSON / JSONL 事件形状
- [RPC 协议](docs/rpc.md) — `--mode rpc` 双向协议、请求/响应与事件约定
- [SDK 与嵌入边界](docs/sdk.md) — HTTP/SSE 接口、库嵌入现状与未提供的稳定 SDK
- [MCP 协议一致性门禁](docs/mcp-conformance.md) — 离线 conformance 套件、基线判定与官方套件接入条件
- [模型反复切换复盘](docs/model-failover-2026-11-30.md) — 提供商冷却为何被误判成「模型不存在」，以及现在的选路口径
- [主循环对标 Pi/DSH 差距分析](docs/pi-dsh-loop-gap-2026-12-26.md) — PrepareRequest 钩子的路由主路径覆盖与「结果未知」工具占位口径，含已排除候选清单
- [安全政策](SECURITY.md) — 漏洞报告渠道、数据/权限边界与依赖可复现性约束

## 许可证

[Apache License 2.0](LICENSE)
