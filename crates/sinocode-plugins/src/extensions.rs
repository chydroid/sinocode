// =============================================================================
// SinoCode Plugins - 运行时宿主扩展（差距 F：registerTool / 动态上下文资源）
// =============================================================================
// Pi 的扩展体系是"活体宿主 API"：扩展可 `registerTool()` 注册新工具、
// `on(event)` 订阅、并贡献动态上下文资源。SinoCode 的 PluginRuntime 此前是纯
// 文件驱动（skills/hooks/commands/subagents），无法让扩展在运行期程序化地
// 注册工具或注入动态资源。
//
// 本模块提供宿主扩展模型：
//   1. `HostExtension`：一次"宿主扩展"的声明——复用现有 `CustomToolConfig`
//      （命令式、JSON args schema、风险分级、超时）作为可调用工具；附带
//      一组 `DynamicResource` 动态上下文资源。
//   2. `DynamicResource`：Text / File / Glob 三类来源，用于运行时向系统提示
//      注入扩展贡献的上下文。
//   3. 目录加载器：扫描 `.sinocode/extensions/*/extension.json`（含 .claude
//      兼容目录），把声明式扩展读入，实现"加一个 JSON + 脚本即可热插拔
//      新工具/上下文，无需改 Rust 源码"——正是差距 F 的落地形态。
//
// 工具接入说明：扩展声明的工具经 `HostExtension.tools → CustomToolConfig`，
// 由执行器 `register_custom_tools` 注册进 ToolRegistry，从而流入模型的可用
// 工具列表并可用 `execute_custom_tool` 执行（命令式），复用既有链路。
// =============================================================================

use crate::resolution::{resolve_sourced, Conflict, ResourceKind, ResourceSource, Sourced};
use serde::{Deserialize, Serialize};
use sinocode_tools::types::CustomToolConfig;
use std::path::{Path, PathBuf};

/// 动态上下文资源的来源类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum DynamicResourceKind {
    /// 静态文本（source 即内容）
    #[default]
    Text,
    /// 读取单个文件（source 为文件路径，支持相对扩展目录）
    File,
    /// 读取匹配 glob 的文件内容（source 为 glob，支持 `**`/`*`，相对扩展目录）
    Glob,
}

/// 一条动态上下文资源
///
/// 扩展通过它向主 Agent 的系统提示注入额外上下文（类似 Pi 的
/// `dynamic-resources` 扩展）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicResource {
    /// 资源 id（渲染为标题，便于模型区分来源）
    pub id: String,
    /// 来源类型
    #[serde(default)]
    pub kind: DynamicResourceKind,
    /// Text：直接内容；File/Glob：相对扩展目录的路径/模式。加载时会被绝对化。
    #[serde(default)]
    pub source: String,
    /// 描述（可选，渲染时附注用途）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl DynamicResource {
    /// 构造一条文本资源
    pub fn text(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: DynamicResourceKind::Text,
            source: content.into(),
            description: None,
        }
    }

    /// 把 File/Glob 的相对 source 相对 `base` 绝对化（Text 不变）
    pub fn absolutize(&mut self, base: &Path) {
        if matches!(
            self.kind,
            DynamicResourceKind::File | DynamicResourceKind::Glob
        ) {
            let p = Path::new(&self.source);
            if p.is_relative() {
                self.source = base.join(p).to_string_lossy().into_owned();
            }
        }
    }
}

/// 一次"宿主扩展"：可注册自定义工具 + 动态上下文资源
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HostExtension {
    /// 扩展 id（唯一，用于去重与排障）
    pub id: String,
    /// 扩展声明式注册的自定义工具（复用 CustomToolConfig，命令式）
    #[serde(default)]
    pub tools: Vec<CustomToolConfig>,
    /// 扩展贡献的动态上下文资源
    #[serde(default)]
    pub resources: Vec<DynamicResource>,
}

/// `extension.json` 的容器（与 `HostExtension` 同构，读入后可直接用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionManifest {
    /// 扩展 id
    pub id: String,
    /// 自定义工具
    #[serde(default)]
    pub tools: Vec<CustomToolConfig>,
    /// 动态资源
    #[serde(default)]
    pub resources: Vec<DynamicResource>,
}

impl ExtensionManifest {
    /// 转换为宿主扩展
    pub fn into_extension(self) -> HostExtension {
        HostExtension {
            id: self.id,
            tools: self.tools,
            resources: self.resources,
        }
    }
}

