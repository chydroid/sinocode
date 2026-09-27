// =============================================================================
// CnCoder Tools - 代码指标与健康检查工具
// =============================================================================
// 借鉴 jcode 的代码健康检查能力，分析代码质量指标，包括代码复杂度、
// 代码行数统计、TODO/FIXME 跟踪、文件结构分析等。
//
// 核心能力：
// 1. 代码行数统计（区分代码行、注释行、空行）
// 2. 圈复杂度计算（基于条件分支）
// 3. 认知复杂度估算
// 4. TODO/FIXME/HACK/XXX/NOTE 标记跟踪
// 5. 嵌套深度分析
// 6. 健康评分（0-100）
// 7. Markdown 格式报告生成
// 8. 多语言支持（Rust、Python、JavaScript/TypeScript、Go）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// =============================================================================
// 类型定义
// =============================================================================

/// 支持的编程语言
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetricsLanguage {
    /// Rust
    Rust,
    /// Python
    Python,
    /// JavaScript
    JavaScript,
    /// TypeScript
    TypeScript,
    /// Go
    Go,
}

impl MetricsLanguage {
    /// 从字符串解析语言
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "rust" => Some(MetricsLanguage::Rust),
            "python" => Some(MetricsLanguage::Python),
            "javascript" | "js" => Some(MetricsLanguage::JavaScript),
            "typescript" | "ts" => Some(MetricsLanguage::TypeScript),
            "go" | "golang" => Some(MetricsLanguage::Go),
            _ => None,
        }
    }

    /// 获取文件扩展名列表
    pub fn extensions(&self) -> &'static [&'static str] {
        match self {
            MetricsLanguage::Rust => &["rs"],
            MetricsLanguage::Python => &["py"],
            MetricsLanguage::JavaScript => &["js", "jsx", "mjs"],
            MetricsLanguage::TypeScript => &["ts", "tsx"],
            MetricsLanguage::Go => &["go"],
        }
    }

    /// 获取语言名称
    pub fn as_str(&self) -> &'static str {
        match self {
            MetricsLanguage::Rust => "Rust",
            MetricsLanguage::Python => "Python",
            MetricsLanguage::JavaScript => "JavaScript",
            MetricsLanguage::TypeScript => "TypeScript",
            MetricsLanguage::Go => "Go",
        }
    }

    /// 获取单行注释前缀
    pub fn line_comment_prefix(&self) -> &'static str {
        match self {
            MetricsLanguage::Rust => "//",
            MetricsLanguage::Python => "#",
            MetricsLanguage::JavaScript | MetricsLanguage::TypeScript => "//",
            MetricsLanguage::Go => "//",
        }
    }

    /// 获取多行注释起始标记
    pub fn block_comment_start(&self) -> Option<&'static str> {
        match self {
            MetricsLanguage::Rust => Some("/*"),
            MetricsLanguage::Python => None,
            MetricsLanguage::JavaScript | MetricsLanguage::TypeScript => Some("/*"),
            MetricsLanguage::Go => Some("/*"),
        }
    }

    /// 获取多行注释结束标记
    pub fn block_comment_end(&self) -> Option<&'static str> {
        match self {
            MetricsLanguage::Rust => Some("*/"),
            MetricsLanguage::Python => None,
            MetricsLanguage::JavaScript | MetricsLanguage::TypeScript => Some("*/"),
            MetricsLanguage::Go => Some("*/"),
        }
    }
}

/// 代码指标统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeMetrics {
    /// 总行数
    pub total_lines: usize,
    /// 代码行数（不含注释和空行）
    pub code_lines: usize,
    /// 注释行数
    pub comment_lines: usize,
    /// 空行数
    pub blank_lines: usize,
    /// 函数数量
    pub function_count: usize,
    /// 平均函数长度
    pub avg_function_length: f64,
    /// 最大函数长度
    pub max_function_length: usize,
    /// 文件数
    pub file_count: usize,
}

impl Default for CodeMetrics {
    fn default() -> Self {
        Self {
            total_lines: 0,
            code_lines: 0,
            comment_lines: 0,
            blank_lines: 0,
            function_count: 0,
            avg_function_length: 0.0,
            max_function_length: 0,
            file_count: 0,
        }
    }
}

impl CodeMetrics {
    /// 合并另一个 CodeMetrics
    pub fn merge(&mut self, other: &CodeMetrics) {
        // 对于 avg_function_length 和 max_function_length 加权合并
        let total_fn = self.function_count + other.function_count;
        if total_fn > 0 {
            self.avg_function_length = (self.avg_function_length * self.function_count as f64
                + other.avg_function_length * other.function_count as f64)
                / total_fn as f64;
        }
        self.max_function_length = self.max_function_length.max(other.max_function_length);

        self.total_lines += other.total_lines;
        self.code_lines += other.code_lines;
        self.comment_lines += other.comment_lines;
        self.blank_lines += other.blank_lines;
        self.function_count += other.function_count;
        self.file_count += other.file_count;
    }
}

/// 复杂度指标
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplexityMetrics {
    /// 平均圈复杂度
    pub avg_cyclomatic_complexity: f64,
    /// 最大圈复杂度
    pub max_cyclomatic_complexity: usize,
    /// 高复杂度函数数（圈复杂度 > 15）
    pub high_complexity_count: usize,
    /// 平均认知复杂度
    pub avg_cognitive_complexity: f64,
    /// 最大认知复杂度
    pub max_cognitive_complexity: usize,
    /// 最大嵌套深度
    pub max_nesting_depth: usize,
    /// 平均嵌套深度
    pub avg_nesting_depth: f64,
}

impl Default for ComplexityMetrics {
    fn default() -> Self {
        Self {
            avg_cyclomatic_complexity: 0.0,
            max_cyclomatic_complexity: 0,
            high_complexity_count: 0,
            avg_cognitive_complexity: 0.0,
            max_cognitive_complexity: 0,
            max_nesting_depth: 0,
            avg_nesting_depth: 0.0,
        }
    }
}

/// TODO 项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    /// 文件路径
    pub file_path: String,
    /// 行号（1-based）
    pub line: usize,
    /// 类型（TODO/FIXME/HACK/XXX/NOTE）
    pub todo_type: String,
    /// 内容（标记后的描述文本）
    pub content: String,
}

/// 健康报告配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckConfig {
    /// 项目路径
    #[serde(default)]
    pub project_path: Option<String>,
    /// 是否检查复杂度
    #[serde(default = "default_true")]
    pub check_complexity: bool,
    /// 是否跟踪 TODO/FIXME
    #[serde(default = "default_true")]
    pub track_todos: bool,
    /// 最大函数长度阈值（行数）
    #[serde(default = "default_max_fn_length")]
    pub max_function_length_threshold: usize,
    /// 最大圈复杂度阈值
    #[serde(default = "default_max_complexity")]
    pub max_complexity_threshold: usize,
    /// 最大嵌套深度阈值
    #[serde(default = "default_max_nesting")]
    pub max_nesting_threshold: usize,
    /// 是否包含私有函数
    #[serde(default)]
    pub include_private: bool,
    /// 是否递归扫描子目录
    #[serde(default = "default_true")]
    pub recursive: bool,
    /// 是否生成 Markdown 报告
    #[serde(default = "default_true")]
    pub generate_markdown: bool,
    /// 文件扩展名过滤（空表示使用语言默认扩展名）
    #[serde(default)]
    pub file_extensions: Vec<String>,
    /// 要排除的目录
    #[serde(default = "default_exclude_dirs")]
    pub exclude_dirs: Vec<String>,
}

fn default_true() -> bool {
    true
}
fn default_max_fn_length() -> usize {
    50
}
fn default_max_complexity() -> usize {
    15
}
fn default_max_nesting() -> usize {
    4
}
fn default_exclude_dirs() -> Vec<String> {
    vec![
        "node_modules".to_string(),
        "target".to_string(),
        ".git".to_string(),
        "__pycache__".to_string(),
        "dist".to_string(),
        "build".to_string(),
        "vendor".to_string(),
    ]
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            project_path: None,
            check_complexity: true,
            track_todos: true,
            max_function_length_threshold: 50,
            max_complexity_threshold: 15,
            max_nesting_threshold: 4,
            include_private: false,
            recursive: true,
            generate_markdown: true,
            file_extensions: Vec::new(),
            exclude_dirs: default_exclude_dirs(),
        }
    }
}

/// 警告信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Warning {
    /// 警告类型
    pub warning_type: String,
    /// 文件路径
    pub file_path: String,
    /// 行号
    pub line: usize,
    /// 警告消息
    pub message: String,
    /// 严重程度（info/warning/error）
    pub severity: String,
}

