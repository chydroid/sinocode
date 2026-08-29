// =============================================================================
// CnCoder Tools - 项目结构分析工具
// =============================================================================
// 借鉴 jcode 的项目结构分析能力，分析项目文件结构，生成目录树，
// 提供文件组织建议，统计文件类型分布。
//
// 核心能力：
// 1. 递归构建项目目录树（支持深度限制、隐藏文件过滤、忽略模式）
// 2. 文件类型分布统计（按扩展名统计文件数、大小、占比）
// 3. 大型文件检测（可配置阈值）
// 4. 空目录检测
// 5. 改进建议生成（文件组织、命名规范、目录结构）
// 6. ASCII 目录树文本生成
// 7. Markdown 格式分析报告生成
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::Path;

// =============================================================================
// 类型定义
// =============================================================================

/// 文件节点类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeType {
    /// 文件
    File,
    /// 目录
    Directory,
}

impl NodeType {
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeType::File => "file",
            NodeType::Directory => "directory",
        }
    }
}

/// 文件节点（表示目录树中的一个文件或目录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileNode {
    /// 节点名称
    pub name: String,
    /// 相对于项目根目录的路径
    pub path: String,
    /// 节点类型（文件或目录）
    pub node_type: NodeType,
    /// 文件大小（字节，目录为 0）
    pub size: u64,
    /// 文件扩展名（目录为空字符串）
    pub extension: String,
    /// 子节点列表（仅目录有）
    pub children: Vec<FileNode>,
    /// 深度（相对于根目录的层级）
    pub depth: usize,
}

/// 目录树
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryTree {
    /// 根节点
    pub root: FileNode,
    /// 总文件数
    pub total_files: usize,
    /// 总目录数
    pub total_dirs: usize,
    /// 最大深度
    pub max_depth: usize,
}

/// 文件类型统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTypeStats {
    /// 文件扩展名（含点号，如 ".rs"）
    pub extension: String,
    /// 该类型的文件数
    pub file_count: usize,
    /// 该类型的总大小（字节）
    pub total_size: u64,
    /// 占总文件数的百分比
    pub percentage: f64,
}

/// 大型文件信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeFileInfo {
    /// 文件路径
    pub path: String,
    /// 文件大小（字节）
    pub size: u64,
    /// 文件大小（人类可读）
    pub size_human: String,
}

/// 空目录信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyDirInfo {
    /// 目录路径
    pub path: String,
    /// 目录深度
    pub depth: usize,
}

/// 改进建议
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Suggestion {
    /// 建议级别（info / warning / error）
    pub level: String,
    /// 建议类别
    pub category: String,
    /// 建议描述
    pub message: String,
}

/// 项目结构分析结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructureAnalysis {
    /// 目录树
    pub tree: DirectoryTree,
    /// 文件类型统计
    pub file_type_stats: Vec<FileTypeStats>,
    /// 大型文件列表
    pub large_files: Vec<LargeFileInfo>,
    /// 空目录列表
    pub empty_dirs: Vec<EmptyDirInfo>,
    /// 改进建议列表
    pub suggestions: Vec<Suggestion>,
    /// 项目根路径
    pub project_path: String,
    /// 分析耗时（毫秒）
    pub elapsed_ms: u64,
}

/// 项目结构分析配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectStructConfig {
    /// 项目根路径
    #[serde(default)]
    pub project_path: Option<String>,
    /// 最大遍历深度（0 表示不限制）
    #[serde(default = "default_max_depth")]
    pub max_depth: usize,
    /// 是否显示隐藏文件（以 . 开头的文件/目录）
    #[serde(default)]
    pub show_hidden: bool,
    /// 忽略模式列表（glob 模式，如 "node_modules"、"target"）
    #[serde(default = "default_ignore_patterns")]
    pub ignore_patterns: Vec<String>,
    /// 大型文件阈值（字节，超过此值视为大文件）
    #[serde(default = "default_large_file_threshold")]
    pub large_file_threshold: u64,
    /// 是否生成 Markdown 报告
    #[serde(default = "default_true")]
    pub generate_markdown: bool,
    /// 是否需要生成 ASCII 目录树
    #[serde(default = "default_true")]
    pub generate_tree_text: bool,
}

fn default_max_depth() -> usize {
    10
}
fn default_ignore_patterns() -> Vec<String> {
    vec![
        "node_modules".to_string(),
        "target".to_string(),
        ".git".to_string(),
        "__pycache__".to_string(),
        "dist".to_string(),
        "build".to_string(),
        ".next".to_string(),
        ".cache".to_string(),
        "vendor".to_string(),
        ".DS_Store".to_string(),
    ]
}
fn default_large_file_threshold() -> u64 {
    1024 * 1024 // 1 MB
}
fn default_true() -> bool {
    true
}

impl Default for ProjectStructConfig {
    fn default() -> Self {
        Self {
            project_path: None,
            max_depth: default_max_depth(),
            show_hidden: false,
            ignore_patterns: default_ignore_patterns(),
            large_file_threshold: default_large_file_threshold(),
            generate_markdown: true,
            generate_tree_text: true,
        }
    }
}

