# 技能安装功能改进计划（与 Claude Code 完全兼容）

## Summary

本计划继续前序会话工作，目标是让 CnCoder 的 Skills/Plugin 安装功能与 Claude Code 完全兼容：
- **命令行安装**：支持 `cncoder plugin install <name>@<marketplace>`、`cncoder plugin marketplace add/list/remove` 等命令（对标 Claude Code 的 `/plugin` 命令）
- **可视化安装**：GUI 提供市场浏览、搜索、一键安装界面
- **完全兼容**：支持 Claude Code 的 `.claude-plugin/marketplace.json` 格式、`SKILL.md` 规范、安装作用域（user/project）
- **双市场支持**：同时支持 Claude Code 官方市场和 CnCoder 自建市场

前序会话已完成：marketplace.rs（833 行）、load_skill 工具注册、PluginRuntimeSkillLoader 包装器、lib.rs 导出、Cargo.toml 依赖。

本计划聚焦剩余 8 项阻断性缺口和功能实现。

---

## Current State Analysis

### 已完成（前序会话验证通过）

| 文件 | 完成内容 | 行号 |
|---|---|---|
| `crates/cncoder-plugins/src/marketplace.rs` | 完整市场系统（833 行）：`MarketplaceClient`、`MarketplaceSource`、`MarketplaceManifest`、`MarketplaceSkillEntry`、`MarketplaceConfig`、`get_install_dir`、15 个单元测试 | 全文件 |
| `crates/cncoder-tools/src/registry.rs` | 注册 `load_skill` 工具到 ToolRegistry | 1507-1526 |
| `crates/cncoder-plugins/src/runtime.rs` | `PluginRuntimeSkillLoader` 包装器（`try_read()` 避免阻塞） | 809-837 |
| `crates/cncoder-plugins/src/lib.rs` | 导出 marketplace 模块和 `PluginRuntimeSkillLoader` | 16, 28-33 |
| `crates/cncoder-plugins/Cargo.toml` | 添加 `reqwest`、`chrono`、`tempfile` 依赖 | 31, 34, 37 |

### 待解决的 8 项关键缺口

1. **`add_skills_metadata` 无调用点**：`PromptBuilder` 已实现该方法（`context.rs:942`），但全代码库无任何调用。导致 Skills 元数据无法注入系统提示，模型不知道有哪些可用 Skill。
2. **`PluginRuntimeSkillLoader::new` 无调用点**：包装器已实现（`runtime.rs:813`），但 4 个入口点（GUI/CLI/CLI-headless/Server）的 `ToolContext.skill_loader` 仍为 `None`。导致 `load_skill` 工具实际不可用。
3. **`install_plugin`（GUI lib.rs:2539）仅支持本地目录复制**：不支持市场源/git clone，`MarketplaceClient` 已就绪但未接入。
4. **`handle_plugin`（CLI main.rs:3876）全部为占位 println**：未接入 `marketplace.rs`，CLI 安装命令实际无效。
5. **`list_plugins`（GUI lib.rs:2372）不返回 Skills**：仅返回 commands 和 subagents；前端 `usePlugins.ts` 通过名称推断 category，数据不完整。
6. **`PluginAction`（CLI main.rs:207）需扩展**：仅含 Install/Uninstall/List/Search，缺少 `marketplace` 子命令和 `--git`/`--path`/`--scope` 参数。
7. **`compat.rs` 的 `load_all`（712 行）未加载全局 Skills**：仅加载项目级 `.cncoder/` 和 `.claude/`，未加载用户级 `~/.cncoder/skills/` 和 `~/.claude/skills/`。
8. **GUI 缺少市场浏览 UI**：`PluginManager.tsx` 安装面板仅有一个 source 输入框，无市场浏览/搜索/一键安装界面。

---

## Proposed Changes

### 阶段 1：解除阻断性缺口（集成修复）

#### 1.1 新增 AgentLoop setter 方法
**文件**：`crates/cncoder-core/src/agent.rs`（AgentLoop 结构定义在 1010 行）

**修改**：在 AgentLoop 的 impl 块中（建议在 `set_project_root` 方法附近，1989 行之前）新增：

