//! # 代码生成后验证
//!
//! 对 Agent 生成的代码进行编译验证、静态分析和测试运行，
//! 确保生成的代码质量，减少人工审查负担。
//!
//! 代码验证理念，提供：
//! - 多语言编译验证（Rust, Python, JS/TS, Go, Java）
//! - 语法检查与静态分析
//! - 测试运行验证
//! - 验证报告生成

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, info, warn};

use crate::error::{CoreError, CoreResult};

/// 创建子进程命令，Windows 下附加 CREATE_NO_WINDOW 避免闪现控制台窗口。
/// npm 系命令经 [`sinocode_tools::process_tree::resolve_program`] 解析到 `.cmd`
/// （`CreateProcess` 不会按 PATHEXT 解析，直接 spawn `npx` 会找不到文件）。
fn command_no_window(program: &str) -> Command {
    // Windows 分支需要 mut 以便调用 creation_flags；Unix 上该绑定不可变。
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut cmd = Command::new(sinocode_tools::process_tree::resolve_program(program));
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

// =============================================================================
// 类型定义
// =============================================================================

/// 验证结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationResult {
    /// 是否通过
    pub passed: bool,
    /// 语言
    pub language: String,
    /// 编译错误列表
    pub compile_errors: Vec<CompileError>,
    /// 编译警告列表
    pub compile_warnings: Vec<CompileWarning>,
    /// 测试结果
    pub test_results: Option<TestRunResult>,
    /// Lint 结果
    pub lint_results: Vec<LintIssue>,
    /// 总耗时（毫秒）
    pub duration_ms: u64,
    /// 验证摘要
    pub summary: String,
}

/// 编译错误
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileError {
    /// 文件路径
    pub file: String,
    /// 行号
    pub line: Option<u32>,
    /// 列号
    pub column: Option<u32>,
    /// 错误信息
    pub message: String,
    /// 错误代码
    pub code: Option<String>,
    /// 建议修复
    pub suggestion: Option<String>,
}

/// 编译警告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileWarning {
    /// 文件路径
    pub file: String,
    /// 行号
    pub line: Option<u32>,
    /// 警告信息
    pub message: String,
    /// 警告代码
    pub code: Option<String>,
}

/// 测试运行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRunResult {
    /// 总测试数
    pub total: usize,
    /// 通过数
    pub passed: usize,
    /// 失败数
    pub failed: usize,
    /// 跳过数
    pub skipped: usize,
    /// 失败测试详情
    pub failures: Vec<TestFailure>,
    /// 耗时（毫秒）
    pub duration_ms: u64,
}

/// 测试失败
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestFailure {
    /// 测试名称
    pub name: String,
    /// 失败信息
    pub message: String,
    /// 文件位置
    pub location: Option<String>,
}

/// Lint 问题
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintIssue {
    /// 文件路径
    pub file: String,
    /// 行号
    pub line: Option<u32>,
    /// 严重程度
    pub severity: LintSeverity,
    /// 问题描述
    pub message: String,
    /// 规则名称
    pub rule: Option<String>,
}

/// Lint 严重程度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

/// 验证配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationConfig {
    /// 是否运行编译检查
    pub compile_check: bool,
    /// 是否运行测试
    pub run_tests: bool,
    /// 是否运行 Lint
    pub run_lint: bool,
    /// 是否在首次错误时停止
    pub fail_fast: bool,
    /// 超时时间（秒）
    pub timeout_secs: u64,
    /// 额外编译参数
    pub extra_compile_args: Vec<String>,
    /// 额外测试参数
    pub extra_test_args: Vec<String>,
    /// 额外 Lint 参数
    pub extra_lint_args: Vec<String>,
}

impl Default for ValidationConfig {
    fn default() -> Self {
        Self {
            compile_check: true,
            run_tests: true,
            run_lint: false,
            fail_fast: false,
            timeout_secs: 120,
            extra_compile_args: vec![],
            extra_test_args: vec![],
            extra_lint_args: vec![],
        }
    }
}

// =============================================================================
// 代码验证器
// =============================================================================

/// 代码验证器
///
/// 对 Agent 生成的代码进行多维度验证，确保代码质量。
pub struct CodeValidator {
    /// 配置
    config: ValidationConfig,
    /// 项目根目录
    project_root: PathBuf,
}

impl CodeValidator {
    /// 创建验证器
    pub fn new(project_root: PathBuf, config: ValidationConfig) -> Self {
        Self {
            config,
            project_root,
        }
    }

