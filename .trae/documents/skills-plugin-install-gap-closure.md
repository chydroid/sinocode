# 技能/插件安装功能查漏补缺 — 对齐 Claude Code

## Summary

前序会话已完成技能安装系统的基础建设（marketplace.rs 市场系统、CLI `cncoder plugin` 子命令、GUI PluginManager 市场浏览标签、8 项阻断性缺口修复）。本次"回头再次检查"聚焦与 Claude Code 官方安装方式的剩余差距，目标是做到**命令行安装基本一致 + 可视化安装 + 搜索方便 + 完全兼容**。

经对比 Claude Code 官方文档（`/plugin install <name>@<marketplace>`、`/plugin marketplace add`、`plugin.json` 包格式、`~/.claude/plugins/` 目录），识别出 **6 项关键差距**，本计划逐一闭环。

## Current State Analysis

### 已实现（前序会话）

| 能力 | 位置 | 状态 |
|------|------|------|
| 市场清单解析（`.claude-plugin/marketplace.json`） | `crates/cncoder-plugins/src/marketplace.rs` | ✅ |
| CLI shell 子命令 `cncoder plugin install/uninstall/list/search/marketplace/update` | `crates/cncoder-cli/src/main.rs` (行 3954-4283) | ✅ |
| GUI Tauri 命令（7 个市场命令 + install/uninstall/list） | `gui/src-tauri/src/lib.rs` (行 2605-2887) | ✅ |
| GUI 市场浏览标签 | `gui/src/components/PluginManager.tsx` | ✅ |
| 全局 Skills 加载（`~/.cncoder/skills/` + `~/.claude/skills/`） | `crates/cncoder-plugins/src/compat.rs` (行 774-821) | ✅ |
| `<skill>@<marketplace>` 安装语法 | CLI + GUI | ✅ |

### 关键差距（本次要修复）

#### 差距 #1：CLI REPL 内没有 `/plugin` 斜杠命令 【可用性关键】
- **Claude Code**：REPL 内 `/plugin install <name>@<market>`、`/plugin marketplace add/list/remove`、`/plugin list`、`/plugin search`，无需退出会话
- **CnCoder 现状**：CLI REPL `handle_slash_command`（`main.rs` 行 2512）完全没有 `/plugin` 分支，用户必须退出 REPL 才能用 `cncoder plugin ...`
- **影响**：与 Claude Code 的核心交互方式不一致；REPL 内无法安装/搜索技能

#### 差距 #2：不支持完整 Plugin 包（`plugin.json`）【兼容性关键】
- **Claude Code**：Plugin 是打包单位，含 `.claude-plugin/plugin.json` + `commands/` + `agents/` + `skills/` + `hooks/` + `.mcp.json`
- **CnCoder 现状**：`install_from_git`/`install_from_path`（marketplace.rs 行 571-644）只查找 `SKILL.md`，把单个 skill 复制到 `skills/<name>/`
- **影响**：安装 `frontend-design`、`code-review` 等 Claude Code 官方插件包时，只复制 skill 部分，丢失 commands/agents/hooks

#### 差距 #3：compat.rs 不扫描 `plugins/` 目录 【兼容性关键】
- **Claude Code**：`~/.claude/plugins/<name>/` 存放完整插件包，加载时每个子目录视为独立插件
- **CnCoder 现状**：compat.rs 只加载 `.cncoder/` 和 `.claude/` 根目录下的 `commands/agents/skills/hooks` 子目录（行 161 `load_plugins_from_dir`），没有扫描 `plugins/<name>/` 子目录的逻辑
- **影响**：即使把插件包放到 `~/.cncoder/plugins/`，也无法被加载

#### 差距 #4：CLI 没有 `enable/disable` 子命令
- **Claude Code**：`/plugin enable <name>` / `/plugin disable <name>`
- **CnCoder 现状**：GUI 有 `toggle_plugin`，CLI 缺失

#### 差距 #5：CLI REPL 安装后未热加载
- **Claude Code**：安装后立即生效（无需重启）
- **CnCoder 现状**：CLI 提示"重启 CnCoder 以加载新安装的技能"（`main.rs` 行 4059）；GUI 已有 `reload_plugin_runtime` 热加载

#### 差距 #6：GUI 市场浏览体验可优化
- **现状**：切换到市场浏览标签不自动加载列表；需手动输入搜索词才能看到技能；安装成功后不自动刷新"已安装"标签
- **Claude Code**：Discover tab 打开即展示全部；安装后即时生效