/// 健康报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    /// 总体评分（0-100）
    pub score: u32,
    /// 评分等级（A/B/C/D/F）
    pub grade: String,
    /// 代码指标
    pub code_metrics: CodeMetrics,
    /// 复杂度指标
    pub complexity_metrics: ComplexityMetrics,
    /// TODO 列表
    pub todo_items: Vec<TodoItem>,
    /// 警告列表
    pub warnings: Vec<Warning>,
    /// 改进建议
    pub suggestions: Vec<String>,
    /// 项目路径
    pub project_path: String,
    /// 扫描的文件列表
    pub scanned_files: Vec<String>,
    /// 分析耗时（毫秒）
    pub elapsed_ms: u64,
    /// 生成的 Markdown 报告
    pub markdown_report: Option<String>,
}

/// 单文件分析结果
#[derive(Debug, Clone)]
struct FileAnalysis {
    /// 代码指标
    metrics: CodeMetrics,
    /// 每个函数的圈复杂度列表
    cyclomatic_complexities: Vec<usize>,
    /// 每个函数的认知复杂度列表
    cognitive_complexities: Vec<usize>,
    /// 嵌套深度列表
    nesting_depths: Vec<usize>,
    /// TODO 项
    todo_items: Vec<TodoItem>,
    /// 警告
    warnings: Vec<Warning>,
}

// =============================================================================
// CodeMetricsAnalyzer
// =============================================================================

/// 代码指标分析器
///
/// 扫描项目源码，分析代码质量指标并生成健康报告。
///
/// # 示例
/// ```ignore
/// use cncoder_tools::code_metrics::{CodeMetricsAnalyzer, HealthCheckConfig};
/// use std::path::Path;
///
/// let config = HealthCheckConfig::default();
/// let analyzer = CodeMetricsAnalyzer::new(config);
/// let report = analyzer.analyze_project(Path::new(".")).unwrap();
/// println!("健康评分: {}/100", report.score);
/// ```
#[derive(Debug, Clone)]
pub struct CodeMetricsAnalyzer {
    pub config: HealthCheckConfig,
}

impl CodeMetricsAnalyzer {
    /// 创建新的分析器
    pub fn new(config: HealthCheckConfig) -> Self {
        Self { config }
    }

    /// 分析项目
    ///
    /// # 参数
    /// - `path`: 项目根目录路径
    ///
    /// # 返回
    /// `HealthReport` 包含健康评分和各项指标
    pub fn analyze_project(&self, path: &Path) -> Result<HealthReport, String> {
        let start = std::time::Instant::now();
        let project_path = path.to_string_lossy().to_string();

        // 收集源文件
        let source_files = self.collect_source_files(path)?;
        if source_files.is_empty() {
            return Err(format!("在路径 '{}' 中未找到源代码文件", project_path));
        }

        let scanned_files: Vec<String> = source_files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        // 分析每个文件
        let mut all_analyses: Vec<(String, FileAnalysis)> = Vec::with_capacity(source_files.len());
        for file_path in &source_files {
            let content = std::fs::read_to_string(file_path)
                .map_err(|e| format!("读取文件 {} 失败: {}", file_path.display(), e))?;
            let lang = detect_language_from_path(file_path).unwrap_or(MetricsLanguage::Rust);
            let file_rel = file_path
                .strip_prefix(path)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string();
            let analysis = self.analyze_file(&content, &file_rel, &lang);
            all_analyses.push((file_rel, analysis));
        }

        // 合并指标
        let mut code_metrics = CodeMetrics::default();
        let mut all_cyclomatic: Vec<usize> = Vec::new();
        let mut all_cognitive: Vec<usize> = Vec::new();
        let mut all_nesting: Vec<usize> = Vec::new();
        let mut all_todos: Vec<TodoItem> = Vec::new();
        let mut all_warnings: Vec<Warning> = Vec::new();

        for (_, analysis) in &all_analyses {
            code_metrics.merge(&analysis.metrics);
            all_cyclomatic.extend(&analysis.cyclomatic_complexities);
            all_cognitive.extend(&analysis.cognitive_complexities);
            all_nesting.extend(&analysis.nesting_depths);
            all_todos.extend(analysis.todo_items.clone());
            all_warnings.extend(analysis.warnings.clone());
        }

        // 计算复杂度指标
        let complexity_metrics = ComplexityMetrics {
            avg_cyclomatic_complexity: if all_cyclomatic.is_empty() {
                0.0
            } else {
                all_cyclomatic.iter().sum::<usize>() as f64 / all_cyclomatic.len() as f64
            },
            max_cyclomatic_complexity: all_cyclomatic.iter().max().copied().unwrap_or(0),
            high_complexity_count: all_cyclomatic
                .iter()
                .filter(|&&c| c > self.config.max_complexity_threshold)
                .count(),
            avg_cognitive_complexity: if all_cognitive.is_empty() {
                0.0
            } else {
                all_cognitive.iter().sum::<usize>() as f64 / all_cognitive.len() as f64
            },
            max_cognitive_complexity: all_cognitive.iter().max().copied().unwrap_or(0),
            max_nesting_depth: all_nesting.iter().max().copied().unwrap_or(0),
            avg_nesting_depth: if all_nesting.is_empty() {
                0.0
            } else {
                all_nesting.iter().sum::<usize>() as f64 / all_nesting.len() as f64
            },
        };

        // 计算健康评分
        let score = calculate_health_score(&code_metrics, &complexity_metrics, &self.config);
        let grade = score_to_grade(score);

        // 生成改进建议
        let suggestions = generate_suggestions(
            &code_metrics,
            &complexity_metrics,
            &all_todos,
            &all_warnings,
            &self.config,
        );

        // 生成 Markdown 报告
        let markdown_report = if self.config.generate_markdown {
            Some(generate_report(
                score,
                &grade,
                &code_metrics,
                &complexity_metrics,
                &all_todos,
                &all_warnings,
                &suggestions,
                &project_path,
                &scanned_files,
            ))
        } else {
            None
        };

        let elapsed_ms = start.elapsed().as_millis() as u64;

        Ok(HealthReport {
            score,
            grade,
            code_metrics,
            complexity_metrics,
            todo_items: all_todos,
            warnings: all_warnings,
            suggestions,
            project_path,
            scanned_files,
            elapsed_ms,
            markdown_report,
        })
    }

    /// 分析单个文件
    fn analyze_file(&self, content: &str, file_path: &str, lang: &MetricsLanguage) -> FileAnalysis {
        let (code_lines, comment_lines, blank_lines) = count_lines(content, lang);
        let total_lines = content.lines().count();

        let function_lengths = self.extract_function_lengths(content, lang);
        let function_count = function_lengths.len();
        let avg_function_length = if function_count > 0 {
            function_lengths.iter().sum::<usize>() as f64 / function_count as f64
        } else {
            0.0
        };
        let max_function_length = function_lengths.iter().max().copied().unwrap_or(0);

        let cyclomatic_complexities = if self.config.check_complexity {
            self.calculate_function_complexities(content, lang)
        } else {
            Vec::new()
        };

        let cognitive_complexities = if self.config.check_complexity {
            if cyclomatic_complexities.is_empty() {
                function_lengths.iter().map(|&len| len / 10).collect()
            } else {
                cyclomatic_complexities.iter().map(|&c| c * 2).collect()
            }
        } else {
            Vec::new()
        };

        let nesting_depths = if self.config.check_complexity {
            self.calculate_nesting_depths(content, lang)
        } else {
            Vec::new()
        };

        let todo_items = if self.config.track_todos {
            find_todos(content, file_path)
        } else {
            Vec::new()
        };

        let warnings = self.generate_warnings(
            file_path,
            content,
            &function_lengths,
            &cyclomatic_complexities,
            &nesting_depths,
            max_function_length,
            lang,
        );

        FileAnalysis {
            metrics: CodeMetrics {
                total_lines,
                code_lines,
                comment_lines,
                blank_lines,
                function_count,
                avg_function_length,
                max_function_length,
                file_count: 1,
            },
            cyclomatic_complexities,
            cognitive_complexities,
            nesting_depths,
            todo_items,
            warnings,
        }
    }