// =============================================================================
// ProjectStructAnalyzer
// =============================================================================

/// 项目结构分析器
///
/// 递归遍历项目目录，构建目录树，分析文件类型分布，
/// 检测大型文件和空目录，生成改进建议。
///
/// # 示例
/// ```ignore
/// use cncoder_tools::proj_struct::{ProjectStructAnalyzer, ProjectStructConfig};
/// use std::path::Path;
///
/// let config = ProjectStructConfig::default();
/// let analyzer = ProjectStructAnalyzer::new(config);
/// let result = analyzer.analyze_project(Path::new(".")).unwrap();
/// if let Some(report) = result.markdown_report {
///     println!("{}", report);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct ProjectStructAnalyzer {
    pub config: ProjectStructConfig,
}

impl ProjectStructAnalyzer {
    /// 创建新的项目结构分析器
    pub fn new(config: ProjectStructConfig) -> Self {
        Self { config }
    }

    /// 分析项目结构
    ///
    /// # 参数
    /// - `path`: 项目根目录路径
    ///
    /// # 返回
    /// `StructureAnalysis` 包含完整的分析结果
    pub fn analyze_project(&self, path: &Path) -> Result<StructureAnalysis, String> {
        let start = std::time::Instant::now();
        let project_path = path.to_string_lossy().to_string();

        if !path.exists() {
            return Err(format!("路径不存在: {}", project_path));
        }
        if !path.is_dir() {
            return Err(format!("路径不是目录: {}", project_path));
        }

        // 构建目录树
        let tree = self.build_tree(path, 0)?;

        // 分析文件类型
        let file_type_stats = analyze_file_types(&tree);

        // 查找大型文件
        let large_files = find_large_files(&tree, self.config.large_file_threshold);

        // 查找空目录
        let empty_dirs = find_empty_dirs(&tree);

        // 生成建议
        let analysis_ref = StructureAnalysis {
            tree: tree.clone(),
            file_type_stats: file_type_stats.clone(),
            large_files: large_files.clone(),
            empty_dirs: empty_dirs.clone(),
            suggestions: Vec::new(),
            project_path: project_path.clone(),
            elapsed_ms: 0,
        };
        let suggestions = generate_suggestions(&analysis_ref);

        let elapsed_ms = start.elapsed().as_millis() as u64;

        Ok(StructureAnalysis {
            tree,
            file_type_stats,
            large_files,
            empty_dirs,
            suggestions,
            project_path,
            elapsed_ms,
        })
    }

    /// 构建目录树
    ///
    /// # 参数
    /// - `path`: 当前目录路径
    /// - `depth`: 当前深度
    ///
    /// # 返回
    /// `DirectoryTree` 包含根节点和统计信息
    pub fn build_tree(&self, path: &Path, depth: usize) -> Result<DirectoryTree, String> {
        let dir_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let mut root = FileNode {
            name: dir_name.clone(),
            path: path.to_string_lossy().to_string(),
            node_type: NodeType::Directory,
            size: 0,
            extension: String::new(),
            children: Vec::new(),
            depth,
        };

        let mut total_files = 0usize;
        let mut total_dirs = 0usize;
        let mut max_depth = depth;

        if self.config.max_depth > 0 && depth >= self.config.max_depth {
            return Ok(DirectoryTree {
                root,
                total_files,
                total_dirs,
                max_depth,
            });
        }

        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(e) => {
                return Err(format!("读取目录 {} 失败: {}", path.display(), e));
            }
        };

        let mut child_nodes: Vec<FileNode> = Vec::new();

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let entry_path = entry.path();
            let entry_name = entry.file_name().to_string_lossy().to_string();

            // 检查是否应该忽略
            if self.should_ignore(&entry_name, &entry_path) {
                continue;
            }

            if entry_path.is_dir() {
                total_dirs += 1;
                let sub_tree = self.build_tree(&entry_path, depth + 1)?;
                total_files += sub_tree.total_files;
                total_dirs += sub_tree.total_dirs;
                if sub_tree.max_depth > max_depth {
                    max_depth = sub_tree.max_depth;
                }
                child_nodes.push(sub_tree.root);
            } else if entry_path.is_file() {
                total_files += 1;
                let metadata = match entry_path.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                let size = metadata.len();
                let extension = entry_path
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_default();

                let file_depth = depth + 1;
                if file_depth > max_depth {
                    max_depth = file_depth;
                }

                child_nodes.push(FileNode {
                    name: entry_name,
                    path: entry_path.to_string_lossy().to_string(),
                    node_type: NodeType::File,
                    size,
                    extension,
                    children: Vec::new(),
                    depth: file_depth,
                });
            }
        }

        // 按类型和名称排序：目录在前，文件在后，同类别按名称排序
        child_nodes.sort_by(|a, b| {
            match (a.node_type, b.node_type) {
                (NodeType::Directory, NodeType::File) => std::cmp::Ordering::Less,
                (NodeType::File, NodeType::Directory) => std::cmp::Ordering::Greater,
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            }
        });

        root.children = child_nodes;

        Ok(DirectoryTree {
            root,
            total_files,
            total_dirs,
            max_depth,
        })
    }

    /// 检查是否应该忽略该条目
    fn should_ignore(&self, name: &str, _path: &Path) -> bool {
        // 检查隐藏文件
        if !self.config.show_hidden && name.starts_with('.') {
            return true;
        }

        // 检查忽略模式
        for pattern in &self.config.ignore_patterns {
            if name == *pattern {
                return true;
            }
        }

        false
    }
}