## Proposed Changes

### 阶段 1：CLI REPL `/plugin` 斜杠命令（差距 #1、#5）

**文件**：`crates/cncoder-cli/src/main.rs`

**1.1 在 `handle_slash_command`（行 2512）新增 `/plugin` 分支**

支持的子命令（对标 Claude Code REPL 语法）：
- `/plugin` 或 `/plugin list` — 列出已安装插件
- `/plugin install <name> [--git|--path] [--scope user|project]` — 安装
- `/plugin uninstall <name>` — 卸载
- `/plugin search <query>` — 搜索市场
- `/plugin marketplace add <name> <source>` — 添加市场源
- `/plugin marketplace list` — 列出市场源
- `/plugin marketplace remove <name>` — 移除市场源
- `/plugin marketplace update [name]` — 更新市场清单
- `/plugin enable <name>` / `/plugin disable <name>` — 启用/禁用（差距 #4）

实现方式：
- 复用现有 `handle_plugin_install/uninstall/list/search/marketplace` 异步函数（行 3982-4247）
- 通过 `session.plugin_runtime`（已有字段，行 345）调用 `reload` 实现热加载（差距 #5）
- `/plugin` 无参数时打印帮助 + 已安装列表

**1.2 新增 `reload_plugin_runtime` 辅助函数**（CLI 版本）

在 REPL 内安装/卸载后调用，重新加载 `session.plugin_runtime` 并刷新 `agent.set_skills_metadata`：
```rust
async fn reload_plugin_runtime(session: &mut ReplSession) -> anyhow::Result<()> {
    let project_root = std::path::PathBuf::from(&session.project_dir);
    let new_runtime = PluginRuntime::new(project_root).await?;
    let mut guard = session.plugin_runtime.write().await;
    *guard = new_runtime;
    // 重新注入 skills 元数据
    let metadata_list = guard.list_skill_metadata();
    if !metadata_list.is_empty() { ... agent.set_skills_metadata(...) ... }
    Ok(())
}
```

**1.3 `/help` 中追加 `/plugin` 帮助行**

在 `handle_slash_command` 的 `/help` 分支（行 2518）添加：
```
/plugin [list|install|uninstall|search|marketplace|enable|disable]  插件/技能管理
```

### 阶段 2：完整 Plugin 包支持（差距 #2、#3）

**文件**：`crates/cncoder-plugins/src/marketplace.rs` + `crates/cncoder-plugins/src/compat.rs`

**2.1 新增 `PluginManifest` 结构（marketplace.rs）**

