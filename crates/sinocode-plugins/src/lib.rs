//! # SinoCode Plugins - 插件系统
//!
//! 插件系统管理 SinoCode 的扩展机制，完全兼容 Claude Code 插件格式：
//! 1. Skills - 按需加载的工作流知识
//! 2. Hooks - 操作前后插入的自定义逻辑
//! 3. Subagents - 独立的 Agent 实例，隔离上下文
//! 4. Slash Commands - 自定义斜杠命令

pub mod catalog;
pub mod commands;
pub mod compat;
pub mod dependency;
pub mod dsh;
pub mod error;
pub mod extensions;
pub mod hooks;
pub mod import_config;
pub mod install_record;
pub mod marketplace;
pub mod resolution;
pub mod runtime;
pub mod sdk;
#[cfg(feature = "extension-wasm")]
pub mod sdk_wasm;
pub mod skills;
pub mod subagents;
pub mod wasm_manifest;

pub use catalog::{
    install_builtin as install_builtin_plugin, list_meta as list_catalog_meta, normalize_mcp_base,
    CatalogEntry, CatalogEntryMeta, CatalogParamField,
};
pub use commands::{load_all_custom_commands, load_commands_from_dir, CustomCommand, SlashCommand};
pub use compat::{
    skill_package_of, ClaudeCodePlugin, ClaudeCodeSettings, PluginCompatLayer,
    PluginMcpDeclaration, PluginPackageBrief, RuleFile,
};
pub use dsh::{
    install_dsh_source, normalize_dsh_source, parse_dsh_command, DshCommand, DshSource,
    NpmPackageInfo,
};
pub use error::{PluginError, PluginResult};
pub use extensions::{
    load_extensions_from_dir, render_dynamic_resources, DynamicResource, DynamicResourceKind,
    ExtensionManifest, HostExtension,
};
pub use hooks::{
    AgentHookConfig, Hook, HookContext, HookEvent, HookLlmProvider, HookManager, HookResult,
    HookType,
};
pub use import_config::{ConfigImporter, ImportDetail, ImportResult, ImportSource, ImportStatus};
pub use install_record::{InstallLock, InstallOrigin, InstallRecord, RecordKind, LOCK_FILE_NAME};
pub use marketplace::{
    get_install_dir, get_plugin_install_dir, is_plugin_package, parse_github_url, InstalledEntry,
    InstalledKind, MarketplaceClient, MarketplaceConfig, MarketplaceManifest,
    MarketplaceSkillEntry, MarketplaceSource, ParsedGithubUrl, PluginManifest, UpdateOutcome,
};
pub use resolution::{
    resolve_sourced, Conflict, DotDir, ResolutionReport, ResourceKind, ResourceSource, Sourced,
};
pub use runtime::{
    render_skill_metadata_summary, ConversationMessage, HookExecutionResult, PluginRuntime,
    PluginRuntimeSkillLoader, SkillContext, SkillExecutionResult,
};
pub use skills::{Skill, SkillContent, SkillMetadata};
pub use subagents::{
    load_agents_from_dir, load_all_custom_agents, CustomAgent, SubagentConfig, SubagentType,
};
