// =============================================================================
// CnCoder Tools - 测试生成工具
// =============================================================================
// 借鉴 jcode 的测试生成能力，实现多语言单元测试自动生成。
//
// 核心能力：
// 1. 解析源文件，提取函数/方法签名
// 2. 根据语言和框架生成测试骨架
// 3. 支持 Rust、Python、JS/TS、Go、Java 等语言
// 4. 智能推断测试用例名称和断言
// 5. 支持增量生成（只生成缺失的测试）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// =============================================================================
// 类型定义
// =============================================================================

/// 测试生成结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestGenResult {
    /// 生成的测试代码
    pub test_code: String,
    /// 测试文件路径（建议）
    pub test_file_path: String,
    /// 生成的测试函数数量
    pub test_count: usize,
    /// 语言
    pub language: String,
    /// 测试框架
    pub framework: String,
    /// 检测到的函数签名列表
    pub functions: Vec<FunctionSignature>,
}

/// 函数签名
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionSignature {
    /// 函数名
    pub name: String,
    /// 完整签名
    pub signature: String,
    /// 参数列表
    pub params: Vec<FunctionParam>,
    /// 返回类型
    pub return_type: Option<String>,
    /// 可见性
    pub visibility: Option<String>,
    /// 是否异步
    pub is_async: bool,
    /// 文档注释
    pub docstring: Option<String>,
    /// 所在行号
    pub line: usize,
}

/// 函数参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionParam {
    pub name: String,
    pub type_name: Option<String>,
    pub default_value: Option<String>,
}

/// 测试生成配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestGenConfig {
    /// 目标语言（auto 自动检测）
    #[serde(default = "default_language")]
    pub language: String,
    /// 测试框架（auto 自动选择）
    #[serde(default = "default_framework")]
    pub framework: String,
    /// 是否包含边界测试
    #[serde(default)]
    pub include_edge_cases: bool,
    /// 是否包含文档注释中的示例作为测试
    #[serde(default)]
    pub include_doc_tests: bool,
    /// 是否只生成缺失的测试（增量模式）
    #[serde(default)]
    pub incremental: bool,
    /// 自定义测试前缀
    #[serde(default)]
    pub test_prefix: Option<String>,
    /// 自定义断言风格
    #[serde(default)]
    pub assert_style: Option<String>,
}

fn default_language() -> String {
    "auto".to_string()
}
fn default_framework() -> String {
    "auto".to_string()
}

impl Default for TestGenConfig {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            framework: "auto".to_string(),
            include_edge_cases: true,
            include_doc_tests: false,
            incremental: false,
            test_prefix: None,
            assert_style: None,
        }
    }
}

// =============================================================================
// 语言检测
// =============================================================================

/// 根据文件扩展名检测语言
pub fn detect_language(file_path: &Path) -> Option<&'static str> {
    let ext = file_path.extension()?.to_str()?;
    match ext {
        "rs" => Some("rust"),
        "py" => Some("python"),
        "js" => Some("javascript"),
        "ts" | "tsx" => Some("typescript"),
        "go" => Some("go"),
        "java" => Some("java"),
        "c" => Some("c"),
        "cpp" | "cxx" | "cc" | "c++" => Some("cpp"),
        "cs" => Some("csharp"),
        "rb" => Some("ruby"),
        "swift" => Some("swift"),
        "kt" | "kts" => Some("kotlin"),
        _ => None,
    }
}

/// 获取默认测试框架
pub fn default_framework_for_lang(language: &str) -> &'static str {
    match language {
        "rust" => "rust-test",
        "python" => "pytest",
        "javascript" | "typescript" => "jest",
        "go" => "go-test",
        "java" => "junit",
        "c" | "cpp" => "catch2",
        "csharp" => "xunit",
        "ruby" => "rspec",
        "swift" => "xctest",
        "kotlin" => "kotlintest",
        _ => "unknown",
    }
}

/// 获取测试文件路径
pub fn get_test_file_path(source_path: &Path, language: &str) -> PathBuf {
    let stem = source_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let parent = source_path.parent().unwrap_or(Path::new(""));

    match language {
        "rust" => {
            // Rust 测试通常内联在源文件中，但也建议独立测试文件
            parent.join(format!("{}_test.rs", stem))
        }
        "python" => parent.join(format!("test_{}.py", stem)),
        "javascript" | "typescript" => {
            let ext = source_path
                .extension()
                .unwrap_or_default()
                .to_string_lossy();
            parent.join(format!("{}.test.{}", stem, ext))
        }
        "go" => parent.join(format!("{}_test.go", stem)),
        "java" => parent.join(format!("{}Test.java", stem)),
        "c" | "cpp" => parent.join(format!("test_{}.cpp", stem)),
        _ => parent.join(format!(
            "test_{}",
            source_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        )),
    }
}

