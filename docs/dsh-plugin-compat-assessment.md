# DSH 插件兼容性评估（2026-12-13）

> 议题：能否改造 SinoCode，使其能安装并运行 DSH Plugin Hub（dsh-plugin.org）的**绝大多数**社区插件，
> 从而替代 SinoCode 现有插件市场。
> 结论：**不可行（对"绝大多数"这一目标）**。现有诚实拒绝是正确行为，应保留。
> 本文给出完整取证与分类分析，并列出真正可行的子集与未来可选立项。

## 0. 结论先行

- DSH 插件是 **Node 进程内、绑定 DSH cordis 宿主（约 50 个服务）的运行时扩展**，不是声明式技能包。
- 已知 Hub 旗舰样本（`dsh-our-free-model`、`ds-harness-remote`）分别属于 **LLM 供应商/适配器型** 与
  **远程控制运行时型**——这两类在 SinoCode 的 Rust agent + Tauri GUI 架构下**无法忠实桥接**。
- 唯一可忠实桥接的是**工具型插件**（`ctx.tools.register(defineTool(...))`），但需要引入 Node 运行时依赖、
  维护 cordis 宿主 shim，且覆盖率无法保证占"绝大多数"。
- **技能型仓库（含 SKILL.md）今天已经能装**（`alchaincyf/huashu-design` 真实网络 e2e 通过）。
- 因此"绝大多数 DSH 插件可用"这一目标**达不到**；按用户"实在不行就算了"的口径，**不启动改造**，
  保留 `dsh.rs` 的诚实拒绝。下文第 8 节给出若未来要立项时的最小子集方案与代价。

## 1. 调研方法与证据来源

- DSH 源码：`D:/develop/sinocode-ref/deepseek-harness`（MIT，`LICENSE:1-3`）。
- 真实社区插件样本：`D:/develop/_research/dsh-our-free-model`（真 DSH 插件）；
  `D:/develop/baizhi-plugin` 经核实**不是** DSH 插件（magpie/opencode 供应商插件，`plugin/package.json:2,6,23`），排除。
- SinoCode 侧：`crates/sinocode-plugins/src/{dsh,marketplace,compat,skills,sdk_wasm,runtime,hooks}.rs`、
  `crates/sinocode-tools/src/registry/mod.rs`、`crates/sinocode-core/src/agent/mcp_tools.rs`、`docs/sdk.md`。
- 三波并行子代理调研 + 主会话直接读关键文件核对。**未拿到 dsh-plugin.org 在线目录**（子代理无网络工具，
  主会话未发起在线抓取），故覆盖率**无法定量**；但第 5 节的架构分类分析已足以定性判定。

## 2. DSH 插件系统技术事实（附证据）

| 事实 | 证据 |
|---|---|
| 运行时 = vendored cordis fork `@deepseek-ai/cordis` 4.2.0-alpha.3（npm 已有 4.0.2 稳定版） | `vendor/cordis/package.json:2-4`；`docs/dependency-catalog.json:376-377` |
| 加载器 = `@deepseek-ai/cordis-plugin-loader`，走 **Node 原生 ESM 模块钩子**（`node:module` 的 `getModuleJobForImport/resolve/load`），插件是 **Node 进程内 JS 模块，无沙箱隔离** | `vendor/loader/package.json:2-4`；`vendor/loader/src/internal.ts:1,58-63` |
| 插件 = 导出 `name`/`inject`/`apply(ctx, config)` 的 TS/JS 模块（函数/对象/类三形态） | `docs/user/develop/basic/index.md`（"A plugin is a TypeScript module that exports an apply function"） |
| 工具型插件 API：`ctx.tools.register(defineTool({name,description,parameters,output:{schema,render},execute}))`，来自 `@deepseek-ai/dsh-tools` | `docs/user/develop/basic/tool.md` |
| cordis 五概念：服务占 `ctx.<key>`、`inject` 门控加载序、类型化事件（`emit/waterfall/parallel/serial/bail` 五种 dispatch）、`ctx.effect()` 可逆注册 | `docs/cordis-primer.md:7-13,19-25` |
| 宿主服务规模：`packages/` 下约 50 个包（llm/session/shell/mcp/skill/subagent/web/tools/commands/credentials/…） | `packages/` 目录 listing |
| profile = bundle 有序列表（`web = dsh-base + dsh-web-app`）；"按 profile 过滤"实为**按 surface bundle 分层**，web UI 插件行只存在于 web bundle | `packages/util/official-bundles/src/bundles.ts:10-24`；`apps/cli/src/profile-boot.ts:80-87` |
| `dsh plugin add` = 把参数转发给 profile 目录内的 **pnpm** | `apps/cli/src/args.ts:197-211`；`packages/boot/plugin-manager/src/operations.ts:305,386` |
| 核心宿主包**已发布公共 npm**：`@deepseek-ai/dsh`、`dsh-tools`、`dsh-llm`、`dsh-commands`、`dsh-credentials`、`dsh-acp`、`dsh-base`、`dsh-headless` | `docs/dependency-catalog.json:2-11,1396,1468,1828,2968-2969`；各 `package.json` `publishConfig.access: public` |
| 插件索引 = 单个静态 JSON（format 1），`plugins[].{name,title,description,repository.url,versions[].{version,source{type:npm\|git,url,commit,path},engines.dsh}}`；**DSH 本体不内置索引源**，dsh-plugin.org 是第三方索引 | `docs/user/guide/plugin-market.md:23,39-79`；`packages/boot/plugin-market/README.md:27` |
| DSH 的 MCP 包**只有 client**（连外部 MCP server、调其工具），**没有把自身工具暴露为 MCP server** 的代码 | `packages/mcp/README.md`（"connect external MCP servers, call their tools"）；包仅 mcp-client/mcp-manager/mcp-resources/mcp-account |
| DSH 有 **ACP automation server**：外部程序可经 JSON-RPC stdio 驱动持久 DSH agent（建/列/恢复/关会话、挂 MCP、选模型、prompt、取消） | `packages/acp/README.md`（"automation-only server … over the standard Agent Client Protocol"） |

