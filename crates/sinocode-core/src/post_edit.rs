// =============================================================================
// SinoCode Core - 编辑后钩子（Auto-lint / Auto-test）
// =============================================================================
// 借鉴 Aider 的自动 lint 和自动测试修复机制：
// - 文件编辑后自动运行 linter，检测语法错误和风格问题
// - 文件编辑后自动运行测试，检测功能回归
// - 将错误反馈给 Agent 进行自动修复，形成"编辑→检查→修复"闭环
//
// 支持的项目类型：
// - Rust (Cargo): cargo fmt, cargo clippy, cargo test
// - Python (pip/poetry): ruff, pytest
// - JavaScript/TypeScript (npm/pnpm/yarn): eslint, npm test
// - Go: gofmt, go vet, go test
// =============================================================================

use std::path::Path;
use std::time::Duration;
use tracing::{debug, info, warn};

/// lint 超时。Rust workspace 的首次 clippy 常需数分钟，60s 会让稍大的项目必然超时，
/// 使 auto_lint 开关在用户看来"打开了却没反应"。
const LINT_TIMEOUT: Duration = Duration::from_secs(300);
/// 测试超时。全量 `cargo test` 在中等规模仓库上经常超过 2 分钟。
const TEST_TIMEOUT: Duration = Duration::from_secs(600);
/// 格式化超时（单个文件）。
const FORMAT_TIMEOUT: Duration = Duration::from_secs(60);

/// 命令执行失败的原因。
///
/// 旧实现用 `Err(String)` 同时表示"启动失败"和"执行超时"，调用方只能统一提示
/// "请确认工具已安装"——超时会在反馈里被误报为未安装，误导 Agent 反复要求
/// 用户装工具。拆分后调用方才能给出准确措辞。
#[derive(Debug)]
enum RunCommandError {
    Spawn {
        program: String,
        source: std::io::Error,
    },
    Wait {
        program: String,
        source: std::io::Error,
    },
    Timeout {
        program: String,
        timeout: Duration,
    },
}

impl RunCommandError {
    /// 是否属于"命令无法启动"（通常是未安装 / 不在 PATH）
    fn is_unavailable(&self) -> bool {
        matches!(self, Self::Spawn { .. })
    }
}

impl std::fmt::Display for RunCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn { program, source } => {
                write!(f, "无法启动命令 '{}': {}", program, source)
            }
            Self::Wait { program, source } => {
                write!(f, "等待命令 '{}' 结束失败: {}", program, source)
            }
            Self::Timeout { program, timeout } => write!(
                f,
                "命令 '{}' 在 {} 秒内未完成，已终止",
                program,
                timeout.as_secs()
            ),
        }
    }
}

/// 编辑后检查结果
#[derive(Debug, Clone)]
pub struct PostEditResult {
    /// 检查类型（"lint" 或 "test"）
    pub check_type: String,
    /// 是否通过
    pub passed: bool,
    /// 输出内容（stdout + stderr）
    pub output: String,
    /// 检测到的错误数量
    pub error_count: usize,
    /// 是否被跳过（如测试命令不可用、未知项目类型）
    ///
    /// Bug C2 修复：此前 `Err(e)` 分支返回 `test_passed()`，导致
    /// 测试命令缺失（如 pytest 未安装）被误报为"所有测试通过"，
    /// Agent 据此继续生成代码而不提示用户。新增 `skipped` 标记
    /// 让 `format_feedback` 区分"真正通过"和"被跳过"。
    pub skipped: bool,
}

impl PostEditResult {
    pub fn lint_passed() -> Self {
        Self {
            check_type: "lint".to_string(),
            passed: true,
            output: String::new(),
            error_count: 0,
            skipped: false,
        }
    }

    pub fn test_passed() -> Self {
        Self {
            check_type: "test".to_string(),
            passed: true,
            output: String::new(),
            error_count: 0,
            skipped: false,
        }
    }