    /// 验证代码文件
    ///
    /// 根据文件扩展名自动检测语言并执行相应验证。
    pub fn validate_file(&self, file_path: &Path) -> CoreResult<ValidationResult> {
        let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let language = Self::detect_language(ext);

        let start = std::time::Instant::now();
        let mut result = ValidationResult {
            passed: true,
            language: language.to_string(),
            compile_errors: vec![],
            compile_warnings: vec![],
            test_results: None,
            lint_results: vec![],
            duration_ms: 0,
            summary: String::new(),
        };

        // 编译检查
        if self.config.compile_check {
            match self.run_compile_check(file_path, language) {
                Ok((errors, warnings)) => {
                    if !errors.is_empty() {
                        result.passed = false;
                    }
                    result.compile_errors = errors;
                    result.compile_warnings = warnings;
                    if self.config.fail_fast && !result.passed {
                        result.duration_ms = start.elapsed().as_millis() as u64;
                        result.summary = "编译检查失败".to_string();
                        return Ok(result);
                    }
                }
                Err(e) => {
                    warn!("编译检查执行失败: {}", e);
                    // R13-CODEVAL-001 修复：原实现仅在 fail_fast 时置 passed=false；
                    // 非 fail_fast 下失败被记录进 compile_errors 但 passed 保持 true，
                    // 若后续 tests/lint 通过，summary 会误报"所有验证通过"。
                    // 编译执行失败是致命错误，无论 fail_fast 与否都须置失败。
                    result.passed = false;
                    result.compile_errors.push(CompileError {
                        file: file_path.display().to_string(),
                        line: None,
                        column: None,
                        message: format!("编译检查执行失败: {}", e),
                        code: None,
                        suggestion: None,
                    });
                    if self.config.fail_fast {
                        result.duration_ms = start.elapsed().as_millis() as u64;
                        result.summary = format!("编译检查执行失败: {}", e);
                        return Ok(result);
                    }
                }
            }
        }

        // 测试运行
        if self.config.run_tests {
            match self.run_tests_check(file_path, language) {
                Ok(test_result) => {
                    if test_result.failed > 0 {
                        result.passed = false;
                    }
                    result.test_results = Some(test_result);
                }
                Err(e) => {
                    warn!("测试运行失败: {}", e);
                }
            }
        }

        // Lint 检查
        if self.config.run_lint {
            match self.run_lint_check(file_path, language) {
                Ok(lint_results) => {
                    let has_errors = lint_results
                        .iter()
                        .any(|l| l.severity == LintSeverity::Error);
                    if has_errors {
                        result.passed = false;
                    }
                    result.lint_results = lint_results;
                }
                Err(e) => {
                    warn!("Lint 检查失败: {}", e);
                }
            }
        }

        result.duration_ms = start.elapsed().as_millis() as u64;
        result.summary = if result.passed {
            "所有验证通过".to_string()
        } else {
            let mut issues = Vec::new();
            if !result.compile_errors.is_empty() {
                issues.push(format!("{} 个编译错误", result.compile_errors.len()));
            }
            if let Some(ref t) = result.test_results {
                if t.failed > 0 {
                    issues.push(format!("{} 个测试失败", t.failed));
                }
            }
            let error_lints = result
                .lint_results
                .iter()
                .filter(|l| l.severity == LintSeverity::Error)
                .count();
            if error_lints > 0 {
                issues.push(format!("{} 个 Lint 错误", error_lints));
            }
            if issues.is_empty() {
                "验证未通过".to_string()
            } else {
                format!("验证未通过: {}", issues.join(", "))
            }
        };

        info!(
            "代码验证完成: {} ({}), 通过={}, 耗时={}ms",
            file_path.display(),
            language,
            result.passed,
            result.duration_ms
        );

        Ok(result)
    }

    /// 验证代码片段（不写入文件）
    pub fn validate_snippet(
        &self,
        code: &str,
        language: &str,
        temp_dir: &Path,
    ) -> CoreResult<ValidationResult> {
        // 创建临时文件
        let temp_file = Self::create_temp_file(code, language, temp_dir)?;
        let result = self.validate_file(&temp_file);

        // 清理临时文件
        let _ = std::fs::remove_file(&temp_file);

        result
    }

    /// 验证多个文件
    pub fn validate_files(&self, files: &[PathBuf]) -> Vec<CoreResult<ValidationResult>> {
        files.iter().map(|f| self.validate_file(f)).collect()
    }

    // ── 语言检测 ──

    fn detect_language(ext: &str) -> &str {
        match ext {
            "rs" => "rust",
            "py" => "python",
            "js" => "javascript",
            "ts" => "typescript",
            "jsx" => "javascript",
            "tsx" => "typescript",
            "go" => "go",
            "java" => "java",
            "c" | "h" => "c",
            "cpp" | "cc" | "cxx" | "hpp" | "hxx" => "cpp",
            "rb" => "ruby",
            "php" => "php",
            "swift" => "swift",
            "kt" | "kts" => "kotlin",
            _ => "unknown",
        }
    }

    fn create_temp_file(code: &str, language: &str, temp_dir: &Path) -> CoreResult<PathBuf> {
        let ext = match language {
            "rust" => "rs",
            "python" => "py",
            "javascript" => "js",
            "typescript" => "ts",
            "go" => "go",
            "java" => "java",
            "c" => "c",
            "cpp" => "cpp",
            "ruby" => "rb",
            _ => "txt",
        };

        let file_name = format!("temp_validate_{}.{}", uuid::Uuid::new_v4(), ext);
        let file_path = temp_dir.join(file_name);
        std::fs::write(&file_path, code)
            .map_err(|e| CoreError::ContextError(format!("创建临时文件失败: {}", e)))?;
        Ok(file_path)
    }

    // ── 编译检查 ──

    fn run_compile_check(
        &self,
        file_path: &Path,
        language: &str,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        match language {
            "rust" => self.rust_compile_check(file_path),
            "python" => self.python_syntax_check(file_path),
            "javascript" | "typescript" => self.js_compile_check(file_path),
            "go" => self.go_compile_check(file_path),
            "java" => self.java_compile_check(file_path),
            _ => {
                debug!("不支持的语言编译检查: {}", language);
                Ok((vec![], vec![]))
            }
        }
    }