```rust
/// 注入 Skills 元数据到系统提示
///
/// 由外部调用方（GUI/CLI/Server）在创建 AgentLoop 后调用，
/// 将已加载 Skills 的元数据摘要注入到 PromptBuilder。
/// 这是因为 cncoder-core 不依赖 cncoder-plugins（依赖方向相反），
/// 需要通过 setter 注入。
pub fn set_skills_metadata(&mut self, metadata: String) {
    if let Err(e) = self.context.builder_mut().add_skills_metadata(metadata) {
        tracing::warn!("注入 Skills 元数据失败: {}", e);
    }
}
```

**原因**：解除缺口 #1，让模型能在系统提示中看到「已启用 Skills」列表。

#### 1.2 注入 skill_loader 到 4 个入口点
**修改 4 个文件**，将 `skill_loader: None` 替换为 `skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime.clone())))`：

| 文件 | 行号 | 当前 | 修改后 |
|---|---|---|---|
| `gui/src-tauri/src/lib.rs` | 454 | `skill_loader: None,` | `skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime.clone()))),` |
| `crates/cncoder-cli/src/main.rs` | 2432 | `skill_loader: None,` | `skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime.clone()))),` |
| `crates/cncoder-cli/src/headless.rs` | 518 | `skill_loader: None,` | `skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime.clone()))),` |
| `crates/cncoder-server/src/main.rs` | 128 | `skill_loader: None,` | `skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime.clone()))),` |

**前置条件**：每个入口点必须先创建 `PluginRuntime`，再用 `Arc<RwLock<PluginRuntime>>` 包装，然后才能注入。

**具体调整**：
- **GUI lib.rs**：ToolContext 创建在 444 行，但 PluginRuntime 创建在 500 行（顺序需调整：先创建 PluginRuntime，再创建 ToolContext）。调整后顺序：500 行 PluginRuntime → 536 行 `Arc<RwLock>` → 444 行 ToolContext 注入。
- **CLI main.rs**：`create_executor`（2410 行）需新增参数 `plugin_runtime: Arc<RwLock<PluginRuntime>>`，并注入。调用方需先创建 PluginRuntime。
- **CLI headless.rs**：`create_headless_executor`（501 行）同上，新增参数。
- **Server main.rs**：PluginRuntime 已在 143 行创建，调整顺序后注入到 128 行的 ToolContext。

**原因**：解除缺口 #2，让 `load_skill` 工具和 `skill://` URI 实际可用。

#### 1.3 注入 skills_metadata 到 AgentLoop
**修改 4 个入口点**，在 AgentLoop 创建后调用 `set_skills_metadata`：

每个入口点在 `AgentLoop::new(...)` 之后，从 `plugin_runtime.read().await` 获取 Skills 元数据列表，格式化为字符串后注入：

```rust
// 在 AgentLoop 创建后（如 GUI lib.rs:727 之后）
{
    let runtime = plugin_runtime.read().await;
    let metadata_list = runtime.list_skill_metadata();
    if !metadata_list.is_empty() {
        let metadata_str = metadata_list
            .iter()
            .map(|s| format!("- **{}**: {}", s.name, s.description))
            .collect::<Vec<_>>()
            .join("\n");
        agent.set_skills_metadata(metadata_str);
    }
}
```

**注意**：`SkillLoader::list_skill_metadata` 返回 `Vec<SkillMetadataInfo>`（含 name/description/tags/triggers），格式化时使用这些字段。

#### 1.4 全局 Skills 加载
**文件**：`crates/cncoder-plugins/src/compat.rs`（`load_all` 方法在 712 行）

**修改**：在 `load_all` 方法末尾（约 759 行之前）新增全局 Skills 加载逻辑：

```rust
// 加载全局 Skills（用户级 ~/.cncoder/skills/ 和 ~/.claude/skills/）
if let Some(home) = dirs::home_dir() {
    for dir_name in &[".cncoder", ".claude"] {
        let global_skills_dir = home.join(dir_name).join("skills");
        if global_skills_dir.exists() {
            if let Ok(entries) = std::fs::read_dir(&global_skills_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let skill_dir = path.join("SKILL.md");
                        if skill_dir.exists() {
                            if let Some(skill) = Self::load_skill_from_dir(&path) {
                                // 项目级同名 Skill 覆盖全局
                                let name = skill.metadata.name.clone();
                                if !plugin.skills.iter().any(|s| s.metadata.name == name) {
                                    plugin.skills.push(skill);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
```