    pub fn lint_failed(output: String, error_count: usize) -> Self {
        Self {
            check_type: "lint".to_string(),
            passed: false,
            output,
            error_count,
            skipped: false,
        }
    }

    pub fn test_failed(output: String, error_count: usize) -> Self {
        Self {
            check_type: "test".to_string(),
            passed: false,
            output,
            error_count,
            skipped: false,
        }
    }

    /// 测试被跳过（命令不可用或项目类型未知）
    ///
    /// Bug C2 修复：与 `test_passed()` 区分，标记 `skipped = true`、
    /// `passed = false`，让 `format_feedback` 把跳过原因反馈给 Agent，
    /// 避免 Agent 误以为测试已通过。
    pub fn test_skipped(reason: String) -> Self {
        Self {
            check_type: "test".to_string(),
            passed: false,
            output: reason,
            error_count: 0,
            skipped: true,
        }
    }

    /// Lint 被跳过（linter 命令不可用）
    ///
    /// Bug High 修复：与 `lint_passed()` 区分，标记 `skipped = true`、
    /// `passed = false`，让 `format_feedback` 把跳过原因反馈给 Agent，
    /// 避免 Agent 误以为 lint 已通过而继续生成可能违规的代码。
    /// 此前 `run_lint` 在 `Err(e)` 分支返回 `lint_passed()`，导致
    /// linter 缺失（如 ruff/eslint 未安装）被误报为"lint 通过"。
    pub fn lint_skipped(reason: String) -> Self {
        Self {
            check_type: "lint".to_string(),
            passed: false,
            output: reason,
            error_count: 0,
            skipped: true,
        }
    }
}

/// 检测项目类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectType {
    Rust,
    Python,
    JavaScript,
    Go,
    Unknown,
}

/// 检测给定目录的项目类型
///
/// 通过查找项目标志文件来判断：
/// - Cargo.toml → Rust
/// - pyproject.toml / setup.py / requirements.txt → Python
/// - package.json → JavaScript/TypeScript
/// - go.mod → Go
pub fn detect_project_type(working_dir: &Path) -> ProjectType {
    if working_dir.join("Cargo.toml").exists() {
        return ProjectType::Rust;
    }
    if working_dir.join("pyproject.toml").exists()
        || working_dir.join("setup.py").exists()
        || working_dir.join("requirements.txt").exists()
    {
        return ProjectType::Python;
    }
    if working_dir.join("package.json").exists() {
        return ProjectType::JavaScript;
    }
    if working_dir.join("go.mod").exists() {
        return ProjectType::Go;
    }
    ProjectType::Unknown
}

/// 根据文件扩展名检测语言
pub fn detect_language_from_file(file_path: &str) -> Option<&'static str> {
    let path = Path::new(file_path);
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => Some("rust"),
        Some("py") => Some("python"),
        Some("js") | Some("jsx") | Some("ts") | Some("tsx") => Some("javascript"),
        Some("go") => Some("go"),
        Some("java") => Some("java"),
        Some("c") | Some("h") => Some("c"),
        Some("cpp") | Some("cc") | Some("cxx") | Some("hpp") => Some("cpp"),
        Some("rb") => Some("ruby"),
        Some("php") => Some("php"),
        Some("sh") | Some("bash") => Some("shell"),
        _ => None,
    }
}