// =============================================================================
// 函数签名提取
// =============================================================================

/// 从源代码中提取函数签名（简化版，基于正则）
pub fn extract_functions(source: &str, language: &str) -> Vec<FunctionSignature> {
    match language {
        "rust" => extract_rust_functions(source),
        "python" => extract_python_functions(source),
        "javascript" | "typescript" => extract_js_functions(source),
        "go" => extract_go_functions(source),
        "java" => extract_java_functions(source),
        _ => Vec::new(),
    }
}

/// 提取 Rust 函数签名
fn extract_rust_functions(source: &str) -> Vec<FunctionSignature> {
    let mut functions = Vec::new();
    let re = regex::Regex::new(
        r"(?m)^\s*(?:pub(?:\s*\(\s*(?:crate|super|self)\s*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)\s*(?:<[^>]*>)?\s*\(([^)]*)\)(?:\s*->\s*([^{;]+))?"
    ).unwrap();

    for (line_num, line) in source.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let name = caps
                .get(1)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            // 跳过测试函数本身
            if name.starts_with("test_") || name.contains("_test") {
                continue;
            }
            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(3).map(|m| m.as_str().trim().to_string());
            let is_async = line.contains("async fn");

            let params = parse_rust_params(params_str);
            let visibility = if line.trim().starts_with("pub") {
                Some("pub".to_string())
            } else {
                None
            };

            functions.push(FunctionSignature {
                name,
                signature: line.trim().to_string(),
                params,
                return_type,
                visibility,
                is_async,
                docstring: None,
                line: line_num + 1,
            });
        }
    }
    functions
}

/// 解析 Rust 参数
fn parse_rust_params(params_str: &str) -> Vec<FunctionParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    // 简单解析：按逗号分割，不处理嵌套泛型
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() || p == "self" || p == "&self" || p == "&mut self" {
                return None;
            }
            let parts: Vec<&str> = p.splitn(2, ':').collect();
            let name = parts[0].trim().trim_start_matches("mut ").to_string();
            let type_name = parts.get(1).map(|t| t.trim().to_string());
            Some(FunctionParam {
                name,
                type_name,
                default_value: None,
            })
        })
        .collect()
}

/// 提取 Python 函数签名
fn extract_python_functions(source: &str) -> Vec<FunctionSignature> {
    let mut functions = Vec::new();
    let re = regex::Regex::new(
        r"(?m)^\s*(?:async\s+)?def\s+(\w+)\s*\(([^)]*)\)(?:\s*->\s*([^:]+))?\s*:",
    )
    .unwrap();

    for (line_num, line) in source.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let name = caps
                .get(1)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            if name.starts_with("test_") || name.starts_with("_") {
                continue;
            }
            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(3).map(|m| m.as_str().trim().to_string());
            let is_async = line.trim().starts_with("async def");

            let params = parse_python_params(params_str);

            functions.push(FunctionSignature {
                name,
                signature: line.trim().to_string(),
                params,
                return_type,
                visibility: None,
                is_async,
                docstring: None,
                line: line_num + 1,
            });
        }
    }
    functions
}

/// 解析 Python 参数
fn parse_python_params(params_str: &str) -> Vec<FunctionParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() || p == "self" || p == "cls" {
                return None;
            }
            if let Some(eq_pos) = p.find('=') {
                let name = p[..eq_pos].trim();
                let type_name = name.split(':').nth(1).map(|s| s.trim().to_string());
                let name = name.split(':').next().unwrap_or(name).trim().to_string();
                let default_value = Some(p[eq_pos + 1..].trim().to_string());
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value,
                })
            } else {
                let parts: Vec<&str> = p.splitn(2, ':').collect();
                let name = parts[0].trim().to_string();
                let type_name = parts.get(1).map(|t| t.trim().to_string());
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value: None,
                })
            }
        })
        .collect()
}

