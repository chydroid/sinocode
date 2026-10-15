# OpenViking 上下文插件 + 可扩展插件安装入口 - 需求规格

## Overview
- **Summary**：为 SinoCode 增加一个可扩展的「内置插件目录 + 一键安装」体系，首款插件为火山引擎 OpenViking 上下文数据库连接器（MCP 工具按需加载 + 记忆技能）；同时在设置窗口新增「插件」Tab，并借鉴 OpenViking 理念完善 SinoCode 已有的持久记忆（检索预算、任务完成自动沉淀）。
- **Purpose**：让 LLM 在长任务/跨会话场景下能取到足够的历史信息，且插件工具「不用就不花 token」；用户安装插件有统一入口，后续新插件可低成本接入。
- **Target Users**：SinoCode GUI 用户（主）；CLI/server 用户共享同一套插件 MCP 接线。

## Goals
- 设置中出现「插件」Tab：官方插件卡片一键安装（表单收集参数 → 落盘到 `~/.sinocode/plugins/<id>/`）、停用/启用、卸载、改参重装、连接测试。
- OpenViking 插件：纯连接器形态，对接用户自填的 OpenViking 服务（火山引擎云服务 URL+Key、自建远程、或用户自行部署的本机 `http://127.0.0.1:1933`）。SinoCode 不负责安装 openviking-server 本体。
- MCP 工具按需加载：插件启用后、模型未激活对应技能前，`mcp__openviking__*` 工具 schema 不进入请求 tools 数组；常驻成本仅一行技能元数据。
- 插件包声明的 MCP 服务器真正接线（现状：解析了但从不连接），支持 stdio 与 http 两种传输。
- 借鉴 OpenViking 完善内置持久记忆：检索注入有预算上限；任务正常完成时复用已有任务摘要自动沉淀一条去重、限长的决策/经验记忆（可开关），全程零额外 LLM 调用。
- 插件目录可扩展：新增一款内置插件 = 增加一个目录条目 + 一个文件生成器，安装/状态/启停/卸载链路全部复用。

## Non-Goals
- 不托管、不自动安装 openviking-server（pip/Go/C++ 重依赖链）；不做 OpenViking Helper、不做 OAuth 2.1 授权流程（仅支持无鉴权本地模式与 API Key Bearer 模式）。
- 不做基于外部 Node/Python 脚本的 hooks 全自动召回/沉淀（平台依赖重）；自动召回继续走内置 FTS5 本地检索，自动沉淀走内置 Rust 路径。
- 不新增/删减内置工具数量（维持现有默认 13 + GUI 按需 3 的约束）；不改 MCP 设置 Tab 的既有交互。
- 不做插件市场（marketplace）新源运营、不做插件版本升级 UI（后续迭代）。