/// 运行 lint 检查
///
/// 根据项目类型选择对应的 linter（只检查，不自动改代码）：
/// - Rust: cargo clippy -- -D warnings
/// - Python: ruff check
/// - JS/TS: npx --no-install eslint
/// - Go: go vet ./...
pub async fn run_lint(working_dir: &Path, _edited_file: &str) -> PostEditResult {
    let project_type = detect_project_type(working_dir);
    debug!("运行 lint 检查，项目类型: {:?}", project_type);

    let (program, args) = match project_type {
        ProjectType::Rust => (
            "cargo",
            vec![
                "clippy".to_string(),
                "--".to_string(),
                "-D".to_string(),
                "warnings".to_string(),
            ],
        ),
        ProjectType::Python => ("ruff", vec!["check".to_string(), ".".to_string()]),
        // --no-install：npx 默认会在包缺失时交互式询问是否安装（CI/无 TTY 下会挂起），
        // 也可能在用户不知情时把包装进缓存。自动检查只应使用项目已有的 eslint。
        ProjectType::JavaScript => (
            "npx",
            vec![
                "--no-install".to_string(),
                "eslint".to_string(),
                ".".to_string(),
            ],
        ),
        ProjectType::Go => ("go", vec!["vet".to_string(), "./...".to_string()]),
        ProjectType::Unknown => {
            info!("未知项目类型，跳过 lint 检查");
            // 未知项目类型时并未真正运行 lint，不能误报 passed；但这不是代码缺陷，
            // 措辞必须中性（PHP/Java 等项目本就无内置 linter），避免模型把"跳过"
            // 当成"出错"去做无谓修复或反复要求用户安装工具。
            return PostEditResult::lint_skipped(
                "项目类型暂无内置 linter（内置支持 Rust/Python/JavaScript/Go），未执行自动 lint；\
                 可按需手动运行项目自带语法检查（如 PHP：php -l 路径）"
                    .to_string(),
            );
        }
    };

    match run_command(program, &args, working_dir, LINT_TIMEOUT).await {
        Ok((exit_code, stdout, stderr)) => {
            if exit_code == 0 {
                PostEditResult::lint_passed()
            } else {
                let combined = format!("{}\n{}", stdout, stderr);
                // Windows 上 JS 工具经由 cmd /C 解析，未安装时 spawn 本身会成功，
                // 只能从 cmd 的输出判断"工具不存在"，否则会被误报为代码缺陷。
                if looks_like_tool_unavailable(&combined) {
                    warn!("lint 工具不可用: {}", combined.trim());
                    PostEditResult::lint_skipped(format!(
                        "lint 工具不可用（不是代码错误）：{}",
                        combined.trim()
                    ))
                } else {
                    let error_count = count_errors(&combined);
                    PostEditResult::lint_failed(combined, error_count)
                }
            }
        }
        Err(e) => {
            warn!("lint 命令执行失败: {}", e);
            // linter 不可用或超时都不应误报为"lint 通过"，也不能一律说成"未安装"。
            let hint = if e.is_unavailable() {
                "（请确认 linter 已安装并在 PATH 中）"
            } else {
                "（不是代码错误，可手动运行 lint 复核）"
            };
            PostEditResult::lint_skipped(format!("自动 lint 未完成：{}{}", e, hint))
        }
    }
}

/// 运行测试
///
/// 根据项目类型选择对应的测试命令：
/// - Rust: cargo test
/// - Python: pytest
/// - JS/TS: npm test
/// - Go: go test ./...
pub async fn run_tests(working_dir: &Path) -> PostEditResult {
    let project_type = detect_project_type(working_dir);
    debug!("运行测试，项目类型: {:?}", project_type);

    let (program, args) = match project_type {
        ProjectType::Rust => ("cargo", vec!["test".to_string()]),
        ProjectType::Python => ("pytest", vec!["-x".to_string()]),
        ProjectType::JavaScript => ("npm", vec!["test".to_string()]),
        ProjectType::Go => ("go", vec!["test".to_string(), "./...".to_string()]),
        ProjectType::Unknown => {
            info!("未知项目类型，跳过测试");
            // 未真正运行测试，不能误报通过；中性措辞，不构成"需要修复的问题"
            return PostEditResult::test_skipped(
                "项目类型暂无内置测试框架（内置支持 Rust/Python/JavaScript/Go），未执行自动测试；\
                 可按需手动运行项目自带测试（如 PHP：vendor/bin/phpunit 或自建测试脚本）"
                    .to_string(),
            );
        }
    };

    match run_command(program, &args, working_dir, TEST_TIMEOUT).await {
        Ok((exit_code, stdout, stderr)) => {
            if exit_code == 0 {
                PostEditResult::test_passed()
            } else {
                let combined = format!("{}\n{}", stdout, stderr);
                if looks_like_tool_unavailable(&combined) {
                    warn!("测试工具不可用: {}", combined.trim());
                    PostEditResult::test_skipped(format!(
                        "测试工具不可用（不是代码错误）：{}",
                        combined.trim()
                    ))
                } else {
                    let error_count = count_test_failures(&combined, &project_type);
                    PostEditResult::test_failed(combined, error_count)
                }
            }
        }
        Err(e) => {
            warn!("测试命令执行失败: {}", e);
            // 测试命令不可用 / 超时都不应误报为"测试通过"；措辞区分原因，
            // 避免把超时说成"未安装"。
            let hint = if e.is_unavailable() {
                "（请确认测试工具已安装并在 PATH 中）"
            } else {
                "（不是代码错误，可手动运行测试复核）"
            };
            PostEditResult::test_skipped(format!("自动测试未完成：{}{}", e, hint))
        }
    }
}