### 2.1 真实社区插件样本：`dsh-our-free-model`

- 入口为 cordis 函数式插件：`export const name` / `export const inject = ['llm']` / `export function apply(ctx, config)`
  （`index.js:65,107,135`）。
- peerDependencies：`@deepseek-ai/cordis`、`dsh-commands`、`dsh-credentials`、`dsh-llm`、`schemastery`
  （`package.json:56-72`）；`dsh.bundle.patch` + `dsh.client{platform:"web"}` 声明。
- 宿主服务/事件使用清单（`index.js`）：
  - `ctx.llm.registerAdapter / registerConfigurableProviders / registerModelDiscovery`（:423-432,446）
  - `ctx.inject(['credentials','commands','llm'])`（:1017）
  - `ctx.inject(['webServer'])` + `server.register({kind:'prefix'/'exact', path:'/api/our-free-model'…})`（:1356-1362,1542）
  - 事件 `loader/volatile-update`（on）、`llm/adapters-updated`（emit）
  - 可选服务 `ctx.get('profileContext')`（:186）、`ctx.get('attachments')`（:1618）
  - `ctx.effect` 清理、`ctx.fiber.entry.options.id`、`ctx.logger`
- 形态判定：**LLM 供应商/适配器型 + 附带 Web 设置页**。它扩展的是 DSH 的推理栈与 DSH 的 web 前端，
  不是 SinoCode 的 Rust provider 栈或 Tauri GUI。

### 2.2 `ds-harness-remote`

- DSH cordis 运行时插件（**P2P 远程访问**，TS bundle），仓库无 SKILL.md/技能内容。
  证据：`CHANGELOG.md:35-37`（v1.0.652 真实网络 e2e "诚实拒绝、零落盘"）；
  `dsh.rs:632-653` 测试夹具（npm 名 `ds-harness-remote` 0.6.10，repo `liguobao/ds-harness-remote` monorepo
  `packages/plugin`，keywords `["dsh","dsh-plugin"]`，`dsh.bundle.patch`）。
- 形态判定：**远程控制运行时型**，钩 DSH 会话/agent 内部，SinoCode 无对应表面。

## 3. SinoCode 现有扩展点（附证据）