    fn rust_compile_check(
        &self,
        _file_path: &Path,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("cargo")
            .args(["check", "--message-format=json"])
            .current_dir(&self.project_root)
            .output()
            .map_err(|e| CoreError::ContextError(format!("cargo check 执行失败: {}", e)))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        for line in stdout.lines() {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) {
                let reason = msg["reason"].as_str().unwrap_or("");
                let is_error = reason == "compiler-message";
                let is_warning = reason == "compiler-message";

                if is_error || is_warning {
                    let level = msg["message"]["level"].as_str().unwrap_or("");
                    let message = msg["message"]["message"].as_str().unwrap_or("").to_string();

                    if let Some(spans) = msg["message"]["spans"].as_array() {
                        if let Some(span) = spans.first() {
                            let file = span["file_name"].as_str().unwrap_or("").to_string();
                            let line = span["line_start"].as_u64().map(|l| l as u32);
                            let column = span["column_start"].as_u64().map(|c| c as u32);

                            match level {
                                "error" => {
                                    let code = msg["message"]["code"]
                                        .as_object()
                                        .and_then(|c| c["code"].as_str())
                                        .map(|s| s.to_string());

                                    errors.push(CompileError {
                                        file,
                                        line,
                                        column,
                                        message,
                                        code,
                                        suggestion: None,
                                    });
                                }
                                "warning" => {
                                    let code = msg["message"]["code"]
                                        .as_object()
                                        .and_then(|c| c["code"].as_str())
                                        .map(|s| s.to_string());

                                    warnings.push(CompileWarning {
                                        file,
                                        line,
                                        message,
                                        code,
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }

        // R13-CODEVAL-001 修复：仅解析带 spans 的结构化错误会漏掉无 spans 的
        // 失败输出（如 "error: could not compile"、找不到 crate 等纯文本错误）。
        // 若进程退出码非 0 且没有任何结构化 error，必须显式判为编译失败，
        // 否则 errors 为空 → passed 误判为 true（真实编译错误被当成通过）。
        if !output.status.success() && errors.is_empty() {
            let brief = stdout
                .lines()
                .map(|s| s.trim())
                .rfind(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "cargo check 失败（退出码非 0）".to_string());
            errors.push(CompileError {
                file: String::new(),
                line: None,
                column: None,
                message: brief,
                code: None,
                suggestion: None,
            });
        }

        Ok((errors, warnings))
    }

    fn python_syntax_check(
        &self,
        file_path: &Path,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("python")
            .args(["-m", "py_compile", &file_path.display().to_string()])
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok((vec![], vec![]))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let errors = Self::parse_python_error(&stderr, file_path);
                    Ok((errors, vec![]))
                }
            }
            Err(_) => {
                // python 不可用，跳过
                debug!("python 不可用，跳过语法检查");
                Ok((vec![], vec![]))
            }
        }
    }

    fn parse_python_error(stderr: &str, file_path: &Path) -> Vec<CompileError> {
        let mut errors = Vec::new();
        for line in stderr.lines() {
            if let Some(rest) = line.strip_prefix("SyntaxError:") {
                errors.push(CompileError {
                    file: file_path.display().to_string(),
                    line: None,
                    column: None,
                    message: format!("语法错误: {}", rest.trim()),
                    code: Some("SyntaxError".to_string()),
                    suggestion: None,
                });
            } else if let Some(rest) = line.strip_prefix("IndentationError:") {
                errors.push(CompileError {
                    file: file_path.display().to_string(),
                    line: None,
                    column: None,
                    message: format!("缩进错误: {}", rest.trim()),
                    code: Some("IndentationError".to_string()),
                    suggestion: None,
                });
            }
        }
        errors
    }

    fn js_compile_check(
        &self,
        file_path: &Path,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        // 使用 tsc 或 node --check
        let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "ts" || ext == "tsx" {
            self.tsc_check(file_path)
        } else {
            self.node_check(file_path)
        }
    }

    fn tsc_check(&self, file_path: &Path) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("npx")
            .args([
                "tsc",
                "--noEmit",
                "--pretty",
                "false",
                &file_path.display().to_string(),
            ])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok((vec![], vec![]))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let combined = format!("{}{}", stdout, stderr);
                    let errors = Self::parse_tsc_errors(&combined);
                    Ok((errors, vec![]))
                }
            }
            Err(_) => {
                debug!("tsc 不可用，跳过 TypeScript 编译检查");
                Ok((vec![], vec![]))
            }
        }
    }