/// 格式化代码（运行 formatter）
///
/// 在 lint 之前先格式化代码，减少因格式问题导致的 lint 错误。
///
/// 只格式化**本次被编辑的文件**，而不是整个项目：
/// - 旧实现执行 `cargo fmt` / `prettier --write .` / `ruff format .` / `gofmt -w .`，
///   会重写工作区里所有文件。开启 auto_fix_after_edit 后，用户一次编辑可能产生
///   大量与任务无关的格式 diff（仓库本身未 rustfmt-clean 时尤其明显）。
/// - Rust 直接调用 rustfmt（`cargo fmt` 无法把作用域限定到单文件），edition 从
///   最近的 Cargo.toml 读取，避免 rustfmt 默认按 2015 版解析新版语法。
pub async fn format_code(working_dir: &Path, edited_file: &str) -> PostEditResult {
    let project_type = detect_project_type(working_dir);

    if edited_file.trim().is_empty() {
        return PostEditResult::lint_skipped("未识别到被编辑文件，跳过格式化".to_string());
    }

    let expected_language = match project_type {
        ProjectType::Rust => "rust",
        ProjectType::Python => "python",
        ProjectType::JavaScript => "javascript",
        ProjectType::Go => "go",
        // R2.3c: 未知项目类型应跳过格式化，不应误报为 "lint passed"
        ProjectType::Unknown => {
            return PostEditResult::lint_skipped("未知项目类型，跳过格式化".to_string())
        }
    };
    if detect_language_from_file(edited_file) != Some(expected_language) {
        return PostEditResult::lint_skipped(format!(
            "{} 不是 {:?} 项目的源文件，跳过格式化",
            edited_file, project_type
        ));
    }

    let file_path = working_dir.join(edited_file);
    let file_arg = file_path.to_string_lossy().to_string();

    let (program, args) = match project_type {
        ProjectType::Rust => (
            "rustfmt",
            vec![
                "--edition".to_string(),
                detect_rust_edition(&file_path),
                file_arg,
            ],
        ),
        ProjectType::Python => ("ruff", vec!["format".to_string(), file_arg]),
        ProjectType::JavaScript => (
            "npx",
            vec![
                // 与 lint 同理：缺包时不要交互式询问或偷偷安装。
                "--no-install".to_string(),
                "prettier".to_string(),
                "--write".to_string(),
                file_arg,
            ],
        ),
        ProjectType::Go => ("gofmt", vec!["-w".to_string(), file_arg]),
        ProjectType::Unknown => unreachable!("未知项目类型已在上方提前返回"),
    };

    match run_command(program, &args, working_dir, FORMAT_TIMEOUT).await {
        Ok((exit_code, stdout, stderr)) => {
            if exit_code == 0 {
                PostEditResult::lint_passed()
            } else {
                let combined = format!("{}\n{}", stdout, stderr);
                if looks_like_tool_unavailable(&combined) {
                    PostEditResult::lint_skipped(format!(
                        "格式化工具不可用（不是代码错误）：{}",
                        combined.trim()
                    ))
                } else {
                    PostEditResult::lint_failed(combined, 1)
                }
            }
        }
        Err(e) => {
            debug!("格式化命令不可用: {}", e);
            // R2.3c: formatter 不可用时应跳过，而非误报为 "lint passed"
            PostEditResult::lint_skipped(format!("格式化未完成：{}", e))
        }
    }
}