| 能力 | 证据 |
|---|---|
| DSH 命令兼容层：解析 `dsh plugin add`、归一 git/npm 源、`is_dsh_bundle` 判定（keywords 含 `dsh-plugin` 或 `dsh.bundle` 为对象）、**诚实拒绝** cordis TS bundle | `dsh.rs:45-95,114-194,355-359,406-420` |
| 现有插件市场：curated 源（anthropics/claude-plugins-official、anthropics/skills、openai/skills、deepseek-harness、pi-skills 等），`.claude-plugin/marketplace.json` 格式，`install_from_git` 带 GitHub 代理回退 | `marketplace.rs:559-662,1345,2357-2407` |
| 技能渐进披露（SKILL.md 描述符常驻、正文按需）；Claude Code 插件兼容（含 `mcp_servers` 声明） | `skills.rs:4-8,16-49`；`compat.rs:50-76` |
| **MCP client 生产级**：stdio 单常驻 reader、eager + deferred 工具注册、轮次边界刷新、用户级 `%APPDATA%\sinocode\mcp_servers.json` + 项目级 `.mcp.json`/`.sinocode/mcp.json`、GUI `install_mcp_skill` dry-run 验证 | `registry/mod.rs:887-956,794-848`；`agent/mcp_tools.rs:460,522-553`；`gui/src-tauri/src/commands/mcp.rs:134-139,219-248`；`mcp/mod.rs:129-176` |
| **扩展可注册新工具**：`register_extension_tools` / `register_sdk_extension_tools` / `ExtensionToolWiring::register_tools_into`（撞名拒绝、不覆盖 builtin） | `hooks/mod.rs:660`；`runtime.rs:405`；`sdk.rs:264,320` |
| WASM 扩展：wasmtime WIT component model，`extension-wasm` **有意默认关闭**（约 20MB 编译增量） | `sdk_wasm.rs:1-24,38-49`；`Cargo.toml:46-51`；`docs/sdk.md:109-110` |
| Rust workspace **无内嵌 JS 运行时**（无 boa/quickjs/deno_core/v8）；spawn node 仅见于 `code_validation.rs` 语法探测（可选）与测试 | `code_validation.rs:1353,1552`；`mcp_lifecycle.rs:32` |
| 本机 Node v24.14.0 + pnpm 11.13.1 可用（开发机；**发布产物是否要求用户装 Node 未核实**） | `node --version` / `pnpm --version` 实测 |

## 4. 插件形态分类与可桥接性（核心判定）

| 形态 | 典型 API | 能否在 SinoCode 忠实运行 | 原因 |
|---|---|---|---|
| **技能型**（仓库含 SKILL.md） | 无运行时 | ✅ **今天已支持** | 走 `dsh.rs`/`marketplace.rs` 技能安装路径（huashu-design e2e 通过） |
| **工具型** | `ctx.tools.register(defineTool)` | ⚠️ 可桥接（需 Node sidecar + cordis shim + MCP 桥） | API 面小且定义清晰；SinoCode MCP client 是现成通道。但需 Node 依赖 + shim 维护 |
| **命令型** | `dsh-commands` | ⚠️ 部分 | 命令处理器接收 DSH ctx（session/interaction），语义映射不完整 |
| **事件/钩子型** | `ctx.on('…')` waterfall/serial | ⚠️ 部分 | DSH 事件 ≠ SinoCode HookEvent；waterfall/serial dispatch 无对应（hooks 仅 Gate/Observer） |
| **LLM 供应商/适配器型** | `ctx.llm.registerAdapter/…` | ❌ 不可 | 扩展 DSH 推理栈；SinoCode provider 是 Rust 原生，含自有 streaming/retry/compaction 预算与只读观测契约。要用它须把 SinoCode 推理整体路由进 DSH——替换 provider 栈，触碰受保护契约 |
| **Web UI 型** | `dsh.client{platform:web}` + `webServer.register` | ❌ 不可 | 绑定 DSH React web 前端；SinoCode GUI 是 Tauri，组件树与 IPC 完全不同，无法移植 |
| **远程控制/运行时型** | 钩 DSH session/agent 内部 | ❌ 不可 | SinoCode 无对应宿主表面（ds-harness-remote 即此类） |

**关键观察**：已知 Hub 旗舰样本 `dsh-our-free-model`（LLM 供应商 + Web）与 `ds-harness-remote`（远程控制）
**恰好都落在 ❌ 不可桥接的两类**。官方教程主推的"工具型"虽可桥接，但无证据表明它占 Hub 的"绝大多数"。

## 5. 三条技术路线评估

### 路线 A：Node sidecar + cordis shim + MCP 桥（仅工具型）
- SinoCode 把 DSH 工具插件装进托管目录，npm 装 `@deepseek-ai/cordis` + `dsh-tools`，跑一个 Node 宿主脚本：
  建 cordis Context、提供 `ctx.tools`/`ctx.effect`/`ctx.on`/`inject` 门控 shim，收集 `defineTool` 注册，
  以 **MCP stdio** 暴露给 SinoCode 现有 MCP client。
- 覆盖：工具型 ✅；命令型部分；LLM/Web/远程 ❌。
- 代价：给 Rust CLI 产品引入 **Node + pnpm 运行时依赖**；shim 须跟踪 DSH 快速演进的 0.2.x alpha API；
  插件 npm 依赖树可能很大；覆盖率未知（已知旗舰样本均非工具型）。
- 判定：**技术上可行但不满足"绝大多数"目标**，且依赖代价高。

