// =============================================================================
// SinoCode Plugins - 插件运行时
// =============================================================================
// 管理所有已加载的插件，提供执行接口：
// 1. Hook 执行 - 在 Agent 操作前后插入自定义逻辑
// 2. Skill 执行 - 按需加载工作流知识并注入 Prompt
// 3. Slash Command 执行 - 自定义斜杠命令
// 4. Subagent 管理 - 提供 Subagent 配置查询
// =============================================================================

use crate::commands::SlashCommand;
use crate::compat::{ClaudeCodePlugin, PluginCompatLayer, RuleFile};
use crate::error::{PluginError, PluginResult};
use crate::extensions::{
    load_extensions_from_dir, render_dynamic_resources, DynamicResource, HostExtension,
};
use crate::hooks::{HookContext, HookEvent, HookManager, HookResult};
use crate::resolution::ResolutionReport;
use crate::skills::{Skill, SkillContent, SkillMetadata};
use crate::subagents::SubagentConfig;
use serde::{Deserialize, Serialize};
use sinocode_tools::types::{CustomToolConfig, SkillLoadedContent, SkillLoader, SkillMetadataInfo};

/// 内置定时任务技能正文。元数据常驻 `<skills_metadata>` 仅一行；完整内容由模型
/// 在用户提出定时/周期任务时用 `read_file` 读 `skill://scheduled-tasks` 按需加载。
/// 正文直接复用仓库中唯一源 `skills/scheduled-tasks/SKILL.md`，避免两份内容漂移。
const BUILTIN_SCHEDULED_TASKS_SKILL: &str =
    include_str!("../../../skills/scheduled-tasks/SKILL.md");

fn builtin_scheduled_tasks_skill() -> Skill {
    Skill {
        metadata: SkillMetadata {
            name: "scheduled-tasks".to_string(),
            description: "用户要求创建/修改/列出/取消定时任务或周期任务时使用。自然语言如“每天早上 9 点推送 AI 新闻”“每 30 分钟检查 CI”“取消定时任务”。".to_string(),
            tags: vec!["scheduling".to_string(), "automation".to_string()],
            triggers: vec![
                "定时任务".to_string(),
                "定时".to_string(),
                "计划任务".to_string(),
                "每隔".to_string(),
                "每天几点".to_string(),
                "取消定时任务".to_string(),
            ],
            ..Default::default()
        },
        content: String::new(),
        supporting_files: Vec::new(),
        scripts: Vec::new(),
    }
}

fn insert_builtin_skill(plugin: &mut ClaudeCodePlugin) {
    if plugin
        .skills
        .iter()
        .any(|skill| skill.metadata.name == "scheduled-tasks")
    {
        return;
    }
    let mut skill = builtin_scheduled_tasks_skill();
    // 无 file_path 时 load_skill_content 会拒绝；内置正文直接放 content 字段，
    // 由 load_skill_content 短路返回。
    skill.content = BUILTIN_SCHEDULED_TASKS_SKILL.to_string();
    plugin.skills.push(skill);
}
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

/// 插件运行时
///
/// 管理所有已加载的插件，提供执行接口
pub struct PluginRuntime {
    /// 已加载的插件
    plugin: ClaudeCodePlugin,
    /// 项目根目录
    project_root: PathBuf,
    /// Hook 管理器（增强版，支持 3 种 Hook 类型）
    hook_manager: Arc<RwLock<HookManager>>,
    /// 一等扩展注册表的同步句柄
    ///
    /// 与 `hook_manager` 内的 `ExtensionRegistry` 是同一个 `Arc`。单独缓存一份
    /// 让装配方在同步函数里也能完成扩展工具接线，不必在 tokio 运行时内对
    /// `RwLock<PluginRuntime>` 调 `blocking_read()`（会 panic）。
    sdk_extensions: Arc<crate::sdk::ExtensionRegistry>,
    /// Hook 执行结果缓存
    hook_results: Arc<RwLock<HashMap<String, HookResult>>>,
    /// 运行时宿主扩展（差距 F：registerTool + 动态上下文资源）
    extensions: Vec<HostExtension>,
    /// 工作区是否已信任；未信任时只加载全局资源
    trusted: bool,
    /// 本次加载的资源同名冲突汇总（含宿主扩展）。
    ///
    /// 初始化/reload 时逐条 `warn!` 过一遍，同时留在这里给 `plugin list`
    /// 等诊断入口展示——冲突只进日志的话，不翻日志的用户永远看不见
    /// 「自己的配置为什么没生效」。
    resolution_report: ResolutionReport,
    /// WASM 扩展的装配状态（§7.8 M3：发现 → feature/信任门 → 注册）
    wasm_extensions: Vec<WasmExtensionStatus>,
}

/// WASM 扩展在装配序列里的结局（诊断与 `plugin list` 展示用）
#[derive(Debug, Clone, PartialEq)]
pub struct WasmExtensionStatus {
    /// 包名
    pub package: String,
    /// 发现作用域
    pub scope: crate::wasm_manifest::WasmExtensionScope,
    /// 装配结局
    pub state: WasmExtensionState,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WasmExtensionState {
    /// 已注册进 HookManager（第三 hook 源）
    Loaded,
    /// 宿主未开 `extension-wasm` feature（默认构建）——清单合法，只是这个
    /// 二进制不带 WASM 运行时
    SkippedNoFeature,
    /// 项目级扩展在未信任工作区被信任门拦下（与 hooks/扩展同语义）
    SkippedUntrusted,
    /// component 加载/编译失败（版本不匹配或非法字节，错误可读）
    Failed(String),
}

/// Hook 执行结果（兼容旧接口）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookExecutionResult {
    /// Hook 名称
    pub hook_name: String,
    /// 触发的事件类型
    pub event: HookEvent,
    /// 是否执行成功
    pub success: bool,
    /// 命令标准输出
    pub output: Option<String>,
    /// 错误信息
    pub error: Option<String>,
    /// 本轮请求改写（`{"decision":"modify","updatedInput":{..}}` 等形态解析而来）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_input: Option<serde_json::Value>,
    /// 本轮附加动态上下文
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
}

impl From<HookResult> for HookExecutionResult {
    fn from(result: HookResult) -> Self {
        Self {
            hook_name: result.hook_name,
            event: HookEvent::PreToolUse, // 默认值，实际使用时由调用方设置
            success: result.proceed,
            output: result.output,
            error: result.reason,
            modified_input: result.modified_input,
            additional_context: result.additional_context,
            duration_ms: result.duration_ms,
        }
    }
}

/// Skill 执行上下文
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillContext {
    /// 项目根目录
    pub project_root: PathBuf,
    /// 当前正在编辑的文件
    pub current_file: Option<PathBuf>,
    /// 用户消息
    pub user_message: String,
    /// 对话历史
    pub conversation_history: Vec<ConversationMessage>,
}

/// 简化的对话消息（避免对 sinocode-models 的直接依赖）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationMessage {
    /// 消息角色
    pub role: String,
    /// 消息内容
    pub content: String,
}

/// Skill 执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillExecutionResult {
    /// Skill 名称
    pub skill_name: String,
    /// Skill 的指令内容（注入到 Prompt 中）
    pub instructions: String,
    /// Skill 引用的相关文件
    pub relevant_files: Vec<PathBuf>,
    /// 是否执行成功
    pub success: bool,
}

impl PluginRuntime {
    /// 发现并装配 WASM 扩展（§7.8 M3）
    ///
    /// 发现层（`wasm_manifest`）纯文件解析；这里做两道门的裁决并注册：
    /// 1. **信任门**：未信任工作区的项目级扩展跳过（与 hooks/扩展同一道门，
    ///    §6 接线）——发现层故意返回全部（含项目级），裁决在这里做，未信任
    ///    用户才能在诊断里看见「有个项目级扩展被拦了」；
    /// 2. **feature 门**：宿主二进制未开 `extension-wasm`（默认）时清单合法
    ///    但不加载——没开 feature 不该阻断启动，也不该静默吞掉。
    ///
    /// 版本协商在加载层：component 与宿主 WIT 契约不匹配时 `from_path` 给
    /// 可读错误（M2），状态记 `Failed`。
    fn assemble_wasm_extensions(
        project_root: &std::path::Path,
        trusted: bool,
        hook_manager: &HookManager,
    ) -> Vec<WasmExtensionStatus> {
        use crate::wasm_manifest::{discover_wasm_extensions, WasmExtensionScope};

        let user_plugins = dirs::home_dir().map(|h| h.join(".sinocode").join("plugins"));
        let project_plugins = Some(project_root.join(".sinocode").join("plugins"));
        let discovered = discover_wasm_extensions(
            user_plugins.as_deref(),
            project_plugins.as_deref(),
            true, // 发现全部，信任门在此裁决（见方法注释）
        );

        let mut statuses = Vec::new();
        for d in discovered {
            let state = if d.scope == WasmExtensionScope::Project && !trusted {
                warn!(
                    "工作区未信任：项目级 WASM 扩展 '{}' 不加载（信任后可用）",
                    d.package
                );
                WasmExtensionState::SkippedUntrusted
            } else {
                Self::load_one_wasm_extension(&d, hook_manager)
            };
            statuses.push(WasmExtensionStatus {
                package: d.package,
                scope: d.scope,
                state,
            });
        }
        statuses
    }