/// 从被格式化文件最近的 Cargo.toml 读取 edition，读不到时退回 2021。
///
/// 绕过 cargo 直接调用 rustfmt 时缺省 edition 是 2015，会把 `let ... else`
/// 等 2021 语法误报为解析错误。
fn detect_rust_edition(file_path: &Path) -> String {
    let mut dir = file_path.parent();
    while let Some(d) = dir {
        let manifest = d.join("Cargo.toml");
        if let Ok(text) = std::fs::read_to_string(&manifest) {
            for line in text.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("edition") {
                    if let Some(value) = rest.trim_start().strip_prefix('=') {
                        let value = value.trim().trim_matches('"').trim_matches('\'');
                        if matches!(value, "2015" | "2018" | "2021" | "2024") {
                            return value.to_string();
                        }
                    }
                }
            }
        }
        dir = d.parent();
    }
    "2021".to_string()
}

/// 输出是否表明"工具根本不可用"而非"代码检查失败"。
///
/// 覆盖两种生产路径上真实出现的形态：
/// - `cmd /C` 找不到可执行文件（Windows 上 npm/npx 未安装）；
/// - `npx --no-install` 发现项目里没有对应的包。
///
/// 不收录 "No such file or directory" 一类通用文本，以免把测试自身的真实失败
/// 误判成工具缺失。
fn looks_like_tool_unavailable(output: &str) -> bool {
    output.contains("不是内部或外部命令")
        || output.contains("is not recognized as an internal or external command")
        || output.contains("npx canceled due to missing packages")
}

/// 构造命令。
///
/// Windows 上 npm/npx/yarn/pnpm 安装的是 `.cmd`/`.ps1` 脚本而非 `.exe`，
/// `CreateProcess` 只会自动补 `.exe`，直接 spawn 会报"找不到文件"——
/// 这正是 JS/TS 项目的 auto_lint / auto_test 此前在 Windows 上恒被跳过的原因。
/// 交给 `cmd /C` 由 PATHEXT 解析。
#[cfg(target_os = "windows")]
fn build_command(program: &str, args: &[String]) -> tokio::process::Command {
    const CMD_SHIMS: [&str; 4] = ["npm", "npx", "yarn", "pnpm"];
    if CMD_SHIMS.contains(&program) {
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut cmd = tokio::process::Command::new(comspec);
        cmd.arg("/C").arg(program).args(args);
        cmd
    } else {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        cmd
    }
}

#[cfg(not(target_os = "windows"))]
fn build_command(program: &str, args: &[String]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    cmd
}

/// 运行命令并捕获输出
async fn run_command(
    program: &str,
    args: &[String],
    working_dir: &Path,
    timeout: Duration,
) -> Result<(i32, String, String), RunCommandError> {
    let mut cmd = build_command(program, args);
    cmd.current_dir(working_dir);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.stdin(std::process::Stdio::null());

    // Windows 上隐藏控制台窗口
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    // Bug 修复：tokio::process::Child 默认 kill_on_drop=false，超时后 wait_with_output
    // 的 future 被丢弃时子进程不会被终止，成为孤儿进程持续占用资源（lint/test 可能
    // 长时间挂起）。开启 kill_on_drop 确保超时或任务取消时子进程被一并终止。
    cmd.kill_on_drop(true);

    let child = cmd.spawn().map_err(|e| RunCommandError::Spawn {
        program: program.to_string(),
        source: e,
    })?;

    let result = tokio::time::timeout(timeout, child.wait_with_output()).await;

    match result {
        Ok(Ok(output)) => {
            let exit_code = output.status.code().unwrap_or(-1);
            // 使用多编码回退解码，避免中文 Windows 上 GBK 输出乱码
            let stdout = sinocode_tools::decode_output(&output.stdout);
            let stderr = sinocode_tools::decode_output(&output.stderr);
            Ok((exit_code, stdout, stderr))
        }
        Ok(Err(e)) => Err(RunCommandError::Wait {
            program: program.to_string(),
            source: e,
        }),
        Err(_) => Err(RunCommandError::Timeout {
            program: program.to_string(),
            timeout,
        }),
    }
}