### 路线 B：跑真实 DSH headless + ACP 委托
- DSH 有 ACP automation server（`packages/acp/README.md`），SinoCode 可经 JSON-RPC stdio 把 DSH 当**子代理**驱动。
- 但这是"SinoCode 调用 DSH 这个 agent"，**不是"SinoCode 自己的 loop 用上 DSH 插件"**：
  插件扩展的是 DSH 的 tools/llm/UI，SinoCode 的 agent/GUI/provider 不因此获得能力。
- DSH **无 MCP server**，要把插件工具 surfaced 给 SinoCode 还得在 DSH 内写自定义桥插件读 `ctx.tools` 再说 MCP。
- LLM/Web/远程插件依旧不可用。需完整 DSH 安装（Node+pnpm+bundles，体积大）。
- 判定：**不满足目标**，且本质是"集成 DSH"而非"兼容 DSH 插件"。

### 路线 C：内嵌 JS 引擎（boa/rquickjs）+ 重写 cordis
- cordis 用 Node ESM loader 钩子、Proxy DI、async；插件 import npm 依赖。须安装期 esbuild 打包 + 在 QuickJS 跑 cordis shim。
- Node API 缺口（`node:crypto/fs/fetch`、ESM loader）长尾不断，脆弱。
- 判定：**不推荐**，工程量与可靠性都不划算。

## 6. 为什么"绝大多数"不可达（汇总）

1. **运行时绑定**：DSH 插件是 Node 进程内、依赖约 50 个宿主服务的 cordis 扩展，不是声明式包。
   SinoCode 是 Rust agent + Tauri GUI，宿主表面不同构。
2. **旗舰样本即不可桥接类**：Hub 已知代表插件是 LLM 供应商型与远程控制型，二者都 ❌。
3. **受保护契约**：让 LLM 适配器插件生效须替换 SinoCode provider 栈，触碰只读观测钩子、compaction 事故阈值等
   项目规则明确保护的设计（`docs/sdk.md` §4、CHANGELOG 对标记录）。
4. **GUI 不同构**：Web UI 插件绑定 DSH React 前端，Tauri 无法承载。
5. **覆盖率无证据**：未拿到在线目录，无法证明工具型占多数；已知样本反而指向相反结论。

## 7. 建议（本轮不启动改造）

- **保留 `dsh.rs:406-420` 的诚实拒绝**——它正确区分了"技能型可装"与"cordis 运行时不可装"，绝不幽灵安装。
- 可选小改进（**已实施**，2026-12-13）：拒绝文案已补形态分类说明（`dsh.rs:413-415`）——
  "此类插件通常属 LLM 适配器、Web UI 面板、远程控制或工具流水线型，深度绑定 DSH 的 cordis 宿主服务
  （如 llm/webServer/session），SinoCode 的 Rust agent 与 Tauri GUI 架构无法承载"，引导更精准。
  措辞用"通常属"而非对具体插件断言类别（安装期不做逐插件形态检测，保持诚实）。
- 技能型 DSH 仓库继续走现有路径，无需改动。

## 8. 若未来要立项：最小子集方案与代价（备忘，非本轮实施）

- 目标收窄为"**DSH 工具型插件桥接**"，明确不承诺 LLM/Web/远程/命令型。
- 架构：路线 A（Node sidecar + 真实 cordis + `ctx.tools` shim + MCP stdio 桥），复用 SinoCode 现成 MCP client
  与 `register_mcp_tools_deferred`（`registry/mod.rs:920-956`）。
- 安装期分类：解析 `package.json`（`dsh.client.platform:web` → 拒绝；`inject` 含 llm/credentials/webServer → 拒绝；
  仅 `['tools']` 且用 `defineTool` → 接受），逐插件给出能力报告。
- 前置决策：是否接受给 CLI 产品引入 Node 运行时依赖；shim 跟踪 DSH alpha API 的维护成本；
  找一个真实 Hub 工具型插件做 e2e（当前无现成样本）。
- 风险：覆盖率可能很低（已知旗舰均非工具型），投入产出比存疑——**这正是本轮判定"算了"的依据**。

## 9. 取证局限（诚实声明）

- 未获取 dsh-plugin.org 在线目录，覆盖率**无定量统计**；分类判定基于架构分析 + 3 个已知样本。
- `ds-harness-remote` 的 repo/版本来自单测夹具与 CHANGELOG 记载，**未在线实时核实**。
- SinoCode 发布产物是否要求/打包 Node **未核实**（仅确认开发机有 Node、生产代码 spawn node 限于可选语法探测）。
- DSH 宿主服务/事件**精确总数未逐一统计**，"约 50 个包"来自目录 listing 定性。