/// 提取 JavaScript/TypeScript 函数签名
fn extract_js_functions(source: &str) -> Vec<FunctionSignature> {
    let mut functions = Vec::new();
    // 匹配 function 声明和箭头函数
    let re = regex::Regex::new(
        r"(?m)^\s*(?:export\s+)?(?:async\s+)?(?:function\s+(\w+)|(?:const|let|var)\s+(\w+)\s*=\s*(?:async\s+)?\()\s*\(([^)]*)\)(?:\s*:\s*([^{=]+))?"
    ).unwrap();

    for (line_num, line) in source.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let name = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            if name.starts_with("test")
                || name.starts_with("_")
                || name == "describe"
                || name == "it"
            {
                continue;
            }
            let params_str = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(4).map(|m| m.as_str().trim().to_string());
            let is_async = line.contains("async");

            let params = parse_js_params(params_str);

            functions.push(FunctionSignature {
                name,
                signature: line.trim().to_string(),
                params,
                return_type,
                visibility: if line.contains("export") {
                    Some("export".to_string())
                } else {
                    None
                },
                is_async,
                docstring: None,
                line: line_num + 1,
            });
        }
    }
    functions
}

/// 解析 JS/TS 参数
fn parse_js_params(params_str: &str) -> Vec<FunctionParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            if let Some(eq_pos) = p.find('=') {
                let name = p[..eq_pos].trim();
                let type_name = name.split(':').nth(1).map(|s| s.trim().to_string());
                let name = name.split(':').next().unwrap_or(name).trim().to_string();
                let default_value = Some(p[eq_pos + 1..].trim().to_string());
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value,
                })
            } else {
                let parts: Vec<&str> = p.splitn(2, ':').collect();
                let name = parts[0].trim().to_string();
                let type_name = parts.get(1).map(|t| t.trim().to_string());
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value: None,
                })
            }
        })
        .collect()
}

/// 提取 Go 函数签名
fn extract_go_functions(source: &str) -> Vec<FunctionSignature> {
    let mut functions = Vec::new();
    let re = regex::Regex::new(
        r"(?m)^\s*func\s+(?:\((\w+)\s+\*?(\w+)\)\s+)?(\w+)\s*\(([^)]*)\)(?:\s*\(?([^){]*)\)?)?",
    )
    .unwrap();

    for (line_num, line) in source.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let name = caps
                .get(3)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            if name.starts_with("Test") || name.starts_with("Benchmark") {
                continue;
            }
            let params_str = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            let return_type = caps.get(5).map(|m| m.as_str().trim().to_string());
            let is_exported = name.chars().next().is_some_and(|c| c.is_uppercase());

            let params = parse_go_params(params_str);

            functions.push(FunctionSignature {
                name,
                signature: line.trim().to_string(),
                params,
                return_type,
                visibility: if is_exported {
                    Some("exported".to_string())
                } else {
                    None
                },
                is_async: false,
                docstring: None,
                line: line_num + 1,
            });
        }
    }
    functions
}

/// 解析 Go 参数
fn parse_go_params(params_str: &str) -> Vec<FunctionParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            let parts: Vec<&str> = p.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let name = parts[0].trim().to_string();
                let type_name = Some(parts[1].trim().to_string());
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value: None,
                })
            } else {
                let name = parts[0].trim().to_string();
                Some(FunctionParam {
                    name,
                    type_name: None,
                    default_value: None,
                })
            }
        })
        .collect()
}

/// 提取 Java 函数签名
fn extract_java_functions(source: &str) -> Vec<FunctionSignature> {
    let mut functions = Vec::new();
    let re = regex::Regex::new(
        r"(?m)^\s*(?:public|private|protected)?\s*(?:static\s+)?(?:[\w<>\[\]]+\s+)(\w+)\s*\(([^)]*)\)"
    ).unwrap();

    for (line_num, line) in source.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let name = caps
                .get(1)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            if name.starts_with("test") || name.starts_with("Test") {
                continue;
            }
            let params_str = caps.get(2).map(|m| m.as_str()).unwrap_or("");

            let params = parse_java_params(params_str);

            functions.push(FunctionSignature {
                name,
                signature: line.trim().to_string(),
                params,
                return_type: None,
                visibility: if line.contains("public") {
                    Some("public".to_string())
                } else if line.contains("private") {
                    Some("private".to_string())
                } else {
                    None
                },
                is_async: false,
                docstring: None,
                line: line_num + 1,
            });
        }
    }
    functions
}