// =============================================================================
// 文件类型分析
// =============================================================================

/// 分析文件类型分布
///
/// 遍历目录树中的所有文件节点，按扩展名统计文件数量和大小，
/// 计算每种类型占总文件数的百分比。
///
/// # 参数
/// - `tree`: 目录树
///
/// # 返回
/// 按文件数降序排列的 `FileTypeStats` 列表
pub fn analyze_file_types(tree: &DirectoryTree) -> Vec<FileTypeStats> {
    let mut extension_map: std::collections::BTreeMap<String, (usize, u64)> =
        std::collections::BTreeMap::new();

    collect_file_stats(&tree.root, &mut extension_map);

    let total_files: usize = extension_map.values().map(|(count, _)| *count).sum();

    let mut stats: Vec<FileTypeStats> = extension_map
        .into_iter()
        .map(|(ext, (count, size))| {
            let percentage = if total_files > 0 {
                (count as f64 / total_files as f64) * 100.0
            } else {
                0.0
            };
            FileTypeStats {
                extension: ext,
                file_count: count,
                total_size: size,
                percentage,
            }
        })
        .collect();

    // 按文件数降序排列
    stats.sort_by_key(|b| std::cmp::Reverse(b.file_count));
    stats
}

/// 递归收集文件统计信息
fn collect_file_stats(
    node: &FileNode,
    map: &mut std::collections::BTreeMap<String, (usize, u64)>,
) {
    if node.node_type == NodeType::File {
        let ext = if node.extension.is_empty() {
            "(无扩展名)".to_string()
        } else {
            node.extension.clone()
        };
        let entry = map.entry(ext).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += node.size;
    }
    for child in &node.children {
        collect_file_stats(child, map);
    }
}

// =============================================================================
// 大型文件检测
// =============================================================================

/// 查找大型文件
///
/// 遍历目录树，找出大小超过阈值的文件。
///
/// # 参数
/// - `tree`: 目录树
/// - `threshold`: 大小阈值（字节）
///
/// # 返回
/// 按大小降序排列的 `LargeFileInfo` 列表
pub fn find_large_files(tree: &DirectoryTree, threshold: u64) -> Vec<LargeFileInfo> {
    let mut large_files = Vec::new();
    collect_large_files(&tree.root, threshold, &mut large_files);

    // 按大小降序排列
    large_files.sort_by_key(|b| std::cmp::Reverse(b.size));
    large_files
}

/// 递归收集大型文件
fn collect_large_files(node: &FileNode, threshold: u64, result: &mut Vec<LargeFileInfo>) {
    if node.node_type == NodeType::File && node.size > threshold {
        result.push(LargeFileInfo {
            path: node.path.clone(),
            size: node.size,
            size_human: format_file_size(node.size),
        });
    }
    for child in &node.children {
        collect_large_files(child, threshold, result);
    }
}

// =============================================================================
// 空目录检测
// =============================================================================

/// 查找空目录
///
/// 遍历目录树，找出所有不包含任何文件（递归）的目录。
///
/// # 参数
/// - `tree`: 目录树
///
/// # 返回
/// 空目录列表
pub fn find_empty_dirs(tree: &DirectoryTree) -> Vec<EmptyDirInfo> {
    let mut empty_dirs = Vec::new();
    collect_empty_dirs(&tree.root, &mut empty_dirs);
    empty_dirs
}

/// 递归收集空目录
fn collect_empty_dirs(node: &FileNode, result: &mut Vec<EmptyDirInfo>) {
    if node.node_type == NodeType::Directory {
        if node.children.is_empty() {
            result.push(EmptyDirInfo {
                path: node.path.clone(),
                depth: node.depth,
            });
        } else {
            let has_files = node.children.iter().any(|c| c.node_type == NodeType::File);
            let has_non_empty_dirs = node
                .children
                .iter()
                .any(|c| c.node_type == NodeType::Directory && !c.children.is_empty());

            if !has_files && !has_non_empty_dirs {
                // 所有子目录也是空的，视为空目录
                result.push(EmptyDirInfo {
                    path: node.path.clone(),
                    depth: node.depth,
                });
            } else {
                for child in &node.children {
                    collect_empty_dirs(child, result);
                }
            }
        }
    }
}

// =============================================================================
// 改进建议生成
// =============================================================================

