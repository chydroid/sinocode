# 插件 / 自动安装 / 按需 MCP 能力评估与改进（2026-11）

> 目标：评估 SinoCode 在「调用插件、自动安装插件、自动使用 MCP（Playwright 浏览器操作、联网搜索）完成复杂任务」上的能力，参考 Pi 的做法补齐短板。
> 结论先行：基础设施（插件包、按需 MCP 中枢、代理继承）已具备，但**能力入口缺失**——Playwright / Tavily 不在内置编目里，用户必须手工敲 `npx` 命令并自配代理；且按需 MCP 只在「包内技能被加载」时激活，缺 SKILL.md 的包永远不会连上。本轮已补齐。

---

## 1. 现状评估

| 环节 | 现状 | 结论 |
|---|---|---|
| 插件调用 | `PluginCompatLayer` 扫描插件包，`mcp/servers.json` 声明 MCP；`ToolRegistry` 注册工具 | 完整 |
| 自动安装 | 内置编目 `catalog.rs`：参数化生成插件包 → 落盘 → `reload_plugin_runtime` | 机制完整，但只有 OpenViking 一个条目 |
| 按需 MCP | `OnDemandMcpHub`：`x-sinocode-on-demand` 的服务器在**包内技能被加载**时才懒连接 | 机制完整，依赖 SKILL.md |
| 代理 | GUI 启动时规范化 `HTTP(S)_PROXY`；stdio 子进程默认继承父进程环境 | 可用 |
| 浏览器自动化 | 无内置条目；用户需手工配置 `npx @playwright/mcp` | **缺口** |
| 联网搜索 | 内置 `web_search`/`web_fetch` 可用；Tavily 结构化搜索无入口 | **缺口** |

## 2. 发现的问题

1. **Playwright / Tavily 不在内置编目**：设置页无法一键安装，用户要自己敲命令、自己配代理，实际不可用。
2. **按需 MCP 激活链断裂**：`OnDemandMcpHub::note_skill_loaded` 只认插件包内技能路径；只生成 `servers.json` 的包永远不会被激活。
3. **密钥状态回显只认 HTTP 头**：`plugin_catalog::read_installed` 只读 `headers/Authorization`，stdio 侧 `env.TAVILY_API_KEY` 永远显示「未设置」，表单无法回填。
4. **必填密钥重装被误判**：`install_builtin` 先做必填校验再保留旧密钥，Tavily 这类必填密钥留空重装会直接报错。
5. **密钥保留逻辑写死 OpenViking**：`preserve_secrets` 只处理 `openviking` + Bearer 头，新增条目无法复用。

## 3. 本轮实施

- `crates/sinocode-plugins/src/catalog.rs`
  - 新增 `playwright`、`tavily-search` 两个内置条目，走同一套 `install_builtin` 流程。
  - `generate_playwright`：生成 `npx -y @playwright/mcp@latest` 的 stdio 声明 + `skills/playwright-browser/SKILL.md`；不写 `PLAYWRIGHT_BROWSERS_PATH`（Playwright 不展开 `~`，默认目录按平台正确选择）。
  - `generate_tavily`：生成 `npx -y tavily-mcp@latest` + `env.TAVILY_API_KEY` + `env.TAVILY_BASE_URL=https://api.tavily.cn`（与手工安装路径一致）+ `skills/tavily-search/SKILL.md`；缺密钥直接报错。
  - 参数新增 `secret_pointer` / `secret_prefix` 元数据，`preserve_secrets` 改为通用实现（按指针读取旧值、剥离前缀）。
  - 调整 `install_builtin` 顺序：先保留旧密钥，再做必填校验。
- `crates/sinocode-tools/src/mcp/mod.rs`
  - stdio spawn 前把 `npm` / `npx` / `yarn` / `pnpm` 解析到 PATH 中的 `.cmd` 完整路径。Windows 的 `CreateProcess` 只自动补 `.exe`，直接 spawn `npx` 会 `program not found`（内置插件此前受此影响）。
- `gui/src-tauri/src/plugin_catalog.rs`
  - `read_installed` 按 `secret_pointer` 读取密钥状态，HTTP 头与 stdio env 两种形态都能正确回显。
- 测试：新增 Playwright/Tavily 渲染、技能文件随包下发、Tavily 必填校验、env 密钥重装保留、Windows npx shim 解析等用例。

## 4. 验证

- `cargo test -p sinocode-plugins --lib catalog`：9 项全部通过。
- `cargo test -p sinocode-tools --lib test_stdio_program_resolves_npm_shim_to_cmd`：通过（本机实测 `Command::new("npx")` 报 `program not found`，`npx.cmd` 正常）。
- `cargo check -p sinocode-gui`：通过。
- `cargo build -p sinocode-plugins -p sinocode-gui`：通过（仅链接器 manifest 警告）。

## 5. 使用方式

设置 → 插件 → 官方插件：
- 「Playwright 浏览器自动化」→ 一键安装（无需参数），首次调用会下载 Chromium 内核。
- 「Tavily 联网搜索」→ 填 API Key 后一键安装。
安装后技能进入技能索引；模型按需加载技能时，`OnDemandMcpHub` 懒连接对应 MCP 并注册工具。
