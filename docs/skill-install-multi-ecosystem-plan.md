# 多生态技能/插件在线安装：可行性分析与实施方案

> 需求：恢复「在线安装技能」入口，并从只支持 Claude Code 扩展到同时支持
> **Claude Code / Codex / DeepSeek Harness（DSH）/ Pi** 四个生态的技能/插件；
> 安装入口有二：① 设置「插件/技能」页在线选择安装；② 聊天框直接输入安装需求。
> 补充：插件页给出各生态市场入口链接，卡片列出第三方插件名+介绍可直接点击安装；
> 卡片显示技能图标/图片便于直观识别。
> 本文先给可行性结论与证据，再给分阶段实施方案与边界。**实施状态见 §6（已全部落地并验证）。**

## 1. 现状与「入口消失」根因（已逐点取证）

### 1.1 后端在线安装能力其实一直在

- `crates/sinocode-plugins/src/marketplace.rs`：`MarketplaceClient` 兼容
  Claude Code 的 `.claude-plugin/marketplace.json` 清单；内置 4 个默认 GitHub
  市场源（`anthropics/claude-plugins-official`、`anthropics/skills`、
  `anthropics/claude-code`、`wshobson/agents`），经 `with_defaults()` 在
  `load()` 时注入 `~/.sinocode/marketplaces.json`。
- 安装入口函数齐全：`install_skill` / `install_skill_with_dependencies` /
  `install_skill_from_git`（支持 `--all` 集合仓库、页面 URL 子路径、`--commit`
  复现某版），`scope` 取 `user`/`project`，落点由 `get_install_dir` /
  `scope_base` 决定（`~/.sinocode/skills|plugins` 或 `<project>/.sinocode/...`）。
  安装记录、回滚、依赖解析均在 `install_record.rs` / `resolution.rs` / `dependency.rs`。
- GUI Tauri 命令已注册并被前端调用：`marketplace_list/add/remove/update/search`、
  `install_skill_from_marketplace`、`install_skill_from_git`（`gui/src/hooks/usePlugins.ts`）。
  安装成功后调 `reload_plugin_runtime` 热加载（`gui/src-tauri/src/commands/marketplace.rs:281/317/329`）。

### 1.2 「入口不见了」的直接原因

- **官方插件目录被清空**：`crates/sinocode-plugins/src/catalog.rs:93`
  `static CATALOG_ENTRIES: [CatalogEntry; 0] = [];`。v1.0.625 把 OpenViking /
  Playwright / Tavily 等连接器下架（CHANGELOG 顶部段），设置「插件」页
  （`Settings.tsx:4139` → `PluginSettingsSection.tsx`）因此只剩空态文案
  「官方插件目录为空……请在 MCP 服务器中自行配置」。**用户记忆里的「一键在线安装卡片」就是这批被清空的目录条目。**
- 市场浏览 UI 其实仍在 `PluginManager.tsx`（「已安装 / 市场浏览」双 tab，
  搜索/安装/增删市场源齐全），但它挂在工具 tab（`Layout.tsx:481 openPluginManager`），
  入口是命令面板 / 快捷键 / `/plugins` / 设置页右上角「插件管理器」小按钮——
  **不在设置「插件」页的主视线里**，目录清空后更显「没有在线安装入口」。

### 1.3 生态目录兼容现状

- `resolution.rs` 的 `DotDir` 枚举只有 `Sinocode(".sinocode")` / `Claude(".claude")`。
- `compat.rs` / `runtime.rs` 的技能发现只扫 `.sinocode` / `.claude`（项目 + 全局），
  **不扫 `.codex` / `.dsh` / `.agents`**。
- `import_config.rs` 的 `ImportSource` 只有 ClaudeCode/Cursor/Copilot/Continue/Aider，无 Codex/DSH。
- 聊天侧：CLI 有完整 `/plugin install|search|marketplace|...`（`slash/plugin.rs`）+
  `sinocode plugin` 子命令 + 热加载；**GUI 聊天只有 `/plugins`（开面板）与 `/skills`（列清单），
  没有 `/plugin install` 真执行**（`gui/src-tauri/src/commands/slash.rs`）。

## 2. 三生态格式事实（可行性依据）