    /// 加载并注册单个 WASM 扩展（feature 门在此收口）
    fn load_one_wasm_extension(
        d: &crate::wasm_manifest::DiscoveredWasmExtension,
        hook_manager: &HookManager,
    ) -> WasmExtensionState {
        #[cfg(feature = "extension-wasm")]
        {
            let Some(path) = d.wasm_path() else {
                return WasmExtensionState::Failed("wasm 路径越界或非法".to_string());
            };
            match crate::sdk_wasm::WasmExtension::from_path(&d.package, &path) {
                Ok(ext) => {
                    if !hook_manager.register_extension(std::sync::Arc::new(ext)) {
                        warn!(
                            "WASM 扩展 '{}' 与已加载扩展 ID 重复，已跳过（{}）",
                            d.package,
                            d.scope.label()
                        );
                        return WasmExtensionState::Failed(
                            "扩展 ID 与已加载扩展重复，已跳过".to_string(),
                        );
                    }
                    info!("WASM 扩展 '{}' 已注册（{}）", d.package, d.scope.label());
                    WasmExtensionState::Loaded
                }
                Err(e) => {
                    // 版本不匹配/非法字节在加载期给可读错误（宁可拒绝不可静默错解）
                    warn!("WASM 扩展 '{}' 加载失败: {}", d.package, e);
                    WasmExtensionState::Failed(format!("{e}"))
                }
            }
        }
        #[cfg(not(feature = "extension-wasm"))]
        {
            info!(
                "插件包 '{}' 声明了 WASM 扩展，但当前二进制未启用 extension-wasm feature，未加载",
                d.package
            );
            let _ = hook_manager;
            WasmExtensionState::SkippedNoFeature
        }
    }

    /// WASM 扩展的装配状态（诊断/`plugin list` 展示用）
    pub fn wasm_extensions(&self) -> &[WasmExtensionStatus] {
        &self.wasm_extensions
    }

    /// 创建新的插件运行时
    ///
    /// `trusted` 为工作区信任状态：未信任时只加载全局 Skills/Hooks/插件，
    /// 项目内 `.sinocode` / `.claude` 的 hooks、扩展、指令与 MCP 配置全部跳过。
    pub async fn new(project_root: PathBuf, trusted: bool) -> PluginResult<Self> {
        let compat = if trusted {
            PluginCompatLayer::new(project_root.clone())
        } else {
            PluginCompatLayer::new_untrusted(project_root.clone())
        };
        let (mut plugin, mut report) = compat.load_all_with_report().await?;
        insert_builtin_skill(&mut plugin);

        // 创建 Hook 管理器并从插件加载 Hook
        let mut hook_manager = HookManager::new();
        let sdk_extensions = hook_manager.extensions_arc();
        hook_manager.set_project_root(project_root.clone());
        for hook in &plugin.hooks {
            hook_manager.register(hook.clone());
        }

        // 尝试从 settings.json 加载 Hook 配置（仅信任工作区）。
        // 加载顺序 = 优先级：hooks.json（解析层已按来源去重）先注册，
        // .sinocode/settings.json 次之，.claude/settings.json 最后——与
        // ResourceSource::rank 的项目内顺序一致；重复的 hook 由统一注册入口
        // （HookManager::register 按身份键查重）拦下，不再双执行。
        if trusted {
            for dir_name in &[".sinocode", ".claude"] {
                let settings_path = project_root.join(dir_name).join("settings.json");
                if settings_path.exists() {
                    if let Err(e) = hook_manager.load_from_settings(&settings_path).await {
                        warn!("从 {} 加载 Hook 配置失败: {}", settings_path.display(), e);
                    }
                }
            }
        } else {
            warn!(
                "工作区 {:?} 未确认信任：仅加载全局 Skills/Hooks/插件，项目内 hooks/扩展/指令/MCP 已跳过",
                project_root
            );
        }

        let extensions = if trusted {
            let (exts, conflicts) = load_extensions_from_dir(&project_root);
            report.extend(conflicts);
            exts
        } else {
            Vec::new()
        };

        // WASM 扩展装配（§7.8 M3：发现 → 信任门/feature 门 → 注册第三 hook 源）
        let wasm_extensions = Self::assemble_wasm_extensions(&project_root, trusted, &hook_manager);

        for line in report.lines(20) {
            warn!("扩展资源同名冲突: {}", line);
        }

        info!(
            "插件运行时初始化完成: {} 个 Skills, {} 个 Hooks, {} 个命令, {} 个 Subagents, {} 个扩展({} 工具/{} 资源)",
            plugin.skills.len(),
            hook_manager.list_hooks().len(),
            plugin.commands.len(),
            plugin.subagents.len(),
            extensions.len(),
            extensions.iter().map(|e| e.tools.len()).sum::<usize>(),
            extensions.iter().map(|e| e.resources.len()).sum::<usize>(),
        );

        Ok(Self {
            plugin,
            project_root,
            trusted,
            hook_manager: Arc::new(RwLock::new(hook_manager)),
            sdk_extensions,
            hook_results: Arc::new(RwLock::new(HashMap::new())),
            extensions,
            resolution_report: report,
            wasm_extensions,
        })
    }

    /// 创建空的插件运行时（作为初始化失败的回退）
    pub fn empty(project_root: PathBuf) -> Self {
        let hook_manager = HookManager::new();
        let sdk_extensions = hook_manager.extensions_arc();
        // 与 `new` / `reload` 保持一致：内置 Skill 不依赖磁盘加载，回退运行时
        // 同样要带上。移除 5 个常驻 schedule_* 工具后，定时任务能力只剩这条
        // 按需 Skill；所有走 `empty()` 的宿主回退路径（GUI/CLI/server/RPC）
        // 若缺了它，模型连「怎么用 sinocode schedule」都查不到。
        let mut plugin = ClaudeCodePlugin::empty();
        insert_builtin_skill(&mut plugin);
        Self {
            plugin,
            project_root,
            trusted: false,
            hook_manager: Arc::new(RwLock::new(hook_manager)),
            sdk_extensions,
            hook_results: Arc::new(RwLock::new(HashMap::new())),
            extensions: Vec::new(),
            resolution_report: ResolutionReport::default(),
            wasm_extensions: Vec::new(),
        }
    }

    /// 把已注册一等扩展的工具写进 `ToolRegistry`（**同步**，装配方专用）
    ///
    /// 这是 `Extension::tools()` 的接线点。装配方在 `ToolRegistry` 建好后调用
    /// 一次即可；重复调用幂等，插件热重载后再次调用会替换成最新 handler。
    /// 返回接线报告，`failures` 需由调用方写日志（不阻断启动）。
    pub fn register_sdk_extension_tools(
        &self,
        registry: &sinocode_tools::registry::ToolRegistry,
    ) -> crate::sdk::ExtensionToolWiring {
        let wiring = self.sdk_extensions.register_tools_into(registry);
        if !wiring.registered.is_empty() {
            info!(
                "已注册 {} 个一等扩展工具: {:?}",
                wiring.registered.len(),
                wiring.registered
            );
        }
        for (id, name, reason) in &wiring.failures {
            warn!("扩展 '{id}' 工具 '{name}' 注册失败: {reason}");
        }
        wiring
    }

    /// 重新加载插件
    pub async fn reload(&mut self) -> PluginResult<()> {
        let compat = if self.trusted {
            PluginCompatLayer::new(self.project_root.clone())
        } else {
            PluginCompatLayer::new_untrusted(self.project_root.clone())
        };
        let (mut plugin, mut report) = compat.load_all_with_report().await?;
        insert_builtin_skill(&mut plugin);
        self.plugin = plugin;
        self.hook_results.write().await.clear();

        // 重新加载 Hook 管理器
        let mut hook_manager = HookManager::new();
        hook_manager.set_project_root(self.project_root.clone());
        for hook in &self.plugin.hooks {
            hook_manager.register(hook.clone());
        }

        // R13-F17: 重新加载 settings.json 中的 Hook 配置（与 new() 保持一致）
        if self.trusted {
            for dir_name in &[".sinocode", ".claude"] {
                let settings_path = self.project_root.join(dir_name).join("settings.json");
                if settings_path.exists() {
                    if let Err(e) = hook_manager.load_from_settings(&settings_path).await {
                        warn!(
                            "reload: 从 {} 加载 Hook 配置失败: {}",
                            settings_path.display(),
                            e
                        );
                    }
                }
            }
        }

        // reload 会整个换掉 HookManager，扩展注册表句柄必须同步换掉，
        // 否则装配方再调 register_sdk_extension_tools 仍指向旧扩展集合。
        self.sdk_extensions = hook_manager.extensions_arc();
        *self.hook_manager.write().await = hook_manager;

        // 重新扫描宿主扩展（工具/资源的增删随热重载生效）；冲突并进同一份报告
        self.extensions = if self.trusted {
            let (exts, conflicts) = load_extensions_from_dir(&self.project_root);
            report.extend(conflicts);
            exts
        } else {
            Vec::new()
        };

        // WASM 扩展随热重载重新装配（写入的是刚换上的新 hook_manager——
        // 扩展注册进新管理器，旧管理器连同旧扩展一起被替换）
        let new_manager = self.hook_manager.read().await;
        self.wasm_extensions =
            Self::assemble_wasm_extensions(&self.project_root, self.trusted, &new_manager);
        drop(new_manager);

        self.resolution_report = report;
        for line in self.resolution_report.lines(20) {
            warn!("扩展资源同名冲突: {}", line);
        }

        info!("插件运行时重新加载完成");
        Ok(())
    }

    /// 本次加载的资源同名冲突汇总（含宿主扩展）
    ///
    /// 供诊断入口（`plugin list` 等）展示；初始化/reload 时已逐条 warn 过。
    pub fn resolution_report(&self) -> &ResolutionReport {
        &self.resolution_report
    }

    /// 获取项目指令（SINOCODE.md / CLAUDE.md）
    pub fn project_instructions(&self) -> Option<&str> {
        self.plugin.project_instructions.as_deref()
    }