**注意**：需确认 `compat.rs` 中是否已有 `load_skill_from_dir` 辅助方法；若无，需新增或调用现有 `load_skills_from_dir`。

**原因**：解除缺口 #7，让用户级安装的 Skills（`~/.cncoder/skills/`）能被加载。项目级同名 Skill 优先。

#### 1.5 list_plugins 返回 Skills
**文件**：`gui/src-tauri/src/lib.rs`（`list_plugins` 命令在 2372 行）

**修改**：在 `list_plugins` 中追加 Skills 到返回列表：

```rust
// 在现有 commands 和 subagents 之后追加 Skills
{
    let runtime = plugin_runtime.read().await;
    for skill in runtime.list_skill_metadata() {
        plugins.push(PluginInfo {
            name: skill.name.clone(),
            description: skill.description.clone(),
            enabled: true,
            category: "skill".to_string(),
            source: "local".to_string(),
            version: "1.0.0".to_string(),
        });
    }
}
```

**注意**：需确认 `PluginInfo` 结构是否已含 `category`/`source`/`version` 字段；若未含，需扩展。前端 `usePlugins.ts` 已有这些字段（第 12-17 行），但后端可能未返回。

**原因**：解除缺口 #5，让前端能正确显示已安装 Skills。

### 阶段 2：CLI plugin 子命令完整实现

#### 2.1 扩展 PluginAction 枚举
**文件**：`crates/cncoder-cli/src/main.rs`（`PluginAction` 枚举在 207 行）

**修改**：重新设计枚举以对标 Claude Code：

```rust
#[derive(Subcommand, Debug)]
enum PluginAction {
    /// 安装插件/技能（支持本地路径、git URL、市场名）
    Install {
        /// 要安装的名称（可以是本地路径、git URL，或 <skill>@<marketplace>）
        name: String,
        /// 从 git URL 安装
        #[arg(long)]
        git: bool,
        /// 从本地路径安装
        #[arg(long)]
        path: bool,
        /// 安装作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 卸载插件/技能
    Uninstall {
        name: String,
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 列出已安装的插件/技能
    List,
    /// 搜索市场中的技能
    Search {
        query: String,
    },
    /// 市场管理
    Marketplace {
        #[command(subcommand)]
        action: MarketplaceAction,
    },
    /// 更新已安装的插件/技能
    Update {
        name: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum MarketplaceAction {
    /// 添加市场源
    Add { name: String, source: String },
    /// 列出已配置的市场源
    List,
    /// 移除市场源
    Remove { name: String },
    /// 更新市场清单缓存
    Update { name: Option<String> },
}
```

#### 2.2 重写 handle_plugin 函数
**文件**：`crates/cncoder-cli/src/main.rs`（`handle_plugin` 在 3876 行）

**修改**：完全重写，接入 `MarketplaceClient`：

```rust
async fn handle_plugin(action: PluginAction, ...) -> Result<()> {
    let client = MarketplaceClient::new();
    match action {
        PluginAction::Install { name, git, path, scope } => {
            if git {
                // git clone 安装
                let dest = get_install_dir(&scope, &extract_name_from_url(&name), project_root)?;
                client.install_from_git(&name, &dest).await?;
            } else if path {
                // 本地路径安装
                let entry = ...; // 从路径构造 entry
                client.install_from_path(Path::new(&name), &dest).await?;
            } else {
                // 市场安装：解析 name@marketplace
                let (skill_name, marketplace_name) = parse_market_ref(&name);
                let config = MarketplaceConfig::load()?;
                let source = config.get_source(&marketplace_name)?;
                let manifest = client.fetch_manifest(&source).await?;
                let entry = manifest.find_skill(&skill_name)?;
                let dest = get_install_dir(&scope, &skill_name, project_root)?;
                client.install_skill(&source, &entry, &dest).await?;
            }
            println!("✓ 安装成功");
        }
        PluginAction::Uninstall { name, scope } => { ... }
        PluginAction::List => { ... }
        PluginAction::Search { query } => { ... }
        PluginAction::Marketplace { action } => {
            match action {
                MarketplaceAction::Add { name, source } => { ... }
                MarketplaceAction::List => { ... }
                MarketplaceAction::Remove { name } => { ... }
                MarketplaceAction::Update { name } => { ... }
            }
        }
        PluginAction::Update { name } => { ... }
    }
    Ok(())
}
```

