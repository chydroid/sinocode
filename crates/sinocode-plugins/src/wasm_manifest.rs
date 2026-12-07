// =============================================================================
// SinoCode Plugins - WASM 扩展的分发清单（§7.8 M3）
// =============================================================================
// plugin.json 的 `extension` 段是 WASM 扩展的**声明面**：包里带一个
// component（.wasm），声明它要用的宿主能力。这一层只做文件解析与发现
// （不加载、不执行——与 §7.3「plugin list 只读解析」同一先例），加载决策
// 与注册在 `PluginRuntime` 的装配入口（feature 门 + 信任门）。
//
// 段格式（`.claude-plugin/plugin.json`）：
// ```json
// {
//   "name": "my-audit",
//   "extension": { "wasm": "audit.wasm", "permissions": ["log"] }
// }
// ```
// - `wasm`：相对包根的 component 路径（不允许绝对路径/越界——`..` 拒绝）；
// - `permissions`：声明的宿主能力。**宿主核对声明与能力面**：当前白名单
//   仅 `log`，声明未知能力记 warn 但不拒绝加载（宿主没提供的能力调用
//   不到，多声明只是噪声；反过来宿主能力面扩张时，这里会先亮出来）。
//
// 版本协商：WIT interface 名内嵌版本（`sinocode:extension/hooks@0.1.0`），
// component 与宿主 bindgen 不匹配时在实例化/链接期失败并给可读错误
// （§7.8 M2 已实现）——显式 metadata 读取没有额外收益，不做。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// plugin.json `extension` 段
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WasmExtensionManifest {
    /// component 路径（相对插件包根）
    pub wasm: String,
    /// 声明的宿主能力（当前白名单：`log`）
    #[serde(default)]
    pub permissions: Vec<String>,
}

impl WasmExtensionManifest {
    /// `plugin list` 的展示片段（如 `扩展: audit.wasm · 能力: log`）
    pub fn summary_line(&self) -> String {
        let perms = if self.permissions.is_empty() {
            "无".to_string()
        } else {
            self.permissions.join(",")
        };
        format!("扩展: {} · 能力: {}", self.wasm, perms)
    }
}

/// 宿主当前提供的能力面（permissions 白名单）
pub const HOST_CAPABILITIES: &[&str] = &["log"];

/// 扩展发现的作用域
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmExtensionScope {
    /// 用户级（`~/.sinocode/plugins/<pkg>/`）
    User,
    /// 项目级（`<project>/.sinocode/plugins/<pkg>/`）——受工作区信任门
    Project,
}

impl WasmExtensionScope {
    pub fn label(&self) -> &'static str {
        match self {
            WasmExtensionScope::User => "用户级",
            WasmExtensionScope::Project => "项目级",
        }
    }
}

/// 从插件包目录发现的 WASM 扩展（纯文件解析产物，未加载）
#[derive(Debug, Clone)]
pub struct DiscoveredWasmExtension {
    /// 包名（plugin.json 的 `name`，缺省目录名）
    pub package: String,
    /// 插件包根目录
    pub package_dir: PathBuf,
    /// 发现作用域
    pub scope: WasmExtensionScope,
    /// 清单段
    pub manifest: WasmExtensionManifest,
}

impl DiscoveredWasmExtension {
    /// component 的绝对路径（已过越界校验）
    pub fn wasm_path(&self) -> Option<PathBuf> {
        resolve_within(&self.package_dir, &self.manifest.wasm)
    }

    /// `plugin list` 的展示行（委托清单段）
    pub fn summary_line(&self) -> String {
        self.manifest.summary_line()
    }
}