    /// 获取项目根目录路径
    pub fn project_root(&self) -> &std::path::Path {
        &self.project_root
    }

    /// 工作区是否已信任（未信任时项目资源未被加载）
    pub fn is_trusted(&self) -> bool {
        self.trusted
    }

    /// 获取所有规则
    pub fn rules(&self) -> &[RuleFile] {
        &self.plugin.rules
    }

    // =========================================================================
    // Hook 执行
    // =========================================================================

    /// 执行指定事件类型的所有 Hooks
    ///
    /// 使用增强版 HookManager 执行，支持 Command/Prompt/Agent 三种类型。
    /// 返回所有 Hook 的执行结果。
    pub async fn execute_hooks(
        &self,
        event: HookEvent,
        context: &HookContext,
    ) -> Vec<HookExecutionResult> {
        // R12-DEEP-010: 修复嵌套锁和锁跨 await 问题。
        // 原实现：let manager = self.hook_manager.read().await;
        //         let results = manager.execute_hooks(...).await;  // 读锁跨 await（30s）
        //         let mut cache = self.hook_results.write().await; // 读锁仍持有！嵌套锁
        // 修复：用花括号限制 manager 作用域，execute_hooks 完成后立即释放读锁，
        // 再获取 hook_results 写锁。避免读锁跨写锁获取导致的潜在死锁和锁竞争。
        let results = {
            let manager = self.hook_manager.read().await;
            manager.execute_hooks(event.clone(), context).await
        };
        // 读锁已释放

        // 转换为兼容的 HookExecutionResult（注入/改写载荷一并带上）
        let compat_results: Vec<HookExecutionResult> = results
            .iter()
            .map(|r| HookExecutionResult {
                hook_name: r.hook_name.clone(),
                event: event.clone(),
                success: r.proceed,
                output: r.output.clone(),
                error: r.reason.clone(),
                modified_input: r.modified_input.clone(),
                additional_context: r.additional_context.clone(),
                duration_ms: r.duration_ms,
            })
            .collect();

        // 缓存结果（读锁已释放，安全获取写锁）
        let mut cache = self.hook_results.write().await;
        for result in results {
            cache.insert(result.hook_name.clone(), result);
        }

        compat_results
    }

    /// 检查 Hook 是否允许操作继续
    ///
    /// 拒绝判定以 `proceed` 为准（stdout 的 deny 文本与 JSON 载荷在解析阶段已折算），
    /// 执行失败同样阻止。保留对 `output` 的一次兜底扫描：本结构的调用方也可能手工
    /// 组装结果，此时用与解析阶段相同的谓词，不另立规则。
    pub fn should_proceed(&self, results: &[HookExecutionResult]) -> bool {
        for result in results {
            // 执行失败的 Hook 阻止操作
            if !result.success {
                warn!("Hook '{}' 执行失败，操作被阻止", result.hook_name);
                return false;
            }

            if let Some(ref output) = result.output {
                if crate::hooks::stdout_text_denies(output) {
                    warn!("Hook '{}' 返回 deny，操作被阻止", result.hook_name);
                    return false;
                }
            }
        }

        true
    }

    /// 获取 Hook 管理器引用
    pub fn hook_manager(&self) -> &Arc<RwLock<HookManager>> {
        &self.hook_manager
    }

    // =========================================================================
    // Skill 执行
    // =========================================================================

    /// 查找匹配用户输入的 Skill
    ///
    /// 匹配策略：
    /// 1. 精确匹配 Skill 名称
    /// 2. 匹配 Skill 标签（中英文不敏感）
    /// 3. 匹配 Skill 描述中的关键词
    pub fn find_matching_skill(&self, user_input: &str) -> Option<&Skill> {
        let input_lower = user_input.to_lowercase();

        // 1. 精确匹配名称
        if let Some(skill) = self
            .plugin
            .skills
            .iter()
            .find(|s| s.metadata.name.to_lowercase() == input_lower)
        {
            return Some(skill);
        }

        // 2. 匹配标签（中英文不敏感）
        if let Some(skill) = self.plugin.skills.iter().find(|s| {
            s.metadata
                .tags
                .iter()
                .any(|tag| tag.to_lowercase() == input_lower)
        }) {
            return Some(skill);
        }

        // 3. 匹配描述中的关键词
        if let Some(skill) = self.plugin.skills.iter().find(|s| {
            let desc_lower = s.metadata.description.to_lowercase();
            // 支持空格分隔的多个关键词
            input_lower
                .split_whitespace()
                .all(|keyword| desc_lower.contains(keyword))
        }) {
            return Some(skill);
        }

        None
    }

    /// 列出所有 Skill 的元数据（用于 Prompt 注入）
    ///
    /// 返回轻量级的元数据列表，不包含 SKILL.md 正文内容。
    /// 模型通过此列表了解可用 Skill，并通过 read_file 的 `skill://<name>`
    /// URI 按需加载完整内容（见 sinocode-tools 的 uri_resolver）。
    pub fn list_skill_metadata(&self) -> Vec<&SkillMetadata> {
        // 强制按名称排序，避免 HashMap 迭代顺序随机导致
        // 系统提示字节变化，破坏 provider 端的 KV prompt cache
        let mut items: Vec<&SkillMetadata> =
            self.plugin.skills.iter().map(|s| &s.metadata).collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    /// 按需加载 Skill 的完整内容
    ///
    /// 根据 Skill 名称，从 SKILL.md 文件读取完整内容（front matter + 正文）。
    /// 用于实现 Progressive Disclosure：元数据常驻上下文，完整内容按需加载。
    ///
    /// R-FALLBACK：若内存索引未命中（例如会话启动后新安装的 Skill，尚未被
    /// `reload()` 重新扫描进索引），则回退到磁盘兜底扫描，直接定位目标
    /// `SKILL.md` 加载，避免 `load_skill` 误报"未找到 Skill"。
    pub fn load_skill_content(&self, skill_name: &str) -> PluginResult<SkillContent> {
        // 1) 内存索引查找
        if let Some(skill) = self
            .plugin
            .skills
            .iter()
            .find(|s| s.metadata.name == skill_name)
        {
            // 内置技能把正文直接放在 content 字段（没有磁盘文件）；优先返回它。
            if !skill.content.is_empty() {
                return Ok(SkillContent {
                    metadata: skill.metadata.clone(),
                    body: skill.content.clone(),
                });
            }
            // 如果 file_path 为空（如测试中直接构造的 Skill），返回错误
            if skill.metadata.file_path.as_os_str().is_empty() {
                return Err(PluginError::Other(format!(
                    "Skill '{}' 未记录 SKILL.md 文件路径，无法按需加载（可能是直接构造的 Skill）",
                    skill_name
                )));
            }
            return SkillContent::load(&skill.metadata).map_err(|e| {
                PluginError::Other(format!("加载 Skill '{}' 内容失败: {}", skill_name, e))
            });
        }

        // 2) 磁盘兜底扫描（索引未命中，可能是新装/扫描延迟的 Skill）
        if let Some(skill_dir) = self.locate_skill_on_disk(skill_name) {
            let skill_md = skill_dir.join("SKILL.md");
            // 用近似元数据加载；SKILL.md 内 front matter 会被重新解析并覆盖关键字段
            let metadata = SkillMetadata {
                name: skill_name.to_string(),
                file_path: skill_md.clone(),
                ..Default::default()
            };
            warn!(
                "Skill '{}' 索引未命中，已从磁盘兜底加载: {}",
                skill_name,
                skill_md.display()
            );
            return SkillContent::load(&metadata).map_err(|e| {
                PluginError::Other(format!("加载 Skill '{}' 内容失败: {}", skill_name, e))
            });
        }

        // 未命中：回报可用 Skill 清单，帮助模型/用户自我纠正，避免反复用不存在的 skill 名重试
        let available: Vec<&str> = self
            .plugin
            .skills
            .iter()
            .map(|s| s.metadata.name.as_str())
            .collect();
        if available.is_empty() {
            Err(PluginError::Other(format!("未找到 Skill: {}", skill_name)))
        } else {
            Err(PluginError::Other(format!(
                "未找到 Skill: {}。可用 Skill: {}。请改用其中一个真实存在的 skill 名",
                skill_name,
                available.join(", ")
            )))
        }
    }

    /// 在磁盘上定位 Skill 目录（索引未命中时的兜底扫描）。
    ///
    /// 按优先级搜索：
    /// - 项目级 `skills/<name>`（`<root>/.sinocode/` 优先，`<root>/.claude/` 其次）
    /// - 项目级已安装插件包 `skills/<name>`
    /// - 全局 `~/.sinocode/skills/<name>`、`~/.claude/skills/<name>`
    /// - 全局已安装插件包 `skills/<name>`
    ///
    /// 命中（目录下存在 `SKILL.md`）则返回该目录，否则返回 `None`。
    fn locate_skill_on_disk(&self, skill_name: &str) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();

        // 项目级根 skills
        for d in &[".sinocode", ".claude"] {
            candidates.push(self.project_root.join(d).join("skills").join(skill_name));
        }
        // 项目级插件包内 skills
        for d in &[".sinocode", ".claude"] {
            let pkgs = self.project_root.join(d).join("plugins");
            if let Ok(rd) = std::fs::read_dir(&pkgs) {
                for e in rd.flatten() {
                    candidates.push(e.path().join("skills").join(skill_name));
                }
            }
        }
        // 全局根 skills + 全局插件包内 skills
        if let Some(home) = dirs::home_dir() {
            for d in &[".sinocode", ".claude"] {
                candidates.push(home.join(d).join("skills").join(skill_name));
            }
            for d in &[".sinocode", ".claude"] {
                let pkgs = home.join(d).join("plugins");
                if let Ok(rd) = std::fs::read_dir(&pkgs) {
                    for e in rd.flatten() {
                        candidates.push(e.path().join("skills").join(skill_name));
                    }
                }
            }
        }

        candidates
            .into_iter()
            .find(|dir| dir.join("SKILL.md").is_file())
    }