    fn node_check(&self, file_path: &Path) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("node")
            .args(["--check", &file_path.display().to_string()])
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok((vec![], vec![]))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let errors = Self::parse_node_error(&stderr, file_path);
                    Ok((errors, vec![]))
                }
            }
            Err(_) => {
                debug!("node 不可用，跳过 JavaScript 语法检查");
                Ok((vec![], vec![]))
            }
        }
    }

    fn parse_tsc_errors(output: &str) -> Vec<CompileError> {
        let mut errors = Vec::new();
        for line in output.lines() {
            // tsc 输出格式: file.ts(line,col): error TS1234: message
            if line.contains("error TS") {
                let parts: Vec<&str> = line.splitn(2, ": error TS").collect();
                if parts.len() == 2 {
                    let file_info = parts[0].trim();
                    let error_info = parts[1].trim();

                    // 解析文件位置
                    let file: String;
                    let mut line_num = None;
                    let mut col_num = None;

                    if let Some(paren_start) = file_info.find('(') {
                        file = file_info[..paren_start].to_string();
                        let pos_info = &file_info[paren_start + 1..];
                        if let Some(comma) = pos_info.find(',') {
                            if let Some(paren_end) = pos_info.find(')') {
                                line_num = pos_info[..comma].parse().ok();
                                col_num = pos_info[comma + 1..paren_end].parse().ok();
                            }
                        }
                    } else {
                        file = file_info.to_string();
                    }

                    // 解析错误代码和消息
                    let mut code = None;
                    let mut message = error_info.to_string();

                    if let Some(space) = error_info.find(' ') {
                        code = Some(format!("TS{}", error_info[..space].trim_end_matches(':')));
                        message = error_info[space + 1..].to_string();
                    }

                    errors.push(CompileError {
                        file,
                        line: line_num,
                        column: col_num,
                        message,
                        code,
                        suggestion: None,
                    });
                }
            }
        }
        errors
    }

    fn parse_node_error(stderr: &str, file_path: &Path) -> Vec<CompileError> {
        let mut errors = Vec::new();
        for line in stderr.lines() {
            if let Some(rest) = line.strip_prefix("SyntaxError:") {
                errors.push(CompileError {
                    file: file_path.display().to_string(),
                    line: None,
                    column: None,
                    message: rest.trim().to_string(),
                    code: Some("SyntaxError".to_string()),
                    suggestion: None,
                });
            }
        }
        errors
    }

    fn go_compile_check(
        &self,
        file_path: &Path,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("go")
            .args(["vet", &file_path.display().to_string()])
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok((vec![], vec![]))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let errors = Self::parse_go_errors(&stderr);
                    Ok((errors, vec![]))
                }
            }
            Err(_) => {
                debug!("go 不可用，跳过编译检查");
                Ok((vec![], vec![]))
            }
        }
    }

    fn parse_go_errors(stderr: &str) -> Vec<CompileError> {
        let mut errors = Vec::new();
        for line in stderr.lines() {
            // go vet 输出格式: file.go:line:col: message
            let parts: Vec<&str> = line.splitn(4, ':').collect();
            if parts.len() >= 3 {
                let file = parts[0].to_string();
                let line_num = parts[1].trim().parse().ok();
                let message = if parts.len() >= 4 {
                    parts[3].trim().to_string()
                } else {
                    parts[2].trim().to_string()
                };

                errors.push(CompileError {
                    file,
                    line: line_num,
                    column: None,
                    message,
                    code: None,
                    suggestion: None,
                });
            }
        }
        errors
    }

    fn java_compile_check(
        &self,
        file_path: &Path,
    ) -> CoreResult<(Vec<CompileError>, Vec<CompileWarning>)> {
        let output = command_no_window("javac")
            .args(["-Xlint:all", &file_path.display().to_string()])
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok((vec![], vec![]))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let errors = Self::parse_javac_errors(&stderr);
                    Ok((errors, vec![]))
                }
            }
            Err(_) => {
                debug!("javac 不可用，跳过编译检查");
                Ok((vec![], vec![]))
            }
        }
    }

    fn parse_javac_errors(stderr: &str) -> Vec<CompileError> {
        let mut errors = Vec::new();
        for line in stderr.lines() {
            // javac 输出格式: file.java:line: error: message
            if line.contains("error:") {
                let parts: Vec<&str> = line.splitn(4, ':').collect();
                if parts.len() >= 3 {
                    let file = parts[0].to_string();
                    let line_num = parts[1].trim().parse().ok();
                    let message = if parts.len() >= 4 {
                        parts[3].trim().to_string()
                    } else {
                        "编译错误".to_string()
                    };

                    errors.push(CompileError {
                        file,
                        line: line_num,
                        column: None,
                        message,
                        code: None,
                        suggestion: None,
                    });
                }
            }
        }
        errors
    }

    // ── 测试运行 ──

    fn run_tests_check(&self, _file_path: &Path, language: &str) -> CoreResult<TestRunResult> {
        match language {
            "rust" => self.rust_test_run(),
            "python" => self.python_test_run(),
            "javascript" | "typescript" => self.js_test_run(),
            "go" => self.go_test_run(),
            "java" => self.java_test_run(),
            _ => {
                debug!("不支持的语言测试运行: {}", language);
                Ok(TestRunResult {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    failures: vec![],
                    duration_ms: 0,
                })
            }
        }
    }

    fn rust_test_run(&self) -> CoreResult<TestRunResult> {
        let output = command_no_window("cargo")
            .args(["test", "--message-format=json"])
            .current_dir(&self.project_root)
            .output()
            .map_err(|e| CoreError::ContextError(format!("cargo test 执行失败: {}", e)))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut total = 0;
        let mut passed = 0;
        let mut failed = 0;
        let skipped = 0;
        let mut failures = Vec::new();

        for line in stdout.lines() {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) {
                if msg["type"].as_str() == Some("test") {
                    let event = msg["event"].as_str().unwrap_or("");
                    total += 1;
                    match event {
                        "ok" => passed += 1,
                        "failed" => {
                            failed += 1;
                            let name = msg["name"].as_str().unwrap_or("").to_string();
                            let message = msg["stdout"].as_str().unwrap_or("测试失败").to_string();
                            failures.push(TestFailure {
                                name,
                                message,
                                location: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(TestRunResult {
            total,
            passed,
            failed,
            skipped,
            failures,
            duration_ms: 0,
        })
    }

    fn python_test_run(&self) -> CoreResult<TestRunResult> {
        let output = command_no_window("python")
            .args(["-m", "pytest", "--tb=short", "-q"])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                Ok(Self::parse_pytest_output(&stdout))
            }
            Err(_) => {
                debug!("pytest 不可用，跳过测试运行");
                Ok(TestRunResult {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    failures: vec![],
                    duration_ms: 0,
                })
            }
        }
    }

    fn parse_pytest_output(stdout: &str) -> TestRunResult {
        let mut total = 0;
        let mut passed = 0;
        let mut failed = 0;
        let mut failures = Vec::new();

        for line in stdout.lines() {
            if line.contains("passed") || line.contains("failed") {
                // 解析形如 "3 passed, 1 failed" 的行
                for part in line.split(',') {
                    let part = part.trim();
                    if let Some(num_str) = part.split_whitespace().next() {
                        if let Ok(num) = num_str.parse::<usize>() {
                            if part.contains("passed") {
                                passed = num;
                            } else if part.contains("failed") {
                                failed = num;
                            }
                            total += num;
                        }
                    }
                }
            }

            // 解析失败测试
            if line.starts_with("FAILED") {
                let name = line
                    .strip_prefix("FAILED")
                    .unwrap_or(line)
                    .trim()
                    .to_string();
                failures.push(TestFailure {
                    name,
                    message: String::new(),
                    location: None,
                });
            }
        }

        TestRunResult {
            total,
            passed,
            failed,
            skipped: 0,
            failures,
            duration_ms: 0,
        }
    }

    fn js_test_run(&self) -> CoreResult<TestRunResult> {
        // 尝试 npm test 或 jest
        let output = command_no_window("npm")
            .args(["test", "--", "--json"])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok(TestRunResult {
                        total: 1,
                        passed: 1,
                        failed: 0,
                        skipped: 0,
                        failures: vec![],
                        duration_ms: 0,
                    })
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    Ok(TestRunResult {
                        total: 1,
                        passed: 0,
                        failed: 1,
                        skipped: 0,
                        failures: vec![TestFailure {
                            name: "npm test".to_string(),
                            message: stderr.to_string(),
                            location: None,
                        }],
                        duration_ms: 0,
                    })
                }
            }
            Err(_) => {
                debug!("npm test 不可用，跳过测试运行");
                Ok(TestRunResult {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    failures: vec![],
                    duration_ms: 0,
                })
            }
        }
    }

    fn go_test_run(&self) -> CoreResult<TestRunResult> {
        let output = command_no_window("go")
            .args(["test", "./...", "-json"])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let mut total = 0;
                let mut passed = 0;
                let mut failed = 0;
                let mut failures = Vec::new();

                for line in stdout.lines() {
                    if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) {
                        if msg["Action"].as_str() == Some("pass") {
                            total += 1;
                            passed += 1;
                        } else if msg["Action"].as_str() == Some("fail") {
                            total += 1;
                            failed += 1;
                            let name = msg["Test"].as_str().unwrap_or("unknown").to_string();
                            let message = msg["Output"].as_str().unwrap_or("测试失败").to_string();
                            failures.push(TestFailure {
                                name,
                                message,
                                location: None,
                            });
                        }
                    }
                }

                Ok(TestRunResult {
                    total,
                    passed,
                    failed,
                    skipped: 0,
                    failures,
                    duration_ms: 0,
                })
            }
            Err(_) => {
                debug!("go test 不可用，跳过测试运行");
                Ok(TestRunResult {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    failures: vec![],
                    duration_ms: 0,
                })
            }
        }
    }

    fn java_test_run(&self) -> CoreResult<TestRunResult> {
        // 尝试 mvn test 或 gradle test
        let output = command_no_window("mvn")
            .args(["test", "-q"])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    Ok(TestRunResult {
                        total: 1,
                        passed: 1,
                        failed: 0,
                        skipped: 0,
                        failures: vec![],
                        duration_ms: 0,
                    })
                } else {
                    Ok(TestRunResult {
                        total: 1,
                        passed: 0,
                        failed: 1,
                        skipped: 0,
                        failures: vec![TestFailure {
                            name: "mvn test".to_string(),
                            message: "Maven 测试失败".to_string(),
                            location: None,
                        }],
                        duration_ms: 0,
                    })
                }
            }
            Err(_) => {
                debug!("mvn 不可用，跳过测试运行");
                Ok(TestRunResult {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    failures: vec![],
                    duration_ms: 0,
                })
            }
        }
    }

    // ── Lint 检查 ──

    fn run_lint_check(&self, _file_path: &Path, language: &str) -> CoreResult<Vec<LintIssue>> {
        match language {
            "rust" => self.rust_lint(),
            "python" => self.python_lint(),
            "javascript" | "typescript" => self.js_lint(),
            _ => {
                debug!("不支持的语言 Lint 检查: {}", language);
                Ok(vec![])
            }
        }
    }

    fn rust_lint(&self) -> CoreResult<Vec<LintIssue>> {
        let output = command_no_window("cargo")
            .args(["clippy", "--message-format=json"])
            .current_dir(&self.project_root)
            .output()
            .map_err(|e| CoreError::ContextError(format!("cargo clippy 执行失败: {}", e)))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut issues = Vec::new();

        for line in stdout.lines() {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) {
                if msg["reason"].as_str() == Some("compiler-message") {
                    let level = msg["message"]["level"].as_str().unwrap_or("");
                    let message = msg["message"]["message"].as_str().unwrap_or("").to_string();

                    let severity = match level {
                        "error" => LintSeverity::Error,
                        "warning" => LintSeverity::Warning,
                        _ => LintSeverity::Info,
                    };

                    if let Some(spans) = msg["message"]["spans"].as_array() {
                        if let Some(span) = spans.first() {
                            let file = span["file_name"].as_str().unwrap_or("").to_string();
                            let line = span["line_start"].as_u64().map(|l| l as u32);
                            let rule = msg["message"]["code"]
                                .as_object()
                                .and_then(|c| c["code"].as_str())
                                .map(|s| s.to_string());

                            issues.push(LintIssue {
                                file,
                                line,
                                severity,
                                message,
                                rule,
                            });
                        }
                    }
                }
            }
        }

        Ok(issues)
    }

    fn python_lint(&self) -> CoreResult<Vec<LintIssue>> {
        // 尝试 ruff 或 flake8
        let output = command_no_window("ruff")
            .args(["check", "--output-format=json", "."])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(&stdout) {
                    let issues: Vec<LintIssue> = entries
                        .iter()
                        .map(|e| {
                            let severity = match e["fix"]
                                .as_object()
                                .and_then(|f| f["applicability"].as_str())
                            {
                                Some(_) => LintSeverity::Warning,
                                None => LintSeverity::Warning,
                            };

                            LintIssue {
                                file: e["filename"].as_str().unwrap_or("").to_string(),
                                line: e["location"]["row"].as_u64().map(|l| l as u32),
                                severity,
                                message: e["message"].as_str().unwrap_or("").to_string(),
                                rule: e["code"].as_str().map(|s| s.to_string()),
                            }
                        })
                        .collect();
                    Ok(issues)
                } else {
                    Ok(vec![])
                }
            }
            Err(_) => {
                debug!("ruff 不可用，跳过 Python Lint 检查");
                Ok(vec![])
            }
        }
    }

    fn js_lint(&self) -> CoreResult<Vec<LintIssue>> {
        // 尝试 eslint
        let output = command_no_window("npx")
            .args(["eslint", "--format=json", "."])
            .current_dir(&self.project_root)
            .output();

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(&stdout) {
                    let mut issues = Vec::new();
                    for entry in &entries {
                        if let Some(messages) = entry["messages"].as_array() {
                            for msg in messages {
                                let severity = match msg["severity"].as_u64() {
                                    Some(2) => LintSeverity::Error,
                                    Some(1) => LintSeverity::Warning,
                                    _ => LintSeverity::Info,
                                };

                                issues.push(LintIssue {
                                    file: entry["filePath"].as_str().unwrap_or("").to_string(),
                                    line: msg["line"].as_u64().map(|l| l as u32),
                                    severity,
                                    message: msg["message"].as_str().unwrap_or("").to_string(),
                                    rule: msg["ruleId"].as_str().map(|s| s.to_string()),
                                });
                            }
                        }
                    }
                    Ok(issues)
                } else {
                    Ok(vec![])
                }
            }
            Err(_) => {
                debug!("eslint 不可用，跳过 JS/TS Lint 检查");
                Ok(vec![])
            }
        }
    }
}