| 生态 | 技能格式 | 目录 | 插件/市场机制 | 证据 |
|---|---|---|---|---|
| Claude Code | `<name>/SKILL.md` + YAML frontmatter（name/description/allowed-tools…） | `.claude/skills`、`~/.claude/skills` | `.claude-plugin/plugin.json` 插件包 + `.claude-plugin/marketplace.json` 市场 | 本项目 compat/marketplace 已实现 |
| Codex | 同款 `SKILL.md` 渐进披露（name/description） | `~/.codex/skills`、`<repo>/.codex/skills`；自定义命令 `~/.codex/prompts/*.md` | 官方技能仓库 `openai/skills`（`skills/.curated/<name>/SKILL.md`，无 marketplace.json 走合成清单）；技能以目录拷贝安装 | DSH skill-system 文档明言 Codex/Claude/OpenCode/Kimi 同用 SKILL.md 原语 |
| DeepSeek Harness | `<name>/SKILL.md` **或** `<name>.md` + YAML frontmatter（name/description 必填，whenToUse/metadata/disable-model-invocation/user-invocable 可选，kebab-case） | 项目 `.dsh`、项目 `.agents`、`customSkillDirs`、用户 `.dsh`、用户 `.agents`（first-wins；用户 `.dsh/skills` 跳过 `.system`） | 插件=npm「bundle」（cordis TS 运行时，pnpm 安装）；`upstream-skills` 连接器按 pinned commit 下载 vendor GitHub 目录 | 本地参考源码 `D:/develop/sinocode-ref/deepseek-harness`（skill-system.md / skills.md / plugin-manager README）；公开仓库 `github.com/deepseek-ai/deepseek-harness` |
| Pi | 扁平 `<name>.md` + YAML frontmatter（name/description） | 项目 `.pi`、项目 `.agents`、用户 `.pi`、用户 `.agents` | 官方技能集合 `badlogic/pi-skills`（根目录目录式 SKILL.md，官方文档唯一引用）；客户端 `.pi/skills` 扁平 .md 亦兼容 | 本地参考 `D:/develop/pi`（main）；技能集合仓库走 git 源 + 合成清单 |

**关键结论：三生态的技能都收敛到 `SKILL.md` 这一事实标准**，frontmatter 以
`name`/`description` 为公共子集。SinoCode 已能解析 SKILL.md 并从 GitHub 安装，
因此「安装并使用三生态技能」天然可行；差异只在**目录布局**与**DSH 的扁平 `.md`**。

## 3. 可行性结论

**可行。** 分三档：

1. **技能（三生态）——完全可行，改动小。** SKILL.md 公共子集已被解析；只需
   ① 扩展生态目录发现（`.codex`/`.dsh`/`.agents`）+ DSH 扁平 `.md`；
   ② 在线源补充 Codex/DSH 技能集合；③ 恢复设置页在线安装入口；④ GUI 聊天 `/plugin install`。
2. **Claude Code 插件包——已支持。** `.claude-plugin/plugin.json`（commands/agents/skills/hooks/MCP）
   经 compat 层加载，市场/git 安装已就绪。
3. **Codex / DSH「插件」——有边界，须如实说明。**
   - Codex 无插件清单，其「插件」实为技能包/prompts；按技能集合安装即可，prompts→命令映射可后续。
   - DSH 插件是 **npm bundle（cordis TS 运行时）**，与 SinoCode 的 Rust/WASM 扩展运行时**不兼容**，
     不能把 DSH bundle 当 SinoCode 扩展加载。**但 DSH 插件携带的 `skills/` 是 SKILL.md，可安装使用。**
     本方案支持「安装 DSH 插件中的技能」，不宣称能运行 DSH 的 TS bundle 本体。

## 4. 分阶段实施方案

### Phase 1 — 后端多生态技能发现（sinocode-plugins）
- `resolution.rs`：`DotDir` 增 `Codex(".codex")`/`Dsh(".dsh")`/`Agents(".agents")`；
  更新 `from_segment`/`as_str`/`rank`/`label`/`from_relpath`。**rank 保持既有相对顺序**
  （项目 .sinocode > .claude > .codex > .dsh > .agents > 用户同序 > 插件包），只插入不重排既有项。
- `compat.rs`：`load_global_skills` 迭代全部 DotDir；项目级对新生态目录复用
  `load_plugins_from_dir`（缺失子目录自然为空）；`load_single_skill` 旁增 DSH 扁平
  `<name>.md` 加载（frontmatter 同解析）。
- `runtime.rs`：`find_skill` 候选目录扩到全部生态目录。
- 单测：新目录发现、DSH 扁平 .md、rank 相对顺序不变、同名冲突诊断。