    /// 从磁盘兜底加载 Skill 完整内容（含 supporting_files/scripts）。
    ///
    /// 供 `SkillLoader::load_skill_content` 在新装 Skill 尚未进入索引时使用。
    fn load_skill_content_disk(&self, skill_name: &str) -> Option<SkillLoadedContent> {
        let skill_dir = self.locate_skill_on_disk(skill_name)?;
        let skill_md = skill_dir.join("SKILL.md");
        let metadata = SkillMetadata {
            name: skill_name.to_string(),
            file_path: skill_md.clone(),
            ..Default::default()
        };
        let content = SkillContent::load(&metadata).ok()?;

        // 收集支持文件与脚本（相对项目根）
        let mut supporting_files = Vec::new();
        let mut scripts = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&skill_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p == skill_md {
                    continue;
                }
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with('.') {
                    continue;
                }
                let rel = p
                    .strip_prefix(&self.project_root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .to_string();
                if p.is_file() {
                    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                    match ext {
                        "sh" | "ps1" | "py" | "js" | "ts" => scripts.push(rel),
                        _ => supporting_files.push(rel),
                    }
                }
            }
        }

        Some(SkillLoadedContent {
            name: content.metadata.name.clone(),
            body: content.body,
            supporting_files,
            scripts,
            file_path: Some(skill_md.to_string_lossy().to_string()),
        })
    }

    /// 根据用户输入匹配多个 Skill（用于 Skill 推荐）
    ///
    /// 返回所有可能匹配的 Skill 元数据列表，按匹配优先级排序：
    /// 1. 名称精确匹配（最高优先级）
    /// 2. 触发词匹配
    /// 3. 标签匹配
    /// 4. 描述关键词匹配
    pub fn match_skills(&self, user_input: &str) -> Vec<&SkillMetadata> {
        let input_lower = user_input.to_lowercase();
        let mut matched: Vec<&SkillMetadata> = Vec::new();
        let mut seen_names: std::collections::HashSet<&str> = std::collections::HashSet::new();

        // 辅助宏：添加未重复的 Skill
        macro_rules! add_skill {
            ($meta:expr, $matched:expr, $seen:expr) => {
                if $seen.insert($meta.name.as_str()) {
                    $matched.push($meta);
                }
            };
        }

        // 1. 名称精确匹配
        for skill in &self.plugin.skills {
            if skill.metadata.name.to_lowercase() == input_lower {
                add_skill!(&skill.metadata, &mut matched, &mut seen_names);
            }
        }

        // 2. 触发词匹配（triggers 字段）
        for skill in &self.plugin.skills {
            if skill.metadata.triggers.iter().any(|t| {
                let t_lower = t.to_lowercase();
                input_lower.contains(&t_lower) || t_lower.contains(&input_lower)
            }) {
                add_skill!(&skill.metadata, &mut matched, &mut seen_names);
            }
        }

        // 3. 标签匹配
        for skill in &self.plugin.skills {
            if skill
                .metadata
                .tags
                .iter()
                .any(|tag| tag.to_lowercase() == input_lower)
            {
                add_skill!(&skill.metadata, &mut matched, &mut seen_names);
            }
        }

        // 4. 描述关键词匹配
        for skill in &self.plugin.skills {
            let desc_lower = skill.metadata.description.to_lowercase();
            if input_lower
                .split_whitespace()
                .all(|keyword| desc_lower.contains(keyword))
            {
                add_skill!(&skill.metadata, &mut matched, &mut seen_names);
            }
        }

        matched
    }

    /// 执行 Skill
    ///
    /// 当 `disable_model_invocation=true` 时，执行脚本并返回结果；
    /// 否则将 SKILL.md 内容作为指令注入到 Prompt 中供模型使用。
    ///
    /// 按需加载：如果 `skill.content` 为空且 `file_path` 已记录，
    /// 会自动从 SKILL.md 加载完整内容。
    pub async fn execute_skill(
        &self,
        skill_name: &str,
        context: &SkillContext,
    ) -> PluginResult<SkillExecutionResult> {
        let skill = self
            .plugin
            .skills
            .iter()
            .find(|s| s.metadata.name == skill_name)
            .ok_or_else(|| PluginError::Other(format!("未找到 Skill: {}", skill_name)))?;

        // 检查是否禁用模型调用（直接执行脚本）
        if skill.metadata.disable_model_invocation && !skill.scripts.is_empty() {
            // 执行第一个脚本
            let script_path = &skill.scripts[0];
            let full_path = self.project_root.join(script_path);
            let output = self
                .run_skill_script(&full_path.to_string_lossy(), context)
                .await?;
            return Ok(SkillExecutionResult {
                skill_name: skill_name.to_string(),
                instructions: output,
                relevant_files: vec![],
                success: true,
            });
            // 没有脚本，继续走默认逻辑（将 SKILL.md 内容注入 Prompt）
        }

        // 按需加载 SKILL.md 内容：如果 content 为空且 file_path 已记录，从文件加载
        let skill_content =
            if skill.content.is_empty() && !skill.metadata.file_path.as_os_str().is_empty() {
                let loaded = self.load_skill_content(skill_name)?;
                loaded.body
            } else {
                skill.content.clone()
            };

        // 默认行为：将 SKILL.md 内容注入 Prompt
        // 构建 Skill 指令文本
        let mut instructions = format!(
            "# Skill: {}\n\n{}\n\n## 上下文信息\n- 项目目录: {}\n- 用户消息: {}",
            skill.metadata.name,
            skill_content,
            context.project_root.display(),
            context.user_message,
        );

        if let Some(ref file) = context.current_file {
            instructions.push_str(&format!("\n- 当前文件: {}", file.display()));
        }

        // 收集相关文件路径
        let relevant_files: Vec<PathBuf> = skill
            .supporting_files
            .iter()
            .chain(skill.scripts.iter())
            .map(|p| self.project_root.join(p))
            .collect();

        debug!(
            "执行 Skill: {}, 指令长度: {} 字节",
            skill_name,
            instructions.len()
        );

        Ok(SkillExecutionResult {
            skill_name: skill_name.to_string(),
            instructions,
            relevant_files,
            success: true,
        })
    }

    /// 执行 Skill 脚本
    ///
    /// 在项目根目录下执行脚本，将上下文信息通过环境变量传入。
    /// Windows 使用 cmd /C，其他平台使用 sh -c。
    async fn run_skill_script(&self, script: &str, context: &SkillContext) -> PluginResult<String> {
        let context_json = serde_json::to_string(context)
            .map_err(|e| PluginError::Other(format!("序列化 Skill 上下文失败: {}", e)))?;

        #[cfg(target_os = "windows")]
        let mut cmd = tokio::process::Command::new("cmd");
        #[cfg(target_os = "windows")]
        cmd.args(["/C", script]);

        #[cfg(not(target_os = "windows"))]
        let mut cmd = tokio::process::Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        cmd.args(["-c", script]);

        // R8.3c: 添加 kill_on_drop 和超时保护，防止脚本 hang 导致调用方永久阻塞
        // 参照 hooks.rs 的 Hook 命令执行实现
        cmd.env("SINOCODE_SKILL_CONTEXT", &context_json)
            .env(
                "SINOCODE_PROJECT_ROOT",
                self.project_root.to_string_lossy().to_string(),
            )
            .current_dir(&self.project_root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // R12-F7: Windows 补 CREATE_NO_WINDOW，避免弹窗
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000);
        }

        let timeout_duration = std::time::Duration::from_secs(120);
        let result = tokio::time::timeout(timeout_duration, cmd.output()).await;

        match result {
            Ok(Ok(output)) => {
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(PluginError::Other(format!(
                        "脚本退出码: {}, 错误: {}",
                        output.status,
                        stderr.trim()
                    )));
                }
                Ok(String::from_utf8_lossy(&output.stdout).to_string())
            }
            Ok(Err(e)) => Err(PluginError::Other(format!("脚本执行失败: {}", e))),
            Err(_) => Err(PluginError::Other(format!(
                "Skill 脚本执行超时（120秒）: {}",
                script
            ))),
        }
    }

    /// 获取所有 Skill 的元数据摘要（用于 Prompt 注入）
    ///
    /// 生成一个简洁的 Skill 列表，描述每个 Skill 的名称和用途，
    /// 以便模型了解可用的 Skill 并决定是否使用。
    ///
    /// 遵循 Progressive Disclosure 模式：摘要只包含元数据，
    /// 模型如需完整内容，应用 read_file 读取 `skill://<技能名>` URI 按需加载。
    ///
    /// 清单常驻静态前缀，必须设预算：单个描述截到 250 字符，整段限 20k 字符；
    /// 超限时逐级降级（完整元数据 → 描述首句 → 纯名称），保证技能再多也不会
    /// 把系统提示撑爆或挤掉真正的行为规则。
    pub fn skill_metadata_summary(&self) -> String {
        if self.plugin.skills.is_empty() {
            return "当前没有可用的 Skill。".to_string();
        }

        const DESC_MAX_CHARS: usize = 250;
        const TOTAL_BUDGET_CHARS: usize = 20_000;
        const HEADER: &str = "## 可用的 Skills\n\n";
        const FOOTER: &str = "\n只用上面列出的 Skills，不臆造技能名。\
             要看完整内容（工作流/清单），用 read_file 读 `skill://<技能名>` 按需加载；\
             任务与某技能的描述或触发词匹配时，先读完整内容再动手，不凭摘要臆测流程。";

        fn truncate_chars(s: &str, max: usize) -> String {
            if s.chars().count() <= max {
                s.to_string()
            } else {
                let cut: String = s.chars().take(max).collect();
                format!("{cut}…")
            }
        }

        fn assemble(lines: &[String]) -> String {
            format!("{HEADER}{}{FOOTER}", lines.join("\n"))
        }

        // 第 1 档：完整元数据（描述/标签/触发词）
        let full: Vec<String> = self
            .plugin
            .skills
            .iter()
            .map(|skill| {
                let meta = &skill.metadata;
                let mut line = format!(
                    "- **{}**: {}",
                    meta.name,
                    truncate_chars(&meta.description, DESC_MAX_CHARS)
                );
                if !meta.tags.is_empty() {
                    line.push_str(&format!(" [标签: {}]", meta.tags.join(", ")));
                }
                if !meta.triggers.is_empty() {
                    line.push_str(&format!(" [触发词: {}]", meta.triggers.join(", ")));
                }
                if meta.disable_model_invocation {
                    line.push_str(" (需手动触发)");
                }
                line
            })
            .collect();
        let summary = assemble(&full);
        if summary.chars().count() <= TOTAL_BUDGET_CHARS {
            return summary;
        }

        // 第 2 档：只留描述首句（≤100 字符），丢弃标签与触发词
        let brief: Vec<String> = self
            .plugin
            .skills
            .iter()
            .map(|skill| {
                let meta = &skill.metadata;
                let head = meta
                    .description
                    .split(['。', '.', '\n'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let desc = if head.is_empty() {
                    truncate_chars(&meta.description, 100)
                } else {
                    truncate_chars(&head, 100)
                };
                let mut line = format!("- **{}**: {}", meta.name, desc);
                if meta.disable_model_invocation {
                    line.push_str(" (需手动触发)");
                }
                line
            })
            .collect();
        let summary = assemble(&brief);
        if summary.chars().count() <= TOTAL_BUDGET_CHARS {
            tracing::debug!(
                "Skills 清单超预算，已降级为描述首句（{} 个技能）",
                brief.len()
            );
            return summary;
        }

        // 第 3 档：纯名称，仍超预算则截断并说明总数
        let total = self.plugin.skills.len();
        let mut names = String::from(HEADER);
        let mut listed = 0usize;
        for skill in &self.plugin.skills {
            let name = &skill.metadata.name;
            // 预留分隔符、截断提示与 FOOTER 的空间（预留量大于尾部实际长度，
            // 保证最终整段仍落在 TOTAL_BUDGET_CHARS 以内）
            if names.chars().count() + name.chars().count() + 256 > TOTAL_BUDGET_CHARS {
                break;
            }
            if listed > 0 {
                names.push('、');
            }
            names.push_str(name);
            listed += 1;
        }
        if listed < total {
            names.push_str(&format!(
                "\n\n（共 {total} 个 Skill，仅列出前 {listed} 个）"
            ));
        }
        names.push_str(FOOTER);
        tracing::warn!(
            "Skills 清单超出 {TOTAL_BUDGET_CHARS} 字符预算，已降级为纯名称列表（{listed}/{total}）"
        );
        names
    }

    // =========================================================================
    // Slash Command 执行
    // =========================================================================

    /// 查找斜杠命令
    pub fn find_command(&self, name: &str) -> Option<&SlashCommand> {
        self.plugin.commands.iter().find(|c| c.name == name)
    }

    /// 执行斜杠命令
    ///
    /// 如果命令有 handler（可执行脚本），执行它；
    /// 否则返回命令的帮助文本（handler 内容作为模板）
    ///
    /// 注意：函数内的 `return` 语句在 `#[cfg]` 条件编译块中是必需的，
    /// 因为每个平台只有一个 cfg 块会被编译，`return` 用于从函数中提前退出。
    #[allow(clippy::needless_return)]
    pub async fn execute_command(&self, name: &str, args: &[String]) -> PluginResult<String> {
        let command = self
            .find_command(name)
            .ok_or_else(|| PluginError::Other(format!("未找到命令: /{}", name)))?;

        // 检查 handler 是否看起来像可执行脚本
        let handler = command.handler.trim();

        // 如果 handler 以 shebang (#!) 开头或是一个可执行命令行，
        // 则尝试执行它
        if handler.starts_with("#!") || self.is_executable_command(handler) {
            // 安全修复：避免 shell 注入。
            // 旧实现 `format!("{} {}", handler, args.join(" "))` 直接拼接用户参数到 shell 字符串，
            // 攻击者可通过 `; rm -rf $HOME` 等参数执行任意命令。
            //
            // 新实现将 handler 作为脚本通过 `sh -c 'SCRIPT "$@"' sh arg1 arg2` 形式执行：
            // - handler 内容作为单个脚本字符串传入（不经过 shell 二次解析）
            // - 用户参数作为位置参数 `$@` 传入，由 shell 负责正确引用
            // - 在 Windows 上使用 `cmd /C` 时仍需谨慎，但至少参数通过 %* 传递而非拼接
            debug!("执行斜杠命令: /{} (参数: {} 个)", name, args.len());

            #[cfg(not(target_os = "windows"))]
            {
                // Unix: sh -c 'handler "$@"' sh arg1 arg2 ...
                // 第一个 "sh" 作为 $0，后续参数作为 $1, $2, ... 传入
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c").arg(handler).arg("sh");
                for arg in args {
                    cmd.arg(arg);
                }
                cmd.stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .current_dir(&self.project_root)
                    .kill_on_drop(true); // R12-F7: 防止 abort 路径子进程泄漏
                let output = cmd.output().await?;

                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                    return Err(PluginError::Other(format!(
                        "命令 /{} 执行失败: {}",
                        name,
                        stderr.trim()
                    )));
                }
                return Ok(stdout);
            }

            #[cfg(target_os = "windows")]
            {
                // Windows: 若 handler 是单个可执行程序（无空格、无特殊字符），
                // 直接调用 Command::new(handler) 并 .args(args)，避免 cmd /C 注入。
                // 否则降级到 cmd /C 但对参数进行 shell 转义。
                let needs_shell = handler.contains(' ')
                    || handler.contains('|')
                    || handler.contains('&')
                    || handler.contains('>')
                    || handler.contains('<')
                    || handler.contains('%');

                if !needs_shell {
                    // 安全路径：直接执行，参数作为独立 argv 传入
                    let mut cmd = tokio::process::Command::new(handler);
                    for arg in args {
                        cmd.arg(arg);
                    }
                    cmd.stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .current_dir(&self.project_root)
                        .kill_on_drop(true); // R12-F7: 防止 abort 路径子进程泄漏
                    #[cfg(target_os = "windows")]
                    {
                        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
                    }
                    let output = cmd.output().await?;
                    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                        return Err(PluginError::Other(format!(
                            "命令 /{} 执行失败: {}",
                            name,
                            stderr.trim()
                        )));
                    }
                    return Ok(stdout);
                }

                // 降级路径：handler 含 shell 元字符，必须通过 cmd /C 执行。
                // 对每个参数进行 Windows 引号转义，防止参数被解析为命令分隔符。
                let escape_win_arg = |a: &str| -> String {
                    if a.is_empty() {
                        return "\"\"".to_string();
                    }
                    if !a.chars().any(|c| {
                        c == ' '
                            || c == '\t'
                            || c == '"'
                            || c == '|'
                            || c == '&'
                            || c == ';'
                            || c == '<'
                            || c == '>'
                            || c == '('
                            || c == ')'
                            || c == '%'
                            || c == '!'
                    }) {
                        return a.to_string();
                    }
                    // 双引号包裹，内部双引号转义为 \"
                    let escaped = a.replace('"', "\\\"");
                    format!("\"{}\"", escaped)
                };
                let escaped_args: Vec<String> = args.iter().map(|a| escape_win_arg(a)).collect();
                let full_command = if escaped_args.is_empty() {
                    handler.to_string()
                } else {
                    format!("{} {}", handler, escaped_args.join(" "))
                };
                let mut cmd = tokio::process::Command::new("cmd");
                cmd.args(["/C", &full_command])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .current_dir(&self.project_root)
                    .kill_on_drop(true); // R12-F7: 防止 abort 路径子进程泄漏
                #[cfg(target_os = "windows")]
                {
                    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
                }
                let output = cmd.output().await?;
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                    return Err(PluginError::Other(format!(
                        "命令 /{} 执行失败: {}",
                        name,
                        stderr.trim()
                    )));
                }
                return Ok(stdout);
            }
        } else {
            // handler 是模板/帮助文本，直接返回
            // 替换参数占位符
            let mut result = handler.to_string();
            for (i, arg) in args.iter().enumerate() {
                result = result.replace(&format!("{{{{arg_{}}}}}", i), arg);
                result = result.replace(&format!("{{{{args[{}]}}}}", i), arg);
            }
            // 替换所有参数占位符
            result = result.replace("{{args}}", &args.join(" "));

            Ok(result)
        }
    }

    /// 判断 handler 是否是可执行命令
    ///
    /// 简单启发式：如果 handler 是单行且不包含 Markdown 语法，
    /// 则认为它是可执行命令
    fn is_executable_command(&self, handler: &str) -> bool {
        let trimmed = handler.trim();
        // 单行且不以 # 开头（Markdown 标题）且不包含换行
        !trimmed.contains('\n') && !trimmed.starts_with('#')
    }

    /// 获取所有可用命令列表
    ///
    /// 返回 (命令名, 描述) 的列表
    pub fn list_commands(&self) -> Vec<(&str, &str)> {
        self.plugin
            .commands
            .iter()
            .map(|c| (c.name.as_str(), c.description.as_str()))
            .collect()
    }

    // =========================================================================
    // Subagent 管理
    // =========================================================================

    /// 获取 Subagent 配置
    pub fn get_subagent(&self, name: &str) -> Option<&SubagentConfig> {
        self.plugin.subagents.iter().find(|s| s.name == name)
    }

    /// 列出所有 Subagent
    ///
    /// 返回 (名称, 描述) 的列表
    pub fn list_subagents(&self) -> Vec<(&str, &str)> {
        self.plugin
            .subagents
            .iter()
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect()
    }

    // =========================================================================
    // 宿主扩展（差距 F：registerTool + 动态上下文资源）
    // =========================================================================

    /// 注册一个宿主扩展（工具 + 动态资源）
    ///
    /// 调用方可程序化地把"自定义工具 + 动态上下文资源"注入运行时；
    /// 工具经 `extension_tools()` 交执行器注册，资源经 `render_dynamic_resources()`
    /// 注入系统提示。同名扩展 id 会替换旧实例（热更）。
    pub fn register_extension(&mut self, extension: HostExtension) {
        self.extensions.retain(|e| e.id != extension.id);
        self.extensions.push(extension);
        info!("已注册宿主扩展 '{}'", self.extensions.last().unwrap().id);
    }

    /// 全部已加载宿主扩展
    pub fn extensions(&self) -> &[HostExtension] {
        &self.extensions
    }

    /// 展开所有扩展声明的自定义工具（供执行器 `register_custom_tools` 注册）
    pub fn extension_tools(&self) -> Vec<CustomToolConfig> {
        self.extensions
            .iter()
            .flat_map(|e| e.tools.iter().cloned())
            .collect()
    }

    /// 全部扩展贡献的动态上下文资源
    pub fn dynamic_resources(&self) -> Vec<DynamicResource> {
        self.extensions
            .iter()
            .flat_map(|e| e.resources.iter().cloned())
            .collect()
    }

    /// 渲染所有扩展的动态上下文资源为可注入系统提示的文本块
    ///
    /// 无资源时返回空串。
    pub fn render_dynamic_resources(&self) -> String {
        let resources = self.dynamic_resources();
        render_dynamic_resources(&resources)
    }
}