// =============================================================================
// 快捷函数
// =============================================================================

/// 快速验证单个文件
pub fn quick_validate(file_path: &Path, project_root: &Path) -> CoreResult<ValidationResult> {
    let validator = CodeValidator::new(project_root.to_path_buf(), ValidationConfig::default());
    validator.validate_file(file_path)
}

/// 语言探测（供外部判断某扩展名是否被本模块支持）
///
/// v1.0.454 接线 `code_validation` 到编辑后路径时需要：先判断文件类型是否受支持，
/// 再决定是否值得发起校验，避免对 `.md` / `.json` 等无编译语义的文件做无谓工作。
pub fn detect_language(ext: &str) -> Option<&'static str> {
    // 直接匹配扩展名，而不是转调 `CodeValidator::detect_language`：
    // 后者签名是 `&str -> &str`（借入入参），无法直接得到 `&'static`，
    // 用 Box::leak 转换又会引入不必要的堆分配与泄漏。这里显式列举，
    // 两处映射保持一致；新增语言支持时须同步修改 `CodeValidator::detect_language`。
    match ext {
        "rs" => Some("rust"),
        "py" => Some("python"),
        "js" => Some("javascript"),
        "ts" => Some("typescript"),
        "go" => Some("go"),
        "java" => Some("java"),
        _ => None,
    }
}