#### 2.3 调整 create_executor 签名
**文件**：`crates/cncoder-cli/src/main.rs`（`create_executor` 在 2410 行）

**修改**：新增 `plugin_runtime: Arc<RwLock<PluginRuntime>>` 参数，注入 skill_loader。调用方（main 函数）需先创建 PluginRuntime 再传入。

### 阶段 3：GUI 可视化改进

#### 3.1 新增 Tauri 命令（后端）
**文件**：`gui/src-tauri/src/lib.rs`

新增 7 个 Tauri 命令并注册到 invoke_handler（3509 行）：

```rust
#[tauri::command]
async fn marketplace_list(...) -> Result<Vec<MarketplaceSource>, String> { ... }

#[tauri::command]
async fn marketplace_add(name: String, source: String, ...) -> Result<(), String> { ... }

#[tauri::command]
async fn marketplace_remove(name: String, ...) -> Result<(), String> { ... }

#[tauri::command]
async fn marketplace_update(name: Option<String>, ...) -> Result<(), String> { ... }

#[tauri::command]
async fn marketplace_search(query: String, market_name: Option<String>, ...) -> Result<Vec<MarketplaceSkillEntry>, String> { ... }

#[tauri::command]
async fn install_skill_from_marketplace(market_name: String, skill_name: String, scope: String, ...) -> Result<(), String> { ... }

#[tauri::command]
async fn install_skill_from_git(git_url: String, scope: String, ...) -> Result<(), String> { ... }
```

**注册**：在 invoke_handler 宏（3509 行）追加这 7 个命令。

#### 3.2 改造 install_plugin 命令
**文件**：`gui/src-tauri/src/lib.rs`（`install_plugin` 在 2539 行）

**修改**：扩展安装逻辑，支持市场源和 git URL：
- 若 source 是 git URL（以 `https://` 或 `git@` 开头）：调用 `install_from_git`
- 若 source 是本地路径：保持现有逻辑
- 安装路径从 `.cncoder/plugins/` 改为 `.cncoder/skills/`（项目级）或 `~/.cncoder/skills/`（用户级）

#### 3.3 改造 usePlugins.ts
**文件**：`gui/src/hooks/usePlugins.ts`

新增方法：
```typescript
const searchMarketplace = async (query: string, marketName?: string) => {
  return await invoke<MarketplaceSkillEntry[]>("marketplace_search", { query, marketName });
};

const listMarketplaces = async () => {
  return await invoke<MarketplaceSource[]>("marketplace_list");
};

const addMarketplace = async (name: string, source: string) => {
  await invoke("marketplace_add", { name, source });
};

const removeMarketplace = async (name: string) => {
  await invoke("marketplace_remove", { name });
};

const installFromMarketplace = async (marketName: string, skillName: string, scope: string = "user") => {
  await invoke("install_skill_from_marketplace", { marketName, skillName, scope });
  await loadPlugins();
};

const installFromGit = async (gitUrl: string, scope: string = "user") => {
  await invoke("install_skill_from_git", { gitUrl, scope });
  await loadPlugins();
};
```

新增类型定义：
```typescript
interface MarketplaceSkillEntry {
  name: string;
  description: string;
  source_path: string;
  tags: string[];
}

interface MarketplaceSource {
  name: string;
  source: string;
}
```

#### 3.4 改造 PluginManager.tsx
**文件**：`gui/src/components/PluginManager.tsx`

新增"市场浏览"标签页（与"已安装"并列）：
- 顶部：市场源选择下拉框 + 搜索框
- 中部：搜索结果列表（每项显示 name/description/tags + "安装"按钮）
- 底部："添加市场源"按钮（弹出对话框输入 name + source）

UI 结构：
```
[已安装] [市场浏览]
─────────────────
[搜索框________________] [搜索]
[市场源: ▼ claude_official]

搜索结果：
┌─────────────────────────────┐
│ skill-name                  │
│ 描述...                      │
│ #tag1 #tag2        [安装 ▼] │
└─────────────────────────────┘
```

### 阶段 4：验证