/// 渲染一组动态资源为可供注入系统提示的文本块
///
/// 返回如下结构：
/// ```text
/// [扩展动态资源]
/// <resource id="...">
///   <description>...</description>
///   <content>...</content>
/// </resource>
/// ...
/// [/扩展动态资源]
/// ```
pub fn render_dynamic_resources(resources: &[DynamicResource]) -> String {
    if resources.is_empty() {
        return String::new();
    }
    let mut s = String::from("[扩展动态资源]\n");
    for r in resources {
        let content = resolve_resource(r);
        s.push_str("<resource id=\"");
        s.push_str(&r.id);
        s.push_str("\">\n");
        if let Some(d) = &r.description {
            s.push_str("  <description>");
            s.push_str(d);
            s.push_str("</description>\n");
        }
        s.push_str("  <content>\n");
        s.push_str(&content);
        if !content.ends_with('\n') {
            s.push('\n');
        }
        s.push_str("  </content>\n");
        s.push_str("</resource>\n");
    }
    s.push_str("[/扩展动态资源]\n");
    s
}

/// 解析单条资源为文本
///
/// - Text：原文返回
/// - File：读取文件；不存在返回占位说明
/// - Glob：递归展开并拼接所有匹配文件；无匹配返回占位说明
pub fn resolve_resource(resource: &DynamicResource) -> String {
    match resource.kind {
        DynamicResourceKind::Text => resource.source.clone(),
        DynamicResourceKind::File => match std::fs::read_to_string(&resource.source) {
            Ok(c) => c,
            Err(e) => format!("[无法读取文件 {}: {}]", resource.source, e),
        },
        DynamicResourceKind::Glob => {
            let matches = expand_glob(Path::new(&resource.source));
            if matches.is_empty() {
                return format!("[无文件匹配 glob: {}]", resource.source);
            }
            let mut out = String::new();
            for p in matches {
                if let Ok(c) = std::fs::read_to_string(&p) {
                    out.push_str(&format!("===== {} =====\n", p.display()));
                    out.push_str(&c);
                    if !c.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            out
        }
    }
}

/// 轻量 glob 展开：把 `**`、`*`、`?` 模式展开为匹配的绝对文件路径
///
/// 不依赖 glob crate；用 std 递归遍历 + 逐段匹配实现，覆盖常见 `**/*.ext`
/// / `dir/*.md` 场景。非 glob（无通配符）视为字面文件路径。
pub fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    let pat_str = pattern.to_string_lossy();
    if !pattern_has_wildcard(&pat_str) {
        return if pattern.is_file() {
            vec![pattern.to_path_buf()]
        } else {
            Vec::new()
        };
    }

    let (base, glob_segs) = split_glob(pattern);
    let mut out = Vec::new();
    walk_and_match(&base, &base, &glob_segs, &mut out);
    out.sort();
    out.dedup();
    out
}

fn pattern_has_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

/// 把 glob 模式拆成"固定前缀目录 base"与"剩余文件段 glob_segs"
fn split_glob(pattern: &Path) -> (PathBuf, Vec<String>) {
    let mut base = PathBuf::new();
    let mut segments: Vec<String> = Vec::new();
    let mut started = false;
    for comp in pattern.components() {
        let seg = comp.as_os_str().to_string_lossy().to_string();
        if !started && !pattern_has_wildcard(&seg) {
            base.push(&seg);
        } else {
            started = true;
            segments.push(seg);
        }
    }
    if !started {
        segments.push("*".to_string());
    }
    if base.as_os_str().is_empty() {
        base = PathBuf::from(".");
    }
    (base, segments)
}

/// 递归遍历 `dir`（以 `base` 为相对锚点），把匹配 `glob_segs` 的文件收集进 `out`
///
/// 递归保护（v1.0.368 加固）：
/// 1. MAX_WALK_DEPTH 防止极端目录嵌套导致栈溢出
/// 2. 跳过符号链接目录，防止 `link → parent_dir` 软链接循环导致无限递归
fn walk_and_match(dir: &Path, base: &Path, glob_segs: &[String], out: &mut Vec<PathBuf>) {
    walk_and_match_inner(dir, base, glob_segs, out, 0);
}

fn walk_and_match_inner(
    dir: &Path,
    base: &Path,
    glob_segs: &[String],
    out: &mut Vec<PathBuf>,
    depth: usize,
) {
    const MAX_WALK_DEPTH: usize = 128;
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // 用 file_type() 而非 metadata()——前者不跟随符号链接，能正确识别 is_symlink()；
        // metadata() 会跟随 symlink 返回目标的 file_type，导致 is_symlink() 永远 false。
        let Some(ft) = entry.file_type().ok() else {
            continue;
        };
        // 跳过符号链接（目录或文件）——防止 link → parent_dir 循环导致无限递归 / 栈溢出
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk_and_match_inner(&path, base, glob_segs, out, depth + 1);
        } else if ft.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                let segs: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect();
                if segments_match(&segs, glob_segs) {
                    out.push(path);
                }
            }
        }
    }
}