/// 语法级快速校验：**不编译、不跑测试**，只把源码交给该语言自带的解析器。
///
/// 【为什么需要这个入口】`quick_validate` 用的是 `ValidationConfig::default()`，
/// 其中 `compile_check` 与 `run_tests` 均为 true —— 对 Rust 而言等同于每次编辑都
/// `cargo build` + `cargo test`（默认超时 120s），完全无法放进编辑的关键路径。
///
/// 【实现取舍】不引入 `syn` / `tree-sitter`：项目已明确移除 tree-sitter（见根
/// Cargo.toml 注释），而新增解析依赖会拖慢全量编译。改为调用各语言自带的
/// 「仅解析、不输出」模式——它们已是进程级常驻工具，单文件开销在毫秒级：
///   rust → `rustc --emit=metadata -Zparse-only` 不可用于 stable，
///          故用 `cargo check` 的替代：`rustc --crate-type lib --emit=metadata`
///          会产临时文件，改为更轻的 `rustfmt --check`（仅解析，不改文件）；
///   python → `python -m py_compile`（字节码缓存，失败即语法错误）
///   js/ts → `node --check`
///
/// 【为什么 rust 用 rustfmt】`rustc` 没有 stable 的纯解析模式，
/// 而 `rustfmt --check` 内部就是完整的 Rust 语法解析器：语法错误会以非零退出码
/// 报出，格式差异同样体现在退出码上。对「捕获语法错误」这一目的已经足够。
///
/// 【行为】受支持且解析失败 → `passed=false` + 错误明细；解析通过或语言不受支持
/// → `passed=true`（不阻断正常编辑流程）。
pub fn syntax_validate(file_path: &Path) -> CoreResult<ValidationResult> {
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let Some(language) = detect_language(ext) else {
        return Ok(ok_result("unknown"));
    };

    let start = std::time::Instant::now();
    let outcome = run_syntax_probe(language, file_path);

    let mut result = match outcome {
        Ok(()) => ok_result(language),
        Err(msg) => ValidationResult {
            passed: false,
            language: language.to_string(),
            compile_errors: vec![CompileError {
                file: file_path.display().to_string(),
                line: None,
                column: None,
                message: msg,
                code: Some("SYNTAX_ERROR".to_string()),
                suggestion: None,
            }],
            compile_warnings: vec![],
            test_results: None,
            lint_results: vec![],
            duration_ms: start.elapsed().as_millis() as u64,
            summary: "语法检查失败".to_string(),
        },
    };
    result.duration_ms = start.elapsed().as_millis() as u64;
    Ok(result)
}