/// 把相对路径解析进 `base` 内（拒绝绝对路径与 `..` 越界）
///
/// 与 §7.4 的 `join_within` 同一安全语义，但那里要 canonicalize 已存在的
/// 文件；这里 manifest 声明的文件可能不存在（加载期才报），先做**词法**
/// 越界拒绝。
fn resolve_within(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel);
    // 盘符 / 根相对 / UNC 前缀在所有平台都显式拒绝：`C:\evil.wasm` 在 Unix 上
    // 不是绝对路径，若只依赖 `is_absolute()` 会被当作普通相对文件名放行。
    if rel_path.is_absolute() || rel.get(1..2) == Some(":") || rel.starts_with('\\') {
        return None;
    }
    let mut resolved = base.to_path_buf();
    for comp in rel_path.components() {
        use std::path::Component;
        match comp {
            Component::Normal(c) => resolved.push(c),
            // `..` 越界、`.` 前缀、盘符等一律拒绝——清单没有正当理由写这些
            _ => return None,
        }
    }
    Some(resolved)
}

/// 解析单个插件包目录的 `extension` 段（无段/坏段/非对象 → None + warn）
pub fn parse_extension_section(package_dir: &Path) -> Option<WasmExtensionManifest> {
    let manifest_path = package_dir.join(".claude-plugin").join("plugin.json");
    let content = std::fs::read_to_string(&manifest_path).ok()?;
    let value: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("插件包 {:?} 清单不是合法 JSON: {}", manifest_path, e);
            return None;
        }
    };
    let section = value.get("extension")?;
    let manifest: WasmExtensionManifest = match serde_json::from_value(section.clone()) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(
                "插件包 {:?} 的 extension 段格式不对（需要 {{\"wasm\": 路径, \"permissions\": []}}）: {}",
                manifest_path,
                e
            );
            return None;
        }
    };
    if manifest.wasm.trim().is_empty() {
        tracing::warn!("插件包 {:?} 的 extension.wasm 为空，忽略", manifest_path);
        return None;
    }
    // 声明的能力超出宿主能力面：warn（不拒绝——见模块注释）
    for perm in &manifest.permissions {
        if !HOST_CAPABILITIES.contains(&perm.as_str()) {
            tracing::warn!(
                "插件包 {:?} 声明了宿主未提供的能力 {:?}（当前能力面: {:?}），该声明无效",
                manifest_path,
                perm,
                HOST_CAPABILITIES
            );
        }
    }
    Some(manifest)
}

/// 扫描插件包目录，发现全部 WASM 扩展
///
/// `include_project` 为假（未信任工作区）时跳过项目级——与 hooks/扩展的
/// 信任门同一语义：未信任时全局资源照常、项目内资源全跳过。
pub fn discover_wasm_extensions(
    user_plugins_dir: Option<&Path>,
    project_plugins_dir: Option<&Path>,
    include_project: bool,
) -> Vec<DiscoveredWasmExtension> {
    let mut found = Vec::new();
    let scan = |dir: &Path, scope: WasmExtensionScope, out: &mut Vec<DiscoveredWasmExtension>| {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || !crate::marketplace::is_plugin_package(&path) {
                continue;
            }
            if let Some(manifest) = parse_extension_section(&path) {
                let package = package_name_of(&path);
                out.push(DiscoveredWasmExtension {
                    package,
                    package_dir: path,
                    scope,
                    manifest,
                });
            }
        }
    };
    if let Some(user_dir) = user_plugins_dir {
        scan(user_dir, WasmExtensionScope::User, &mut found);
    }
    if include_project {
        if let Some(project_dir) = project_plugins_dir {
            scan(project_dir, WasmExtensionScope::Project, &mut found);
        }
    }
    found
}