/// 判断相对段序列是否匹配 glob 段序列（支持 `**` 匹配任意深层）
fn segments_match(rel: &[String], glob: &[String]) -> bool {
    if glob.is_empty() {
        return rel.is_empty();
    }
    let (first, rest) = glob.split_first().unwrap();
    if first == "**" {
        for i in 0..=rel.len() {
            if segments_match(&rel[i..], rest) {
                return true;
            }
        }
        return false;
    }
    if rel.is_empty() {
        return false;
    }
    let (r0, rrest) = rel.split_first().unwrap();
    segment_wildcard_match(r0, first) && segments_match(rrest, rest)
}

/// 单段文件名的通配符匹配（`*`/`?`），DP 实现
fn segment_wildcard_match(rel: &str, glob: &str) -> bool {
    let rel_chars: Vec<char> = rel.chars().collect();
    let glob_chars: Vec<char> = glob.chars().collect();
    let (n, m) = (rel_chars.len(), glob_chars.len());
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[0][0] = true;
    for j in 0..m {
        if glob_chars[j] == '*' {
            dp[0][j + 1] = dp[0][j];
        }
    }
    for i in 0..n {
        for j in 0..m {
            match glob_chars[j] {
                '*' => dp[i + 1][j + 1] = dp[i + 1][j] || dp[i][j + 1],
                '?' => dp[i + 1][j + 1] = dp[i][j],
                g => dp[i + 1][j + 1] = dp[i][j] && rel_chars[i] == g,
            }
        }
    }
    dp[n][m]
}

/// 从 project_root 或单个扩展目录扫描 `extension.json`（含 .claude 兼容目录）
///
/// 扫描规则：`<dir_name>/extensions/<ext_id>/extension.json`。
/// 加载后把 File/Glob 资源的相对 source 绝对化到对应扩展目录。
///
/// 同名（同 id）扩展通过资源解析层（`resolve_sourced`）去重：项目
/// `.sinocode` 的 rank 高于 `.claude`，与规则/技能/Hook 的优先级同一张表；
/// 被盖掉的来源汇总进返回的 `Vec<Conflict>`（此前是两份都进列表静默共存，
/// 消费侧 `find` 永远只命中先扫到的那个，另一份是死数据）。
pub fn load_extensions_from_dir(project_root: &Path) -> (Vec<HostExtension>, Vec<Conflict>) {
    let mut sourced: Vec<Sourced<HostExtension>> = Vec::new();
    for dir_name in [".sinocode", ".claude"] {
        let base = project_root.join(dir_name).join("extensions");
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let manifest_path = dir.join("extension.json");
            if !manifest_path.is_file() {
                continue;
            }
            match std::fs::read_to_string(&manifest_path)
                .map_err(|e| format_err("读取扩展清单失败", &e))
                .and_then(|raw| {
                    serde_json::from_str::<ExtensionManifest>(&raw)
                        .map_err(|e| format_err("解析扩展清单失败", &e))
                }) {
                Ok(mut ext) => {
                    // 相对资源路径绝对化到扩展目录
                    for r in &mut ext.resources {
                        r.absolutize(&dir);
                    }
                    tracing::info!(
                        "加载扩展 '{}': {} 个自定义工具, {} 个动态资源",
                        ext.id,
                        ext.tools.len(),
                        ext.resources.len()
                    );
                    let source = ResourceSource::classify(&dir, project_root, None);
                    sourced.push(Sourced {
                        source,
                        item: ext.into_extension(),
                    });
                }
                Err(e) => {
                    tracing::warn!("跳过无效扩展 {}: {}", manifest_path.display(), e);
                }
            }
        }
    }
    resolve_sourced(ResourceKind::Extension, sourced, |e| e.id.clone())
}