// =============================================================================
// SkillLoader trait 实现
// =============================================================================
// 为 PluginRuntime 实现 sinocode-tools 定义的 SkillLoader trait，
// 通过依赖倒置让 ToolExecutor 能够按需加载 Skill 内容，
// 同时避免 sinocode-tools 对 sinocode-plugins 的循环依赖。

impl SkillLoader for PluginRuntime {
    fn list_skill_metadata(&self) -> Vec<SkillMetadataInfo> {
        self.plugin
            .skills
            .iter()
            .map(|s| SkillMetadataInfo {
                name: s.metadata.name.clone(),
                description: s.metadata.description.clone(),
                tags: s.metadata.tags.clone(),
                triggers: s.metadata.triggers.clone(),
                disable_model_invocation: s.metadata.disable_model_invocation,
            })
            .collect()
    }

    fn load_skill_content(&self, skill_name: &str) -> Result<SkillLoadedContent, String> {
        // 优先走内存索引（含磁盘兜底）：从中取出 supporting_files/scripts
        if self
            .plugin
            .skills
            .iter()
            .any(|s| s.metadata.name == skill_name)
        {
            // 调用固有方法加载 SkillContent（plugins 层类型）
            let content =
                PluginRuntime::load_skill_content(self, skill_name).map_err(|e| e.to_string())?;
            let skill = self
                .plugin
                .skills
                .iter()
                .find(|s| s.metadata.name == skill_name)
                .ok_or_else(|| format!("未找到 Skill: {}", skill_name))?;
            return Ok(SkillLoadedContent {
                name: content.metadata.name.clone(),
                body: content.body,
                supporting_files: skill.supporting_files.clone(),
                scripts: skill.scripts.clone(),
                file_path: Some(skill.metadata.file_path.to_string_lossy().to_string()),
            });
        }

        // 索引未命中：磁盘兜底扫描，同时收集 supporting_files/scripts
        self.load_skill_content_disk(skill_name)
            .ok_or_else(|| format!("未找到 Skill: {}", skill_name))
    }
}