fn ok_result(language: &str) -> ValidationResult {
    ValidationResult {
        passed: true,
        language: language.to_string(),
        compile_errors: vec![],
        compile_warnings: vec![],
        test_results: None,
        lint_results: vec![],
        duration_ms: 0,
        summary: String::new(),
    }
}

/// 调用语言自带的解析器做语法探测。成功返回 `Ok(())`，失败返回可读错误信息。
///
/// 【关键：如何只取语法错误、不把格式差异误报为语法错误】
/// `rustfmt --check` 的两类输出形态互不相同且稳定：
///   · 语法错误 → `error: this file contains an unclosed delimiter ...`（前缀 `error:`）
///   · 格式差异 → `Diff in <path>:N:` 开头，随后是 `-`/`+` 对照行（不含 `error:`）
/// 非零退出码对两者都会发生，因此**不能只看退出码**——否则未格式化的正常文件会被
/// 大量误报成语法错误，反过来污染模型上下文。这里按 `Diff in` 识别并放行格式差异，
/// 只保留真正的解析失败。
fn run_syntax_probe(language: &str, file_path: &Path) -> Result<(), String> {
    // v1.0.457：改走 `command_no_window` 助手。
    //
    // 【会话实证 → 用户报告】GUI（Windows GUI 子系统，无自有控制台）每次编辑文件后
    // 的语法探测会 spawn `rustfmt` / `python` / `node` —— 这些都是控制台子系统程序，
    // 父进程没有控制台时 Windows 会**为它们新建一个控制台窗口**再销毁，
    // 表现为「每次编辑闪现一个 CLI 窗口」。此前本文件明明已有 `command_no_window`
    // 助手（顶部注释还写着「避免闪现控制台窗口」），但这三处是后加的，没走它。
    let mut cmd = match language {
        // rustfmt --check 内部执行完整 Rust 语法解析；非零退出码即语法错误。
        // 注意：--check 不修改文件，安全。
        "rust" => {
            let mut c = command_no_window("rustfmt");
            c.arg("--check").arg("--edition").arg("2021");
            c.arg(file_path);
            c
        }
        "python" => {
            let mut c = command_no_window(if cfg!(windows) { "python" } else { "python3" });
            c.arg("-m").arg("py_compile").arg(file_path);
            c
        }
        "javascript" => {
            // node --check 只支持 .js；对 .mjs 用 --input-type 需要 stdin，
            // 这里统一走临时 .js 语义的默认解析，模块语法差异不影响
            // 「括号/引号不闭合」这类最高频的语法错误检出。
            let mut c = command_no_window("node");
            c.arg("--check").arg(file_path);
            c
        }
        _ => return Ok(()),
    };

    // 静默：stdout/stderr 由 output() 捕获，不继承终端，避免刷屏。
    let out = cmd
        .output()
        .map_err(|e| format!("语法检查器不可用: {}", e))?;
    if out.status.success() {
        return Ok(());
    }

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );

    // rustfmt 的格式差异以 `Diff in <path>` 开头，不算语法错误，直接放行。
    if combined
        .lines()
        .any(|l| l.trim_start().starts_with("Diff in"))
    {
        return Ok(());
    }

    // 只回传与语法相关的诊断行；找不到就给出笼统提示，避免把整段输出灌进上下文。
    let detail = combined
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("error:") || l.contains("SyntaxError") || l.contains("Error:"))
        .unwrap_or("语法错误")
        .to_string();
    Err(detail)
}

