// =============================================================================
// SinoCode Core - 编辑后钩子（Auto-lint / Auto-test）
// =============================================================================
// 自动 lint 和自动测试修复机制：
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

/// 按**被编辑文件自身所属的子项目**判定项目类型（而非整个工作区根）。
///
/// 【为什么必须分文件判定】旧实现只看 `working_dir/Cargo.toml`：本仓库是 Rust
/// workspace，根目录有 `Cargo.toml`，于是编辑 `gui/src/components/ChatPanel.tsx`
/// 也会被判成 Rust 项目，进而 `auto_test_after_edit` 在编辑关键路径上跑
/// `cargo test`（`TEST_TIMEOUT=600s`）。2026-11-27 17:1x–17:29 GUI 会话实证：
/// 53 次 edit/write 中 27 次耗时 ≥30s、累计 4754 秒，单次最长 423 秒，只改了一个
/// 字符。更糟的是 `cargo test` 的失败输出挂在「编辑后检查发现问题」下返回给模型，
/// 而错误全在别人未提交的 Rust 代码里（E0521/E0505/E0308/E0597），模型据此怀疑
/// 自己的 `.tsx` 改动、反复重读文件核对 —— 26 分钟 94 次调用零写入的空转燃料。
///
/// 判定顺序：从被编辑文件所在目录开始向上查找，**最近的**标志文件所属语言即
/// 该文件的项目类型（`gui/package.json` 比根 `Cargo.toml` 更近 → JavaScript）。
/// 找不到任何标志文件时退回工作区根判定，保持旧行为不破坏单语言仓库。
pub fn detect_project_type_for_file(working_dir: &Path, edited_file: &str) -> ProjectType {
    // 语言与项目类型的映射：先由扩展名给出语言，再用最近的标志文件确认该语言可信。
    // 扩展名无法识别时（如 .md/.json）不做项目级检查，避免拿全量测试去验证无关文件。
    let Some(language) = detect_language_from_file(edited_file) else {
        return ProjectType::Unknown;
    };

    // 定位被编辑文件所在目录（相对路径以工作区根为基准）。
    let path = Path::new(edited_file);
    let mut cursor = if path.is_absolute() {
        path.parent().map(Path::to_path_buf)
    } else {
        let joined = working_dir.join(path);
        joined.parent().map(Path::to_path_buf)
    };

    while let Some(dir) = cursor {
        if let Some(kind) = project_type_at(&dir) {
            // 只接受与文件语言一致的项目类型：`.tsx` 落在 Rust 子目录里时不跑 cargo。
            if language_matches_project(language, &kind) {
                return kind;
            }
            // 不匹配（例如被编辑的是 .md、或子目录里的 package.json 但文件是 .rs）
            // 继续向上找，最终退回根判定。
        }
        if dir == working_dir || dir.parent().is_none() {
            break;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }

    // 兜底：根目录判定，但同样要求与文件语言一致；不一致则视为 Unknown（跳过
    // 项目级检查），宁可少跑一次全量测试，也不要把无关项目的错误塞给模型。
    let root_kind = detect_project_type(working_dir);
    if language_matches_project(language, &root_kind) {
        root_kind
    } else {
        ProjectType::Unknown
    }
}

/// 读取单个目录下的标志文件，返回该目录的项目类型（无标志文件返回 None）。
fn project_type_at(dir: &Path) -> Option<ProjectType> {
    if dir.join("Cargo.toml").exists() {
        return Some(ProjectType::Rust);
    }
    if dir.join("pyproject.toml").exists()
        || dir.join("setup.py").exists()
        || dir.join("requirements.txt").exists()
    {
        return Some(ProjectType::Python);
    }
    if dir.join("package.json").exists() {
        return Some(ProjectType::JavaScript);
    }
    if dir.join("go.mod").exists() {
        return Some(ProjectType::Go);
    }
    None
}

/// 文件语言与项目类型是否一致（决定该文件是否适合用该项目级命令验证）。
fn language_matches_project(language: &str, project: &ProjectType) -> bool {
    matches!(
        (language, project),
        ("rust", ProjectType::Rust)
            | ("python", ProjectType::Python)
            | ("javascript", ProjectType::JavaScript)
            | ("go", ProjectType::Go)
    )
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
    // 按被编辑文件所属子项目判定（见 detect_project_type_for_file 的说明）：
    // 在 Rust 根目录编辑 gui/ 下的 .tsx 时，必须跑 eslint 而不是 cargo clippy。
    let project_type = detect_project_type_for_file(working_dir, _edited_file);
    debug!("运行 lint 检查，项目类型: {:?}", project_type);

    let (program, args, command_dir) = match project_type {
        ProjectType::Rust => (
            "cargo",
            vec![
                "clippy".to_string(),
                "--".to_string(),
                "-D".to_string(),
                "warnings".to_string(),
            ],
            nearest_cargo_package(working_dir, _edited_file)
                .map(|(_, dir)| dir)
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        // v1.0.603：Python 同样只检查被编辑文件（`ruff check .` 是整目录扫描，
        // 在编辑关键路径上既慢又会把无关文件的问题算到本次编辑）。
        ProjectType::Python => (
            "ruff",
            vec!["check".to_string(), _edited_file.to_string()],
            nearest_dir_with(working_dir, _edited_file, "pyproject.toml")
                .or_else(|| nearest_dir_with(working_dir, _edited_file, "setup.py"))
                .or_else(|| nearest_dir_with(working_dir, _edited_file, "requirements.txt"))
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        // --no-install：npx 默认会在包缺失时交互式询问是否安装（CI/无 TTY 下会挂起），
        // 也可能在用户不知情时把包装进缓存。自动检查只应使用项目已有的 eslint。
        //
        // v1.0.603：只检查**被编辑的那个文件**，不再对 `eslint .` 做整目录扫描。
        // 编辑关键路径上的 lint 必须是 O(单文件)：整目录 eslint 在本仓库要数十秒，
        // 且会把他人未提交文件的问题算到本次编辑上（与 auto_test 的同类缺陷）。
        ProjectType::JavaScript => {
            let package_dir = nearest_dir_with(working_dir, _edited_file, "package.json")
                .unwrap_or_else(|| working_dir.to_path_buf());
            // 相对该包根的文件路径（eslint 在包根下按相对路径解析）
            let rel = Path::new(_edited_file);
            let abs = if rel.is_absolute() {
                rel.to_path_buf()
            } else {
                working_dir.join(rel)
            };
            let rel_owned = abs
                .strip_prefix(&package_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| _edited_file.replace('\\', "/"));
            (
                "npx",
                vec!["--no-install".to_string(), "eslint".to_string(), rel_owned],
                package_dir,
            )
        }
        ProjectType::Go => (
            "go",
            vec!["vet".to_string(), "./...".to_string()],
            nearest_dir_with(working_dir, _edited_file, "go.mod")
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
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

    match run_command(program, &args, &command_dir, LINT_TIMEOUT).await {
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

    run_test_command(project_type, working_dir, program, args).await
}

/// 编辑关键路径上的测试入口：按**被编辑文件**所属子项目选择命令，并把命令限制
/// 在「与本次编辑相关的最小范围」。
///
/// 【为什么不能沿用 `run_tests`】`run_tests` 是整仓语义（`cargo test` 全量、
/// `npm test` 全量），适合显式验证步骤，绝不能放在每次编辑的关键路径上：
/// 2026-11-27 GUI 会话实证，27 次慢编辑累计 4754 秒，其中 423 秒只是为一个字符
/// 的改动在跑全量 Rust 测试。
///
/// 分级策略：
/// - **Rust**：`cargo check -p <crate>`（编译校验），不做全量 `cargo test`。
/// - **JS/TS**：仅当存在同名测试文件时跑 `vitest run <该测试文件>`；没有则明确跳过。
/// - **Python / Go**：`pytest -x <file>` / `go build ./...`。
/// - 无法判定所属子项目 → 跳过并说明（不拿全量测试兜底）。
pub async fn run_tests_for_file(working_dir: &Path, edited_file: &str) -> PostEditResult {
    let project_type = detect_project_type_for_file(working_dir, edited_file);
    if project_type == ProjectType::Unknown {
        // 无法判定所属项目：明确跳过，避免把无关项目的全量测试结果糊到本次编辑上。
        return PostEditResult::test_skipped(format!(
            "未能由被编辑文件判定所属子项目（{edited_file}），未执行自动测试；\
             可按需手动运行该文件所属项目的测试"
        ));
    }

    match project_type {
        ProjectType::Rust => {
            let Some((crate_name, crate_dir)) = nearest_cargo_package(working_dir, edited_file)
            else {
                return PostEditResult::test_skipped(format!(
                    "未能定位 {edited_file} 所属的 Cargo 包，未执行自动编译校验"
                ));
            };
            info!("编辑后编译校验: cargo check -p {crate_name}");
            let args = vec![
                "check".to_string(),
                "-p".to_string(),
                crate_name,
                "--message-format=short".to_string(),
            ];
            let result = run_test_command(ProjectType::Rust, &crate_dir, "cargo", args).await;
            // 只有错误出现在**被编辑文件**里才算本次编辑引入的回归，其余降级为统计，
            // 避免把工作区里他人未提交代码的错误当成"请修复"塞给模型。
            PostEditResult {
                check_type: "test".to_string(),
                passed: result.passed,
                output: filter_errors_by_file(&result.output, edited_file),
                error_count: result.error_count,
                skipped: result.skipped,
            }
        }
        ProjectType::JavaScript => {
            let Some(test_file) = find_sibling_test_file(working_dir, edited_file) else {
                return PostEditResult::test_skipped(format!(
                    "未找到 {edited_file} 对应的测试文件（同目录 *.test.ts(x)/*.spec.ts(x) 或 \
                     __tests__/），未执行自动测试；不要为此新建无关测试文件"
                ));
            };
            let Some(package_dir) = nearest_dir_with(working_dir, edited_file, "package.json")
            else {
                return PostEditResult::test_skipped(format!(
                    "未能定位 {edited_file} 所属的 package.json，未执行自动测试"
                ));
            };
            // 只跑与该文件对应的测试，绝不跑全量（全量 vitest 在本仓库约 40s+）。
            let rel = test_file
                .strip_prefix(&package_dir)
                .unwrap_or(test_file.as_path())
                .to_string_lossy()
                .replace('\\', "/");
            info!("编辑后单文件测试: vitest run {rel}");
            let args = vec!["vitest".to_string(), "run".to_string(), rel];
            let result = run_test_command(ProjectType::JavaScript, &package_dir, "npx", args).await;
            PostEditResult {
                check_type: "test".to_string(),
                passed: result.passed,
                output: filter_errors_by_file(&result.output, edited_file),
                error_count: result.error_count,
                skipped: result.skipped,
            }
        }
        ProjectType::Python => {
            let args = vec!["-x".to_string(), edited_file.to_string()];
            return run_test_command(ProjectType::Python, working_dir, "pytest", args).await;
        }
        ProjectType::Go => {
            let args = vec!["build".to_string(), "./...".to_string()];
            return run_test_command(ProjectType::Go, working_dir, "go", args).await;
        }
        ProjectType::Unknown => unreachable!("Unknown 已在上方提前返回"),
    }
}

/// 由被编辑文件向上定位最近的 Cargo 包，返回 `(包名, 包目录)`。
///
/// 包名取自该目录 `Cargo.toml` 的 `[package].name`；workspace 根只有
/// `[workspace]` 没有 `[package]`，因此会自动命中真正的 crate 目录。
fn nearest_cargo_package(
    working_dir: &Path,
    edited_file: &str,
) -> Option<(String, std::path::PathBuf)> {
    let mut cursor = Some(containing_dir(working_dir, edited_file)?);
    while let Some(dir) = cursor {
        let manifest = dir.join("Cargo.toml");
        if manifest.exists() {
            if let Ok(content) = std::fs::read_to_string(&manifest) {
                if let Ok(value) = toml::from_str::<toml::Value>(&content) {
                    if let Some(name) = value
                        .get("package")
                        .and_then(|p| p.get("name"))
                        .and_then(|n| n.as_str())
                    {
                        return Some((name.to_string(), dir));
                    }
                }
            }
        }
        if dir == working_dir || dir.parent().is_none() {
            break;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }
    None
}

/// 由被编辑文件向上定位最近一个包含指定标志文件的目录。
fn nearest_dir_with(
    working_dir: &Path,
    edited_file: &str,
    marker: &str,
) -> Option<std::path::PathBuf> {
    let mut cursor = Some(containing_dir(working_dir, edited_file)?);
    while let Some(dir) = cursor {
        if dir.join(marker).exists() {
            return Some(dir);
        }
        if dir == working_dir || dir.parent().is_none() {
            break;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }
    None
}

/// 被编辑文件所在的绝对目录（相对路径以工作区根为基准补全）。
fn containing_dir(working_dir: &Path, edited_file: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(edited_file);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    // 文件可能尚不存在（如新建），此时用父目录。
    if abs.is_dir() {
        Some(abs)
    } else {
        abs.parent().map(Path::to_path_buf)
    }
}

/// 执行测试/编译校验命令并归类结果（`run_tests` 与 `run_tests_for_file` 共用）。
async fn run_test_command(
    project_type: ProjectType,
    cwd: &Path,
    program: &str,
    args: Vec<String>,
) -> PostEditResult {
    match run_command(program, &args, cwd, TEST_TIMEOUT).await {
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

/// 查找与被编辑源文件相关的测试文件。
///
/// 覆盖工程里真实使用的三种布局（实测 `gui/src/components/`）：
/// - 同目录 `X.test.ts(x)` / `X.spec.ts(x)`（严格同名）；
/// - 同目录 `X.<主题>.test.ts(x)`（如 `ChatPanel.steer.test.tsx`、
///   `Settings.providerDialog.test.ts`）——组件名后跟 `.<段>.test`；
/// - 同目录 `__tests__/X.test.ts(x)`。
///
/// 找不到返回 None（调用方据此跳过，而不是退回全量测试）。
fn find_sibling_test_file(working_dir: &Path, edited_file: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(edited_file);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    let dir = abs.parent()?;
    let stem = abs.file_stem()?.to_string_lossy().to_string();
    // 编辑测试文件自身时不再找"它的测试"，避免自我递归。
    if stem.ends_with(".test") || stem.ends_with(".spec") {
        return None;
    }

    // 1) 严格同名优先（最相关）
    const EXTS: [&str; 4] = ["ts", "tsx", "js", "jsx"];
    for ext in EXTS {
        for suffix in [".test", ".spec"] {
            let candidate = dir.join(format!("{stem}{suffix}.{ext}"));
            if candidate.exists() {
                return Some(candidate);
            }
            let nested = dir.join("__tests__").join(format!("{stem}{suffix}.{ext}"));
            if nested.exists() {
                return Some(nested);
            }
        }
    }

    // 2) `X.<主题>.test.ts(x)`：必须以下一个字符是 `.` 为界，避免把
    //    `ChatPanelX.test.tsx` 误配给 `ChatPanel.tsx`。
    let prefix = format!("{stem}.");
    let mut themed: Option<std::path::PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut candidates: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                    return false;
                };
                // 只取文件，不递归子目录
                if !p.is_file() || !name.starts_with(&prefix) {
                    return false;
                }
                EXTS.iter().any(|ext| {
                    name.ends_with(&format!(".test.{ext}"))
                        || name.ends_with(&format!(".spec.{ext}"))
                })
            })
            .collect();
        // 命多个时取字典序第一个（稳定、可预期），不随机挑
        candidates.sort();
        themed = candidates.into_iter().next();
    }
    themed
}

/// 从检查输出里剔除非被编辑文件的错误行，只保留与该文件相关的部分。
///
/// `cargo check -p` / `vitest` 的输出都可能包含其它文件的既有问题（尤其多 Agent
/// 并行改同一工作树时）。旧实现把这些错误原样挂在「编辑后检查发现问题，请修复」
/// 下返回，模型会误以为是自己引入的，转而修改无关文件——2026-11-27 会话中 26 次
/// `.tsx` 编辑都带着别人未提交代码的 Rust 错误，正是空转的主要燃料之一。
fn filter_errors_by_file(output: &str, edited_file: &str) -> String {
    if output.trim().is_empty() {
        return String::new();
    }
    let normalized = edited_file.replace('\\', "/");
    let normalized = normalized.trim_start_matches("./");

    // 归属判定不能只用**文件名**：本仓库有 4 个 `config.rs`
    // （core / sandbox / server / gui commands），只比文件名会把别人的错误留下。
    // 用「路径后缀」判定：从被编辑文件的相对路径逐级加长后缀，取最长匹配，
    // 至少要求 2 段（`src/config.rs`），避免仅凭 `config.rs` 命中同名的无关文件。
    let segments: Vec<&str> = normalized.split('/').collect();
    let candidates: Vec<String> = if segments.len() >= 2 {
        (2..=segments.len())
            .map(|n| segments[segments.len() - n..].join("/"))
            .collect()
    } else {
        vec![normalized.to_string()]
    };

    // 先把输出切成「错误块」再判定归属：cargo 的一条错误往往是
    // `error[E0308]: ...` + ` --> path:line:col` + 若干 `  |` 行，
    // 只有块头含文件路径；逐行判定会把续行误留或误删，归属不清。
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    for line in output.lines() {
        let starts_block = line.starts_with("error")
            || line.starts_with("warning")
            || line.contains(": error ")
            || line.starts_with("FAILED")
            || line.contains("FAILED");
        if starts_block || blocks.is_empty() {
            blocks.push(vec![line]);
        } else if let Some(last) = blocks.last_mut() {
            last.push(line);
        }
    }

    let mut relevant: Vec<String> = Vec::new();
    let mut unrelated = 0usize;
    let mut unrelated_files: Vec<String> = Vec::new();

    for block in blocks {
        let joined = block.join("\n");
        let joined_normalized = joined.replace('\\', "/");
        // 该块是否提到被编辑文件（按最长后缀优先）
        let belongs = candidates
            .iter()
            .any(|suffix| joined_normalized.contains(suffix.as_str()));
        if belongs {
            relevant.push(joined);
            continue;
        }
        // 与本文件无关：只统计，不把正文回给模型（否则模型会去修无关文件）。
        if joined.contains("error") || joined.contains("ERROR") || joined.contains("FAILED") {
            unrelated += 1;
            if let Some(path) = extract_error_path(&joined) {
                if !unrelated_files.contains(&path) {
                    unrelated_files.push(path);
                }
            }
        } else if joined.trim().is_empty() {
            continue;
        } else {
            // 既非错误也非空白（如 vitest 的统计行）：保留，避免吞掉有用信息。
            relevant.push(joined);
        }
    }

    let mut out = relevant.join("\n\n");
    if unrelated > 0 {
        let files_note = if unrelated_files.is_empty() {
            String::new()
        } else {
            format!("，涉及 {}", truncate_files(&unrelated_files))
        };
        out.push_str(&format!(
            "\n\n[已省略 {unrelated} 段与本次编辑无关的错误{files_note}。\
             这些不是本次改动引入的，不要为此修改无关文件。]"
        ));
    }
    out
}

/// 从一个错误块里提取出错文件路径。
///
/// 覆盖三种真实格式：
/// - ` --> crates/x/src/lib.rs:12:3`（rustc）
/// - `src/a.ts(12,3): error TS2322`（tsc）
/// - `File "x.py", line 3, in`（pytest）
fn extract_error_path(block: &str) -> Option<String> {
    if let Some(pos) = block.find("--> ") {
        let tail = &block[pos + 4..];
        let path = tail.split(':').next().unwrap_or(tail).trim();
        if !path.is_empty() {
            return Some(path.to_string());
        }
    }
    if let Some(pos) = block.find(": error ") {
        let head = &block[..pos];
        let path = head.split('(').next().unwrap_or(head).trim();
        let looks_like_path = !path.is_empty()
            && (path.contains('/') || path.ends_with(".ts") || path.ends_with(".tsx"));
        if looks_like_path {
            return Some(path.to_string());
        }
    }
    if let Some(pos) = block.find("File \"") {
        let tail = &block[pos + 6..];
        if let Some(end) = tail.find('"') {
            let path = &tail[..end];
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// 无关文件清单的有界展示（最多 3 个，避免反馈膨胀）。
fn truncate_files(files: &[String]) -> String {
    let head: Vec<&str> = files.iter().take(3).map(String::as_str).collect();
    if files.len() > 3 {
        format!("{} 等 {} 个文件", head.join("、"), files.len())
    } else {
        head.join("、")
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
    if edited_file.trim().is_empty() {
        return PostEditResult::lint_skipped("未识别到被编辑文件，跳过格式化".to_string());
    }

    // 与 lint/test 一致：按被编辑文件所属子项目判定。旧实现只看工作区根的
    // `Cargo.toml`，Rust workspace 根下编辑 `gui/**/*.tsx` 会直接跳过 prettier。
    let project_type = detect_project_type_for_file(working_dir, edited_file);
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

    let file_path = if Path::new(edited_file).is_absolute() {
        Path::new(edited_file).to_path_buf()
    } else {
        working_dir.join(edited_file)
    };
    let file_arg = file_path.to_string_lossy().to_string();

    let (program, args, command_dir) = match project_type {
        ProjectType::Rust => (
            "rustfmt",
            vec![
                "--edition".to_string(),
                detect_rust_edition(&file_path),
                file_arg,
            ],
            nearest_cargo_package(working_dir, edited_file)
                .map(|(_, dir)| dir)
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        ProjectType::Python => (
            "ruff",
            vec!["format".to_string(), file_arg],
            nearest_dir_with(working_dir, edited_file, "pyproject.toml")
                .or_else(|| nearest_dir_with(working_dir, edited_file, "setup.py"))
                .or_else(|| nearest_dir_with(working_dir, edited_file, "requirements.txt"))
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        ProjectType::JavaScript => (
            "npx",
            vec![
                // 与 lint 同理：缺包时不要交互式询问或偷偷安装。
                "--no-install".to_string(),
                "prettier".to_string(),
                "--write".to_string(),
                file_arg,
            ],
            nearest_dir_with(working_dir, edited_file, "package.json")
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        ProjectType::Go => (
            "gofmt",
            vec!["-w".to_string(), file_arg],
            nearest_dir_with(working_dir, edited_file, "go.mod")
                .unwrap_or_else(|| working_dir.to_path_buf()),
        ),
        ProjectType::Unknown => unreachable!("未知项目类型已在上方提前返回"),
    };

    match run_command(program, &args, &command_dir, FORMAT_TIMEOUT).await {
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
        || output.contains("npm error 400")
        || output.contains("npm error network")
        || output.contains("ENOTFOUND")
        || output.contains("ECONNREFUSED")
        || output.contains("Proxy connect error")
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
            // v1.0.603：编辑关键路径用的是 `cargo check -p`（不是 cargo test），
            // 失败输出里没有 "test result: FAILED"，而是 `error[E0308]: ...` +
            // `error: could not compile ...`。按错误条数计数，否则永远返回 1、
            // 把"3 个编译错误"显示成"1 个错误"，误导模型判断修复进度。
            let compile_errors = output
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    t.starts_with("error[") || t.starts_with("error: ")
                })
                .count();
            compile_errors.max(1)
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
        // npx 在无本地包时仍会访问 registry；代理/网络不可达时 npm 以非零退出，
        // 这是「工具拿不到」而非「代码有错」，必须中性跳过（2026-12-19 发布门实测）。
        assert!(looks_like_tool_unavailable(
            "npm error code E400\nnpm error 400 Proxy connect error: connect ENOBUFS 111.7.90.54:443 - GET https://registry.npmmirror.com/prettier"
        ));
        assert!(looks_like_tool_unavailable(
            "npm error network request to https://registry.npmjs.org/prettier failed, reason: getaddrinfo ENOTFOUND registry.npmjs.org"
        ));
        assert!(looks_like_tool_unavailable("npm error code ECONNREFUSED"));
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

    /// v1.0.603 回归：`cargo check -p` 的编译错误必须按条数计数。
    ///
    /// 编辑关键路径从全量 `cargo test` 改成 `cargo check -p` 后，失败输出里
    /// 没有 `test result: FAILED`（旧实现只认这个），会一路落到 `return 1`，
    /// 把"3 个编译错误"报成"1 个错误"，误导模型判断修复进度。
    #[test]
    fn test_count_test_failures_rust_cargo_check() {
        let out = "error[E0308]: mismatched types
 --> crates/x/src/a.rs:10:9
error[E0425]: cannot find value `y` in this scope
 --> crates/x/src/b.rs:3:5
error: could not compile `sinocode-core` (lib) due to 2 previous errors
";
        assert_eq!(
            count_test_failures(out, &ProjectType::Rust),
            3,
            "两条 error[] + 一条 error: 汇总行"
        );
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

    /// R4 回归（2026-11-27 空转会话）：Rust workspace 根目录下编辑 `gui/` 里的
    /// `.tsx` 必须判成 JavaScript（跑 eslint / 相关 vitest），**不得**判成 Rust
    /// 后在编辑关键路径上跑 `cargo clippy` + 全量 `cargo test`（单次可达数分钟）。
    ///
    /// 复核补强：格式化同样按被编辑文件判定；Rust workspace 根下的 `.tsx` 必须
    /// 走 prettier，且 eslint / prettier 都在最近的 `package.json` 目录执行。
    #[test]
    fn test_detect_project_type_for_file_prefers_nearest_subproject() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        // 模拟本仓库结构：根是 Rust workspace，gui/ 是独立 npm 包。
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::create_dir_all(root.join("gui/src/components")).unwrap();
        std::fs::write(root.join("gui/package.json"), "{\"name\":\"gui\"}").unwrap();

        let tsx = "gui/src/components/ChatPanel.tsx";
        assert_eq!(
            detect_project_type_for_file(root, tsx),
            ProjectType::JavaScript,
            "gui 下的 .tsx 必须按最近的 package.json 判成 JavaScript"
        );

        // 同仓库里的 .rs 仍应是 Rust。
        std::fs::create_dir_all(root.join("crates/core/src")).unwrap();
        std::fs::write(
            root.join("crates/core/Cargo.toml"),
            "[package]\nname = \"sinocode-core\"\n",
        )
        .unwrap();
        assert_eq!(
            detect_project_type_for_file(root, "crates/core/src/lib.rs"),
            ProjectType::Rust
        );

        // 语言与子项目不匹配时必须跳过，而不是退回根判定跑全量测试。
        assert_eq!(
            detect_project_type_for_file(root, "README.md"),
            ProjectType::Unknown
        );
    }

    /// 复核回归：`format_code` 必须在子包目录执行 JS formatter，不能因为工作区
    /// 根有 `Cargo.toml` 就跳过 `.tsx` 的 prettier。
    #[tokio::test]
    async fn test_format_code_uses_subproject_for_tsx() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::create_dir_all(root.join("gui/src/components")).unwrap();
        std::fs::write(root.join("gui/package.json"), "{\"name\":\"gui\"}").unwrap();
        // 必须先写出目标文件：本机 npm 缓存里有 prettier 时 npx 会真的执行格式化，
        // 对不存在的文件报 "No files matching the pattern"，把「formatter 缺失应跳过」
        // 的断言变成环境依赖型 flaky（发布前 npm ci 后稳定失败）。
        std::fs::write(
            root.join("gui/src/components/Lonely.tsx"),
            "const lonely = 1;\n",
        )
        .unwrap();

        let result = format_code(root, "gui/src/components/Lonely.tsx").await;
        assert!(
            !result.output.contains("不是 Rust 项目的源文件"),
            "不得按工作区根把 .tsx 判成 Rust 源文件：{}",
            result.output
        );
        // 本机预装了 prettier 时命令会成功；未安装时只应中性跳过，不能误报代码错误。
        assert!(
            result.passed || result.skipped,
            "formatter 缺失只能是跳过，不能变成代码错误：{:?}",
            result
        );
    }

    /// R4 回归：由被编辑文件向上定位 Cargo 包名，供 `cargo check -p` 限定范围。
    #[test]
    fn test_nearest_cargo_package_resolves_crate_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::create_dir_all(root.join("crates/core/src")).unwrap();
        std::fs::write(
            root.join("crates/core/Cargo.toml"),
            "[package]\nname = \"my-core\"\n",
        )
        .unwrap();

        let (name, dir) =
            nearest_cargo_package(root, "crates/core/src/lib.rs").expect("应能定位 crate");
        assert_eq!(name, "my-core");
        assert_eq!(dir, root.join("crates/core"));

        // workspace 根只有 [workspace]，没有包名 → 必须继续向上/命中真实 crate，
        // 不能把根 manifest 当成包。
        assert!(nearest_cargo_package(root, "crates/missing/src/lib.rs").is_none());
    }

    /// R4 回归：同目录测试文件能被找到（`X.test.tsx` / `__tests__/X.test.ts`）。
    #[test]
    fn test_find_sibling_test_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join("gui/src/components");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("HotkeysPanel.tsx"), "export {}").unwrap();
        std::fs::write(dir.join("HotkeysPanel.test.tsx"), "").unwrap();

        let found = find_sibling_test_file(root, "gui/src/components/HotkeysPanel.tsx")
            .expect("应找到同名测试文件");
        assert!(found.ends_with("HotkeysPanel.test.tsx"));

        // 没有对应测试时必须返回 None（调用方据此跳过，而不是跑全量）。
        std::fs::write(dir.join("NoTest.tsx"), "export {}").unwrap();
        assert!(find_sibling_test_file(root, "gui/src/components/NoTest.tsx").is_none());

        // 编辑测试文件自身不应递归找"它的测试"。
        assert!(find_sibling_test_file(root, "gui/src/components/HotkeysPanel.test.tsx").is_none());
    }

    /// R4 回归：`X.<主题>.test.tsx` 形式的测试文件必须能被找到。
    ///
    /// 本仓库实测命名：`ChatPanel.steer.test.tsx`、`Settings.providerDialog.test.ts`。
    /// 旧实现只做 `X.test.tsx` 严格同名匹配，这些组件会被判为"无对应测试"而跳过
    /// 检查（或退回全量），等于该组件的编辑失去自动验证。
    #[test]
    fn test_find_sibling_test_file_themed_variant() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join("gui/src/components");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ChatPanel.tsx"), "export {}").unwrap();
        std::fs::write(dir.join("ChatPanel.steer.test.tsx"), "").unwrap();
        std::fs::write(dir.join("Settings.tsx"), "export {}").unwrap();
        std::fs::write(dir.join("Settings.providerDialog.test.ts"), "").unwrap();

        let found = find_sibling_test_file(root, "gui/src/components/ChatPanel.tsx")
            .expect("应找到 ChatPanel.steer.test.tsx");
        assert!(
            found.ends_with("ChatPanel.steer.test.tsx"),
            "实际={found:?}"
        );

        let found = find_sibling_test_file(root, "gui/src/components/Settings.tsx")
            .expect("应找到 Settings.providerDialog.test.ts");
        assert!(
            found.ends_with("Settings.providerDialog.test.ts"),
            "实际={found:?}"
        );

        // 前缀必须以下一个字符 `.` 为界：`ChatPanelX.test.tsx` 不得配给 ChatPanel.tsx
        std::fs::write(dir.join("ChatPanelX.test.tsx"), "").unwrap();
        let found = find_sibling_test_file(root, "gui/src/components/ChatPanel.tsx").unwrap();
        assert!(
            found.ends_with("ChatPanel.steer.test.tsx"),
            "不得误配 ChatPanelX.test.tsx，实际={found:?}"
        );
    }

    /// P1-2 回归：与本文件无关的错误必须折叠成一行统计，不能让模型以为是自己引入的。
    #[test]
    fn test_filter_errors_by_file_drops_unrelated() {
        let output = "\
error[E0308]: mismatched types
 --> gui/src-tauri/src/commands/chat.rs:749:28
  |
749 |         .set_user_input_tx(user_input_tx)
  |          ^^^^^^^^^^^^^^^^^ expected `Option<UnboundedSender<String>>`
";
        let filtered = filter_errors_by_file(output, "gui/src/components/ChatPanel.tsx");
        assert!(
            filtered.contains("与本次编辑无关的错误"),
            "无关错误必须折叠：{filtered}"
        );
        assert!(
            !filtered.contains("expected `Option<UnboundedSender<String>>`"),
            "无关错误的正文不得原样回给模型：{filtered}"
        );
        assert!(filtered.contains("chat.rs"), "应点出无关文件：{filtered}");
    }

    /// P1-2 回归：**同名文件不得互相误认**。
    ///
    /// 本仓库有 4 个 `config.rs`（core / sandbox / server / gui commands）。
    /// 旧实现只比文件名，编辑 `gui/src-tauri/src/commands/config.rs` 时，
    /// `crates/sinocode-core/src/config.rs` 的错误会被误判为"本文件"而原样回给
    /// 模型 → 模型去改别人的文件。改用路径后缀（≥2 段）判定。
    #[test]
    fn test_filter_errors_by_file_does_not_confuse_same_filename() {
        let output = "error[E0308]: mismatched types
 --> crates/sinocode-core/src/config.rs:120:9
  |
120 |     let x: u32 = \"s\";
  |            ^^^ expected `u32`, found `&str`
";
        let filtered = filter_errors_by_file(output, "gui/src-tauri/src/commands/config.rs");
        assert!(
            !filtered.contains("expected `u32`"),
            "同名但不同路径的错误不得被当成本文件错误：{filtered}"
        );
        assert!(
            filtered.contains("与本次编辑无关") || filtered.trim().is_empty(),
            "应折叠为无关统计：{filtered}"
        );

        // 本文件（同名且路径匹配）的错误仍必须保留
        let own = "error[E0308]: mismatched types
 --> gui/src-tauri/src/commands/config.rs:88:5
";
        let kept = filter_errors_by_file(own, "gui/src-tauri/src/commands/config.rs");
        assert!(
            kept.contains("config.rs:88:5"),
            "本文件错误必须保留：{kept}"
        );
    }

    /// P1-2 回归：本文件自身的错误必须保留（不能被过滤掉）。
    #[test]
    fn test_filter_errors_by_file_keeps_own_errors() {
        let output = "\
src/components/ChatPanel.tsx(4713,17): error TS2322: Type '(...) => Promise<void>' is not assignable
";
        let filtered = filter_errors_by_file(output, "gui/src/components/ChatPanel.tsx");
        assert!(
            filtered.contains("error TS2322"),
            "本文件错误必须保留：{filtered}"
        );
        assert!(!filtered.contains("与本次编辑无关"), "{filtered}");
    }

    /// R4 回归：`.tsx` 的自动测试必须是「单文件 vitest 或无对应测试即跳过」，
    /// 绝不能落到 Rust 全量 `cargo test` 上。
    #[tokio::test]
    async fn test_run_tests_for_file_tssx_never_runs_cargo() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::create_dir_all(root.join("gui/src/components")).unwrap();
        std::fs::write(root.join("gui/package.json"), "{\"name\":\"gui\"}").unwrap();
        std::fs::write(root.join("gui/src/components/Lonely.tsx"), "export {}").unwrap();

        let result = run_tests_for_file(root, "gui/src/components/Lonely.tsx").await;
        // 没有同名测试 → 跳过，且原因必须点明"未找到测试文件"，不能是 cargo 输出。
        assert!(result.skipped, "无对应测试时应跳过：{:?}", result);
        assert!(
            result.output.contains("未找到") && result.output.contains("测试文件"),
            "跳过原因必须明确：{}",
            result.output
        );
        assert!(
            !result.output.contains("cargo") && !result.output.contains("Compiling"),
            "绝不能在 .tsx 编辑路径上跑 cargo：{}",
            result.output
        );
    }
}