### Phase 2 — 在线源与生态标注
- `MarketplaceSource` 增 `ecosystem` 字段（claude/codex/dsh/community，默认 community，向后兼容）。
- 默认源补充 Codex/DSH/Pi 技能集合（已在线核实仓库布局）：Codex 官方技能仓 `openai/skills`
  （`skills/.curated/<name>/SKILL.md`）、Pi 官方技能集合 `badlogic/pi-skills`（根目录目录式 SKILL.md）；
  DSH 无独立市场仓，技能在 harness 仓 `.agents/skills`（目录式）与 connector/preset 包内。
  安装逻辑已生态无关（SKILL.md 通用）。
- GUI 市场浏览/设置页按 ecosystem 过滤。

### Phase 3 — 设置「插件/技能」页在线安装入口（恢复可见性）
- `PluginSettingsSection.tsx`：在官方目录（空态）之上/之外新增「技能市场」内联区，
  复用 `usePlugins` 的 `listMarketplaces/searchMarketplace/installFromMarketplace/addMarketplace`，
  提供搜索框 + 生态过滤 + 结果列表 + 一键安装 + 市场源管理。空目录不再是死胡同。
- 保留「插件管理器」按钮通往完整 PluginManager。

### Phase 4 — 聊天框直接安装（GUI 真执行）
- `gui/src-tauri/src/commands/slash.rs`：新增 `/plugin` 路由，解析
  `install|search|list|marketplace` 子命令，复用后端 `MarketplaceClient` 安装 +
  `reload_plugin_runtime` 热加载（对齐 CLI `slash/plugin.rs` 语义），结果以系统事件回显。
- 自然语言安装需求：模型经 `/plugin` 指引或后续可选 `install_skill` 工具（本期先落斜杠真执行，
  工具化另立项以免触碰 agent 循环热加载边界）。
- 守卫测试：`/plugin install` 真执行、未知子命令给用法、安装后热加载被调用。

### Phase 5 — 接线契约 / 文档 / 验证
- `scripts/check-wiring.ps1` 补接线 needle（新生态发现、GUI `/plugin` 真执行、设置页市场区）。
- 文档：本文 + `docs/sdk.md`（若 wire 变更）+ CHANGELOG 顶部段。
- 分层验证：`cargo check -p sinocode-plugins` → 靶向单测 → `cargo test -p sinocode-plugins`
  → GUI `npm run typecheck && npm run test` → 收尾 `preflight.ps1`。

## 5. 边界与不做项（如实声明）
- 不运行 DSH 的 npm/cordis TS bundle 本体（运行时不兼容）；只安装其 SKILL.md 技能。
- 不默认开启 `extension-wasm`（有意关闭，见 AGENTS.md）。
- Codex prompts→命令映射、自然语言安装的 agent 工具化：本期不做，另立项。
- 不改动既有 `.sinocode`/`.claude` 的生效优先级（rank 只插入新生态，不重排）。

## 6. 实施状态（2026-12-11，已全部落地并验证）

### 6.1 后端（crates/sinocode-plugins）
- **Phase1 多生态发现**：`resolution.rs` `DotDir` 增 `Codex(.codex)`/`Dsh(.dsh)`/`Agents(.agents)`/`Pi(.pi)`；
  `compat.rs:1701` `flat_ok = matches!(dot, DotDir::Dsh | DotDir::Agents | DotDir::Pi)` 覆盖生态扁平 `.md`，
  目录式 `<name>/SKILL.md` 复用 `load_plugins_from_dir`；`runtime.rs` `find_skill` 候选目录扩到全部生态。
  rank 只插入新生态、不重排既有 `.sinocode`/`.claude` 优先级。
- **Phase2 市场源/合成清单/扁平归一化**：`marketplace.rs` 默认源 4→7（新增 `codex_skills()`(git,main,openai/skills)、
  `deepseek_harness()`(git,master)、`pi_skills()`(git,main,badlogic/pi-skills)）；`ecosystem()` 由 source/name **派生**（claude/codex/dsh/pi/community，不加持久化字段、避免配置迁移）；
  无 `marketplace.json` 的 git/local 仓库走 `synthesize_manifest()`（扫描目录式 SKILL.md + 生态目录扁平 .md 合成条目）；
  `materialize_flat_skill()`（marketplace.rs:1815）把扁平 .md 归一化为临时 `<name>/SKILL.md`，接入 local(1422)/marketplace(1481)
  两条安装分支，复用统一 place/校验/回滚（TempDir 存活到安装结束）。