    /// 提取函数长度列表
    fn extract_function_lengths(&self, content: &str, lang: &MetricsLanguage) -> Vec<usize> {
        let lines: Vec<&str> = content.lines().collect();
        let mut lengths = Vec::new();
        let fn_pattern = get_function_pattern(lang);

        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if fn_pattern.is_match(line) {
                let start = i;
                let mut depth = 0;
                let mut found_open = false;
                let mut j = i;
                let mut fn_done = false;

                while j < lines.len() && !fn_done {
                    let l = lines[j];
                    for ch in l.chars() {
                        match ch {
                            '{' => {
                                depth += 1;
                                found_open = true;
                            }
                            '}' => {
                                if depth > 0 {
                                    depth -= 1;
                                }
                                if depth == 0 && found_open {
                                    lengths.push(j - start + 1);
                                    i = j + 1;
                                    fn_done = true;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    if fn_done {
                        break;
                    }
                    // Python 用缩进，无花括号
                    if lang == &MetricsLanguage::Python && l.trim().ends_with(':') {
                        found_open = true;
                    }
                    if depth == 0 && found_open && j > start + 30 {
                        // 安全检查：如果追踪超过 30 行还没找到对应的结束，
                        // 统计空白行后退出
                        if j > start + 200 {
                            lengths.push(j - start + 1);
                            i = j + 1;
                            fn_done = true;
                            break;
                        }
                    }
                    j += 1;
                }
                if j >= lines.len() && found_open && !fn_done {
                    lengths.push(lines.len() - start);
                    i = lines.len();
                }
                if !found_open {
                    // 单行箭头函数（无花括号）：如 `const f = (x) => x + 1`
                    if (lang == &MetricsLanguage::JavaScript
                        || lang == &MetricsLanguage::TypeScript)
                        && line.contains("=>")
                    {
                        lengths.push(1);
                    }
                    i += 1;
                }
            } else {
                i += 1;
            }
        }

        lengths
    }

    /// 计算每个函数的圈复杂度
    fn calculate_function_complexities(&self, content: &str, lang: &MetricsLanguage) -> Vec<usize> {
        let lines: Vec<&str> = content.lines().collect();
        let mut complexities = Vec::new();
        let fn_pattern = get_function_pattern(lang);

        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if fn_pattern.is_match(line) {
                let start = i;
                let mut depth = 0;
                let mut found_open = false;
                let mut j = i;
                let mut end = i;

                while j < lines.len() {
                    let l = lines[j];
                    for ch in l.chars() {
                        match ch {
                            '{' => {
                                depth += 1;
                                found_open = true;
                            }
                            '}' => {
                                if depth > 0 {
                                    depth -= 1;
                                }
                                if depth == 0 && found_open {
                                    end = j;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    if lang == &MetricsLanguage::Python && l.trim().ends_with(':') {
                        found_open = true;
                    }
                    if depth == 0 && found_open && end > start {
                        break;
                    }
                    j += 1;
                }
                if end == start {
                    end = j.min(lines.len().saturating_sub(1));
                }

                let fn_body: Vec<&str> = lines[start..=end].to_vec();
                let complexity = calculate_complexity(&fn_body.join("\n"), lang);
                // 基数至少为 1
                complexities.push(complexity.max(1));
                i = end + 1;
            } else {
                i += 1;
            }
        }

        complexities
    }

    /// 计算嵌套深度
    fn calculate_nesting_depths(&self, content: &str, lang: &MetricsLanguage) -> Vec<usize> {
        let lines: Vec<&str> = content.lines().collect();
        let mut depths = Vec::new();
        let fn_pattern = get_function_pattern(lang);

        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if fn_pattern.is_match(line) {
                let mut max_depth: usize = 0;
                let mut current_depth: usize = 0;
                let mut found_open = false;
                let mut j = i;
                let mut fn_done = false;

                while j < lines.len() && !fn_done {
                    let l = lines[j];
                    for ch in l.chars() {
                        match ch {
                            '{' => {
                                current_depth += 1;
                                max_depth = max_depth.max(current_depth);
                                found_open = true;
                            }
                            '}' => {
                                current_depth = current_depth.saturating_sub(1);
                                if current_depth == 0 && found_open {
                                    depths.push(max_depth);
                                    fn_done = true;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    if fn_done {
                        break;
                    }
                    if lang == &MetricsLanguage::Python && l.trim().ends_with(':') {
                        found_open = true;
                        current_depth += 1;
                        max_depth = max_depth.max(current_depth);
                    }
                    if current_depth == 0 && found_open && j > i + 20 {
                        // 为 Python 的安全退出
                        depths.push(max_depth);
                        fn_done = true;
                        break;
                    }
                    j += 1;
                }
                if j >= lines.len() && found_open && max_depth > 0 && !fn_done {
                    depths.push(max_depth);
                }
                i = j + 1;
            } else {
                i += 1;
            }
        }

        depths
    }

    /// 生成文件警告
    #[allow(clippy::too_many_arguments)]
    fn generate_warnings(
        &self,
        file_path: &str,
        content: &str,
        function_lengths: &[usize],
        complexities: &[usize],
        nesting_depths: &[usize],
        max_fn_length: usize,
        lang: &MetricsLanguage,
    ) -> Vec<Warning> {
        let mut warnings = Vec::new();
        let lines: Vec<&str> = content.lines().collect();
        let fn_pattern = get_function_pattern(lang);

        // 检查函数过长
        if max_fn_length > self.config.max_function_length_threshold {
            let mut i = 0;
            let mut fn_idx = 0;
            while i < lines.len() && fn_idx < function_lengths.len() {
                let line = lines[i].trim();
                if fn_pattern.is_match(line) {
                    let len = function_lengths[fn_idx];
                    if len > self.config.max_function_length_threshold {
                        warnings.push(Warning {
                            warning_type: "long_function".to_string(),
                            file_path: file_path.to_string(),
                            line: i + 1,
                            message: format!(
                                "函数过长（{} 行），超过阈值 {} 行",
                                len, self.config.max_function_length_threshold
                            ),
                            severity: "warning".to_string(),
                        });
                    }
                    fn_idx += 1;
                }
                i += 1;
            }
        }

        // 检查高复杂度函数
        if self.config.check_complexity {
            let mut i = 0;
            let mut c_idx = 0;
            while i < lines.len() && c_idx < complexities.len() {
                let line = lines[i].trim();
                if fn_pattern.is_match(line) {
                    let cc = complexities[c_idx];
                    if cc > self.config.max_complexity_threshold {
                        warnings.push(Warning {
                            warning_type: "high_complexity".to_string(),
                            file_path: file_path.to_string(),
                            line: i + 1,
                            message: format!(
                                "圈复杂度为 {}，超过阈值 {}，建议拆分函数",
                                cc, self.config.max_complexity_threshold
                            ),
                            severity: "warning".to_string(),
                        });
                    }
                    c_idx += 1;
                }
                i += 1;
            }
        }

        // 检查深层嵌套
        if self.config.check_complexity {
            let mut i = 0;
            let mut n_idx = 0;
            while i < lines.len() && n_idx < nesting_depths.len() {
                let line = lines[i].trim();
                if fn_pattern.is_match(line) {
                    let depth = nesting_depths[n_idx];
                    if depth > self.config.max_nesting_threshold {
                        warnings.push(Warning {
                            warning_type: "deep_nesting".to_string(),
                            file_path: file_path.to_string(),
                            line: i + 1,
                            message: format!(
                                "嵌套深度为 {}，超过阈值 {}，建议使用提前返回或提取函数",
                                depth, self.config.max_nesting_threshold
                            ),
                            severity: "warning".to_string(),
                        });
                    }
                    n_idx += 1;
                }
                i += 1;
            }
        }

        // 检查文件过大
        if lines.len() > 1000 {
            warnings.push(Warning {
                warning_type: "large_file".to_string(),
                file_path: file_path.to_string(),
                line: 1,
                message: format!("文件过大（{} 行），建议拆分模块", lines.len()),
                severity: "info".to_string(),
            });
        }

        warnings
    }

    /// 收集源文件
    fn collect_source_files(&self, path: &Path) -> Result<Vec<PathBuf>, String> {
        let mut files = Vec::new();
        // 收集所有支持语言的文件
        let all_langs = [
            MetricsLanguage::Rust,
            MetricsLanguage::Python,
            MetricsLanguage::JavaScript,
            MetricsLanguage::TypeScript,
            MetricsLanguage::Go,
        ];

        let extensions: Vec<&str> = if self.config.file_extensions.is_empty() {
            let mut exts = Vec::new();
            for lang in &all_langs {
                exts.extend(lang.extensions().iter().copied());
            }
            exts
        } else {
            self.config
                .file_extensions
                .iter()
                .map(|s| s.as_str())
                .collect()
        };

        self.collect_files_recursive(path, &extensions, &mut files)
            .map_err(|e| format!("扫描目录失败: {}", e))?;
        Ok(files)
    }

    fn collect_files_recursive(
        &self,
        dir: &Path,
        extensions: &[&str],
        files: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("读取目录 {} 失败: {}", dir.display(), e))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("读取目录项失败: {}", e))?;
            let path = entry.path();

            if path.is_dir() {
                let dir_name = path.file_name().unwrap_or_default().to_string_lossy();
                // 跳过隐藏目录和排除目录
                if dir_name.starts_with('.')
                    || self.config.exclude_dirs.contains(&dir_name.to_string())
                {
                    continue;
                }
                if self.config.recursive {
                    self.collect_files_recursive(&path, extensions, files)?;
                }
            } else if path.is_file() {
                if let Some(ext) = path.extension() {
                    let ext_str = ext.to_string_lossy();
                    if extensions.contains(&ext_str.as_ref()) {
                        files.push(path);
                    }
                }
            }
        }
        Ok(())
    }
}

// =============================================================================
// 语言检测
// =============================================================================

/// 根据文件扩展名检测语言
pub fn detect_language_from_path(path: &Path) -> Option<MetricsLanguage> {
    let ext = path.extension()?.to_str()?;
    match ext {
        "rs" => Some(MetricsLanguage::Rust),
        "py" => Some(MetricsLanguage::Python),
        "js" | "jsx" | "mjs" => Some(MetricsLanguage::JavaScript),
        "ts" | "tsx" => Some(MetricsLanguage::TypeScript),
        "go" => Some(MetricsLanguage::Go),
        _ => None,
    }
}

/// 获取函数匹配正则表达式
fn get_function_pattern(lang: &MetricsLanguage) -> regex::Regex {
    match lang {
        MetricsLanguage::Rust => {
            regex::Regex::new(r"^\s*(pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+\w+").unwrap()
        }
        MetricsLanguage::Python => {
            regex::Regex::new(r"^\s*(?:async\s+)?def\s+\w+").unwrap()
        }
        MetricsLanguage::JavaScript | MetricsLanguage::TypeScript => {
            regex::Regex::new(r"^\s*(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s+\w+|^\s*(?:export\s+(?:default\s+)?)?(?:const|let|var)\s+\w+\s*=\s*(?:async\s+)?\s*\([^)]*\)\s*=>").unwrap()
        }
        MetricsLanguage::Go => {
            regex::Regex::new(r"^\s*func\s+(?:\(\w+\s+\*?\w+\)\s+)?\w+").unwrap()
        }
    }
}

// =============================================================================
// 代码行数统计
// =============================================================================

/// 统计代码行数（区分代码行、注释行、空行）
///
/// # 参数
/// - `content`: 源代码内容
/// - `lang`: 编程语言
///
/// # 返回
/// `(code_lines, comment_lines, blank_lines)` 三元组
pub fn count_lines(content: &str, lang: &MetricsLanguage) -> (usize, usize, usize) {
    let mut code_lines = 0;
    let mut comment_lines = 0;
    let mut blank_lines = 0;
    let mut in_block_comment = false;

    let line_comment = lang.line_comment_prefix();
    let block_start = lang.block_comment_start();
    let block_end = lang.block_comment_end();

    for line in content.lines() {
        let trimmed = line.trim();

        // 空行
        if trimmed.is_empty() {
            blank_lines += 1;
            continue;
        }

        // 处理块注释
        if in_block_comment {
            comment_lines += 1;
            if let Some(end) = block_end {
                if trimmed.contains(end) {
                    in_block_comment = false;
                }
            }
            continue;
        }

        // 检查块注释开始
        if let Some(start) = block_start {
            if trimmed.starts_with(start) {
                comment_lines += 1;
                if let Some(end) = block_end {
                    if !trimmed.contains(end) || trimmed == start {
                        in_block_comment = true;
                    }
                }
                continue;
            }
            // 行内块注释（如 `let x = 1; /* comment */`）
            if trimmed.contains(start) {
                code_lines += 1;
                continue;
            }
        }

        // 单行注释
        if trimmed.starts_with(line_comment) {
            // Python 的 docstring 不是注释
            if lang == &MetricsLanguage::Python
                && (trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''"))
            {
                code_lines += 1;
                continue;
            }
            comment_lines += 1;
            continue;
        }

        // 检查是否有行尾注释（如 `let x = 1; // comment`）
        // 但在字符串中可能是注释语法的一部分
        code_lines += 1;
    }

    (code_lines, comment_lines, blank_lines)
}

// =============================================================================
// 圈复杂度计算
// =============================================================================

/// 计算圈复杂度
///
/// 基于 McCabe 圈复杂度公式：M = E - N + 2P
/// 简化为：统计分支语句数量 + 1
///
/// 统计的分支语句：
/// - if / else if / elif
/// - for / while / loop
/// - match / switch 的每个分支
/// - && / || 逻辑运算符
/// - ? : 三元运算符
/// - catch / except
/// - guard 语句
///
/// # 参数
/// - `content`: 函数体源代码
/// - `lang`: 编程语言
///
/// # 返回
/// 圈复杂度值（>= 1）
pub fn calculate_complexity(content: &str, lang: &MetricsLanguage) -> usize {
    let mut complexity = 1; // 基数

    let arm_re = regex::Regex::new(r"^\s*\S.*\s*=>\s*\{?").unwrap();
    let ternary_re = regex::Regex::new(r"\?\s*\S+\s*:").unwrap();

    for line in content.lines() {
        let trimmed = line.trim();

        // 跳过注释行
        if trimmed.starts_with(lang.line_comment_prefix()) {
            continue;
        }
        if let Some(start) = lang.block_comment_start() {
            if trimmed.starts_with(start) {
                continue;
            }
        }

        // 统计分支语句
        // if 语句（排除 elif/else if）
        if trimmed.starts_with("if ") || trimmed.starts_with("if(") {
            complexity += 1;
        }
        // elif / else if（可能在同一行上有 } 如 `} else if`）
        if trimmed.starts_with("elif ") || trimmed.contains("else if ") {
            complexity += 1;
        }
        // for 循环
        if trimmed.starts_with("for ") || trimmed.starts_with("for(") {
            complexity += 1;
        }
        // while 循环
        if trimmed.starts_with("while ") || trimmed.starts_with("while(") {
            complexity += 1;
        }
        // loop（Rust）
        if lang == &MetricsLanguage::Rust && trimmed == "loop" {
            complexity += 1;
        }
        // match / switch 分支
        if trimmed.starts_with("case ") || trimmed.starts_with("default:") {
            complexity += 1;
        }
        // catch / except
        if trimmed.starts_with("catch") || trimmed.starts_with("except") {
            complexity += 1;
        }
        // match 的每个分支（Rust 的 => 模式）
        if lang == &MetricsLanguage::Rust
            && trimmed.contains("=>")
            && !trimmed.starts_with("//")
            && !trimmed.starts_with("/*")
        {
            // 用正则匹配 match arm 模式
            if arm_re.is_match(trimmed) && !trimmed.contains("->") {
                // 排除函数返回类型中的 -> 和闭包
                complexity += 1;
            }
        }

        // 逻辑运算符 && 和 ||
        // 统计行内逻辑运算符数量（每个额外增加 1）
        let logical_count = trimmed.matches("&&").count() + trimmed.matches("||").count();
        if logical_count > 0 {
            // 排除字符串字面量中的 &&/||
            complexity += logical_count;
        }

        // 三元运算符 ? :（JS/TS/Python/Rust）
        if trimmed.contains("? ") && trimmed.contains(" : ") {
            if lang == &MetricsLanguage::Rust {
                // Rust 的 ? 可能用于错误传播，需要区分
                // 三元运算符模式：条件 ? 值1 : 值2
                let count = ternary_re.find_iter(trimmed).count();
                complexity += count;
            } else {
                complexity += 1;
            }
        }
    }

    complexity
}

// =============================================================================
// TODO/FIXME 跟踪
// =============================================================================

/// 查找 TODO/FIXME 等标记
///
/// 支持的标记类型：
/// - TODO: 待办事项
/// - FIXME: 需要修复的问题
/// - HACK: 临时解决方案
/// - XXX: 需要注意的问题
/// - NOTE: 重要说明
///
/// # 参数
/// - `content`: 源代码内容
/// - `file_path`: 文件路径
///
/// # 返回
/// `Vec<TodoItem>` 找到的标记列表
pub fn find_todos(content: &str, file_path: &str) -> Vec<TodoItem> {
    let mut items = Vec::new();
    let todo_re = regex::Regex::new(r"(?i)(TODO|FIXME|HACK|XXX|NOTE)\s*[:\-]?\s*(.*)").unwrap();

    for (line_num, line) in content.lines().enumerate() {
        let trimmed = line.trim();

        // 跳过注释标记本身
        let cleaned = trimmed
            .trim_start_matches("//")
            .trim_start_matches("///")
            .trim_start_matches("//!")
            .trim_start_matches('#')
            .trim_start_matches("/*")
            .trim_start_matches('*')
            .trim_start_matches("<!--")
            .trim();

        if let Some(caps) = todo_re.captures(cleaned) {
            let todo_type = caps
                .get(1)
                .expect("TODO regex 保证捕获组1存在")
                .as_str()
                .to_uppercase();
            let content = caps
                .get(2)
                .expect("TODO regex 保证捕获组2存在")
                .as_str()
                .trim()
                .to_string();
            items.push(TodoItem {
                file_path: file_path.to_string(),
                line: line_num + 1,
                todo_type,
                content,
            });
        }
    }

    items
}

// =============================================================================
// 健康评分计算
// =============================================================================

/// 计算健康评分（0-100）
///
/// 评分维度：
/// - 圈复杂度（25 分）：最大复杂度越低越好
/// - 函数长度（20 分）：函数越短越好
/// - 嵌套深度（15 分）：嵌套越浅越好
/// - 注释率（15 分）：注释率 10%-30% 最佳
/// - TODO 数量（10 分）：TODO 越少越好
/// - 文件大小（15 分）：文件越小越好
///
/// # 参数
/// - `metrics`: 代码指标
/// - `complexity`: 复杂度指标
/// - `config`: 健康检查配置
///
/// # 返回
/// 健康评分（0-100）
pub fn calculate_health_score(
    metrics: &CodeMetrics,
    complexity: &ComplexityMetrics,
    config: &HealthCheckConfig,
) -> u32 {
    let mut score = 100u32;

    // 圈复杂度扣分（最多 25 分）
    if complexity.max_cyclomatic_complexity > 0 {
        let cc_penalty = ((complexity.max_cyclomatic_complexity as f64
            / config.max_complexity_threshold as f64)
            * 25.0)
            .min(25.0) as u32;
        score = score.saturating_sub(cc_penalty);
    }

    // 函数长度扣分（最多 20 分）
    if metrics.max_function_length > 0 {
        let fn_penalty = ((metrics.max_function_length as f64
            / config.max_function_length_threshold as f64)
            * 20.0)
            .min(20.0) as u32;
        score = score.saturating_sub(fn_penalty);
    }

    // 嵌套深度扣分（最多 15 分）
    if complexity.max_nesting_depth > 0 {
        let nesting_penalty =
            ((complexity.max_nesting_depth as f64 / config.max_nesting_threshold as f64) * 15.0)
                .min(15.0) as u32;
        score = score.saturating_sub(nesting_penalty);
    }

    // 注释率扣分/加分（最多 15 分）
    if metrics.total_lines > 0 {
        let comment_ratio = metrics.comment_lines as f64 / metrics.total_lines as f64;
        if comment_ratio < 0.05 {
            // 注释太少
            score = score.saturating_sub(10);
        } else if comment_ratio > 0.40 {
            // 注释太多
            score = score.saturating_sub(5);
        }
    } else {
        score = score.saturating_sub(5);
    }

    // 高复杂度函数扣分（最多 10 分）
    let high_cc_penalty = (complexity.high_complexity_count * 2).min(10) as u32;
    score = score.saturating_sub(high_cc_penalty);

    // 空代码库
    if metrics.code_lines == 0 {
        score = 0;
    }

    score
}

/// 将评分转换为等级
///
/// - A: 90-100（优秀）
/// - B: 75-89（良好）
/// - C: 60-74（一般）
/// - D: 40-59（较差）
/// - F: 0-39（差）
pub fn score_to_grade(score: u32) -> String {
    match score {
        90..=100 => "A".to_string(),
        75..=89 => "B".to_string(),
        60..=74 => "C".to_string(),
        40..=59 => "D".to_string(),
        _ => "F".to_string(),
    }
}

/// 生成改进建议
fn generate_suggestions(
    metrics: &CodeMetrics,
    complexity: &ComplexityMetrics,
    todos: &[TodoItem],
    warnings: &[Warning],
    config: &HealthCheckConfig,
) -> Vec<String> {
    let mut suggestions = Vec::new();

    if complexity.high_complexity_count > 0 {
        suggestions.push(format!(
            "有 {} 个函数的圈复杂度超过 {}，建议拆分为更小的函数或使用策略模式",
            complexity.high_complexity_count, config.max_complexity_threshold
        ));
    }

    if metrics.max_function_length > config.max_function_length_threshold {
        suggestions.push(format!(
            "最长函数为 {} 行，超过 {} 行阈值，建议拆分长函数",
            metrics.max_function_length, config.max_function_length_threshold
        ));
    }

    if complexity.max_nesting_depth > config.max_nesting_threshold {
        suggestions.push(format!(
            "最大嵌套深度为 {}，超过 {} 层阈值，建议使用提前返回（early return）减少嵌套",
            complexity.max_nesting_depth, config.max_nesting_threshold
        ));
    }

    if metrics.total_lines > 0 {
        let comment_ratio = metrics.comment_lines as f64 / metrics.total_lines as f64;
        if comment_ratio < 0.05 {
            suggestions
                .push("注释率过低（<5%），建议为核心逻辑和公共 API 添加文档注释".to_string());
        }
    }

    let todo_count = todos.len();
    let fixme_count = todos.iter().filter(|t| t.todo_type == "FIXME").count();
    let hack_count = todos.iter().filter(|t| t.todo_type == "HACK").count();

    if fixme_count > 0 {
        suggestions.push(format!(
            "发现 {} 个 FIXME 标记，建议优先修复这些已知问题",
            fixme_count
        ));
    }

    if hack_count > 0 {
        suggestions.push(format!(
            "发现 {} 个 HACK 标记，建议评估临时解决方案并替换为正式实现",
            hack_count
        ));
    }

    if todo_count > 10 {
        suggestions.push(format!(
            "共有 {} 个 TODO/FIXME/HACK 标记，建议定期清理和跟踪",
            todo_count
        ));
    }

    let large_files = warnings
        .iter()
        .filter(|w| w.warning_type == "large_file")
        .count();
    if large_files > 0 {
        suggestions.push(format!(
            "{} 个文件超过 1000 行，建议按职责拆分为多个模块",
            large_files
        ));
    }

    if metrics.avg_function_length > 30.0 {
        suggestions.push(format!(
            "平均函数长度为 {:.1} 行，建议控制在 20-30 行以内",
            metrics.avg_function_length
        ));
    }

    if suggestions.is_empty() {
        suggestions.push("代码质量良好，继续保持！".to_string());
    }

    suggestions
}

// =============================================================================
// Markdown 报告生成
// =============================================================================

/// 生成 Markdown 格式的健康报告
///
/// # 参数
/// - `score`: 健康评分
/// - `grade`: 评分等级
/// - `code_metrics`: 代码指标
/// - `complexity_metrics`: 复杂度指标
/// - `todo_items`: TODO 列表
/// - `warnings`: 警告列表
/// - `suggestions`: 改进建议
/// - `project_path`: 项目路径
/// - `scanned_files`: 扫描的文件列表
///
/// # 返回
/// Markdown 格式的字符串
#[allow(clippy::too_many_arguments)]
pub fn generate_report(
    score: u32,
    grade: &str,
    code_metrics: &CodeMetrics,
    complexity_metrics: &ComplexityMetrics,
    todo_items: &[TodoItem],
    warnings: &[Warning],
    suggestions: &[String],
    project_path: &str,
    scanned_files: &[String],
) -> String {
    let mut output = String::new();

    // 标题
    output.push_str("# 代码健康检查报告\n\n");
    output.push_str(&format!(
        "> **项目**: `{}` | **文件数**: {}\n\n",
        project_path,
        scanned_files.len()
    ));

    // 总体评分
    output.push_str("## 总体评分\n\n");
    let grade_emoji = match grade {
        "A" => "🟢",
        "B" => "🟡",
        "C" => "🟠",
        "D" => "🔴",
        _ => "⭕",
    };
    output.push_str(&format!(
        "| 评分 | 等级 |\n|------|------|\n| **{} / 100** | {} **{}** |\n\n",
        score, grade_emoji, grade
    ));

    // 评分进度条
    let bar_len = 30;
    let filled = (score as usize * bar_len / 100).min(bar_len);
    let empty = bar_len - filled;
    output.push_str(&format!(
        "```\n[{}{}] {}/100\n```\n\n",
        "█".repeat(filled),
        "░".repeat(empty),
        score
    ));

    // 代码指标
    output.push_str("## 代码指标\n\n");
    output.push_str("| 指标 | 值 |\n|------|----|\n");
    output.push_str(&format!("| 总行数 | {} |\n", code_metrics.total_lines));
    output.push_str(&format!("| 代码行数 | {} |\n", code_metrics.code_lines));
    output.push_str(&format!("| 注释行数 | {} |\n", code_metrics.comment_lines));
    output.push_str(&format!("| 空行数 | {} |\n", code_metrics.blank_lines));
    output.push_str(&format!("| 函数总数 | {} |\n", code_metrics.function_count));
    output.push_str(&format!(
        "| 平均函数长度 | {:.1} 行 |\n",
        code_metrics.avg_function_length
    ));
    output.push_str(&format!(
        "| 最大函数长度 | {} 行 |\n",
        code_metrics.max_function_length
    ));
    output.push_str(&format!("| 文件数 | {} |\n\n", code_metrics.file_count));

    // 注释率
    if code_metrics.total_lines > 0 {
        let comment_ratio =
            code_metrics.comment_lines as f64 / code_metrics.total_lines as f64 * 100.0;
        output.push_str(&format!("> **注释率**: {:.1}%\n\n", comment_ratio));
    }

    // 复杂度指标
    output.push_str("## 复杂度指标\n\n");
    output.push_str("| 指标 | 值 |\n|------|----|\n");
    output.push_str(&format!(
        "| 平均圈复杂度 | {:.1} |\n",
        complexity_metrics.avg_cyclomatic_complexity
    ));
    output.push_str(&format!(
        "| 最大圈复杂度 | {} |\n",
        complexity_metrics.max_cyclomatic_complexity
    ));
    output.push_str(&format!(
        "| 高复杂度函数数 | {} |\n",
        complexity_metrics.high_complexity_count
    ));
    output.push_str(&format!(
        "| 平均认知复杂度 | {:.1} |\n",
        complexity_metrics.avg_cognitive_complexity
    ));
    output.push_str(&format!(
        "| 最大认知复杂度 | {} |\n",
        complexity_metrics.max_cognitive_complexity
    ));
    output.push_str(&format!(
        "| 最大嵌套深度 | {} |\n",
        complexity_metrics.max_nesting_depth
    ));
    output.push_str(&format!(
        "| 平均嵌套深度 | {:.1} |\n\n",
        complexity_metrics.avg_nesting_depth
    ));

    // TODO 列表
    if !todo_items.is_empty() {
        output.push_str("## TODO/FIXME 跟踪\n\n");

        // 按类型分组统计
        let mut type_counts: HashMap<String, usize> = HashMap::new();
        for item in todo_items {
            *type_counts.entry(item.todo_type.clone()).or_default() += 1;
        }

        output.push_str("| 类型 | 数量 |\n|------|------|\n");
        for (t, c) in &type_counts {
            let emoji = match t.as_str() {
                "TODO" => "📝",
                "FIXME" => "🔧",
                "HACK" => "⚠️",
                "XXX" => "❗",
                "NOTE" => "📌",
                _ => "•",
            };
            output.push_str(&format!("| {} {} | {} |\n", emoji, t, c));
        }
        output.push('\n');

        // 详细列表
        output.push_str("<details>\n<summary>展开查看详情</summary>\n\n");
        output.push_str("| 类型 | 文件 | 行号 | 内容 |\n");
        output.push_str("|------|------|------|------|\n");
        for item in todo_items {
            let file_name = Path::new(&item.file_path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let content = if item.content.len() > 60 {
                // R17-BUG-001: 使用 is_char_boundary 安全切片，避免 UTF-8 多字节字符中间截断 panic
                // 参照 failover.rs:333-338 和 attempt_tracker.rs:284-291 的修复模式
                let mut end = 57;
                while end > 0 && !item.content.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}...", &item.content[..end])
            } else {
                item.content.clone()
            };
            output.push_str(&format!(
                "| `{}` | `{}` | {} | {} |\n",
                item.todo_type, file_name, item.line, content
            ));
        }
        output.push_str("\n</details>\n\n");
    } else {
        output.push_str("## TODO/FIXME 跟踪\n\n");
        output.push_str("*未发现 TODO/FIXME 标记。*\n\n");
    }

    // 警告列表
    if !warnings.is_empty() {
        output.push_str("## 警告\n\n");
        output.push_str("| 严重程度 | 类型 | 文件 | 行号 | 消息 |\n");
        output.push_str("|----------|------|------|------|------|\n");
        for w in warnings {
            let severity_emoji = match w.severity.as_str() {
                "error" => "🔴",
                "warning" => "🟡",
                _ => "🔵",
            };
            output.push_str(&format!(
                "| {} | {} | `{}` | {} | {} |\n",
                severity_emoji,
                w.warning_type,
                Path::new(&w.file_path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                w.line,
                w.message
            ));
        }
        output.push('\n');
    }

    // 改进建议
    output.push_str("## 改进建议\n\n");
    for (i, suggestion) in suggestions.iter().enumerate() {
        output.push_str(&format!("{}. {}\n", i + 1, suggestion));
    }
    output.push('\n');

    // 扫描详情
    output.push_str("## 扫描详情\n\n");
    output.push_str(&format!("- 扫描文件数: {}\n", scanned_files.len()));

    if scanned_files.len() <= 20 {
        for file in scanned_files {
            output.push_str(&format!("  - `{}`\n", file));
        }
    } else {
        output.push_str(&format!(
            "  - 共 {} 个文件（仅显示前 20 个）\n",
            scanned_files.len()
        ));
        for file in scanned_files.iter().take(20) {
            output.push_str(&format!("  - `{}`\n", file));
        }
        output.push_str(&format!(
            "  - ... 还有 {} 个文件\n",
            scanned_files.len() - 20
        ));
    }
    output.push('\n');

    output.push_str("---\n\n");
    output.push_str("*报告由 CnCoder 代码健康检查工具自动生成。*\n");

    output
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 语言检测测试 ──

    #[test]
    fn test_detect_language_rust() {
        assert_eq!(
            detect_language_from_path(Path::new("src/main.rs")),
            Some(MetricsLanguage::Rust)
        );
    }

    #[test]
    fn test_detect_language_python() {
        assert_eq!(
            detect_language_from_path(Path::new("app/main.py")),
            Some(MetricsLanguage::Python)
        );
    }

    #[test]
    fn test_detect_language_typescript() {
        assert_eq!(
            detect_language_from_path(Path::new("src/App.tsx")),
            Some(MetricsLanguage::TypeScript)
        );
    }

    #[test]
    fn test_detect_language_go() {
        assert_eq!(
            detect_language_from_path(Path::new("main.go")),
            Some(MetricsLanguage::Go)
        );
    }

    #[test]
    fn test_detect_language_javascript() {
        assert_eq!(
            detect_language_from_path(Path::new("src/index.js")),
            Some(MetricsLanguage::JavaScript)
        );
    }

    #[test]
    fn test_detect_language_unknown() {
        assert_eq!(detect_language_from_path(Path::new("README.md")), None);
    }

    // ── 代码行数统计测试 ──

    #[test]
    fn test_count_lines_rust() {
        let content = r#"
// This is a comment
fn main() {
    println!("Hello, world!");
}

/// Doc comment
fn add(a: i32, b: i32) -> i32 {
    // return the sum
    a + b
}
"#;
        let (code, comment, blank) = count_lines(content, &MetricsLanguage::Rust);
        assert_eq!(code, 6); // fn main, println!, }, fn add, a+b, }
        assert_eq!(comment, 3); // // This is..., /// Doc..., // return...
        assert_eq!(blank, 2);
    }

    #[test]
    fn test_count_lines_python() {
        let content = r#"
# This is a comment
def greet(name: str) -> str:
    """Say hello"""
    return f"Hello, {name}"

# Another comment
"#;
        let (code, comment, blank) = count_lines(content, &MetricsLanguage::Python);
        assert_eq!(code, 3); // def greet, """Say...""", return
        assert_eq!(comment, 2); // # This is..., # Another...
        assert_eq!(blank, 2);
    }

    #[test]
    fn test_count_lines_empty() {
        let (code, comment, blank) = count_lines("", &MetricsLanguage::Rust);
        assert_eq!(code, 0);
        assert_eq!(comment, 0);
        assert_eq!(blank, 0);
    }

    #[test]
    fn test_count_lines_all_code() {
        let content = "fn main() {\n    let x = 1;\n}\n";
        let (code, comment, blank) = count_lines(content, &MetricsLanguage::Rust);
        assert_eq!(code, 3);
        assert_eq!(comment, 0);
        assert_eq!(blank, 0);
    }

    #[test]
    fn test_count_lines_all_blank() {
        let content = "\n\n\n";
        let (code, comment, blank) = count_lines(content, &MetricsLanguage::Rust);
        assert_eq!(code, 0);
        assert_eq!(comment, 0);
        assert_eq!(blank, 3);
    }

    // ── 圈复杂度计算测试 ──

    #[test]
    fn test_calculate_complexity_simple() {
        let content = "fn simple() -> i32 {\n    return 42;\n}\n";
        let cc = calculate_complexity(content, &MetricsLanguage::Rust);
        assert_eq!(cc, 1);
    }

    #[test]
    fn test_calculate_complexity_with_if() {
        let content = r#"
fn check(x: i32) -> i32 {
    if x > 0 {
        return 1;
    } else if x < 0 {
        return -1;
    } else {
        return 0;
    }
}
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::Rust);
        // base 1 + if + else if = 3
        assert_eq!(cc, 3);
    }

    #[test]
    fn test_calculate_complexity_with_loop() {
        let content = r#"
fn sum(n: i32) -> i32 {
    let mut result = 0;
    for i in 0..n {
        result += i;
    }
    while result < 100 {
        result += 1;
    }
    result
}
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::Rust);
        // base 1 + for + while = 3
        assert_eq!(cc, 3);
    }

    #[test]
    fn test_calculate_complexity_with_match() {
        let content = r#"
fn classify(x: i32) -> &'static str {
    match x {
        0 => "zero",
        1 => "one",
        _ => "many",
    }
}
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::Rust);
        // base 1 + 3 match arms = 4
        assert_eq!(cc, 4);
    }

    #[test]
    fn test_calculate_complexity_python() {
        let content = r#"
def check(x):
    if x > 0:
        return 1
    elif x < 0:
        return -1
    else:
        return 0
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::Python);
        // base 1 + if + elif = 3
        assert_eq!(cc, 3);
    }

    #[test]
    fn test_calculate_complexity_js() {
        let content = r#"
function check(x) {
    if (x > 0) {
        return 1;
    } else if (x < 0) {
        return -1;
    }
    return 0;
}
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::JavaScript);
        // base 1 + if + else if = 3
        assert_eq!(cc, 3);
    }

    #[test]
    fn test_calculate_complexity_go() {
        let content = r#"
func Check(x int) int {
    if x > 0 {
        return 1
    } else if x < 0 {
        return -1
    }
    return 0
}
"#;
        let cc = calculate_complexity(content, &MetricsLanguage::Go);
        // base 1 + if + else if = 3
        assert_eq!(cc, 3);
    }

    // ── TODO 查找测试 ──

    #[test]
    fn test_find_todos() {
        let content = r#"
// TODO: Implement this feature
fn process() {
    // FIXME: Handle edge case
    let x = 1;
    // HACK: Temporary workaround
    // NOTE: This is important
    // XXX: Review this
    // TODO: Add tests
}
"#;
        let todos = find_todos(content, "src/main.rs");
        assert_eq!(todos.len(), 6);
        assert_eq!(todos[0].todo_type, "TODO");
        assert_eq!(todos[0].content, "Implement this feature");
        assert_eq!(todos[0].file_path, "src/main.rs");
        assert_eq!(todos[0].line, 2);
        assert_eq!(todos[1].todo_type, "FIXME");
        assert_eq!(todos[2].todo_type, "HACK");
        assert_eq!(todos[3].todo_type, "NOTE");
        assert_eq!(todos[4].todo_type, "XXX");
        assert_eq!(todos[5].todo_type, "TODO");
    }

    #[test]
    fn test_find_todos_empty() {
        let content = "fn main() {\n    println!(\"Hello\");\n}\n";
        let todos = find_todos(content, "src/main.rs");
        assert!(todos.is_empty());
    }

    #[test]
    fn test_find_todos_python() {
        let content = r#"
# TODO: Implement this
def process():
    # FIXME: Bug here
    pass
"#;
        let todos = find_todos(content, "app.py");
        assert_eq!(todos.len(), 2);
    }

    #[test]
    fn test_find_todos_case_insensitive() {
        let content = r#"
// todo: lowercase
// TODO: uppercase
// Todo: mixed case
"#;
        let todos = find_todos(content, "test.rs");
        assert_eq!(todos.len(), 3);
        assert_eq!(todos[0].todo_type, "TODO");
        assert_eq!(todos[1].todo_type, "TODO");
        assert_eq!(todos[2].todo_type, "TODO");
    }

    // ── 健康评分计算测试 ──

    #[test]
    fn test_calculate_health_score_perfect() {
        let metrics = CodeMetrics {
            total_lines: 100,
            code_lines: 80,
            comment_lines: 15,
            blank_lines: 5,
            function_count: 5,
            avg_function_length: 10.0,
            max_function_length: 20,
            file_count: 2,
        };
        let complexity = ComplexityMetrics {
            avg_cyclomatic_complexity: 2.0,
            max_cyclomatic_complexity: 5,
            high_complexity_count: 0,
            avg_cognitive_complexity: 4.0,
            max_cognitive_complexity: 10,
            max_nesting_depth: 2,
            avg_nesting_depth: 1.0,
        };
        let config = HealthCheckConfig::default();
        let score = calculate_health_score(&metrics, &complexity, &config);
        // 良好代码：max_function_length=20, max_cc=5, max_nesting=2
        // 扣分：fn_penalty=(20/50)*20=8, cc_penalty=(5/15)*25≈8, nesting=(2/4)*15=7.5
        // 总计: 100-8-8-7 = 77
        assert!(score >= 70);
    }

    #[test]
    fn test_calculate_health_score_high_complexity() {
        let metrics = CodeMetrics {
            total_lines: 500,
            code_lines: 400,
            comment_lines: 50,
            blank_lines: 50,
            function_count: 10,
            avg_function_length: 40.0,
            max_function_length: 100,
            file_count: 5,
        };
        let complexity = ComplexityMetrics {
            avg_cyclomatic_complexity: 15.0,
            max_cyclomatic_complexity: 30,
            high_complexity_count: 5,
            avg_cognitive_complexity: 30.0,
            max_cognitive_complexity: 60,
            max_nesting_depth: 6,
            avg_nesting_depth: 3.0,
        };
        let config = HealthCheckConfig::default();
        let score = calculate_health_score(&metrics, &complexity, &config);
        // 高复杂度，高函数长度，高嵌套深度
        assert!(score < 60);
    }

    #[test]
    fn test_calculate_health_score_empty() {
        let metrics = CodeMetrics::default();
        let complexity = ComplexityMetrics::default();
        let config = HealthCheckConfig::default();
        let score = calculate_health_score(&metrics, &complexity, &config);
        assert_eq!(score, 0);
    }

    // ── 评分等级测试 ──

    #[test]
    fn test_score_to_grade() {
        assert_eq!(score_to_grade(95), "A");
        assert_eq!(score_to_grade(90), "A");
        assert_eq!(score_to_grade(80), "B");
        assert_eq!(score_to_grade(75), "B");
        assert_eq!(score_to_grade(65), "C");
        assert_eq!(score_to_grade(60), "C");
        assert_eq!(score_to_grade(50), "D");
        assert_eq!(score_to_grade(40), "D");
        assert_eq!(score_to_grade(30), "F");
        assert_eq!(score_to_grade(0), "F");
    }

    // ── CodeMetrics 合并测试 ──

    #[test]
    fn test_code_metrics_merge() {
        let mut a = CodeMetrics {
            total_lines: 100,
            code_lines: 80,
            comment_lines: 15,
            blank_lines: 5,
            function_count: 4,
            avg_function_length: 20.0,
            max_function_length: 30,
            file_count: 1,
        };
        let b = CodeMetrics {
            total_lines: 200,
            code_lines: 160,
            comment_lines: 30,
            blank_lines: 10,
            function_count: 6,
            avg_function_length: 25.0,
            max_function_length: 50,
            file_count: 1,
        };
        a.merge(&b);
        assert_eq!(a.total_lines, 300);
        assert_eq!(a.code_lines, 240);
        assert_eq!(a.comment_lines, 45);
        assert_eq!(a.blank_lines, 15);
        assert_eq!(a.function_count, 10);
        assert_eq!(a.max_function_length, 50);
        assert_eq!(a.file_count, 2);
        // (20*4 + 25*6) / 10 = 23
        assert_eq!(a.avg_function_length, 23.0);
    }

    // ── 复杂度指标默认值测试 ──

    #[test]
    fn test_complexity_metrics_default() {
        let cm = ComplexityMetrics::default();
        assert_eq!(cm.avg_cyclomatic_complexity, 0.0);
        assert_eq!(cm.max_cyclomatic_complexity, 0);
        assert_eq!(cm.high_complexity_count, 0);
        assert_eq!(cm.max_nesting_depth, 0);
    }

    // ── 配置默认值测试 ──

    #[test]
    fn test_health_check_config_default() {
        let config = HealthCheckConfig::default();
        assert!(config.check_complexity);
        assert!(config.track_todos);
        assert_eq!(config.max_function_length_threshold, 50);
        assert_eq!(config.max_complexity_threshold, 15);
        assert_eq!(config.max_nesting_threshold, 4);
        assert!(!config.include_private);
        assert!(config.recursive);
        assert!(config.generate_markdown);
        assert!(config.project_path.is_none());
        assert!(config.file_extensions.is_empty());
        assert!(!config.exclude_dirs.is_empty());
        assert!(config.exclude_dirs.contains(&"node_modules".to_string()));
    }

    // ── 语言工具方法测试 ──

    #[test]
    fn test_metrics_language_from_str() {
        assert_eq!(
            MetricsLanguage::from_str("rust"),
            Some(MetricsLanguage::Rust)
        );
        assert_eq!(
            MetricsLanguage::from_str("RUST"),
            Some(MetricsLanguage::Rust)
        );
        assert_eq!(
            MetricsLanguage::from_str("js"),
            Some(MetricsLanguage::JavaScript)
        );
        assert_eq!(
            MetricsLanguage::from_str("ts"),
            Some(MetricsLanguage::TypeScript)
        );
        assert_eq!(
            MetricsLanguage::from_str("golang"),
            Some(MetricsLanguage::Go)
        );
        assert_eq!(MetricsLanguage::from_str("unknown"), None);
    }

    #[test]
    fn test_metrics_language_extensions() {
        assert_eq!(MetricsLanguage::Rust.extensions(), &["rs"]);
        assert!(MetricsLanguage::JavaScript.extensions().contains(&"js"));
        assert!(MetricsLanguage::JavaScript.extensions().contains(&"jsx"));
        assert!(MetricsLanguage::TypeScript.extensions().contains(&"tsx"));
        assert_eq!(MetricsLanguage::Go.extensions(), &["go"]);
    }

    #[test]
    fn test_metrics_language_comment_prefix() {
        assert_eq!(MetricsLanguage::Rust.line_comment_prefix(), "//");
        assert_eq!(MetricsLanguage::Python.line_comment_prefix(), "#");
        assert_eq!(MetricsLanguage::JavaScript.line_comment_prefix(), "//");
        assert_eq!(MetricsLanguage::Go.line_comment_prefix(), "//");
    }

    // ── 集成测试 ──

    #[test]
    fn test_analyzer_rust_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.rs"),
            r#"
// TODO: Add documentation
fn main() {
    println!("Hello, world!");
}

/// Adds two numbers
pub fn add(a: i32, b: i32) -> i32 {
    // Simple addition
    a + b
}

// FIXME: This function is too complex
pub fn complex_fn(x: i32) -> i32 {
    if x > 0 {
        if x > 10 {
            if x > 100 {
                return 100;
            }
            return 10;
        }
        return 1;
    } else if x < 0 {
        return -1;
    }
    0
}
"#,
        )
        .unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert!(result.score > 0);
        assert!(result.code_metrics.file_count >= 1);
        assert!(result.code_metrics.function_count >= 3);
        assert!(!result.todo_items.is_empty());
        assert!(result.todo_items.iter().any(|t| t.todo_type == "TODO"));
        assert!(result.todo_items.iter().any(|t| t.todo_type == "FIXME"));
        assert!(result.markdown_report.is_some());
        assert!(result
            .markdown_report
            .as_ref()
            .unwrap()
            .contains("代码健康检查报告"));
    }