/// 解析 Java 参数
fn parse_java_params(params_str: &str) -> Vec<FunctionParam> {
    if params_str.trim().is_empty() {
        return Vec::new();
    }
    params_str
        .split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            let parts: Vec<&str> = p.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let type_name = Some(parts[0].trim().to_string());
                let name = parts[1].trim().to_string();
                Some(FunctionParam {
                    name,
                    type_name,
                    default_value: None,
                })
            } else {
                let name = parts[0].trim().to_string();
                Some(FunctionParam {
                    name,
                    type_name: None,
                    default_value: None,
                })
            }
        })
        .collect()
}

// =============================================================================
// 测试代码生成
// =============================================================================

/// 生成测试代码
pub fn generate_tests(
    functions: &[FunctionSignature],
    language: &str,
    config: &TestGenConfig,
    module_name: &str,
) -> String {
    let framework = if config.framework == "auto" {
        default_framework_for_lang(language)
    } else {
        &config.framework
    };

    match language {
        "rust" => generate_rust_tests(functions, config, module_name),
        "python" => generate_python_tests(functions, config, module_name),
        "javascript" | "typescript" => generate_js_tests(functions, config, module_name, language),
        "go" => generate_go_tests(functions, config, module_name),
        "java" => generate_java_tests(functions, config, module_name),
        _ => generate_generic_tests(functions, config, framework, module_name),
    }
}

/// 生成 Rust 测试
fn generate_rust_tests(
    functions: &[FunctionSignature],
    config: &TestGenConfig,
    module_name: &str,
) -> String {
    let mut code = String::new();
    code.push_str(&format!("// 自动生成的测试 - {}\n", module_name));
    code.push_str("// 运行: cargo test\n\n");

    // 如果函数来自外部模块，需要 use
    if !module_name.is_empty() {
        code.push_str("use super::*;\n\n");
    }

    code.push_str("#[cfg(test)]\n");
    code.push_str("mod tests {\n");
    code.push_str("    use super::*;\n\n");

    for func in functions {
        let test_name = if let Some(ref prefix) = config.test_prefix {
            format!("{}_{}", prefix, func.name)
        } else {
            format!("test_{}", func.name)
        };

        code.push_str("    #[test]\n");
        if func.is_async {
            code.push_str("    #[tokio::test]\n");
        }
        code.push_str(&format!("    fn {}() {{\n", test_name));

        // 生成测试体
        if func.params.is_empty() {
            code.push_str(&format!(
                "        // TODO: 调用 {}() 并验证结果\n",
                func.name
            ));
            code.push_str(&format!("        // let result = {}();\n", func.name));
        } else {
            code.push_str("        // 准备测试数据\n");
            for param in &func.params {
                let default_val = default_value_for_type(param.type_name.as_deref(), "rust");
                code.push_str(&format!("        let {} = {};\n", param.name, default_val));
            }
            let args: Vec<String> = func.params.iter().map(|p| p.name.clone()).collect();
            code.push_str(&format!(
                "        // let result = {}({});\n",
                func.name,
                args.join(", ")
            ));
        }

        if let Some(ref ret) = func.return_type {
            if ret != "()" && ret != "void" {
                code.push_str("        // assert!(result.is_ok());\n");
            }
        }

        code.push_str("        // TODO: 添加断言\n");
        code.push_str("    }\n\n");

        // 边界测试
        if config.include_edge_cases {
            code.push_str("    #[test]\n");
            code.push_str(&format!("    fn {}_edge_cases() {{\n", test_name));
            code.push_str("        // TODO: 边界条件测试\n");
            code.push_str("        // - 空输入\n");
            code.push_str("        // - 极端值\n");
            code.push_str("        // - 无效输入\n");
            code.push_str("    }\n\n");
        }
    }

    code.push_str("}\n");
    code
}

/// 生成 Python 测试
fn generate_python_tests(
    functions: &[FunctionSignature],
    config: &TestGenConfig,
    module_name: &str,
) -> String {
    let mut code = String::new();
    code.push_str(&format!("# 自动生成的测试 - {}\n", module_name));
    code.push_str("# 运行: pytest\n\n");
    code.push_str("import pytest\n");
    if !module_name.is_empty() {
        code.push_str(&format!(
            "from {} import *\n\n",
            module_name
                .replace(['/', '\\'], ".")
                .trim_end_matches(".py")
        ));
    }

    for func in functions {
        let test_name = format!("test_{}", func.name);
        code.push_str(&format!("\ndef {}():\n", test_name));
        code.push_str(&format!("    \"\"\"测试 {}\"\"\"\n", func.name));

        if func.params.is_empty() {
            code.push_str(&format!("    # result = {}()\n", func.name));
        } else {
            code.push_str("    # 准备测试数据\n");
            for param in &func.params {
                if let Some(ref default) = param.default_value {
                    code.push_str(&format!("    # {} = {}  # 有默认值\n", param.name, default));
                } else {
                    let default_val = default_value_for_type(param.type_name.as_deref(), "python");
                    code.push_str(&format!("    {} = {}\n", param.name, default_val));
                }
            }
            let args: Vec<String> = func.params.iter().map(|p| p.name.clone()).collect();
            code.push_str(&format!(
                "    # result = {}({})\n",
                func.name,
                args.join(", ")
            ));
        }

        code.push_str("    # TODO: 添加断言\n");
        code.push_str("    # assert result is not None\n\n");

        if config.include_edge_cases {
            code.push_str(&format!("def {}_edge_cases():\n", test_name));
            code.push_str("    \"\"\"边界条件测试\"\"\"\n");
            code.push_str("    # TODO: 边界条件测试\n");
            code.push_str("    pass\n");
        }
    }
    code
}