/// 生成改进建议
///
/// 根据分析结果，自动生成项目结构改进建议。
///
/// # 参数
/// - `analysis`: 结构分析结果
///
/// # 返回
/// 建议列表
pub fn generate_suggestions(analysis: &StructureAnalysis) -> Vec<Suggestion> {
    let mut suggestions = Vec::new();

    // 1. 检查最大深度
    if analysis.tree.max_depth > 8 {
        suggestions.push(Suggestion {
            level: "warning".to_string(),
            category: "目录结构".to_string(),
            message: format!(
                "项目目录深度达到 {} 层，建议控制在 5-7 层以内，考虑扁平化某些嵌套目录。",
                analysis.tree.max_depth
            ),
        });
    }

    // 2. 检查大文件
    if !analysis.large_files.is_empty() {
        suggestions.push(Suggestion {
            level: "warning".to_string(),
            category: "文件大小".to_string(),
            message: format!(
                "发现 {} 个大型文件（>{}），建议拆分大文件以提升代码可维护性。",
                analysis.large_files.len(),
                format_file_size(1024 * 1024)
            ),
        });
    }

    // 3. 检查空目录
    if !analysis.empty_dirs.is_empty() {
        suggestions.push(Suggestion {
            level: "info".to_string(),
            category: "空目录".to_string(),
            message: format!(
                "发现 {} 个空目录，建议清理无用的空目录以保持项目整洁。",
                analysis.empty_dirs.len()
            ),
        });
    }

    // 4. 检查文件类型分布
    if analysis.file_type_stats.len() > 15 {
        suggestions.push(Suggestion {
            level: "info".to_string(),
            category: "文件类型".to_string(),
            message: format!(
                "项目包含 {} 种不同的文件类型，类型过多可能表明项目结构复杂，建议按模块或功能分类整理。",
                analysis.file_type_stats.len()
            ),
        });
    }

    // 5. 检查是否有无扩展名文件
    if let Some(no_ext) = analysis.file_type_stats.iter().find(|s| s.extension == "(无扩展名)") {
        if no_ext.file_count > 5 {
            suggestions.push(Suggestion {
                level: "warning".to_string(),
                category: "文件命名".to_string(),
                message: format!(
                    "发现 {} 个无扩展名文件，建议为所有文件添加合适的扩展名以明确文件类型。",
                    no_ext.file_count
                ),
            });
        }
    }

    // 6. 检查总文件数
    let total_files = analysis.tree.total_files;
    if total_files > 1000 {
        suggestions.push(Suggestion {
            level: "info".to_string(),
            category: "项目规模".to_string(),
            message: format!(
                "项目包含 {} 个文件，规模较大，建议按功能模块拆分为多个子项目或 workspace。",
                total_files
            ),
        });
    }

    // 7. 检查是否缺少常见目录结构
    check_common_dirs(analysis, &mut suggestions);

    suggestions
}

/// 检查常见目录结构是否存在
fn check_common_dirs(analysis: &StructureAnalysis, suggestions: &mut Vec<Suggestion>) {
    let dir_names: Vec<String> = analysis
        .tree
        .root
        .children
        .iter()
        .filter(|c| c.node_type == NodeType::Directory)
        .map(|c| c.name.to_lowercase())
        .collect();

    let common = ["src", "tests", "docs", "examples", "scripts", "config"];
    let missing: Vec<&str> = common
        .iter()
        .filter(|name| !dir_names.contains(&name.to_string()))
        .copied()
        .collect();

    if !missing.is_empty() {
        suggestions.push(Suggestion {
            level: "info".to_string(),
            category: "项目结构".to_string(),
            message: format!(
                "建议考虑添加以下标准目录: {}",
                missing.join(", ")
            ),
        });
    }
}

// =============================================================================
// ASCII 目录树生成
// =============================================================================

/// 生成 ASCII 目录树文本
///
/// 将目录树渲染为可视化的文本表示。
///
/// # 参数
/// - `tree`: 目录树
///
/// # 返回
/// ASCII 格式的目录树字符串
pub fn generate_tree_text(tree: &DirectoryTree) -> String {
    let mut output = String::new();
    output.push_str(&format!("{}\n", tree.root.name));
    render_tree_node(&tree.root, "", &mut output);
    output.push_str(&format!(
        "\n{} 个目录, {} 个文件\n",
        tree.total_dirs, tree.total_files
    ));
    output
}

/// 递归渲染树节点
fn render_tree_node(node: &FileNode, prefix: &str, output: &mut String) {
    let children_count = node.children.len();
    for (i, child) in node.children.iter().enumerate() {
        let is_last = i == children_count - 1;
        let connector = if is_last { "└── " } else { "├── " };
        let extension_prefix = if is_last { "    " } else { "│   " };

        let display_name = if child.node_type == NodeType::Directory {
            format!("{}/", child.name)
        } else {
            child.name.clone()
        };

        output.push_str(&format!("{}{}{}\n", prefix, connector, display_name));

        if child.node_type == NodeType::Directory && !child.children.is_empty() {
            let new_prefix = format!("{}{}", prefix, extension_prefix);
            render_tree_node(child, &new_prefix, output);
        }
    }
}

// =============================================================================
// Markdown 报告生成
// =============================================================================