解析 `.claude-plugin/plugin.json`：
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    pub description: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub dependencies: std::collections::HashMap<String, String>,
}
```

**2.2 新增 `is_plugin_package` 检测函数**

```rust
pub fn is_plugin_package(dir: &Path) -> bool {
    dir.join(".claude-plugin").join("plugin.json").exists()
}
```

**2.3 改造 `install_from_git` / `install_from_path` / `install_skill`**

安装逻辑分叉：
- 若源目录含 `.claude-plugin/plugin.json` → 完整 Plugin 包，复制到 `~/.cncoder/plugins/<name>/`（调用新函数 `get_plugin_install_dir`）
- 否则 → 独立 Skill，复制到 `~/.cncoder/skills/<name>/`（现有逻辑）

新增 `get_plugin_install_dir(scope, name, project_root)`：
- `user` → `~/.cncoder/plugins/<name>/`
- `project` → `<project>/.cncoder/plugins/<name>/`

**2.4 compat.rs 新增 `load_installed_plugins` 方法**

扫描 `~/.cncoder/plugins/` 和 `~/.claude/plugins/`，对每个子目录调用现有 `load_plugins_from_dir`，合并到结果中：
```rust
async fn load_installed_plugins(&self) -> PluginResult<Vec<ClaudeCodePlugin>> {
    let home = dirs::home_dir()...;
    let mut plugins = Vec::new();
    for dir_name in &[".cncoder", ".claude"] {
        let plugins_dir = home.join(dir_name).join("plugins");
        if !plugins_dir.exists() { continue; }
        // 遍历子目录，对每个调用 load_plugins_from_dir
    }
    Ok(plugins)
}
```

在 `load_all`（行 711）中调用，合并到最终的 `ClaudeCodePlugin`。

**2.5 CLI/GUI 安装提示区分**

安装后打印：
- Plugin 包 → `✓ 插件包 <name> 已安装 → ~/.cncoder/plugins/<name>/`
- 独立 Skill → `✓ 技能 <name> 已安装 → ~/.cncoder/skills/<name>/`

### 阶段 3：CLI enable/disable + 热加载（差距 #4、#5）

**文件**：`crates/cncoder-cli/src/main.rs`

**3.1 `PluginAction` 枚举新增 `Enable`/`Disable` 变体**（行 210）

```rust
Enable { name: String },
Disable { name: String },
```

**3.2 新增 `handle_plugin_enable/disable` 函数**

通过维护 `~/.cncoder/disabled_plugins.json` 记录被禁用的插件名，compat.rs 加载时跳过这些插件。

**3.3 compat.rs `load_installed_plugins` 跳过 disabled**

读取 `~/.cncoder/disabled_plugins.json`，加载时 skip 同名插件。

**3.4 CLI shell 子命令 + REPL `/plugin` 都支持 enable/disable**

### 阶段 4：GUI 体验优化（差距 #6）

**文件**：`gui/src/components/PluginManager.tsx` + `gui/src/hooks/usePlugins.ts`

**4.1 市场浏览标签打开即加载全部**

`useEffect` 监听 `mainView === "marketplace"`，自动调用 `searchMarketplace("")`（空查询返回全部）。

**4.2 安装成功后自动刷新已安装列表**

`handleInstallFromMarket` 成功后，除了 `loadPlugins()`，还触发 `loadMarketplaces()` 刷新市场状态。

**4.3 市场源显示描述和技能数量**

`MarketplaceSource` 列表项展示 `name` + `source_type` + `url`（当前已有），新增显示该市场清单中的技能数（通过 `marketplace_search("")` 返回数量）。

**4.4 搜索结果排序与计数**

搜索结果按 `name` 字母序排序，顶部显示"共 N 个结果"。

### 阶段 5：验证

1. **编译验证**：`cargo build --workspace` 无错误
2. **Clippy 验证**：`cargo clippy --workspace --all-targets -- -D warnings` 无警告
3. **测试验证**：`cargo test --workspace` 全部通过（新增 plugin.json 解析测试、plugins/ 目录加载测试、disabled_plugins 测试）
4. **TypeScript 验证**：`npx tsc --noEmit` 无错误
5. **功能验证**：
   - CLI：`cncoder plugin install <skill>@<market>` 成功
   - CLI REPL：`/plugin list`、`/plugin search <q>`、`/plugin install <name>` 工作
   - GUI：市场浏览打开即有内容，安装后已安装列表自动刷新
   - 兼容性：安装含 `plugin.json` 的完整插件包，其 commands/agents/hooks 被正确加载

## Assumptions & Decisions

1. **REPL `/plugin` 复用现有 handler**：不重复实现安装逻辑，直接调用 `handle_plugin_install` 等异步函数，通过 `session.plugin_runtime` 触发热加载
2. **Plugin 包安装位置**：`~/.cncoder/plugins/<name>/`（与 skills/ 平级），与 Claude Code 的 `~/.claude/plugins/` 对齐
3. **disabled_plugins 持久化**：用 JSON 文件 `~/.cncoder/disabled_plugins.json`（简单列表），避免引入数据库
4. **plugin.json 字段**：遵循 Claude Code 官方格式（name/description/version/author/repository/keywords/dependencies）
5. **向后兼容**：现有 `install_from_git`/`install_from_path` 改造后，对纯 SKILL.md 目录行为不变（仍装到 skills/）
6. **REPL 斜杠命令不实现 TUI 浏览器**：用简单文本输出（列表 + 安装提示），对标 Claude Code 的命令语法而非交互式 UI
7. **不实现 tarball 回退安装**：保持 git clone 依赖（GitHub 源拉清单用 raw API，安装用 git clone），这与前序会话一致

## Verification Steps

1. `cargo clippy --workspace --all-targets -- -D warnings` — 0 warnings
2. `cargo test --workspace` — 全部通过（含新增测试）
3. `npx tsc --noEmit` — 0 errors
4. 手动验证：
   - `cncoder plugin list` 显示已安装
   - `cncoder plugin search code-review` 返回市场结果
   - REPL 内 `/plugin install <name>@cncoder-official` 安装后 `/plugin list` 立即看到（热加载）
   - GUI 市场浏览标签打开即显示技能列表
   - 安装含 plugin.json 的插件包后，其 slash command 可用