## Background & Context
- OpenViking（github.com/volcengine/OpenViking）：Agent 上下文数据库，viking:// 文件范式组织 memories/resources/skills，L0/L1/L2 分层；服务默认 `http://127.0.0.1:1933`，内置 MCP 端点 `/mcp`（streamable HTTP），本地模式免鉴权，远程用 `Authorization: Bearer <key>` 或 `X-Api-Key`；MCP 工具含 find/search/read/list/grep/glob/remember/add_resource/forget/health/tree/write/edit/add_skill。官方 Agent Plugins 包 = MCP 声明 + 4 个 SKILL.md 技能；本地部署需 Python 3.10+/Go 1.22+/C++ 编译器与火山 Ark embedding key，依赖重。火山引擎提供托管云服务。
- 现有插件框架（crates/sinocode-plugins）：插件包位于 `~/.sinocode/plugins/<名>/`（含 `.claude-plugin/plugin.json`），可含 skills/hooks/commands/subagents/`mcp/servers.json`；禁用列表 `~/.sinocode/disabled_plugins.json`；技能元数据常驻、`load_skill` 工具按需加载正文（SkillLoader，[runtime.rs](file:///e:/develop/sinocode/crates/sinocode-plugins/src/runtime.rs)）。
- 现状缺口：`ClaudeCodePlugin.mcp_servers` 解析后无任何消费方（[compat.rs](file:///e:/develop/sinocode/crates/sinocode-plugins/src/compat.rs) L689-L746），插件声明的 MCP 服务器从不连接；GUI 持久化 MCP 仅支持 stdio（[mcp.rs](file:///e:/develop/sinocode/crates/sinocode-tools/src/mcp.rs) `McpServerConfig`），但底层已有 `McpTransportConfig::Http{url,headers}` 与 `McpClient::from_transport_config`。
- 现有持久记忆（[persistent_memory.rs](file:///e:/develop/sinocode/crates/sinocode-core/src/persistent_memory.rs)）：SQLite FTS5 + Markdown 双层；每轮 `inject_context(用户消息, 5)` 检索 top-5 折叠为当轮 user 消息的 `<retrieved_context>` 前缀（[agent.rs](file:///e:/develop/sinocode/crates/sinocode-core/src/agent.rs) L6409-L6450，run/run_single 两路径一致）；仅显式 add 的内容可检索；GUI 已注入 store（lib.rs L2322）。
- Agent 已具备 MCP 动态注册/注销与后台晚注册机制（agent.rs L5092/L5106/L5181、`mcp_late_register_resolved`、会话切换清理点 L3194 附近）。
- 安装链路已有 Tauri command `install_plugin`（本地目录/Git URL/市场引用）与 PluginManager 浮窗（工具栏进入，[PluginManager.tsx](file:///e:/develop/sinocode/gui/src/components/PluginManager.tsx)）；设置窗口 Tab 定义在 [Settings.tsx](file:///e:/develop/sinocode/gui/src/components/Settings.tsx) L88-L109，无插件入口。
- 用户决策（2026-10-01）：① 不强制装 OpenViking 本体，优先连接器形态并完善已有记忆；② MCP 工具必须按需、不做全量常驻；③ 入口放设置内新 Tab；④ 插件包内置随程序分发、一键落盘。

## Functional Requirements
- **FR-1 内置插件目录**：sinocode-plugins 提供内置 catalog（代码内置，不依赖网络）。每个条目含：id、显示名、描述、版本、官网、参数表单 schema（字段 id/标签/是否必填/默认值/是否密钥/占位提示）、文件生成器（参数 → 插件包相对路径文件列表）。首款条目 `openviking`。
- **FR-2 OpenViking 插件包内容**：安装后生成
  - `.claude-plugin/plugin.json`（标准清单）；
  - `mcp/servers.json`：`{"x-sinocode-on-demand":true,"mcpServers":{"openviking":{"type":"http","url":"<base>/mcp","headers":{...}}}}`；base 为用户填写的服务地址，安装器负责规范化（去尾 `/`、无 `/mcp` 后缀时补 `/mcp`）；API Key 为空时不写 headers（本地免鉴权），非空时写 `Authorization: Bearer <key>`；
  - `skills/openviking-memory/SKILL.md`：精简中文记忆工作流技能（触发场景：跨会话/「上次/记住/回忆」/长任务找历史经验；先 search/find 后 read、先 L0/L1 摘要后 L2 全文；任务完成或用户明确要求时 remember/add_resource；工具不可达时降级跳过不阻塞任务；避免无谓每轮检索），含 YAML front matter（name/description/triggers/tags），正文 ≤ 800 汉字。
- **FR-3 插件 MCP 接线**：宿主（GUI/CLI/server）加载插件运行时后，调和（reconcile）所有启用插件包的 MCP 声明：解析为 `McpTransportConfig`（支持 stdio/http）；非按需服务器按现有 MCP 启动策略异步连接注册；按需服务器仅登记不连接；与用户自有 MCP 同名时用户配置优先、跳过插件项；停用/卸载/改参重装后对应客户端停止、工具注销、配置刷新（复用现有 reload_plugin_runtime）。
- **FR-4 按需激活**：启用 on-demand 插件时不连接不注册；当模型在会话内成功调用 `load_skill` 加载属于该插件包的技能（由 SKILL.md 路径的 `/plugins/<包名>/` 归属判定）时，宿主懒连接其声明的 MCP 服务器（30s 超时），list_tools 后注册进当前会话 registry 与共享 mcp_clients；同会话重复激活只连接一次；连接失败在 load_skill 工具结果中追加一行中性降级提示（服务不可达 + 引导去设置检查 URL/Key），任务继续；会话结束/切换/项目切换时注销工具并停止懒连接客户端。
- **FR-5 Tauri 命令**：`catalog_list`（条目元数据 + 每条安装状态：未安装/已启用/已停用 + 连接状态）、`catalog_install(id, params)`（落盘 + 自动启用 + 运行时刷新）、`catalog_uninstall(id)`（删目录 + 停止注销客户端 + 刷新）、`catalog_set_enabled(id, bool)`、`catalog_test_connection(id 或 url/key)`（对 `/mcp` 做 initialize 级探活，超时 10s，返回 ok/error 文案）。
- **FR-6 设置「插件」Tab**：新增 Tab（FiPackage 图标、i18n 中英文案）。分区：
  1. 官方插件：catalog 卡片列表，未安装显示「安装」展开内联表单（OpenViking：服务 URL 默认 `http://127.0.0.1:1933`、火山云示例占位、API Key 选填密码框、「测试连接」）；已安装显示状态徽标、停用/启用、卸载、修改参数（同表单重新生成）；
  2. 本地持久记忆（内置）：存储路径、条目总数（只读展示）、「任务完成自动沉淀经验记忆」开关（默认开）；
  3. 高级安装：本地目录路径 / Git URL 输入框（复用 install_plugin）+「打开完整插件管理器」按钮（跳转现有 PluginManager 浮窗）。
- **FR-7 持久记忆完善**：
  - 检索注入预算：`inject_context` 输出受字符预算上限约束（默认 1500 字符，配置可调），按 FTS rank 顺序装填、单条超长截断并加省略标记；零命中零注入；
  - 自动沉淀：任务正常完成且本轮已有任务摘要产物时，复用该摘要（不新增 LLM 调用）裁剪为 ≤500 字符的 decision 类记忆，标题指纹去重（同标题 24h 内不重复写）、总量防护（失败静默 warn，绝不阻塞收尾）；开关接入 config（`memory.auto_capture` 默认 true）与 FR-6 卡片；
  - 现有每轮 FTS 召回时机不变（本地检索、零 LLM 成本）。
- **FR-8 健壮性**：插件 MCP 全部异步连接，不阻塞 GUI 启动与首轮对话；插件包文件损坏/JSON 非法时跳过该插件并 warn，不影响其他插件与宿主；API Key 在 UI 掩码显示（`••••`），不回显明文。

## Non-Functional Requirements
- **NFR-1 性能**：全新会话（未激活插件技能）tools 数组相对无插件环境零增量；技能元数据行数 = 插件技能数 × 一行；激活后懒连接超时 30s、探活超时 10s。
- **NFR-2 质量**：`cargo test --workspace` 全绿、`cargo clippy --workspace --all-targets` 零警告、前端 `tsc` 与 vite build 通过；新增逻辑具备 Rust 单测/集成测试覆盖。
- **NFR-3 兼容**：现有 stdio MCP、市场/Git/本地插件安装、PluginManager 浮窗、disable_plugins 持久化行为不回归；旧 `mcp/servers.json`（无 x 标记）按非按需常驻连接处理（语义与现状预期一致）。
- **NFR-4 安全**：密钥仅写入用户目录下插件包文件（与现有 mcp_servers.json 同等信任边界），不落日志、不进错误回显；只允许 http/https scheme（复用现有 URL 校验）。
- **NFR-5 可扩展**：新增内置插件不需要改 Tauri 命令、设置 Tab 状态机与激活链路；catalog 条目驱动 UI 与安装。

## Constraints
- **Technical**：Tauri 2 + React 18 + Rust workspace；MCP HTTP 传输与 streamable HTTP 握手已存在于 sinocode-tools；插件加载器对插件包只认含 `.claude-plugin/plugin.json` 的目录；Windows + PowerShell 7 为主要运行环境。
- **Business**：遵循版本铁律（本次 1.0.407 → 1.0.408，四文件同步 + CHANGELOG）；完成后默认走完整 Gitee 打包发布流程。
- **Dependencies**：OpenViking 服务由用户自备（云或自建）；测试 MCP HTTP 通路使用本地 mock（沿用 mcp.rs 既有 HTTP 测试设施）。

## Assumptions
- 火山云 OpenViking MCP 路径同为 `<服务基址>/mcp` 且接受 Bearer 鉴权（官方 MCP 通用配置即此格式）；若云服务基址已含 `/mcp`，安装器不重复追加。
- 用户主要诉求是「长上下文有信息」，自动沉淀默认开启带来的少量低质量记忆可被去重/限长/开关接受。
- 现有 load_skill 工具执行路径能拿到已加载技能的 SKILL.md 文件路径（SkillLoadedContent 已含路径信息；如缺失则在该结构补字段）。

## Acceptance Criteria

### AC-1: 目录安装 OpenViking 插件包落盘正确
- **Type**: `rule`
- **Given**: 干净用户目录（`~/.sinocode/plugins/openviking` 不存在）
- **When**: 调用 `catalog_install("openviking", {url:"https://ov.example.com/", api_key:"k1"})`
- **Then**: 生成 `.claude-plugin/plugin.json`、`mcp/servers.json`（url 规范化为 `https://ov.example.com/mcp`、headers 含 `Authorization: Bearer k1`、含 `x-sinocode-on-demand:true`）、`skills/openviking-memory/SKILL.md`（front matter 合法、正文 ≤800 汉字）
- **Pass Condition**: Rust 单测断言全部文件存在且 JSON/字段精确匹配；api_key 留空时 headers 缺省
- **Evidence**: sinocode-plugins catalog 单元测试日志

### AC-2: 未激活时工具 schema 零注入
- **Type**: `rule`
- **Given**: OpenViking 插件已启用，服务端可达或不可达均可，当前会话尚未调用 load_skill
- **When**: 构建任意一轮请求的工具清单
- **Then**: tools 数组不含任何 `mcp__openviking__*`；技能清单仅含 openviking-memory 的一行元数据（name+description）；未发生任何到 OpenViking 服务的网络连接
- **Pass Condition**: 集成测试抓 registry 工具名集合 + 连接计数为 0
- **Evidence**: agent + plugins 集成测试

### AC-3: load_skill 激活后工具可用、会话结束即注销
- **Type**: `rule`
- **Given**: 测试用 mock HTTP MCP 服务（返回 ≥1 个工具），插件指向该 mock
- **When**: 会话内执行 `load_skill("openviking-memory")`
- **Then**: 同会话 registry 出现 `mcp__openviking__*` 且可调用；重复 load_skill 不产生第二次连接；执行会话重置/切换后这些工具注销、客户端停止
- **Pass Condition**: mock 服务器收到恰好 1 次 initialize 连接；重置后 registry 无该前缀工具
- **Evidence**: 带 mock MCP 服务的 Rust 集成测试

### AC-4: 服务不可达降级不阻塞
- **Type**: `rule`
- **Given**: 插件 URL 指向不可达端口
- **When**: 模型激活技能
- **Then**: 30s 内（实际立即失败）load_skill 仍成功返回技能正文，工具结果尾部出现一次中性「服务不可达，去设置检查」提示；本轮对话与后续轮次正常进行，无 openviking 工具
- **Pass Condition**: 集成测试断言工具成功 + 提示文案 + 无 panic/错误中断
- **Evidence**: 集成测试

### AC-5: 插件 MCP 调和与生命周期
- **Type**: `rule`
- **Given**: 含非按需 http MCP 声明的插件包与 openviking 按需包各一
- **When**: GUI 启动加载插件；随后停用、再启用、卸载
- **Then**: 启动时仅非按需服务器连接注册；停用即时注销、启用即时重连、卸载删目录并注销；与用户 MCP 同名服务器不被插件覆盖
- **Pass Condition**: 对调和函数的单元测试（用 mock/假 transport 记录连接事件）覆盖四种状态迁移与同名跳过
- **Evidence**: sinocode-plugins/宿主接线测试

### AC-6: 设置插件 Tab 端到端
- **Type**: `rule`
- **Given**: GUI 启动
- **When**: 打开设置 → 插件 Tab：看到 OpenViking 卡片（未安装）→ 填 URL 测试连接（失败有明确文案）→ 安装 → 状态变已启用 → 停用/启用/卸载；切换自动沉淀开关并持久化
- **Then**: 所有操作有 loading/成功/失败反馈；密钥框掩码、刷新后不回显明文；高级安装的本地/Git 入口可完成一次安装
- **Pass Condition**: 前端构建通过 + 手工冒烟清单全过（记录于任务证据）
- **Evidence**: 浏览器/打包 GUI 冒烟记录

### AC-7: 持久记忆预算与自动沉淀
- **Type**: `rule`
- **When**: ① 注入多条 FTS 命中合计超过 1500 字符；② 任务正常完成且存在摘要、开关开启；③ 同标题 24h 内再次完成
- **Then**: ① 注入文本 ≤1500 字符且按 rank 截断有标记；② 新增 1 条 ≤500 字符 decision 记忆；③ 不产生第二条重复记忆；开关关闭时②不写入
- **Pass Condition**: persistent_memory/agent 单元测试覆盖三场景
- **Evidence**: 测试日志

### AC-8: catalog 可扩展性
- **Type**: `rule`
- **When**: 开发者仅在 catalog.rs 增加一个条目（含生成器）
- **Then**: catalog_list 自动返回、设置自动出卡片、安装/启停/卸载/测试连接零新增胶水代码
- **Pass Condition**: 代码审查确认 FR-5 命令与设置卡片均由条目数据驱动；单测用一个最小假条目走通安装/卸载
- **Evidence**: 单测 + review 核查

### AC-9: 不回归与全量质量门
- **Type**: `rule`
- **Pass Condition**: `cargo test --workspace` 全绿、`cargo clippy --workspace --all-targets` 零警告、前端 tsc + vite build 通过；stdio MCP 与既有插件市场功能手工抽查正常
- **Evidence**: 命令输出归档

### AC-10: SKILL.md 质量
- **Type**: `rubric`
- **Dimension**: 技能指令的精简度与可执行性
- **Scale**: 1-5
- **Anchors**: 1 = 冗长或缺失关键工作流；3 = 覆盖召回/沉淀/降级但有废话；5 = ≤800 汉字，触发时机、检索顺序（search→read、L0/L1→L2）、沉淀时机、不可达降级、禁止滥用五条齐备且无废话
- **Pass Threshold**: >= 4
- **Evidence**: review 评阅

### AC-11: 设置 Tab 交互一致性
- **Type**: `rubric`
- **Dimension**: 新 Tab 与现有设置页视觉/交互一致性（主题变量、徽标样式、反馈 toast、中英文案完整）
- **Scale**: 1-5
- **Anchors**: 1 = 风格割裂/无反馈；3 = 功能完整但样式或文案有瑕疵；5 = 与 MCP Tab 同等完成度
- **Pass Threshold**: >= 4
- **Evidence**: review 截图/冒烟