/// 生成 Markdown 格式的分析报告
///
/// # 参数
/// - `analysis`: 结构分析结果
///
/// # 返回
/// Markdown 格式的字符串
pub fn generate_report(analysis: &StructureAnalysis) -> String {
    let mut output = String::new();

    // 标题
    output.push_str("# 项目结构分析报告\n\n");
    output.push_str(&format!(
        "> **项目路径**: {} | **分析耗时**: {}ms\n\n",
        analysis.project_path, analysis.elapsed_ms
    ));

    // 摘要
    output.push_str("## 摘要\n\n");
    output.push_str(&format!(
        "- 文件总数: {}\n",
        analysis.tree.total_files
    ));
    output.push_str(&format!(
        "- 目录总数: {}\n",
        analysis.tree.total_dirs
    ));
    output.push_str(&format!(
        "- 最大深度: {}\n",
        analysis.tree.max_depth
    ));
    output.push_str(&format!(
        "- 文件类型数: {}\n",
        analysis.file_type_stats.len()
    ));
    output.push_str(&format!(
        "- 大型文件数: {}\n",
        analysis.large_files.len()
    ));
    output.push_str(&format!(
        "- 空目录数: {}\n\n",
        analysis.empty_dirs.len()
    ));

    // 目录树
    let tree_text = if analysis.tree.total_files > 0 || analysis.tree.total_dirs > 0 {
        generate_tree_text(&analysis.tree)
    } else {
        "(空项目)".to_string()
    };
    output.push_str("## 目录树\n\n```\n");
    output.push_str(&tree_text);
    output.push_str("\n```\n\n");

    // 文件类型分布
    output.push_str("## 文件类型分布\n\n");
    if analysis.file_type_stats.is_empty() {
        output.push_str("*无文件*\n\n");
    } else {
        output.push_str("| 扩展名 | 文件数 | 总大小 | 占比 |\n");
        output.push_str("|--------|--------|--------|------|\n");
        for stat in &analysis.file_type_stats {
            output.push_str(&format!(
                "| `{}` | {} | {} | {:.1}% |\n",
                stat.extension,
                stat.file_count,
                format_file_size(stat.total_size),
                stat.percentage
            ));
        }
        output.push('\n');
    }

    // 大型文件
    output.push_str("## 大型文件\n\n");
    if analysis.large_files.is_empty() {
        output.push_str("*无大型文件*\n\n");
    } else {
        output.push_str("| 文件路径 | 大小 |\n");
        output.push_str("|----------|------|\n");
        for file in &analysis.large_files {
            output.push_str(&format!(
                "| `{}` | {} |\n",
                file.path, file.size_human
            ));
        }
        output.push('\n');
    }

    // 空目录
    output.push_str("## 空目录\n\n");
    if analysis.empty_dirs.is_empty() {
        output.push_str("*无空目录*\n\n");
    } else {
        for dir in &analysis.empty_dirs {
            output.push_str(&format!("- `{}` (深度: {})\n", dir.path, dir.depth));
        }
        output.push('\n');
    }

    // 改进建议
    output.push_str("## 改进建议\n\n");
    if analysis.suggestions.is_empty() {
        output.push_str("*项目结构良好，暂无改进建议。* ✓\n\n");
    } else {
        for suggestion in &analysis.suggestions {
            let level_icon = match suggestion.level.as_str() {
                "error" => "🔴",
                "warning" => "⚠️",
                _ => "ℹ️",
            };
            output.push_str(&format!(
                "{} **[{}]** {}: {}\n\n",
                level_icon, suggestion.level, suggestion.category, suggestion.message
            ));
        }
    }

    output.push_str("---\n\n");
    output.push_str("*报告由 CnCoder 项目结构分析工具自动生成。*\n");

    output
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 格式化文件大小为人类可读的字符串
pub fn format_file_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;

    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }

    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[unit_idx])
    } else {
        format!("{:.2} {}", size, UNITS[unit_idx])
    }
}

/// 计算目录树中所有文件的总大小
pub fn total_size(tree: &DirectoryTree) -> u64 {
    sum_node_size(&tree.root)
}

fn sum_node_size(node: &FileNode) -> u64 {
    let mut total = node.size;
    for child in &node.children {
        total += sum_node_size(child);
    }
    total
}

/// 收集目录树中所有文件的路径
pub fn collect_all_files(tree: &DirectoryTree) -> Vec<String> {
    let mut files = Vec::new();
    collect_files_recursive(&tree.root, &mut files);
    files.sort();
    files
}