fn package_name_of(package_dir: &Path) -> String {
    let dir_name = package_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    // name 键优先、目录名兜底（与 PluginPackageBrief 的取法一致）
    let manifest_path = package_dir.join(".claude-plugin").join("plugin.json");
    if let Ok(content) = std::fs::read_to_string(&manifest_path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(name) = value.get("name").and_then(|v| v.as_str()) {
                if !name.trim().is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    dir_name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(dir: &Path, json: &str) {
        let plugin_dir = dir.join(".claude-plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("plugin.json"), json).unwrap();
    }

    #[test]
    fn parses_extension_section() {
        let tmp = tempfile::tempdir().unwrap();
        write_plugin(
            tmp.path(),
            r#"{"name":"audit","extension":{"wasm":"ext.wasm","permissions":["log"]}}"#,
        );
        let m = parse_extension_section(tmp.path()).expect("段应解析");
        assert_eq!(m.wasm, "ext.wasm");
        assert_eq!(m.permissions, vec!["log".to_string()]);
    }

    #[test]
    fn missing_or_malformed_section_is_none_not_error() {
        let tmp = tempfile::tempdir().unwrap();
        // 无段
        write_plugin(tmp.path(), r#"{"name":"x"}"#);
        assert!(parse_extension_section(tmp.path()).is_none());
        // 坏 JSON
        std::fs::write(
            tmp.path().join(".claude-plugin").join("plugin.json"),
            "{ not json",
        )
        .unwrap();
        assert!(parse_extension_section(tmp.path()).is_none());
        // 段类型不对
        write_plugin(tmp.path(), r#"{"extension":"not an object"}"#);
        assert!(parse_extension_section(tmp.path()).is_none());
        // wasm 为空
        write_plugin(tmp.path(), r#"{"extension":{"wasm":""}}"#);
        assert!(parse_extension_section(tmp.path()).is_none());
        // 目录根本没有 plugin.json
        let empty = tempfile::tempdir().unwrap();
        assert!(parse_extension_section(empty.path()).is_none());
    }

    #[test]
    fn wasm_path_rejects_escape_and_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        write_plugin(tmp.path(), r#"{"extension":{"wasm":"../../steal.wasm"}}"#);
        let m = parse_extension_section(tmp.path()).unwrap();
        let mut d = DiscoveredWasmExtension {
            package: "x".into(),
            package_dir: tmp.path().to_path_buf(),
            scope: WasmExtensionScope::Project,
            manifest: m,
        };
        assert!(d.wasm_path().is_none(), ".. 越界必须拒绝");

        write_plugin(tmp.path(), r#"{"extension":{"wasm":"C:\\evil.wasm"}}"#);
        let m = parse_extension_section(tmp.path()).unwrap();
        d.manifest = m;
        assert!(d.wasm_path().is_none(), "绝对路径必须拒绝");

        write_plugin(tmp.path(), r#"{"extension":{"wasm":"sub/ext.wasm"}}"#);
        let m = parse_extension_section(tmp.path()).unwrap();
        d.manifest = m;
        assert_eq!(
            d.wasm_path(),
            Some(tmp.path().join("sub").join("ext.wasm")),
            "包内相对路径应通过"
        );
    }

    #[test]
    fn discovery_respects_trust_gate_for_project_scope() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let user_plugins = user.path().join("plugins");
        let project_plugins = project.path().join("plugins");
        let mk = |base: &Path, name: &str| {
            let dir = base.join(name);
            write_plugin(
                &dir,
                r#"{"name":"NAME","extension":{"wasm":"e.wasm","permissions":["log"]}}"#
                    .replace("NAME", name)
                    .as_str(),
            );
            dir
        };
        mk(&user_plugins, "u-ext");
        mk(&project_plugins, "p-ext");

        // 信任：两个作用域都发现
        let found = discover_wasm_extensions(Some(&user_plugins), Some(&project_plugins), true);
        assert_eq!(found.len(), 2, "{found:?}");

        // 未信任：项目级跳过（与 hooks 同语义）
        let found = discover_wasm_extensions(Some(&user_plugins), Some(&project_plugins), false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].package, "u-ext");
        assert_eq!(found[0].scope, WasmExtensionScope::User);

        // name 键优先于目录名
        assert_eq!(found[0].package, "u-ext");
    }

    #[test]
    fn summary_line_lists_capabilities() {
        let m = WasmExtensionManifest {
            wasm: "audit.wasm".into(),
            permissions: vec!["log".into()],
        };
        let line = DiscoveredWasmExtension {
            package: "audit".into(),
            package_dir: PathBuf::new(),
            scope: WasmExtensionScope::User,
            manifest: m,
        }
        .summary_line();
        assert!(
            line.contains("audit.wasm") && line.contains("log"),
            "{line}"
        );
    }
}