/// PluginRuntime 的 SkillLoader 包装器
///
/// 包装 `Arc<RwLock<PluginRuntime>>`，使其可作为 `Arc<dyn SkillLoader>` 注入 ToolContext。
/// 使用 `try_read()` 避免在 tokio 异步上下文中阻塞；如果运行时正在重载（写锁），
/// 返回空列表或错误。
pub struct PluginRuntimeSkillLoader {
    runtime: Arc<RwLock<PluginRuntime>>,
}

impl PluginRuntimeSkillLoader {
    /// 创建包装器
    pub fn new(runtime: Arc<RwLock<PluginRuntime>>) -> Self {
        Self { runtime }
    }
}

impl SkillLoader for PluginRuntimeSkillLoader {
    fn list_skill_metadata(&self) -> Vec<SkillMetadataInfo> {
        match self.runtime.try_read() {
            Ok(guard) => SkillLoader::list_skill_metadata(&*guard),
            Err(_) => {
                warn!("PluginRuntime 正在重载，返回空 Skills 列表");
                Vec::new()
            }
        }
    }

    fn load_skill_content(&self, skill_name: &str) -> Result<SkillLoadedContent, String> {
        match self.runtime.try_read() {
            Ok(guard) => SkillLoader::load_skill_content(&*guard, skill_name),
            Err(_) => Err("插件运行时正在重新加载，请稍后重试".to_string()),
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::CommandArg;
    use crate::hooks::{Hook, HookType};
    use crate::skills::SkillMetadata;
    use crate::subagents::SubagentType;
    use std::fs;

    /// 创建测试用的 PluginRuntime（不依赖文件系统）
    fn create_test_runtime() -> PluginRuntime {
        let plugin = ClaudeCodePlugin {
            project_instructions: Some("测试项目指令".to_string()),
            settings: None,
            rules: vec![RuleFile {
                name: "test-rule".to_string(),
                content: "测试规则内容".to_string(),
                path: PathBuf::from(".sinocode/rules/test.md"),
            }],
            skills: vec![
                Skill {
                    metadata: SkillMetadata {
                        name: "review".to_string(),
                        description: "Code review skill 代码审查技能".to_string(),
                        version: "1.0.0".to_string(),
                        disable_model_invocation: false,
                        tags: vec!["review".to_string(), "审查".to_string()],
                        author: None,
                        ..Default::default()
                    },
                    content: "# Review Skill\n审查代码质量。".to_string(),
                    supporting_files: vec!["review/checklist.md".to_string()],
                    scripts: vec![],
                },
                Skill {
                    metadata: SkillMetadata {
                        name: "deploy".to_string(),
                        description: "Deploy the project 部署项目".to_string(),
                        version: "1.0.0".to_string(),
                        disable_model_invocation: true,
                        tags: vec!["deploy".to_string(), "部署".to_string()],
                        author: None,
                        ..Default::default()
                    },
                    content: "# Deploy Skill\n部署项目到服务器。".to_string(),
                    supporting_files: vec![],
                    scripts: vec!["deploy.sh".to_string()],
                },
                Skill {
                    metadata: SkillMetadata {
                        name: "security-review".to_string(),
                        description: "Security audit and vulnerability scan 安全审计与漏洞扫描"
                            .to_string(),
                        version: "1.0.0".to_string(),
                        disable_model_invocation: false,
                        tags: vec![
                            "security".to_string(),
                            "安全".to_string(),
                            "review".to_string(),
                        ],
                        author: None,
                        ..Default::default()
                    },
                    content: "# Security Review\n安全审查流程。".to_string(),
                    supporting_files: vec![],
                    scripts: vec![],
                },
            ],
            hooks: vec![
                Hook {
                    if_condition: None,
                    name: "edit-check".to_string(),
                    event: HookEvent::PreToolUse,
                    hook_type: HookType::Command,
                    command: Some("echo allowed".to_string()),
                    prompt: None,
                    agent_config: None,
                    matcher: Some("Edit".to_string()),
                    enabled: true,
                    status_message: Some("检查编辑权限".to_string()),
                    timeout: None,
                    async_run: false,
                    mode: None,
                },
                Hook {
                    if_condition: None,
                    name: "bash-check".to_string(),
                    event: HookEvent::PreToolUse,
                    hook_type: HookType::Command,
                    command: Some("echo deny".to_string()),
                    prompt: None,
                    agent_config: None,
                    matcher: Some("Bash".to_string()),
                    enabled: true,
                    status_message: Some("检查命令执行权限".to_string()),
                    timeout: None,
                    async_run: false,
                    mode: None,
                },
                Hook {
                    if_condition: None,
                    name: "session-start".to_string(),
                    event: HookEvent::SessionStart,
                    hook_type: HookType::Command,
                    command: Some("echo session started".to_string()),
                    prompt: None,
                    agent_config: None,
                    matcher: None,
                    enabled: true,
                    status_message: None,
                    timeout: None,
                    async_run: false,
                    mode: None,
                },
            ],
            commands: vec![
                SlashCommand {
                    name: "commit".to_string(),
                    description: "生成提交信息".to_string(),
                    args: vec![CommandArg {
                        name: "message".to_string(),
                        description: "提交信息".to_string(),
                        required: false,
                    }],
                    handler: "# Commit Command\n生成规范的 Git 提交信息。".to_string(),
                },
                SlashCommand {
                    name: "build".to_string(),
                    description: "构建项目".to_string(),
                    args: vec![],
                    handler: "cargo build --release".to_string(),
                },
            ],
            subagents: vec![
                SubagentConfig {
                    name: "explorer".to_string(),
                    subagent_type: SubagentType::Explore,
                    description: "探索代码库结构".to_string(),
                    allowed_tools: vec!["Grep".to_string(), "Read".to_string()],
                    disallowed_tools: vec!["Edit".to_string()],
                    model: None,
                    max_iterations: Some(10),
                },
                SubagentConfig {
                    name: "reviewer".to_string(),
                    subagent_type: SubagentType::Review,
                    description: "代码审查".to_string(),
                    allowed_tools: vec!["Read".to_string(), "Grep".to_string()],
                    disallowed_tools: vec![],
                    model: None,
                    max_iterations: Some(5),
                },
            ],
            mcp_servers: HashMap::new(),
            source: crate::resolution::ResourceSource::Unknown,
        };

        // 创建 Hook 管理器
        let mut hook_manager = HookManager::new();
        for hook in &plugin.hooks {
            hook_manager.register(hook.clone());
        }
        let sdk_extensions = hook_manager.extensions_arc();

        PluginRuntime {
            plugin,
            project_root: PathBuf::from("/tmp/test-project"),
            hook_manager: Arc::new(RwLock::new(hook_manager)),
            sdk_extensions,
            hook_results: Arc::new(RwLock::new(HashMap::new())),
            extensions: Vec::new(),
            trusted: true,
            resolution_report: ResolutionReport::default(),
            wasm_extensions: Vec::new(),
        }
    }

    // ---- Skill 查找测试 ----

    #[test]
    fn test_find_skill_by_exact_name() {
        let runtime = create_test_runtime();

        // 精确匹配名称（不区分大小写）
        let skill = runtime.find_matching_skill("review");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "review");

        let skill = runtime.find_matching_skill("Review");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "review");

        let skill = runtime.find_matching_skill("DEPLOY");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "deploy");
    }

    #[test]
    fn test_find_skill_by_tag() {
        let runtime = create_test_runtime();

        // 通过标签匹配
        let skill = runtime.find_matching_skill("审查");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "review");

        let skill = runtime.find_matching_skill("部署");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "deploy");

        let skill = runtime.find_matching_skill("安全");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "security-review");
    }

    #[test]
    fn test_find_skill_by_description_keyword() {
        let runtime = create_test_runtime();

        // 通过描述中的关键词匹配
        let skill = runtime.find_matching_skill("代码审查");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "review");

        let skill = runtime.find_matching_skill("漏洞扫描");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().metadata.name, "security-review");
    }

    #[test]
    fn test_find_skill_not_found() {
        let runtime = create_test_runtime();

        let skill = runtime.find_matching_skill("nonexistent");
        assert!(skill.is_none());
    }

    #[test]
    fn test_load_skill_content_disk_fallback() {
        // 构造一个磁盘上存在但未进入索引的 Skill，验证磁盘兜底扫描
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let skill_dir = root
            .join(".sinocode")
            .join("skills")
            .join("newly-installed");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: newly-installed\ndescription: 新装技能\ntags: [new]\n---\n# 正文\n新技能说明。",
        )
        .unwrap();
        // 附带一个脚本，验证 supporting_files/scripts 收集
        fs::write(skill_dir.join("checklist.md"), "# 检查清单").unwrap();

        // 空插件运行时，索引为空
        let runtime = PluginRuntime::empty(root.to_path_buf());

        // 固有方法：磁盘兜底应能加载正确正文
        let content = runtime.load_skill_content("newly-installed").unwrap();
        assert!(content.body.contains("新技能说明"));

        // 工具层 SkillLoader：磁盘兜底应能返回 supporting_files
        let loader = &runtime as &dyn SkillLoader;
        let loaded = loader.load_skill_content("newly-installed").unwrap();
        assert_eq!(loaded.name, "newly-installed");
        assert!(loaded.body.contains("新技能说明"));
        // Windows 分隔符为 `\`，此处按平台拼接期望相对路径
        let expected_rel = skill_dir
            .join("checklist.md")
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert_eq!(loaded.supporting_files, vec![expected_rel]);
        assert!(loaded.scripts.is_empty());

        // 不存在的 Skill 仍报错
        assert!(runtime.load_skill_content("no-such-skill").is_err());
    }

    // ---- Hook 结果判断测试 ----

    fn compat_result(name: &str, success: bool, output: Option<&str>) -> HookExecutionResult {
        HookExecutionResult {
            hook_name: name.to_string(),
            event: HookEvent::PreToolUse,
            success,
            output: output.map(|s| s.to_string()),
            error: None,
            modified_input: None,
            additional_context: None,
            duration_ms: 10,
        }
    }

    #[test]
    fn test_should_proceed_all_success() {
        let results = vec![
            compat_result("hook1", true, Some("allowed")),
            compat_result("hook2", true, Some("ok")),
        ];

        let runtime = create_test_runtime();
        assert!(runtime.should_proceed(&results));
    }

    #[test]
    fn test_should_proceed_deny_output() {
        let results = vec![compat_result("hook1", true, Some("deny"))];

        let runtime = create_test_runtime();
        assert!(!runtime.should_proceed(&results));
    }

    #[test]
    fn test_should_proceed_deny_in_output() {
        let results = vec![compat_result(
            "hook1",
            true,
            Some("Operation deny: not allowed"),
        )];

        let runtime = create_test_runtime();
        assert!(!runtime.should_proceed(&results));
    }

    #[test]
    fn test_should_proceed_failed_hook() {
        let results = vec![HookExecutionResult {
            error: Some("command not found".to_string()),
            ..compat_result("hook1", false, None)
        }];

        let runtime = create_test_runtime();
        assert!(!runtime.should_proceed(&results));
    }

    #[test]
    fn test_should_proceed_empty_results() {
        let runtime = create_test_runtime();
        assert!(runtime.should_proceed(&[]));
    }

    #[test]
    fn builtin_scheduled_tasks_skill_is_always_available_on_demand() {
        let mut plugin = ClaudeCodePlugin::empty();
        insert_builtin_skill(&mut plugin);
        assert!(plugin
            .skills
            .iter()
            .any(|s| s.metadata.name == "scheduled-tasks"));

        // 重复插入应幂等，避免用户同名技能被覆盖或元数据重复。
        insert_builtin_skill(&mut plugin);
        assert_eq!(
            plugin
                .skills
                .iter()
                .filter(|s| s.metadata.name == "scheduled-tasks")
                .count(),
            1
        );

        let mut runtime = create_test_runtime();
        runtime.plugin = plugin;
        let content = runtime.load_skill_content("scheduled-tasks").unwrap();
        assert!(content.body.contains("/schedule \"0 9 * * 1-5\""));
        assert!(content.body.contains("没有常驻"));

        // 回退运行时（插件加载失败时 GUI/CLI/server 都走它）也必须自带该技能。
        // 5 个常驻 schedule_* 工具移除后，这是这些宿主唯一能发现定时任务能力的入口。
        let empty = PluginRuntime::empty(std::env::temp_dir());
        let content = empty.load_skill_content("scheduled-tasks").unwrap();
        assert!(content.body.contains("没有常驻"));
    }

    /// 兼容层不得丢弃结构化载荷：注入与请求改写要跟着结果一起交给调用方
    #[test]
    fn hook_execution_result_carries_structured_payload() {
        let payload = HookResult {
            hook_name: "h".to_string(),
            proceed: true,
            reason: None,
            modified_input: Some(serde_json::json!({"model": "gpt-x"})),
            output: Some(r#"{"decision":"modify","updatedInput":{"model":"gpt-x"}}"#.to_string()),
            additional_context: Some("注意：生产环境".to_string()),
            duration_ms: 3,
        };
        let compat = HookExecutionResult::from(payload);
        assert!(compat.success);
        assert_eq!(compat.additional_context.as_deref(), Some("注意：生产环境"));
        assert_eq!(
            compat.modified_input.as_ref().map(|v| v["model"].as_str()),
            Some(Some("gpt-x"))
        );
        assert_eq!(
            compat.modified_input.as_ref().map(|v| v["model"].as_str()),
            Some(Some("gpt-x"))
        );
    }

    // ---- 命令列表测试 ----

    #[test]
    fn test_list_commands() {
        let runtime = create_test_runtime();
        let commands = runtime.list_commands();

        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0], ("commit", "生成提交信息"));
        assert_eq!(commands[1], ("build", "构建项目"));
    }

    #[test]
    fn test_find_command() {
        let runtime = create_test_runtime();

        let cmd = runtime.find_command("commit");
        assert!(cmd.is_some());
        assert_eq!(cmd.unwrap().name, "commit");

        let cmd = runtime.find_command("nonexistent");
        assert!(cmd.is_none());
    }

    // ---- Subagent 测试 ----

    #[test]
    fn test_list_subagents() {
        let runtime = create_test_runtime();
        let subagents = runtime.list_subagents();

        assert_eq!(subagents.len(), 2);
        assert_eq!(subagents[0], ("explorer", "探索代码库结构"));
        assert_eq!(subagents[1], ("reviewer", "代码审查"));
    }

    #[test]
    fn test_get_subagent() {
        let runtime = create_test_runtime();

        let subagent = runtime.get_subagent("explorer");
        assert!(subagent.is_some());
        assert_eq!(subagent.unwrap().name, "explorer");

        let subagent = runtime.get_subagent("nonexistent");
        assert!(subagent.is_none());
    }

    // ---- 项目指令和规则测试 ----

    #[test]
    fn test_project_instructions() {
        let runtime = create_test_runtime();
        assert_eq!(runtime.project_instructions(), Some("测试项目指令"));
    }

    #[test]
    fn test_rules() {
        let runtime = create_test_runtime();
        assert_eq!(runtime.rules().len(), 1);
        assert_eq!(runtime.rules()[0].name, "test-rule");
    }

    // ---- Skill 元数据摘要测试 ----

    #[test]
    fn test_skill_metadata_summary() {
        let runtime = create_test_runtime();
        let summary = runtime.skill_metadata_summary();

        assert!(summary.contains("review"));
        assert!(summary.contains("deploy"));
        assert!(summary.contains("security-review"));
        assert!(summary.contains("需手动触发")); // deploy 的 disable_model_invocation

        // v1.0.450：最关键的一句——告诉模型「怎么加载」Skill 完整内容。
        // 各入口（GUI/CLI）曾各自拼一版只有 `- 名字: 描述` 的裸列表、漏掉这句，
        // 结果模型知道有 Skill 却不知道 skill:// 机制，Skill 从不被使用。
        // 这里把该指令钉死，防止摘要被再次简化掉。
        assert!(
            summary.contains("read_file"),
            "摘要必须包含加载方式指引（read_file），实际: {}",
            summary
        );
        assert!(
            summary.contains("skill://"),
            "摘要必须包含 skill:// URI 形式，实际: {}",
            summary
        );
    }

    // ---- Skill 元数据摘要预算测试 ----

    fn runtime_with_skills(skills: Vec<Skill>) -> PluginRuntime {
        let mut runtime = create_test_runtime();
        runtime.plugin.skills = skills;
        runtime
    }

    fn make_skill(name: &str, description: &str) -> Skill {
        Skill {
            metadata: SkillMetadata {
                name: name.to_string(),
                description: description.to_string(),
                version: "1.0.0".to_string(),
                disable_model_invocation: false,
                tags: vec!["预算测试".to_string()],
                author: None,
                ..Default::default()
            },
            content: String::new(),
            supporting_files: vec![],
            scripts: vec![],
        }
    }

    /// 单个技能的长描述必须按字符截断（不能按字节，否则中文会切出乱码）。
    #[test]
    fn test_skill_summary_caps_long_description() {
        let runtime = runtime_with_skills(vec![make_skill("verbose", &"描".repeat(1_000))]);
        let summary = runtime.skill_metadata_summary();

        assert!(
            summary.contains(&format!("{}…", "描".repeat(250))),
            "长描述应截到 250 字符并加省略号"
        );
        assert!(
            !summary.contains(&"描".repeat(251)),
            "描述不得超出 250 字符上限"
        );
    }

    /// 技能多到第一档超预算时，降级为「描述首句」，并丢弃标签/触发词。
    #[test]
    fn test_skill_summary_degrades_when_over_budget() {
        let skills: Vec<Skill> = (0..100)
            .map(|i| {
                make_skill(
                    &format!("skill-{i:02}"),
                    &"描述正文。后续补充说明".repeat(60),
                )
            })
            .collect();
        let runtime = runtime_with_skills(skills);
        let summary = runtime.skill_metadata_summary();

        assert!(
            summary.chars().count() <= 20_000,
            "摘要必须受 20k 字符预算约束，实际 {}",
            summary.chars().count()
        );
        assert!(summary.contains("skill-99"), "降级后仍应保留全部技能");
        assert!(!summary.contains("[标签:"), "降级后应丢弃标签");
        assert!(summary.contains("read_file"), "降级后仍要保留加载方式指引");
    }

    /// 极端规模（第二档仍超预算）降级为纯名称，并说明清单被截断。
    #[test]
    fn test_skill_summary_names_only_when_extremely_large() {
        let skills: Vec<Skill> = (0..200)
            .map(|i| {
                make_skill(
                    &format!("skill-{i:03}-{}", "名".repeat(100)),
                    &"描述正文。".repeat(10),
                )
            })
            .collect();
        let runtime = runtime_with_skills(skills);
        let summary = runtime.skill_metadata_summary();

        assert!(
            summary.chars().count() <= 20_000,
            "纯名称档同样不得超预算，实际 {}",
            summary.chars().count()
        );
        assert!(
            summary.contains("仅列出前"),
            "清单被截断时必须说明总数与已列数量"
        );
        assert!(summary.contains("read_file"), "仍需保留加载方式指引");
    }

    // ---- Skill 执行测试 ----

    #[test]
    fn test_hook_context_to_json() {
        let context = HookContext::new(HookEvent::PreToolUse)
            .with_tool_name("Edit")
            .with_tool_args(serde_json::json!({"file": "test.rs"}))
            .with_file_path("/tmp/test.rs");

        let json = context.to_json();
        assert_eq!(json["tool_name"], "Edit");
        assert_eq!(json["file_path"], "/tmp/test.rs");
        assert!(json["tool_args"]["file"].is_string());
    }

    // ---- Skill 执行测试 ----

    #[tokio::test]
    async fn test_execute_skill() {
        let runtime = create_test_runtime();
        let context = SkillContext {
            project_root: PathBuf::from("/tmp/test-project"),
            current_file: Some(PathBuf::from("/tmp/test-project/src/main.rs")),
            user_message: "审查这段代码".to_string(),
            conversation_history: vec![],
        };

        let result = runtime.execute_skill("review", &context).await.unwrap();
        assert_eq!(result.skill_name, "review");
        assert!(result.success);
        assert!(result.instructions.contains("Review Skill"));
        assert!(result.instructions.contains("审查这段代码"));
        assert!(!result.relevant_files.is_empty());
    }

    #[tokio::test]
    async fn test_execute_skill_not_found() {
        let runtime = create_test_runtime();
        let context = SkillContext {
            project_root: PathBuf::from("/tmp/test-project"),
            current_file: None,
            user_message: "test".to_string(),
            conversation_history: vec![],
        };

        let result = runtime.execute_skill("nonexistent", &context).await;
        assert!(result.is_err());
    }

    // ---- 命令执行测试 ----

    #[tokio::test]
    async fn test_execute_command_template() {
        let runtime = create_test_runtime();
        // commit 命令的 handler 是 Markdown 模板，应直接返回
        let result = runtime.execute_command("commit", &[]).await.unwrap();
        assert!(result.contains("Commit Command"));
    }

    #[tokio::test]
    async fn test_execute_command_not_found() {
        let runtime = create_test_runtime();
        let result = runtime.execute_command("nonexistent", &[]).await;
        assert!(result.is_err());
    }

    // ---- 基于 Hook 事件的过滤测试 ----

    #[tokio::test]
    async fn test_execute_hooks_filters_by_event() {
        let runtime = create_test_runtime();
        let context = HookContext::new(HookEvent::PreToolUse).with_tool_name("Edit");

        // PreToolUse 事件应该匹配 edit-check Hook（matcher = "Edit"）
        let results = runtime.execute_hooks(HookEvent::PreToolUse, &context).await;
        // 只有一个 Hook 匹配（matcher = "Edit"）
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].hook_name, "edit-check");
    }

    #[tokio::test]
    async fn test_execute_hooks_session_start() {
        let runtime = create_test_runtime();
        let context = HookContext::new(HookEvent::SessionStart);

        let results = runtime
            .execute_hooks(HookEvent::SessionStart, &context)
            .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].hook_name, "session-start");
    }

    #[tokio::test]
    async fn test_execute_hooks_no_match() {
        let runtime = create_test_runtime();
        let context = HookContext::new(HookEvent::PostToolUse).with_tool_name("Read");

        let results = runtime
            .execute_hooks(HookEvent::PostToolUse, &context)
            .await;
        assert!(results.is_empty());
    }

    // ---- 集成测试：从文件系统加载 ----

    #[tokio::test]
    async fn test_runtime_from_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // 创建 .sinocode/ 目录结构
        let sinocode_dir = root.join(".sinocode");
        fs::create_dir_all(sinocode_dir.join("skills").join("test-skill")).unwrap();
        fs::create_dir_all(sinocode_dir.join("commands")).unwrap();
        fs::create_dir_all(sinocode_dir.join("hooks")).unwrap();

        // SINOCODE.md
        fs::write(root.join("SINOCODE.md"), "# 测试项目\n这是测试指令。").unwrap();

        // skills/test-skill/SKILL.md
        fs::write(
            sinocode_dir.join("skills").join("test-skill").join("SKILL.md"),
            "---\nname: test-skill\ndescription: 测试技能\nversion: 1.0.0\ndisable_model_invocation: false\ntags: [test]\n---\n# Test Skill\n这是一个测试技能。",
        ).unwrap();

        // commands/test.md
        fs::write(
            sinocode_dir.join("commands").join("test.md"),
            "# Test Command\n测试命令。",
        )
        .unwrap();

        let runtime = PluginRuntime::new(root.to_path_buf(), true).await.unwrap();

        // 验证项目指令
        assert_eq!(
            runtime.project_instructions(),
            Some("# 测试项目\n这是测试指令。")
        );

        // 验证 Skill
        let skill = runtime.find_matching_skill("test-skill");
        assert!(skill.is_some());

        // 验证命令
        let cmd = runtime.find_command("test");
        assert!(cmd.is_some());

        // 验证元数据摘要
        let summary = runtime.skill_metadata_summary();
        assert!(summary.contains("test-skill"));
    }
}