fn collect_files_recursive(node: &FileNode, result: &mut Vec<String>) {
    if node.node_type == NodeType::File {
        result.push(node.path.clone());
    }
    for child in &node.children {
        collect_files_recursive(child, result);
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 辅助函数测试 ──

    #[test]
    fn test_format_file_size_bytes() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(500), "500 B");
        assert_eq!(format_file_size(1023), "1023 B");
    }

    #[test]
    fn test_format_file_size_kb() {
        assert_eq!(format_file_size(1024), "1.00 KB");
        assert_eq!(format_file_size(2048), "2.00 KB");
        assert_eq!(format_file_size(1536), "1.50 KB");
    }

    #[test]
    fn test_format_file_size_mb() {
        assert_eq!(format_file_size(1024 * 1024), "1.00 MB");
        assert_eq!(format_file_size(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn test_format_file_size_gb() {
        assert_eq!(format_file_size(1024 * 1024 * 1024), "1.00 GB");
    }

    #[test]
    fn test_node_type_as_str() {
        assert_eq!(NodeType::File.as_str(), "file");
        assert_eq!(NodeType::Directory.as_str(), "directory");
    }

    // ── 配置默认值测试 ──

    #[test]
    fn test_project_struct_config_default() {
        let config = ProjectStructConfig::default();
        assert_eq!(config.max_depth, 10);
        assert!(!config.show_hidden);
        assert_eq!(config.large_file_threshold, 1024 * 1024);
        assert!(config.generate_markdown);
        assert!(config.generate_tree_text);
        assert!(config.ignore_patterns.contains(&"node_modules".to_string()));
        assert!(config.ignore_patterns.contains(&"target".to_string()));
        assert!(config.ignore_patterns.contains(&".git".to_string()));
    }

    // ── 构建目录树测试 ──

    #[test]
    fn test_build_tree_simple() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();
        std::fs::create_dir(dir.path().join("utils")).unwrap();
        std::fs::write(dir.path().join("utils").join("helper.rs"), "fn helper() {}").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 2);
        assert_eq!(tree.total_dirs, 1);
        assert_eq!(tree.max_depth, 2);
        assert_eq!(tree.root.children.len(), 2); // utils/ 目录 + main.rs
    }

    #[test]
    fn test_build_tree_empty_directory() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 0);
        assert_eq!(tree.total_dirs, 0);
        assert_eq!(tree.root.children.len(), 0);
    }

    #[test]
    fn test_build_tree_max_depth() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let mut current = dir.path().to_path_buf();
        for i in 0..5 {
            let sub = current.join(format!("level_{}", i));
            std::fs::create_dir(&sub).unwrap();
            std::fs::write(sub.join("file.txt"), "content").unwrap();
            current = sub;
        }

        let config = ProjectStructConfig { max_depth: 2, ..Default::default() };
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        // 深度 0 = root, 深度 1 = level_0, 深度 2 = level_1, 深度 2 处停止
        assert!(tree.max_depth <= 2);
    }

    #[test]
    fn test_build_tree_ignore_hidden() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("visible.txt"), "hello").unwrap();
        std::fs::write(dir.path().join(".hidden.txt"), "secret").unwrap();
        std::fs::create_dir(dir.path().join(".hidden_dir")).unwrap();
        std::fs::write(dir.path().join(".hidden_dir").join("inner.txt"), "inner").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 1);
        assert_eq!(tree.total_dirs, 0);
    }

    #[test]
    fn test_build_tree_show_hidden() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("visible.txt"), "hello").unwrap();
        std::fs::write(dir.path().join(".hidden.txt"), "secret").unwrap();

        let config = ProjectStructConfig { show_hidden: true, ..Default::default() };
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 2);
    }

    #[test]
    fn test_build_tree_ignore_patterns() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("node_modules")).unwrap();
        std::fs::write(
            dir.path().join("node_modules").join("dep.js"),
            "module.exports = {}",
        )
        .unwrap();
        std::fs::write(dir.path().join("src.rs"), "fn main() {}").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 1);
        assert_eq!(tree.total_dirs, 0);
    }

    #[test]
    fn test_build_tree_custom_ignore_patterns() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("vendor")).unwrap();
        std::fs::write(dir.path().join("vendor").join("lib.rs"), "pub fn foo() {}").unwrap();
        std::fs::create_dir(dir.path().join("my_custom_dir")).unwrap();
        std::fs::write(
            dir.path().join("my_custom_dir").join("code.rs"),
            "pub fn bar() {}",
        )
        .unwrap();

        let config = ProjectStructConfig {
            ignore_patterns: vec![
                "vendor".to_string(),
                "my_custom_dir".to_string(),
                "target".to_string(),
                ".git".to_string(),
            ],
            ..Default::default()
        };
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        assert_eq!(tree.total_files, 0);
        assert_eq!(tree.total_dirs, 0);
    }

    // ── 文件类型分析测试 ──

    #[test]
    fn test_analyze_file_types() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn add() {}").unwrap();
        std::fs::write(dir.path().join("config.toml"), "[package]\nname = \"test\"").unwrap();
        std::fs::write(dir.path().join("README.md"), "# README").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let stats = analyze_file_types(&tree);

        assert_eq!(stats.len(), 3); // .rs, .toml, .md
        let rs_stat = stats.iter().find(|s| s.extension == ".rs").unwrap();
        assert_eq!(rs_stat.file_count, 2);
        let toml_stat = stats.iter().find(|s| s.extension == ".toml").unwrap();
        assert_eq!(toml_stat.file_count, 1);
    }

    #[test]
    fn test_analyze_file_types_no_extension() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("LICENSE"), "MIT").unwrap();
        std::fs::write(dir.path().join("Makefile"), "all:\n\techo hello").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let stats = analyze_file_types(&tree);

        let no_ext = stats.iter().find(|s| s.extension == "(无扩展名)").unwrap();
        assert_eq!(no_ext.file_count, 2);
    }

    #[test]
    fn test_analyze_file_types_empty() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let stats = analyze_file_types(&tree);

        assert!(stats.is_empty());
    }

    // ── 大型文件检测测试 ──

    #[test]
    fn test_find_large_files() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let content = "a".repeat(10000);
        std::fs::write(dir.path().join("large.txt"), &content).unwrap();
        std::fs::write(dir.path().join("small.txt"), "tiny").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let large_files = find_large_files(&tree, 5000);

        assert_eq!(large_files.len(), 1);
        assert!(large_files[0].path.contains("large.txt"));
    }

    #[test]
    fn test_find_large_files_none() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("small.txt"), "tiny").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let large_files = find_large_files(&tree, 1024 * 1024);

        assert!(large_files.is_empty());
    }

    #[test]
    fn test_find_large_files_custom_threshold() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let content = "x".repeat(100);
        std::fs::write(dir.path().join("medium.txt"), &content).unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();

        // 阈值 50 字节，medium.txt 是 100 字节，应该被检测到
        let large_files = find_large_files(&tree, 50);
        assert_eq!(large_files.len(), 1);

        // 阈值 200 字节，不应该被检测到
        let large_files = find_large_files(&tree, 200);
        assert!(large_files.is_empty());
    }

    // ── 空目录检测测试 ──

    #[test]
    fn test_find_empty_dirs() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("empty_dir")).unwrap();
        std::fs::create_dir(dir.path().join("not_empty")).unwrap();
        std::fs::write(dir.path().join("not_empty").join("file.txt"), "content").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let empty_dirs = find_empty_dirs(&tree);

        assert_eq!(empty_dirs.len(), 1);
        assert!(empty_dirs[0].path.contains("empty_dir"));
    }

    #[test]
    fn test_find_empty_dirs_none() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("file.txt"), "content").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let empty_dirs = find_empty_dirs(&tree);

        assert!(empty_dirs.is_empty());
    }

    #[test]
    fn test_find_empty_dirs_nested_empty() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("a").join("b").join("c");
        std::fs::create_dir_all(&nested).unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let empty_dirs = find_empty_dirs(&tree);

        // 嵌套空目录：a/b/c 全是空的，但 a 包含 b（空目录），b 包含 c（空目录）
        // 只有 c 是真正没有子节点的空目录
        assert_eq!(empty_dirs.len(), 1);
        assert!(empty_dirs[0].path.contains("c"));
    }

    // ── ASCII 目录树生成测试 ──

    #[test]
    fn test_generate_tree_text() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let text = generate_tree_text(&tree);

        assert!(text.contains("src/"));
        assert!(text.contains("main.rs"));
        assert!(text.contains("Cargo.toml"));
        assert!(text.contains("个目录"));
        assert!(text.contains("个文件"));
    }

    #[test]
    fn test_generate_tree_text_empty() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let text = generate_tree_text(&tree);

        assert!(text.contains("0 个目录"));
        assert!(text.contains("0 个文件"));
    }

    // ── 改进建议测试 ──

    #[test]
    fn test_generate_suggestions_deep_structure() {
        let analysis = create_mock_analysis(100, 9, 10, 0, 0);
        let suggestions = generate_suggestions(&analysis);
        assert!(suggestions.iter().any(|s| s.category == "目录结构"));
    }

    #[test]
    fn test_generate_suggestions_large_files() {
        let analysis = create_mock_analysis(100, 3, 10, 5, 0);
        let suggestions = generate_suggestions(&analysis);
        assert!(suggestions.iter().any(|s| s.category == "文件大小"));
    }

    #[test]
    fn test_generate_suggestions_empty_dirs() {
        let analysis = create_mock_analysis(100, 3, 10, 0, 3);
        let suggestions = generate_suggestions(&analysis);
        assert!(suggestions.iter().any(|s| s.category == "空目录"));
    }

    #[test]
    fn test_generate_suggestions_many_types() {
        let analysis = create_mock_analysis(100, 3, 20, 0, 0);
        let suggestions = generate_suggestions(&analysis);
        assert!(suggestions.iter().any(|s| s.category == "文件类型"));
    }

    #[test]
    fn test_generate_suggestions_large_project() {
        let analysis = create_mock_analysis(1500, 3, 5, 0, 0);
        let suggestions = generate_suggestions(&analysis);
        assert!(suggestions.iter().any(|s| s.category == "项目规模"));
    }

    #[test]
    fn test_generate_suggestions_no_issues() {
        let analysis = create_mock_analysis(50, 2, 3, 0, 0);
        // 手动清空建议，只保留可能由 check_common_dirs 产生的建议
        let suggestions = generate_suggestions(&analysis);
        // 即使没有深度、大文件等问题，也可能有建议（如缺少 src 目录）
        // 所以只检查没有错误级别的建议
        assert!(!suggestions.iter().any(|s| s.level == "error"));
    }

    // ── Markdown 报告生成测试 ──

    #[test]
    fn test_generate_report_basic() {
        let analysis = create_mock_analysis(10, 2, 3, 0, 0);
        let report = generate_report(&analysis);

        assert!(report.contains("# 项目结构分析报告"));
        assert!(report.contains("## 摘要"));
        assert!(report.contains("## 目录树"));
        assert!(report.contains("## 文件类型分布"));
        assert!(report.contains("## 大型文件"));
        assert!(report.contains("## 空目录"));
        assert!(report.contains("## 改进建议"));
    }

    #[test]
    fn test_generate_report_with_large_files() {
        let analysis = create_mock_analysis(10, 2, 3, 3, 0);
        let report = generate_report(&analysis);
        assert!(report.contains("大型文件"));
    }

    #[test]
    fn test_generate_report_with_empty_dirs() {
        let analysis = create_mock_analysis(10, 2, 3, 0, 2);
        let report = generate_report(&analysis);
        assert!(report.contains("空目录"));
    }

    #[test]
    fn test_generate_report_empty_project() {
        let analysis = create_mock_analysis(0, 0, 0, 0, 0);
        let report = generate_report(&analysis);
        assert!(report.contains("(空项目)"));
    }

    // ── 集成测试 ──

    #[test]
    fn test_analyze_project_success() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"test\"").unwrap();
        std::fs::write(dir.path().join("README.md"), "# Test").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.tree.total_files, 3);
        assert_eq!(result.tree.total_dirs, 1);
        assert!(!result.project_path.is_empty());
        assert!(!result.file_type_stats.is_empty());
    }

    #[test]
    fn test_analyze_project_path_not_exist() {
        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let result = analyzer.analyze_project(Path::new("nonexistent_path_12345_xyz"));
        assert!(result.is_err());
    }

    #[test]
    fn test_analyze_project_path_is_file() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "test").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let result = analyzer.analyze_project(&file_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_analyze_project_with_subdirs() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src").join("models")).unwrap();
        std::fs::create_dir_all(dir.path().join("src").join("routes")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("src").join("models").join("user.rs"), "pub struct User;").unwrap();
        std::fs::write(dir.path().join("src").join("routes").join("api.rs"), "pub fn handler() {}").unwrap();
        std::fs::write(dir.path().join("tests").join("integration.rs"), "#[test] fn test() {}").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.tree.total_files, 3);
        // src, tests, models, routes = 4 个目录
        assert_eq!(result.tree.total_dirs, 4);
    }

    #[test]
    fn test_total_size_function() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap(); // 5 bytes
        std::fs::write(dir.path().join("b.txt"), "world!").unwrap(); // 6 bytes

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let size = total_size(&tree);

        assert_eq!(size, 11);
    }

    #[test]
    fn test_collect_all_files() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::write(dir.path().join("sub").join("b.txt"), "b").unwrap();

        let config = ProjectStructConfig::default();
        let analyzer = ProjectStructAnalyzer::new(config);
        let tree = analyzer.build_tree(dir.path(), 0).unwrap();
        let files = collect_all_files(&tree);

        assert_eq!(files.len(), 2);
    }

    /// 创建模拟分析结果，用于测试建议生成和报告生成
    fn create_mock_analysis(
        total_files: usize,
        max_depth: usize,
        type_count: usize,
        large_file_count: usize,
        empty_dir_count: usize,
    ) -> StructureAnalysis {
        let mut file_type_stats = Vec::new();
        for i in 0..type_count {
            let count = total_files / type_count.max(1);
            file_type_stats.push(FileTypeStats {
                extension: if i == 0 {
                    ".rs".to_string()
                } else {
                    format!(".ext{}", i)
                },
                file_count: count,
                total_size: (count * 1024) as u64,
                percentage: if total_files > 0 {
                    100.0 / type_count as f64
                } else {
                    0.0
                },
            });
        }

        let large_files: Vec<LargeFileInfo> = (0..large_file_count)
            .map(|i| LargeFileInfo {
                path: format!("/project/large_file_{}.bin", i),
                size: 2 * 1024 * 1024,
                size_human: "2.00 MB".to_string(),
            })
            .collect();

        let empty_dirs: Vec<EmptyDirInfo> = (0..empty_dir_count)
            .map(|i| EmptyDirInfo {
                path: format!("/project/empty_dir_{}", i),
                depth: 1,
            })
            .collect();

        let root = FileNode {
            name: "project".to_string(),
            path: "/project".to_string(),
            node_type: NodeType::Directory,
            size: 0,
            extension: String::new(),
            children: Vec::new(),
            depth: 0,
        };

        let tree = DirectoryTree {
            root,
            total_files,
            total_dirs: empty_dir_count,
            max_depth,
        };

        let suggestions = generate_suggestions(&StructureAnalysis {
            tree: tree.clone(),
            file_type_stats: file_type_stats.clone(),
            large_files: large_files.clone(),
            empty_dirs: empty_dirs.clone(),
            suggestions: Vec::new(),
            project_path: "/project".to_string(),
            elapsed_ms: 0,
        });

        StructureAnalysis {
            tree,
            file_type_stats,
            large_files,
            empty_dirs,
            suggestions,
            project_path: "/project".to_string(),
            elapsed_ms: 42,
        }
    }
}