- **存量配置补齐与源纠正（v1.0.649）**：`MarketplaceConfig.defaults_version`（旧文件反序列化为 0）+
  `load()` 一次性 `supplement_new_defaults()` 补齐 Codex/DSH/Pi 源（用户删除的源不再加回）；
  同时纠正早期 fallback 指向客户端本体仓的源（codex-skills：openai/codex→openai/skills；
  pi-skills：earendil-works/pi→badlogic/pi-skills）。真实技能仓已在线核实并浅克隆确认结构：
  openai/skills 44 个 `skills/.curated/<name>/SKILL.md`（depth 2 可扫出）、badlogic/pi-skills 8 个
  根目录目录式 SKILL.md；DSH 无独立市场仓，harness 仓 `.agents/skills` 22 个可扫出。
- **图标（用户补充2）**：`MarketplaceSkillEntry.icon: Option<String>`（serde default）+ `MarketplacePluginEntryRaw.icon` 透传；
  `read_skill_meta(md) -> (String, Option<String>)` 取 frontmatter `icon`/`emoji`/`logo`；合成清单两分支带 icon。

### 6.2 GUI
- **Phase3 设置页市场区**：新建 `gui/src/components/SkillMarketplaceSection.tsx`（生态入口卡片+仓库外链+浏览技能、
  市场源下拉、搜索、结果卡片、一键安装），接入 `PluginSettingsSection.tsx`。卡片图标 `SkillIcon` **三级兜底**：
  URL 图片（onError 回退）→ ≤4 字短文本/emoji → 名称哈希取色首字母头像（`ICON_COLORS`/`iconColor`）；仓库相对路径不当图片加载。
  `usePlugins.ts` `MarketplaceSkillEntry` 增 `icon: string|null`。
- **Phase4 聊天真执行**：`marketplace.rs` 拆 `install_skill_from_marketplace_impl(&Arc<AppState>,&str,&str,&str)` /
  `install_skill_from_git_impl(&Arc<AppState>,&str,&str,bool)`，Tauri 命令改薄 wrapper（含 `reload_plugin_runtime` 热加载）。
  `slash.rs` `plugins_action` 支持 `list|search|marketplace/markets|install`（无参仍开面板）；`/plugin` **复用 `plugins` 路由别名**
  （catalog 已含 alias `plugin`，无需新增 Route/ROUTES 行，满足守卫测试）。`parse_install_target` 解析 `--all`/`--git`、
  `名称@市场`（rsplit_once('@')）、`://`/`git@`/`.git` 判 Git；`plugin_install_action` scope="user"，成功后
  `send_ui(app,"refresh-plugins",..)`（slash.rs:2353）→ `ChatPanel.tsx` 桥接为 window `plugins-changed` 刷新面板。
  聊天与 Tauri 命令**共用同一落盘+热加载 impl**，以 `include_str!("marketplace.rs")` 守卫测试锁定。

### 6.3 Phase5 接线契约 / 验证
- `scripts/check-wiring.ps1` 新增 5 条契约：`chat-plugin-install-marketplace`(minFiles=2)、`chat-plugin-install-git`(minFiles=2)、
  `flat-skill-materialize`(minHits=2)、`ecosystem-skill-discovery`(minFiles=1)、`chat-plugin-refresh-bridge`(minFiles=1)。
- 验证结果：`cargo test -p sinocode-plugins --lib marketplace` 54 passed（含补齐/纠正/parse 守卫）；`--test ecosystem_skills` 2 + `--test market_install_repro` 6 全绿；
  `cargo test -p sinocode-gui slash` 24 passed（含 `plugin_alias_routes_to_plugins`/`plugin_install_target_parses_flags_and_git_urls`/
  `plugin_usage_lists_subcommands`/`plugin_install_impls_keep_hot_reload` 4 新守卫）；`cargo check -p sinocode-gui --all-targets` 通过；
  `npm run typecheck` 通过；`check-wiring.ps1` 175 条契约 0 失败（含 `marketplace-defaults-supplement`）、无新增零引用模块。
- 边界如实声明：Codex 官方技能仓 `openai/skills`（无 marketplace.json，合成清单）；DSH 无独立市场仓（技能在 harness 仓 `.agents/skills`）；不运行 DSH TS bundle 本体；
  Codex prompts→命令映射、自然语言安装 agent 工具化另立项。