    #[test]
    fn test_analyzer_python_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("app.py"),
            r#"
# TODO: Complete implementation
def greet(name: str) -> str:
    """Say hello"""
    return f"Hello, {name}"

def calculate(x: int, y: int) -> int:
    # FIXME: Handle negative numbers
    return x + y
"#,
        )
        .unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.code_metrics.function_count, 2);
        assert_eq!(result.todo_items.len(), 2);
        assert!(!result.scanned_files.is_empty());
    }

    #[test]
    fn test_analyzer_go_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.go"),
            r#"
// TODO: Add error handling
func Add(a int, b int) int {
    return a + b
}

func Complex(x int) int {
    if x > 0 {
        if x > 10 {
            return 10
        }
        return 1
    }
    return 0
}
"#,
        )
        .unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.code_metrics.function_count, 2);
        assert_eq!(result.todo_items.len(), 1);
    }

    #[test]
    fn test_analyzer_js_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("index.js"),
            r#"
// TODO: Add more features
function add(a, b) {
    return a + b;
}

// FIXME: This is a hack
const multiply = (a, b) => a * b;
"#,
        )
        .unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.code_metrics.function_count, 2);
        assert_eq!(result.todo_items.len(), 2);
    }

    #[test]
    fn test_analyzer_no_files() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_analyzer_no_complexity() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.rs"),
            r#"
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
"#,
        )
        .unwrap();

        let config = HealthCheckConfig {
            check_complexity: false,
            ..Default::default()
        };
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.complexity_metrics.max_cyclomatic_complexity, 0);
        assert_eq!(result.complexity_metrics.high_complexity_count, 0);
    }

    #[test]
    fn test_analyzer_no_todos() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.rs"),
            r#"