fn format_err(msg: &str, e: &dyn std::fmt::Display) -> String {
    format!("{msg}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_tools::types::CustomToolConfig;

    fn sample_tool(name: &str) -> CustomToolConfig {
        CustomToolConfig {
            name: name.to_string(),
            description: format!("{name} 示例工具"),
            command: "echo".to_string(),
            args: vec!["{{query}}".to_string()],
            parameters: Some(serde_json::json!({
                "type": "object",
                "properties": { "query": { "type": "string" } }
            })),
            risk_level: "low".to_string(),
            parallelizable: true,
            timeout_secs: 30,
        }
    }

    #[test]
    fn test_render_dynamic_resources_text() {
        let r = DynamicResource::text("context", "这是动态上下文");
        let s = render_dynamic_resources(&[r]);
        assert!(s.contains("[扩展动态资源]"));
        assert!(s.contains("context"));
        assert!(s.contains("这是动态上下文"));
        assert!(s.contains("[/扩展动态资源]"));
    }

    #[test]
    fn test_render_empty_is_empty() {
        assert_eq!(render_dynamic_resources(&[]), "");
    }

    #[test]
    fn test_resolve_file_resource() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("note.txt");
        std::fs::write(&f, "file-content").unwrap();
        let r = DynamicResource {
            id: "f".to_string(),
            kind: DynamicResourceKind::File,
            source: f.to_string_lossy().into_owned(),
            description: None,
        };
        assert_eq!(resolve_resource(&r), "file-content");
    }

    #[test]
    fn test_expand_glob_and_render() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "A").unwrap();
        std::fs::write(dir.path().join("b.md"), "B").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("c.md"), "C").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), "X").unwrap();

        let pattern = dir.path().join("**").join("*.md");
        let matches = expand_glob(&pattern);
        let names: Vec<String> = matches
            .iter()
            .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
            .collect();
        assert!(names.contains(&"a.md".to_string()));
        assert!(names.contains(&"b.md".to_string()));
        assert!(names.contains(&"c.md".to_string()));
        assert!(!names.contains(&"ignored.txt".to_string()));
    }

    #[test]
    fn test_host_extension_roundtrip_manifest() {
        let ext = HostExtension {
            id: "demo".to_string(),
            tools: vec![sample_tool("demo_echo")],
            resources: vec![DynamicResource::text("doc", "说明")],
        };
        let json = serde_json::to_string(&ext).unwrap();
        let back: HostExtension = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "demo");
        assert_eq!(back.tools.len(), 1);
        assert_eq!(back.resources.len(), 1);
    }

    #[test]
    fn test_load_extensions_from_dir_discovers_manifest() {
        let root = tempfile::tempdir().unwrap();
        let ext_dir = root.path().join(".sinocode").join("extensions").join("e1");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let manifest = serde_json::json!({
            "id": "e1",
            "tools": [ {
                "name": "e1_hello",
                "description": "hello 工具",
                "command": "echo",
                "args": ["hello", "{{name}}"],
                "risk_level": "low"
            } ],
            "resources": [
                { "id": "note", "kind": "file", "source": "note.txt" }
            ]
        });
        std::fs::write(
            ext_dir.join("extension.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(ext_dir.join("note.txt"), "note-body").unwrap();

        let (exts, conflicts) = load_extensions_from_dir(root.path());
        assert_eq!(exts.len(), 1);
        assert!(conflicts.is_empty(), "无同名扩展时不应有冲突");
        assert_eq!(exts[0].id, "e1");
        assert_eq!(exts[0].tools.len(), 1);
        assert_eq!(exts[0].tools[0].name, "e1_hello");
        assert_eq!(exts[0].resources.len(), 1);
        // 文件相对路径已绝对化
        assert!(Path::new(&exts[0].resources[0].source).is_absolute());
        // 渲染能读到 note.txt 内容
        let rendered = render_dynamic_resources(&exts[0].resources);
        assert!(rendered.contains("note-body"));
    }

    /// 同名（同 id）扩展只留高优先级来源，被盖掉的进冲突报告：
    /// 此前两份都进列表，消费侧 `find` 永远只命中先扫到的 `.sinocode` 那份，
    /// `.claude` 的同名扩展是静默死数据。
    #[test]
    fn same_id_extension_keeps_sinocode_and_reports_conflict() {
        let root = tempfile::TempDir::new().unwrap();
        let manifest = serde_json::json!({
            "id": "dup",
            "tools": [],
            "resources": []
        });
        for dir_name in [".sinocode", ".claude"] {
            let ext_dir = root.path().join(dir_name).join("extensions").join("dup");
            std::fs::create_dir_all(&ext_dir).unwrap();
            std::fs::write(
                ext_dir.join("extension.json"),
                serde_json::to_string_pretty(&manifest).unwrap(),
            )
            .unwrap();
        }

        let (exts, conflicts) = load_extensions_from_dir(root.path());
        assert_eq!(exts.len(), 1, "同 id 只留一份");
        assert_eq!(exts[0].id, "dup");
        assert_eq!(conflicts.len(), 1, "被盖掉的来源要进报告");
        assert!(
            conflicts[0].line().contains("扩展"),
            "实际: {}",
            conflicts[0].line()
        );

        // 不同 id 各自保留；dup 的冲突不受影响
        let other = root.path().join(".claude").join("extensions").join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("extension.json"),
            serde_json::json!({ "id": "other", "tools": [], "resources": [] }).to_string(),
        )
        .unwrap();
        let (exts, conflicts) = load_extensions_from_dir(root.path());
        assert_eq!(exts.len(), 2, "不同 id 的扩展各自保留");
        assert_eq!(conflicts.len(), 1, "dup 的冲突不变，other 不产生新冲突");
    }
}