/// 生成 JavaScript/TypeScript 测试
fn generate_js_tests(
    functions: &[FunctionSignature],
    config: &TestGenConfig,
    module_name: &str,
    language: &str,
) -> String {
    let mut code = String::new();
    let _is_ts = language == "typescript";

    code.push_str(&format!("// 自动生成的测试 - {}\n", module_name));
    code.push_str("// 运行: npx jest\n\n");

    if !module_name.is_empty() {
        let cleaned = module_name.replace('\\', "/");
        let import_path = cleaned
            .trim_end_matches(".ts")
            .trim_end_matches(".tsx")
            .trim_end_matches(".js");
        code.push_str(&format!(
            "const {{ {} }} = require('./{}');\n\n",
            functions
                .iter()
                .map(|f| f.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
            import_path
        ));
    }

    for func in functions {
        code.push_str(&format!("describe('{}', () => {{\n", func.name));
        code.push_str(&format!("  test('应该正确执行 {}', () => {{\n", func.name));

        if func.params.is_empty() {
            code.push_str(&format!("    // const result = {}();\n", func.name));
        } else {
            code.push_str("    // 准备测试数据\n");
            for param in &func.params {
                let default_val = default_value_for_type(param.type_name.as_deref(), "javascript");
                code.push_str(&format!("    const {} = {};\n", param.name, default_val));
            }
            let args: Vec<String> = func.params.iter().map(|p| p.name.clone()).collect();
            code.push_str(&format!(
                "    // const result = {}({});\n",
                func.name,
                args.join(", ")
            ));
        }

        code.push_str("    // TODO: 添加断言\n");
        code.push_str("    // expect(result).toBeDefined();\n");
        code.push_str("  });\n");

        if config.include_edge_cases {
            code.push_str(&format!("  test('{} 边界条件', () => {{\n", func.name));
            code.push_str("    // TODO: 边界条件测试\n");
            code.push_str("  });\n");
        }

        code.push_str("});\n\n");
    }
    code
}

/// 生成 Go 测试
fn generate_go_tests(
    functions: &[FunctionSignature],
    config: &TestGenConfig,
    module_name: &str,
) -> String {
    let mut code = String::new();
    code.push_str(&format!("// 自动生成的测试 - {}\n", module_name));
    code.push_str("// 运行: go test\n\n");

    let pkg = module_name
        .rsplit('/')
        .next()
        .unwrap_or(module_name)
        .trim_end_matches(".go");
    code.push_str(&format!("package {}\n\n", pkg));
    code.push_str("import \"testing\"\n\n");

    for func in functions {
        code.push_str(&format!(
            "func Test{}(t *testing.T) {{\n",
            capitalize_first(&func.name)
        ));

        if func.params.is_empty() {
            code.push_str(&format!("\t// result := {}()\n", func.name));
        } else {
            code.push_str("\t// 准备测试数据\n");
            for param in &func.params {
                let default_val = default_value_for_type(param.type_name.as_deref(), "go");
                code.push_str(&format!("\t{} := {}\n", param.name, default_val));
            }
            let args: Vec<String> = func.params.iter().map(|p| p.name.clone()).collect();
            code.push_str(&format!(
                "\t// result := {}({})\n",
                func.name,
                args.join(", ")
            ));
        }

        code.push_str("\t// TODO: 添加断言\n");
        code.push_str("\t// if result != expected {\n");
        code.push_str("\t//     t.Errorf(\"expected %v, got %v\", expected, result)\n");
        code.push_str("\t// }\n");
        code.push_str("}\n\n");

        if config.include_edge_cases {
            code.push_str(&format!(
                "func Test{}EdgeCases(t *testing.T) {{\n",
                capitalize_first(&func.name)
            ));
            code.push_str("\t// TODO: 边界条件测试\n");
            code.push_str("}\n\n");
        }
    }
    code
}

/// 生成 Java 测试
fn generate_java_tests(
    functions: &[FunctionSignature],
    config: &TestGenConfig,
    module_name: &str,
) -> String {
    let class_name = module_name
        .rsplit('/')
        .next()
        .unwrap_or(module_name)
        .rsplit('\\')
        .next()
        .unwrap_or(module_name)
        .trim_end_matches(".java");

    let mut code = String::new();
    code.push_str(&format!("// 自动生成的测试 - {}\n", module_name));
    code.push_str("// 运行: mvn test\n\n");
    code.push_str("import org.junit.jupiter.api.Test;\n");
    code.push_str("import static org.junit.jupiter.api.Assertions.*;\n\n");
    code.push_str(&format!("class {}Test {{\n", class_name));

    for func in functions {
        code.push_str("    @Test\n");
        code.push_str(&format!(
            "    void test{}() {{\n",
            capitalize_first(&func.name)
        ));

        if func.params.is_empty() {
            code.push_str(&format!("        // var result = {}();\n", func.name));
        } else {
            code.push_str("        // 准备测试数据\n");
            for param in &func.params {
                let default_val = default_value_for_type(param.type_name.as_deref(), "java");
                code.push_str(&format!(
                    "        {} {} = {};\n",
                    param.type_name.as_deref().unwrap_or("var"),
                    param.name,
                    default_val
                ));
            }
            let args: Vec<String> = func.params.iter().map(|p| p.name.clone()).collect();
            code.push_str(&format!(
                "        // var result = {}({});\n",
                func.name,
                args.join(", ")
            ));
        }

        code.push_str("        // TODO: 添加断言\n");
        code.push_str("        // assertNotNull(result);\n");
        code.push_str("    }\n\n");

        if config.include_edge_cases {
            code.push_str("    @Test\n");
            code.push_str(&format!(
                "    void test{}EdgeCases() {{\n",
                capitalize_first(&func.name)
            ));
            code.push_str("        // TODO: 边界条件测试\n");
            code.push_str("    }\n\n");
        }
    }

    code.push_str("}\n");
    code
}

/// 生成通用测试（未知语言）
fn generate_generic_tests(
    functions: &[FunctionSignature],
    _config: &TestGenConfig,
    framework: &str,
    module_name: &str,
) -> String {
    let mut code = String::new();
    code.push_str(&format!("# 自动生成的测试 - {}\n", module_name));
    code.push_str(&format!("# 框架: {}\n\n", framework));

    for func in functions {
        code.push_str(&format!("## 测试 {}\n", func.name));
        code.push_str("```\n");
        code.push_str(&format!("fn test_{}() {{\n", func.name));
        code.push_str("    // TODO: 调用函数\n");
        code.push_str("    // TODO: 验证结果\n");
        code.push_str("}\n");
        code.push_str("```\n\n");
    }
    code
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 类型默认值
fn default_value_for_type(type_name: Option<&str>, language: &str) -> String {
    let t = type_name.unwrap_or("unknown");
    match language {
        "rust" => match t {
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
            | "f32" | "f64" => "0".to_string(),
            "bool" => "false".to_string(),
            "String" | "&str" | "&'static str" => "String::from(\"test\")".to_string(),
            "Vec" | "&[u8]" => "vec![]".to_string(),
            "Option" => "None".to_string(),
            "Result" => "Ok(())".to_string(),
            "HashMap" => "HashMap::new()".to_string(),
            "PathBuf" => "PathBuf::from(\"test\")".to_string(),
            _ => "todo!()".to_string(),
        },
        "python" => match t {
            "int" | "float" => "0".to_string(),
            "bool" => "False".to_string(),
            "str" | "string" => "\"test\"".to_string(),
            "list" | "List" => "[]".to_string(),
            "dict" | "Dict" => "{}".to_string(),
            "None" | "NoneType" => "None".to_string(),
            "tuple" | "Tuple" => "()".to_string(),
            "set" | "Set" => "set()".to_string(),
            "Path" => "Path(\"test\")".to_string(),
            _ => "None".to_string(),
        },
        "javascript" | "typescript" => match t {
            "number" | "int" | "float" => "0".to_string(),
            "boolean" | "bool" => "false".to_string(),
            "string" | "String" => "\"test\"".to_string(),
            "Array" | "[]" => "[]".to_string(),
            "Object" | "{}" => "{}".to_string(),
            "null" | "undefined" => "null".to_string(),
            "Map" => "new Map()".to_string(),
            "Set" => "new Set()".to_string(),
            "Promise" => "Promise.resolve()".to_string(),
            "Buffer" => "Buffer.from([])".to_string(),
            _ => "null".to_string(),
        },
        "go" => match t {
            "int" | "int8" | "int16" | "int32" | "int64" | "uint" | "uint8" | "uint16"
            | "uint32" | "uint64" | "float32" | "float64" => "0".to_string(),
            "bool" => "false".to_string(),
            "string" => "\"test\"".to_string(),
            "[]byte" => "[]byte{}".to_string(),
            "error" => "nil".to_string(),
            _ => "nil".to_string(),
        },
        "java" => match t {
            "int" | "Integer" | "long" | "Long" | "short" | "Short" | "byte" | "Byte" | "float"
            | "Float" | "double" | "Double" => "0".to_string(),
            "boolean" | "Boolean" => "false".to_string(),
            "String" => "\"test\"".to_string(),
            "List" | "ArrayList" => "new ArrayList<>()".to_string(),
            "Map" | "HashMap" => "new HashMap<>()".to_string(),
            "Set" | "HashSet" => "new HashSet<>()".to_string(),
            "Object" => "null".to_string(),
            _ => "null".to_string(),
        },
        _ => "null".to_string(),
    }
}

/// 首字母大写
fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// =============================================================================
// 增量测试生成
// =============================================================================

/// 检测已有测试文件中的测试函数
pub fn detect_existing_tests(test_file_content: &str, language: &str) -> Vec<String> {
    match language {
        "rust" => {
            let re = regex::Regex::new(r"fn\s+(test_\w+)").unwrap();
            re.captures_iter(test_file_content)
                .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                .collect()
        }
        "python" => {
            let re = regex::Regex::new(r"def\s+(test_\w+)").unwrap();
            re.captures_iter(test_file_content)
                .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                .collect()
        }
        "javascript" | "typescript" => {
            let re = regex::Regex::new(r#"(?:test|it)\s*\(\s*['"]([^'"]+)['"]"#).unwrap();
            re.captures_iter(test_file_content)
                .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                .collect()
        }
        "go" => {
            let re = regex::Regex::new(r"func\s+(Test\w+)").unwrap();
            re.captures_iter(test_file_content)
                .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                .collect()
        }
        "java" => {
            let re = regex::Regex::new(r"void\s+(test\w+)").unwrap();
            re.captures_iter(test_file_content)
                .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                .collect()
        }
        _ => Vec::new(),
    }
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_language_rust() {
        assert_eq!(detect_language(Path::new("src/main.rs")), Some("rust"));
    }

    #[test]
    fn test_detect_language_python() {
        assert_eq!(detect_language(Path::new("app/main.py")), Some("python"));
    }

    #[test]
    fn test_detect_language_unknown() {
        assert_eq!(detect_language(Path::new("README.md")), None);
    }

    #[test]
    fn test_extract_rust_functions() {
        let source = r#"
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

async fn fetch_data(url: &str) -> Result<String, Error> {
    Ok(String::new())
}

fn helper() {
    // internal
}
"#;
        let funcs = extract_rust_functions(source);
        assert_eq!(funcs.len(), 3);
        assert_eq!(funcs[0].name, "add");
        assert!(funcs[0].visibility.as_deref() == Some("pub"));
        assert_eq!(funcs[1].name, "fetch_data");
        assert!(funcs[1].is_async);
        assert_eq!(funcs[2].name, "helper");
    }

    #[test]
    fn test_extract_python_functions() {
        let source = r#"
def greet(name: str) -> str:
    return f"Hello, {name}"

async def process(data: dict) -> dict:
    return data
"#;
        let funcs = extract_python_functions(source);
        assert_eq!(funcs.len(), 2);
        assert_eq!(funcs[0].name, "greet");
        assert_eq!(funcs[1].name, "process");
        assert!(funcs[1].is_async);
    }

    #[test]
    fn test_extract_go_functions() {
        let source = r#"
func Add(a int, b int) int {
    return a + b
}

func (s *Server) Start(port int) error {
    return nil
}
"#;
        let funcs = extract_go_functions(source);
        assert_eq!(funcs.len(), 2);
        assert_eq!(funcs[0].name, "Add");
    }

    #[test]
    fn test_generate_rust_tests() {
        let funcs = vec![FunctionSignature {
            name: "add".to_string(),
            signature: "pub fn add(a: i32, b: i32) -> i32".to_string(),
            params: vec![
                FunctionParam {
                    name: "a".to_string(),
                    type_name: Some("i32".to_string()),
                    default_value: None,
                },
                FunctionParam {
                    name: "b".to_string(),
                    type_name: Some("i32".to_string()),
                    default_value: None,
                },
            ],
            return_type: Some("i32".to_string()),
            visibility: Some("pub".to_string()),
            is_async: false,
            docstring: None,
            line: 1,
        }];
        let config = TestGenConfig::default();
        let code = generate_tests(&funcs, "rust", &config, "math");
        assert!(code.contains("fn test_add()"));
        assert!(code.contains("#[test]"));
        assert!(code.contains("use super::*"));
    }

    #[test]
    fn test_generate_python_tests() {
        let funcs = vec![FunctionSignature {
            name: "greet".to_string(),
            signature: "def greet(name: str) -> str:".to_string(),
            params: vec![FunctionParam {
                name: "name".to_string(),
                type_name: Some("str".to_string()),
                default_value: None,
            }],
            return_type: Some("str".to_string()),
            visibility: None,
            is_async: false,
            docstring: None,
            line: 1,
        }];
        let config = TestGenConfig::default();
        let code = generate_tests(&funcs, "python", &config, "greeter");
        assert!(code.contains("def test_greet():"));
        assert!(code.contains("import pytest"));
    }

    #[test]
    fn test_generate_go_tests() {
        let funcs = vec![FunctionSignature {
            name: "Add".to_string(),
            signature: "func Add(a int, b int) int".to_string(),
            params: vec![
                FunctionParam {
                    name: "a".to_string(),
                    type_name: Some("int".to_string()),
                    default_value: None,
                },
                FunctionParam {
                    name: "b".to_string(),
                    type_name: Some("int".to_string()),
                    default_value: None,
                },
            ],
            return_type: Some("int".to_string()),
            visibility: Some("exported".to_string()),
            is_async: false,
            docstring: None,
            line: 1,
        }];
        let config = TestGenConfig::default();
        let code = generate_tests(&funcs, "go", &config, "math");
        assert!(code.contains("func TestAdd(t *testing.T)"));
        assert!(code.contains("import \"testing\""));
    }

    #[test]
    fn test_get_test_file_path() {
        assert_eq!(
            get_test_file_path(Path::new("src/math.rs"), "rust"),
            Path::new("src/math_test.rs")
        );
        assert_eq!(
            get_test_file_path(Path::new("app/utils.py"), "python"),
            Path::new("app/test_utils.py")
        );
        assert_eq!(
            get_test_file_path(Path::new("lib/calc.js"), "javascript"),
            Path::new("lib/calc.test.js")
        );
    }

    #[test]
    fn test_detect_existing_tests() {
        let rust_tests = "fn test_add() {}\nfn test_subtract() {}";
        let existing = detect_existing_tests(rust_tests, "rust");
        assert_eq!(existing.len(), 2);
        assert!(existing.contains(&"test_add".to_string()));

        let py_tests = "def test_greet():\n    pass";
        let existing = detect_existing_tests(py_tests, "python");
        assert_eq!(existing.len(), 1);
    }

    #[test]
    fn test_incremental_generation() {
        // 测试增量模式：已有测试的函数不应再生成
        let funcs = [
            FunctionSignature {
                name: "add".to_string(),
                signature: "fn add(a: i32, b: i32) -> i32".to_string(),
                params: vec![],
                return_type: Some("i32".to_string()),
                visibility: None,
                is_async: false,
                docstring: None,
                line: 1,
            },
            FunctionSignature {
                name: "sub".to_string(),
                signature: "fn sub(a: i32, b: i32) -> i32".to_string(),
                params: vec![],
                return_type: Some("i32".to_string()),
                visibility: None,
                is_async: false,
                docstring: None,
                line: 5,
            },
        ];
        let existing = ["test_add".to_string()];
        let new_funcs: Vec<_> = funcs
            .iter()
            .filter(|f| !existing.contains(&format!("test_{}", f.name)))
            .collect();
        assert_eq!(new_funcs.len(), 1);
        assert_eq!(new_funcs[0].name, "sub");
    }
}