#### 4.1 代码质量验证
```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd gui; npm run tsc  # 或 npx tsc --noEmit
```

#### 4.2 功能验证
- CLI: `cncoder plugin marketplace add cncoder https://github.com/cncoder-community/cncoder-skills-official`
- CLI: `cncoder plugin marketplace list`
- CLI: `cncoder plugin search <keyword>`
- CLI: `cncoder plugin install <skill>@cncoder`
- CLI: `cncoder plugin list`
- CLI: `cncoder plugin uninstall <skill>`
- GUI: 打开插件管理器，切换到"市场浏览"标签，搜索并安装

#### 4.3 兼容性验证
- 验证 `~/.cncoder/skills/` 和 `~/.claude/skills/` 中的 Skills 都能被加载
- 验证 Claude Code 官方市场的 `marketplace.json` 格式能被正确解析
- 验证 `load_skill` 工具能正常调用（skill_loader 已注入）

---

## Assumptions & Decisions

1. **默认市场**：同时支持 Claude Code 官方市场（`anthropics/claude-plugins-official`）和 CnCoder 自建市场（`cncoder-community/cncoder-skills-official`），在 `marketplace.rs` 中已配置。
2. **安装作用域**：user（`~/.cncoder/skills/{name}/`）和 project（`.cncoder/skills/{name}/`），默认 user。
3. **兼容性**：完全兼容 Claude Code 的 `.claude-plugin/marketplace.json` 格式和 `SKILL.md` 规范。
4. **Plugin vs Skill**：Plugin 是打包单位（含 skills/agents/hooks/commands），Skill 是其中一种内容类型（SKILL.md）。CLI 命令统一用 `plugin` 子命令，但安装路径使用 `skills/` 目录（对标 Claude Code）。
5. **依赖方向**：cncoder-core 不依赖 cncoder-plugins，通过 setter（`set_skills_metadata`）和 trait 注入（`SkillLoader`）解耦。
6. **SkillLoader 注入时机**：在 PluginRuntime 创建后、ToolContext 创建前注入。GUI 需调整初始化顺序。
7. **全局 Skills 加载**：`~/.cncoder/skills/` 和 `~/.claude/skills/` 中的 Skills 都加载，项目级同名 Skill 覆盖全局。

---

## Verification Steps

1. **编译验证**：`cargo build --workspace` 无错误
2. **Clippy 验证**：`cargo clippy --workspace --all-targets -- -D warnings` 无警告
3. **测试验证**：`cargo test --workspace` 全部通过（含 marketplace.rs 的 15 个新测试）
4. **TypeScript 验证**：`npx tsc --noEmit` 无错误
5. **CLI 功能验证**：手动测试 install/uninstall/list/search/marketplace 子命令
6. **GUI 功能验证**：手动测试市场浏览、搜索、一键安装
7. **集成验证**：验证 `load_skill` 工具能正常调用、Skills 元数据出现在系统提示中

---

## 文件修改清单（14 个文件）

| # | 文件 | 修改类型 | 阶段 |
|---|---|---|---|
| 1 | `crates/cncoder-core/src/agent.rs` | 新增 `set_skills_metadata` 方法 | 1.1 |
| 2 | `gui/src-tauri/src/lib.rs` | 注入 skill_loader + 调整顺序 + list_plugins 返回 Skills + 新增 7 个 Tauri 命令 + 改造 install_plugin | 1.2, 1.3, 1.5, 3.1, 3.2 |
| 3 | `crates/cncoder-cli/src/main.rs` | 注入 skill_loader + 扩展 PluginAction + 重写 handle_plugin + 调整 create_executor | 1.2, 2.1, 2.2, 2.3 |
| 4 | `crates/cncoder-cli/src/headless.rs` | 注入 skill_loader + 调整 create_headless_executor | 1.2 |
| 5 | `crates/cncoder-server/src/main.rs` | 注入 skill_loader + 调整初始化顺序 | 1.2 |
| 6 | `crates/cncoder-plugins/src/compat.rs` | 全局 Skills 加载 | 1.4 |
| 7 | `gui/src/hooks/usePlugins.ts` | 新增市场相关方法 | 3.3 |
| 8 | `gui/src/components/PluginManager.tsx` | 新增市场浏览标签 | 3.4 |