/// 从 lint 输出中统计错误数量
fn count_errors(output: &str) -> usize {
    // 常见 lint 错误标记
    let markers = ["error", "ERROR", "Error[E", "warning: unused", "FAILED"];
    output
        .lines()
        .filter(|line| markers.iter().any(|m| line.contains(m)))
        .count()
        .max(1)
}

/// 从测试输出中统计失败数量
fn count_test_failures(output: &str, project_type: &ProjectType) -> usize {
    match project_type {
        ProjectType::Rust => {
            // cargo test: "test result: FAILED. X passed; Y failed;"
            for line in output.lines() {
                if line.contains("test result:") && line.contains("FAILED") {
                    if let Some(failed_start) = line.find("failed") {
                        let before = &line[..failed_start];
                        if let Some(num) = before
                            .rsplit(|c: char| !c.is_ascii_digit())
                            .find(|s| !s.is_empty())
                        {
                            if let Ok(n) = num.parse::<usize>() {
                                return n;
                            }
                        }
                    }
                    return 1;
                }
            }
            1
        }
        ProjectType::Python => {
            // pytest: "X failed, Y passed"
            output
                .lines()
                .filter(|l| l.contains("FAILED") || l.contains("failed"))
                .count()
                .max(1)
        }
        ProjectType::JavaScript => output
            .lines()
            .filter(|l| l.contains("failing") || l.contains("FAIL "))
            .count()
            .max(1),
        ProjectType::Go => output.lines().filter(|l| l.contains("FAIL")).count().max(1),
        ProjectType::Unknown => 1,
    }
}