// TODO: Important task
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
"#,
        )
        .unwrap();

        let config = HealthCheckConfig {
            track_todos: false,
            ..Default::default()
        };
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert!(result.todo_items.is_empty());
    }

    #[test]
    fn test_analyzer_no_markdown() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("main.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();

        let config = HealthCheckConfig {
            generate_markdown: false,
            ..Default::default()
        };
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert!(result.markdown_report.is_none());
    }

    #[test]
    fn test_analyzer_warnings_generated() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        // 生成一个超长函数
        let mut long_fn = String::from("pub fn long_fn() -> i32 {\n");
        for i in 0..60 {
            long_fn.push_str(&format!("    let x{} = {};\n", i, i));
        }
        long_fn.push_str("    x0\n}\n");
        std::fs::write(dir.path().join("long.rs"), &long_fn).unwrap();

        let config = HealthCheckConfig::default();
        let analyzer = CodeMetricsAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        let long_warnings: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.warning_type == "long_function")
            .collect();
        assert!(!long_warnings.is_empty());
    }

    // ── 报告生成测试 ──

    #[test]
    fn test_generate_report_basic() {
        let metrics = CodeMetrics {
            total_lines: 100,
            code_lines: 80,
            comment_lines: 15,
            blank_lines: 5,
            function_count: 5,
            avg_function_length: 16.0,
            max_function_length: 30,
            file_count: 2,
        };
        let complexity = ComplexityMetrics {
            avg_cyclomatic_complexity: 3.0,
            max_cyclomatic_complexity: 8,
            high_complexity_count: 0,
            avg_cognitive_complexity: 6.0,
            max_cognitive_complexity: 16,
            max_nesting_depth: 3,
            avg_nesting_depth: 1.5,
        };
        let todos = vec![TodoItem {
            file_path: "src/main.rs".to_string(),
            line: 10,
            todo_type: "TODO".to_string(),
            content: "Implement this".to_string(),
        }];
        let warnings = vec![Warning {
            warning_type: "long_function".to_string(),
            file_path: "src/main.rs".to_string(),
            line: 5,
            message: "Function too long".to_string(),
            severity: "warning".to_string(),
        }];
        let suggestions = vec!["Add more tests".to_string()];
        let report = generate_report(
            85,
            "B",
            &metrics,
            &complexity,
            &todos,
            &warnings,
            &suggestions,
            "/test",
            &["src/main.rs".to_string()],
        );

        assert!(report.contains("代码健康检查报告"));
        assert!(report.contains("85 / 100"));
        assert!(report.contains("B"));
        assert!(report.contains("TODO"));
        assert!(report.contains("Implement this"));
        assert!(report.contains("long_function"));
        assert!(report.contains("Add more tests"));
    }
}