/// 快速验证代码片段
pub fn quick_validate_snippet(
    code: &str,
    language: &str,
    project_root: &Path,
) -> CoreResult<ValidationResult> {
    let validator = CodeValidator::new(project_root.to_path_buf(), ValidationConfig::default());
    let temp_dir = std::env::temp_dir();
    validator.validate_snippet(code, language, &temp_dir)
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_syntax_validate_detects_unclosed_delimiter() {
        // 括号不闭合是最常见、后果最直接的语法错误，必须能检出。
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.rs");
        std::fs::write(&bad, "fn main() {\n    let x = 1;\n").unwrap();

        let r = syntax_validate(&bad).expect("语法检查不应返回 Err");
        assert!(!r.passed, "未闭合的大括号应被判为语法错误");
        assert_eq!(r.compile_errors.len(), 1);
        assert!(
            r.compile_errors[0].message.contains("unclosed delimiter")
                || r.compile_errors[0].message.contains("error:")
        );
    }

    #[test]
    fn test_syntax_validate_does_not_flag_formatting_only_diff() {
        // 回归防线：rustfmt --check 对「仅格式差异」也返回非零退出码。
        // 若只看退出码，所有未格式化文件都会被误报成语法错误，反过来污染模型上下文。
        let dir = tempfile::tempdir().unwrap();
        let ugly = dir.path().join("ugly.rs");
        // 语法完全合法，只是排版不符合 rustfmt
        std::fs::write(
            &ugly,
            "fn  main( ) {\nlet x=1;\nlet y = 2 ;\nprintln!(\"{} {}\",x,y);\n}\n",
        )
        .unwrap();

        let r = syntax_validate(&ugly).expect("不应返回 Err");
        assert!(
            r.passed,
            "仅格式差异不应被判为语法错误，实际错误: {:?}",
            r.compile_errors
        );
    }

    #[test]
    fn test_syntax_validate_passes_on_unsupported_language() {
        // 不受支持的文件类型（.md / .txt）必须放行，不能阻断正常编辑流程。
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path().join("README.md");
        std::fs::write(&md, "# 标题\n\n随便写点什么都不是代码 [[[ ").unwrap();

        let r = syntax_validate(&md).expect("不应返回 Err");
        assert!(r.passed, "不受支持的语言应直接放行");
        assert_eq!(r.language, "unknown");
    }

    #[test]
    fn test_detect_language() {
        assert_eq!(CodeValidator::detect_language("rs"), "rust");
        assert_eq!(CodeValidator::detect_language("py"), "python");
        assert_eq!(CodeValidator::detect_language("js"), "javascript");
        assert_eq!(CodeValidator::detect_language("ts"), "typescript");
        assert_eq!(CodeValidator::detect_language("go"), "go");
        assert_eq!(CodeValidator::detect_language("java"), "java");
        assert_eq!(CodeValidator::detect_language("xyz"), "unknown");
    }

    #[test]
    fn test_validation_config_default() {
        let config = ValidationConfig::default();
        assert!(config.compile_check);
        assert!(config.run_tests);
        assert!(!config.run_lint);
        assert!(!config.fail_fast);
        assert_eq!(config.timeout_secs, 120);
    }

    #[test]
    fn test_parse_python_error() {
        let stderr = "SyntaxError: invalid syntax\n";
        let errors = CodeValidator::parse_python_error(stderr, Path::new("test.py"));
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, Some("SyntaxError".to_string()));
    }

    #[test]
    fn test_parse_tsc_errors() {
        let output =
            "test.ts(10,5): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let errors = CodeValidator::parse_tsc_errors(output);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file, "test.ts");
        assert_eq!(errors[0].line, Some(10));
        assert_eq!(errors[0].column, Some(5));
        assert_eq!(errors[0].code, Some("TS2322".to_string()));
    }

    #[test]
    fn test_parse_go_errors() {
        let stderr = "test.go:10:5: undefined: x\n";
        let errors = CodeValidator::parse_go_errors(stderr);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file, "test.go");
        assert_eq!(errors[0].line, Some(10));
    }

    #[test]
    fn test_validation_result_serialization() {
        let result = ValidationResult {
            passed: true,
            language: "rust".to_string(),
            compile_errors: vec![],
            compile_warnings: vec![],
            test_results: None,
            lint_results: vec![],
            duration_ms: 100,
            summary: "所有验证通过".to_string(),
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: ValidationResult = serde_json::from_str(&json).unwrap();
        assert!(deserialized.passed);
        assert_eq!(deserialized.language, "rust");
    }

    /// Windows 上 `npx` 实际是 `npx.cmd`，必须经解析后才能 spawn。
    /// 回归：此前 `Command::new("npx")` 走 CreateProcess，直接报 program not found。
    #[cfg(target_os = "windows")]
    #[test]
    fn test_command_no_window_spawns_npx_shim() {
        let resolved = sinocode_tools::process_tree::resolve_program("npx");
        if resolved.extension().and_then(|e| e.to_str()) != Some("cmd") {
            return; // 本机未安装 Node.js
        }
        let output = command_no_window("npx")
            .arg("--version")
            .output()
            .expect("解析后的 npx.cmd 应能启动");
        assert!(output.status.success(), "npx --version 退出码非 0");
    }
}