/// 生成反馈给 Agent 的消息
///
/// 将 lint/test 结果格式化为消息指导 Agent：
/// - 存在真实失败（!passed 且非 skipped）→ 警告并要求修复；
/// - 全部只是跳过（如 PHP 等无内置检查的项目）→ 中性信息提示，明确"无需修复"，
///   避免模型把自动检查缺失误判为代码缺陷、反复做无意义动作（v1.0.326 实测问题）。
pub fn format_feedback(results: &[PostEditResult]) -> Option<String> {
    // 真实失败（命令确实运行且返回非零）
    let hard_failures: Vec<&PostEditResult> =
        results.iter().filter(|r| !r.passed && !r.skipped).collect();
    // 仅跳过（未运行，非缺陷）
    let skipped: Vec<&PostEditResult> = results.iter().filter(|r| r.skipped).collect();

    if hard_failures.is_empty() {
        if skipped.is_empty() {
            return None;
        }
        // 全是跳过：中性告知，不写"发现问题/请修复"
        let mut feedback = String::from("ℹ️ 编辑后自动检查未执行（非代码错误，无需修复）：\n\n");
        for result in &skipped {
            let noun = if result.check_type == "test" {
                "测试"
            } else {
                "检查"
            };
            feedback.push_str(&format!(
                "【{}】{}已跳过：{}\n\n",
                result.check_type,
                noun,
                result.output.trim()
            ));
        }
        return Some(feedback);
    }

    let mut feedback = String::new();
    feedback.push_str("⚠️ 编辑后检查发现问题，请修复：\n\n");

    for result in hard_failures {
        // 截断过长的输出，只保留前 2000 字节的安全字符边界
        let output_display = if result.output.len() > 2000 {
            // 使用 char_indices 找到不超过 2000 字节的最大字符边界
            // 避免在多字节 UTF-8 字符（如中文/emoji）中间切片导致 panic
            let end = result
                .output
                .char_indices()
                .take_while(|(i, _)| *i <= 2000)
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(0);
            format!("{}...(输出已截断)", &result.output[..end])
        } else {
            result.output.trim().to_string()
        };

        feedback.push_str(&format!(
            "【{}】{} 个错误\n```\n{}\n```\n\n",
            result.check_type, result.error_count, output_display
        ));
    }

    // 夹杂的跳过项中性附注（不作为必须修复的问题）
    for result in &skipped {
        let noun = if result.check_type == "test" {
            "测试"
        } else {
            "检查"
        };
        feedback.push_str(&format!(
            "【{}】{}已跳过（非错误）：{}\n\n",
            result.check_type,
            noun,
            result.output.trim()
        ));
    }

    feedback.push_str("请根据上述错误信息修复代码。");

    Some(feedback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_project_type_rust() {
        let temp = std::env::temp_dir();
        let rust_dir = temp.join("test_rust_project");
        std::fs::create_dir_all(&rust_dir).unwrap();
        std::fs::write(rust_dir.join("Cargo.toml"), "[package]\nname = \"test\"\n").unwrap();
        assert_eq!(detect_project_type(&rust_dir), ProjectType::Rust);
        std::fs::remove_dir_all(&rust_dir).ok();
    }

    #[test]
    fn test_detect_language_from_file() {
        assert_eq!(detect_language_from_file("main.rs"), Some("rust"));
        assert_eq!(detect_language_from_file("app.py"), Some("python"));
        assert_eq!(detect_language_from_file("index.ts"), Some("javascript"));
        assert_eq!(detect_language_from_file("main.go"), Some("go"));
        assert_eq!(detect_language_from_file("readme.md"), None);
    }

    #[test]
    fn test_format_feedback_no_failures() {
        let results = vec![PostEditResult::lint_passed(), PostEditResult::test_passed()];
        assert!(format_feedback(&results).is_none());
    }

    #[test]
    fn test_format_feedback_with_failures() {
        let results = vec![
            PostEditResult::lint_passed(),
            PostEditResult::test_failed("test result: FAILED. 0 passed; 2 failed;".to_string(), 2),
        ];
        let feedback = format_feedback(&results).unwrap();
        assert!(feedback.contains("test"));
        assert!(feedback.contains("2 个错误"));
        assert!(feedback.contains("FAILED"));
    }

    #[test]
    fn test_count_test_failures_rust() {
        let output = "running 3 tests\ntest foo ... ok\ntest bar ... FAILED\ntest baz ... FAILED\n\ntest result: FAILED. 1 passed; 2 failed;";
        assert_eq!(count_test_failures(output, &ProjectType::Rust), 2);
    }

    /// Bug C2 回归测试：test_skipped 应该 passed=false, skipped=true
    #[test]
    fn test_skipped_not_reported_as_passed() {
        let r = PostEditResult::test_skipped("pytest 未安装".to_string());
        assert!(!r.passed, "skipped 不应被误报为 passed");
        assert!(r.skipped);
        assert_eq!(r.error_count, 0);
        assert!(r.output.contains("pytest"));
    }

    /// Bug C2 回归测试：test_skipped 必须能被 format_feedback 反馈给 Agent
    #[test]
    fn test_format_feedback_includes_skipped() {
        let results = vec![PostEditResult::test_skipped("pytest 未安装".to_string())];
        let feedback = format_feedback(&results);
        assert!(
            feedback.is_some(),
            "skipped 必须被反馈，不能像 passed 那样被忽略"
        );
        let msg = feedback.unwrap();
        assert!(msg.contains("跳过"), "反馈应明确标注'跳过'");
        assert!(msg.contains("pytest"));
    }

    /// Bug C2 回归测试：test_passed 仍不应被反馈（避免回归）
    #[test]
    fn test_format_feedback_passed_still_silent() {
        let results = vec![PostEditResult::lint_passed(), PostEditResult::test_passed()];
        assert!(format_feedback(&results).is_none());
    }

    /// v1.0.326：全是 skipped（如 PHP 项目无内置检查）时必须是中性提示，
    /// 不得出现"发现问题/请修复"，否则模型会把检查缺失误判为代码缺陷
    #[test]
    fn test_format_feedback_all_skipped_is_neutral() {
        let results = vec![
            PostEditResult::lint_skipped("项目类型暂无内置 linter".to_string()),
            PostEditResult::test_skipped("项目类型暂无内置测试框架".to_string()),
        ];
        let msg = format_feedback(&results).unwrap();
        assert!(
            msg.contains("无需修复"),
            "全 skip 应明确无需修复，实际: {}",
            msg
        );
        assert!(
            !msg.contains("请修复"),
            "全 skip 不得要求修复，实际: {}",
            msg
        );
        assert!(
            !msg.contains("发现问题"),
            "全 skip 不得称发现问题，实际: {}",
            msg
        );
    }

    /// v1.0.326：真实失败与跳过混合时仍必须要求修复（不能因去噪放松硬失败）
    #[test]
    fn test_format_feedback_hard_failure_with_skip_still_warns() {
        let results = vec![
            PostEditResult::test_failed("FAILED x".to_string(), 1),
            PostEditResult::lint_skipped("无 linter".to_string()),
        ];
        let msg = format_feedback(&results).unwrap();
        assert!(msg.contains("请根据上述错误信息修复代码"));
        assert!(msg.contains("1 个错误"));
        assert!(msg.contains("非错误"), "skip 项应中性附注，实际: {}", msg);
    }

    /// v1.0.481：只能把"工具不存在/未安装"的明确输出识别为工具缺失。
    /// 测试自身输出 "No such file or directory" 时不能被误判为跳过。
    #[test]
    fn test_tool_unavailable_detection_is_conservative() {
        assert!(looks_like_tool_unavailable(
            "'npx' is not recognized as an internal or external command"
        ));
        assert!(looks_like_tool_unavailable(
            "'npx' 不是内部或外部命令，也不是可运行的程序"
        ));
        // npx --no-install 在项目未安装 eslint/prettier 时的固定输出
        assert!(looks_like_tool_unavailable(
            "npm error npx canceled due to missing packages and no YES option: [\"eslint@10.13.0\"]"
        ));
        assert!(!looks_like_tool_unavailable(
            "error[E0308]: mismatched types"
        ));
        assert!(
            !looks_like_tool_unavailable("No such file or directory"),
            "通用错误文本可能来自测试本身，不能据此判定工具缺失"
        );
    }

    /// v1.0.481：直接调用 rustfmt 时必须带上最近的 Cargo.toml 里的 edition，
    /// 否则 2021 语法会被按 2015 解析。
    #[test]
    fn test_detect_rust_edition_from_nearest_manifest() {
        let temp = std::env::temp_dir().join(format!(
            "sinocode_edition_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let crate_dir = temp.join("crate_a");
        let nested = crate_dir.join("src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .unwrap();

        assert_eq!(detect_rust_edition(&nested.join("lib.rs")), "2018");
        std::fs::remove_dir_all(&temp).ok();
    }

    /// v1.0.481：格式化只作用于本次编辑的源文件。
    /// 空路径 / 与项目语言不匹配的文件必须跳过，而不是对全项目执行 formatter。
    #[tokio::test]
    async fn test_format_code_skips_out_of_scope_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();

        let empty = format_code(dir.path(), "").await;
        assert!(empty.skipped && !empty.passed);

        let doc = format_code(dir.path(), "README.md").await;
        assert!(doc.skipped && !doc.passed);
        assert!(doc.output.contains("跳过格式化"));
    }

    /// v1.0.481：spawn 失败必须被标记为"工具不可用"，以便调用方给出
    /// "请确认已安装"而不是"代码有问题"的反馈。
    #[tokio::test]
    async fn test_run_command_spawn_error_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let err = run_command(
            "sinocode_no_such_tool_xyz",
            &[],
            dir.path(),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(err.is_unavailable());
        assert!(err.to_string().contains("无法启动命令"));
    }
}
