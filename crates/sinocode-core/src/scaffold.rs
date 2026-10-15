// =============================================================================
// SinoCode Core - 项目脚手架 (Project Scaffolding)
// =============================================================================
// 借鉴 GPT Engineer 的项目生成能力和 Bolt.new 的快速原型能力：
// - 预定义常用项目类型的模板（Rust CLI、Rust 库、Python、Node.js、Go）
// - 从模板快速生成完整项目结构
// - 支持变量替换（项目名、作者、描述等）
// - 生成后可选执行初始化命令
//
// GPT Engineer 核心理念：自然语言 → 完整项目结构
// =============================================================================

use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// =============================================================================
// 模板定义
// =============================================================================

/// 项目模板类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TemplateType {
    /// Rust CLI 应用
    RustCli,
    /// Rust 库
    RustLib,
    /// Python 包
    PythonPackage,
    /// Node.js / TypeScript 应用
    NodeApp,
    /// Go 项目
    GoProject,
    /// 通用项目（仅 README + .gitignore）
    Generic,
}

impl std::str::FromStr for TemplateType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "rust-cli" | "rustcli" | "rust_cli" => Ok(Self::RustCli),
            "rust-lib" | "rustlib" | "rust_lib" | "rust-library" => Ok(Self::RustLib),
            "python" | "python-package" | "python_package" | "py" => Ok(Self::PythonPackage),
            "node" | "node-app" | "node_app" | "nodejs" | "typescript" | "ts" => Ok(Self::NodeApp),
            "go" | "go-project" | "go_project" | "golang" => Ok(Self::GoProject),
            "generic" | "basic" | "empty" => Ok(Self::Generic),
            other => Err(format!("未知模板类型: {}", other)),
        }
    }
}

impl TemplateType {
    /// 从字符串解析模板类型（返回 Option）
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// 获取模板显示名称
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::RustCli => "Rust CLI 应用",
            Self::RustLib => "Rust 库",
            Self::PythonPackage => "Python 包",
            Self::NodeApp => "Node.js / TypeScript 应用",
            Self::GoProject => "Go 项目",
            Self::Generic => "通用项目",
        }
    }

    /// 获取所有可用模板类型
    pub fn all() -> Vec<Self> {
        vec![
            Self::RustCli,
            Self::RustLib,
            Self::PythonPackage,
            Self::NodeApp,
            Self::GoProject,
            Self::Generic,
        ]
    }
}

impl std::fmt::Display for TemplateType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// 模板变量
///
/// 用于填充模板文件中的占位符。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateVars {
    /// 项目名称
    pub project_name: String,
    /// 项目描述
    pub description: String,
    /// 作者
    pub author: String,
    /// 版本号
    pub version: String,
    /// 许可证
    pub license: String,
    /// 额外变量
    pub extra: HashMap<String, String>,
}

impl TemplateVars {
    /// 创建新模板变量
    pub fn new(project_name: &str) -> Self {
        Self {
            project_name: project_name.to_string(),
            description: format!("{} 项目", project_name),
            author: "Your Name".to_string(),
            version: "0.1.0".to_string(),
            license: "MIT".to_string(),
            extra: HashMap::new(),
        }
    }

    /// R3.3d: 校验 project_name 是否安全（不含路径分隔符、..、控制字符）
    ///
    /// 防止恶意项目名（如 `../../etc` 或 `foo/bar`）导致目录穿越，
    /// 在 `create_scaffold` 调用前应执行此校验。
    pub fn validate_project_name(name: &str) -> CoreResult<()> {
        if name.is_empty() {
            return Err(CoreError::Internal("项目名不能为空".to_string()));
        }
        if name.contains('/') || name.contains('\\') {
            return Err(CoreError::Internal(format!(
                "项目名不能包含路径分隔符: {:?}",
                name
            )));
        }
        if name == ".." || name == "." || name.contains("..") {
            return Err(CoreError::Internal(format!(
                "项目名不能为 '.' 或 '..' 或包含 '..': {:?}",
                name
            )));
        }
        if name.chars().any(|c| c.is_control()) {
            return Err(CoreError::Internal(format!(
                "项目名不能包含控制字符: {:?}",
                name
            )));
        }
        // 检查 Windows 保留名
        let upper = name.to_uppercase();
        const RESERVED: &[&str] = &[
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        if RESERVED.contains(&upper.as_str()) {
            return Err(CoreError::Internal(format!(
                "项目名不能使用系统保留名: {:?}",
                name
            )));
        }
        Ok(())
    }

    /// 设置描述
    pub fn with_description(mut self, desc: &str) -> Self {
        self.description = desc.to_string();
        self
    }

    /// 设置作者
    pub fn with_author(mut self, author: &str) -> Self {
        self.author = author.to_string();
        self
    }

    /// 设置额外变量
    pub fn with_extra(mut self, key: &str, value: &str) -> Self {
        self.extra.insert(key.to_string(), value.to_string());
        self
    }

    /// 替换模板文本中的变量
    ///
    /// 支持 `{{project_name}}`、`{{description}}` 等占位符。
    pub fn render(&self, template: &str) -> String {
        let mut result = template.to_string();
        result = result.replace("{{project_name}}", &self.project_name);
        result = result.replace("{{description}}", &self.description);
        result = result.replace("{{author}}", &self.author);
        result = result.replace("{{version}}", &self.version);
        result = result.replace("{{license}}", &self.license);
        // snake_case 项目名（Rust 模块名常用）
        let snake = self.project_name.replace('-', "_");
        result = result.replace("{{project_name_snake}}", &snake);
        // PascalCase 项目名
        let pascal = snake
            .split('_')
            .map(|s| {
                let mut c = s.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => String::new(),
                }
            })
            .collect::<String>();
        result = result.replace("{{project_name_pascal}}", &pascal);
        // 额外变量
        for (k, v) in &self.extra {
            result = result.replace(&format!("{{{{{}}}}}", k), v);
        }
        result
    }
}

/// 模板文件定义
#[derive(Debug, Clone)]
pub struct TemplateFile {
    /// 文件路径（相对于项目根目录，支持变量）
    pub path: &'static str,
    /// 文件内容（支持变量）
    pub content: &'static str,
    /// 是否可执行（设置文件权限，Unix 上生效）
    pub executable: bool,
}

impl TemplateFile {
    /// 创建新模板文件
    pub const fn new(path: &'static str, content: &'static str) -> Self {
        Self {
            path,
            content,
            executable: false,
        }
    }

    /// 标记为可执行
    pub const fn executable(mut self) -> Self {
        self.executable = true;
        self
    }
}

/// 脚手架结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScaffoldResult {
    /// 项目名称
    pub project_name: String,
    /// 模板类型
    pub template_type: String,
    /// 项目根目录
    pub project_dir: PathBuf,
    /// 创建的文件列表
    pub created_files: Vec<String>,
    /// 建议的后续命令
    pub post_commands: Vec<String>,
}

// =============================================================================
// 模板定义
// =============================================================================

/// Rust CLI 应用模板
fn rust_cli_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "Cargo.toml",
            r#"[package]
name = "{{project_name}}"
version = "{{version}}"
edition = "2021"
description = "{{description}}"
authors = ["{{author}}"]
license = "{{license}}"

[dependencies]
clap = { version = "4", features = ["derive"] }
tokio = { version = "1", features = ["full"] }
anyhow = "1"

[profile.release]
opt-level = 3
lto = true
"#,
        ),
        TemplateFile::new(
            "src/main.rs",
            r#"use clap::Parser;
use std::path::PathBuf;

/// {{description}}
#[derive(Parser, Debug)]
#[command(name = "{{project_name}}", version, about)]
struct Cli {
    /// 输入文件路径
    #[arg(short, long)]
    input: Option<PathBuf>,

    /// 详细输出
    #[arg(short, long, default_value_t = false)]
    verbose: bool,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if cli.verbose {
        eprintln!("[{{project_name}}] 启动中...");
    }

    if let Some(input) = cli.input {
        println!("处理文件: {}", input.display());
    } else {
        println!("Hello from {{project_name}}!");
    }

    Ok(())
}
"#,
        ),
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 安装

```bash
cargo install --path .
```

## 使用

```bash
{{project_name}} --help
```

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(
            ".gitignore",
            r#"target/
Cargo.lock
*.swp
*.swo
.idea/
.vscode/
"#,
        ),
    ]
}

/// Rust 库模板
fn rust_lib_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "Cargo.toml",
            r#"[package]
name = "{{project_name}}"
version = "{{version}}"
edition = "2021"
description = "{{description}}"
authors = ["{{author}}"]
license = "{{license}}"

[dependencies]
serde = { version = "1", features = ["derive"] }
"#,
        ),
        TemplateFile::new(
            "src/lib.rs",
            r#"//! {{project_name}} - {{description}}
//!
//! 这是一个 Rust 库。

/// 示例函数：返回问候语
pub fn greet(name: &str) -> String {
    format!("Hello, {}!", name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_greet() {
        assert_eq!(greet("World"), "Hello, World!");
    }
}
"#,
        ),
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 安装

在 `Cargo.toml` 中添加：

```toml
[dependencies]
{{project_name}} = "{{version}}"
```

## 使用

```rust
use {{project_name_snake}};

fn main() {
    println!("{}", {{project_name_snake}}::greet("World"));
}
```

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(".gitignore", "target/\nCargo.lock\n"),
    ]
}

/// Python 包模板
fn python_package_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "pyproject.toml",
            r#"[build-system]
requires = ["setuptools>=61.0"]
# R13-SCF-001 修复：原值 "setuptools.backends._legacy:_Backend" 是不存在的
# 模块路径，会导致 `pip install -e .` 报 "invalid build backend" 而无法构建
# 任何由该模板生成的 Python 项目。改为标准 PEP 517 后端。
build-backend = "setuptools.build_meta"

[project]
name = "{{project_name}}"
version = "{{version}}"
description = "{{description}}"
authors = [{ name = "{{author}}" }]
license = { text = "{{license}}" }
requires-python = ">=3.8"

[tool.setuptools.packages.find]
where = ["src"]
"#,
        ),
        TemplateFile::new(
            "src/{{project_name_snake}}/__init__.py",
            r#"""{{project_name}} - {{description}}"""

__version__ = "{{version}}"


def greet(name: str) -> str:
    """返回问候语"""
    return f"Hello, {name}!"
"#,
        ),
        TemplateFile::new(
            "src/{{project_name_snake}}/__main__.py",
            r#"""{{project_name}} 命令行入口"""

from . import greet


def main():
    print(greet("World"))


if __name__ == "__main__":
    main()
"#,
        ),
        TemplateFile::new(
            "tests/test_{{project_name_snake}}.py",
            r#"from {{project_name_snake}} import greet


def test_greet():
    assert greet("World") == "Hello, World!"
    assert greet("Python") == "Hello, Python!"
"#,
        ),
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 安装

```bash
pip install -e .
```

## 使用

```python
from {{project_name_snake}} import greet

print(greet("World"))
```

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(
            ".gitignore",
            r#"__pycache__/
*.py[cod]
*.egg-info/
dist/
build/
.venv/
venv/
.pytest_cache/
"#,
        ),
    ]
}

/// Node.js / TypeScript 应用模板
fn node_app_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "package.json",
            r#"{
  "name": "{{project_name}}",
  "version": "{{version}}",
  "description": "{{description}}",
  "main": "dist/index.js",
  "scripts": {
    "build": "tsc",
    "start": "node dist/index.js",
    "dev": "ts-node src/index.ts",
    "test": "jest"
  },
  "author": "{{author}}",
  "license": "{{license}}",
  "devDependencies": {
    "typescript": "^5.0.0",
    "ts-node": "^10.0.0",
    "@types/node": "^20.0.0"
  }
}
"#,
        ),
        TemplateFile::new(
            "tsconfig.json",
            r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "commonjs",
    "lib": ["ES2022"],
    "outDir": "./dist",
    "rootDir": "./src",
    "strict": true,
    "esModuleInterop": true,
    "skipLibCheck": true,
    "forceConsistentCasingInFileNames": true
  },
  "include": ["src/**/*"],
  "exclude": ["node_modules", "dist"]
}
"#,
        ),
        TemplateFile::new(
            "src/index.ts",
            r#"/* {{description}} */

function greet(name: string): string {
  return `Hello, ${name}!`;
}

console.log(greet("World"));
"#,
        ),
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 安装

```bash
npm install
```

## 使用

```bash
npm run dev
```

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(
            ".gitignore",
            r#"node_modules/
dist/
*.js
*.js.map
*.d.ts
!jest.config.js
.env
"#,
        ),
    ]
}

/// Go 项目模板
fn go_project_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "go.mod",
            r#"module {{project_name}}

go 1.21
"#,
        ),
        TemplateFile::new(
            "main.go",
            r#"package main

import (
  "flag"
  "fmt"
)

// {{description}}
func main() {
  name := flag.String("name", "World", "问候对象")
  flag.Parse()
  fmt.Printf("Hello, %s!\n", *name)
}
"#,
        ),
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 安装

```bash
go build -o {{project_name}}
```

## 使用

```bash
./{{project_name}} --name=World
```

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(
            ".gitignore",
            r#"{{project_name}}
*.exe
*.exe~
*.dll
*.so
*.dylib
*.test
*.out
"#,
        ),
    ]
}

/// 通用项目模板
fn generic_files() -> Vec<TemplateFile> {
    vec![
        TemplateFile::new(
            "README.md",
            r#"# {{project_name}}

{{description}}

## 许可证

{{license}}
"#,
        ),
        TemplateFile::new(
            ".gitignore",
            r#"# 通用忽略规则
*.log
*.tmp
*.swp
.idea/
.vscode/
.env
.DS_Store
"#,
        ),
    ]
}

/// 获取模板的所有文件
pub fn get_template_files(template: &TemplateType) -> Vec<TemplateFile> {
    match template {
        TemplateType::RustCli => rust_cli_files(),
        TemplateType::RustLib => rust_lib_files(),
        TemplateType::PythonPackage => python_package_files(),
        TemplateType::NodeApp => node_app_files(),
        TemplateType::GoProject => go_project_files(),
        TemplateType::Generic => generic_files(),
    }
}

/// 获取模板的后续建议命令
pub fn get_post_commands(template: &TemplateType) -> Vec<String> {
    match template {
        TemplateType::RustCli => vec!["cargo build".to_string(), "cargo test".to_string()],
        TemplateType::RustLib => vec!["cargo build".to_string(), "cargo test".to_string()],
        TemplateType::PythonPackage => vec!["pip install -e .".to_string(), "pytest".to_string()],
        TemplateType::NodeApp => vec![
            "npm install".to_string(),
            "npm run build".to_string(),
            "npm test".to_string(),
        ],
        TemplateType::GoProject => vec!["go build".to_string(), "go test ./...".to_string()],
        TemplateType::Generic => vec![],
    }
}

// =============================================================================
// 脚手架执行
// =============================================================================

/// 创建项目脚手架
///
/// 借鉴 GPT Engineer 的项目生成能力：
/// 1. 在目标目录下创建项目结构
/// 2. 渲染模板变量
/// 3. 写入所有文件
/// 4. 返回创建结果和后续命令
///
/// # 参数
/// - `template`: 模板类型
/// - `vars`: 模板变量
/// - `target_dir`: 目标目录（项目将创建在此目录下，目录名为项目名）
///
/// # 返回
/// 脚手架结果，包含创建的文件列表和后续命令
pub async fn create_scaffold(
    template: &TemplateType,
    vars: &TemplateVars,
    target_dir: &Path,
) -> CoreResult<ScaffoldResult> {
    // R3.3d: 校验 project_name 防止目录穿越
    TemplateVars::validate_project_name(&vars.project_name)?;

    let project_dir = target_dir.join(&vars.project_name);

    // 检查目录是否已存在
    if project_dir.exists() {
        return Err(CoreError::Internal(format!(
            "项目目录已存在: {}",
            project_dir.display()
        )));
    }

    // 创建项目根目录
    std::fs::create_dir_all(&project_dir)
        .map_err(|e| CoreError::Internal(format!("创建项目目录失败: {}", e)))?;

    let files = get_template_files(template);
    let mut created_files = Vec::with_capacity(files.len());

    for file in &files {
        // 渲染文件路径中的变量
        let rendered_path = vars.render(file.path);
        let file_path = project_dir.join(&rendered_path);

        // 创建父目录
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                CoreError::Internal(format!("创建目录失败 {}: {}", parent.display(), e))
            })?;
        }

        // 渲染文件内容
        let rendered_content = vars.render(file.content);

        // 写入文件
        std::fs::write(&file_path, &rendered_content).map_err(|e| {
            CoreError::Internal(format!("写入文件失败 {}: {}", file_path.display(), e))
        })?;

        // 设置可执行权限（Unix）
        #[cfg(unix)]
        if file.executable {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&file_path)
                .map_err(|e| CoreError::Internal(format!("获取文件元数据失败: {}", e)))?
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&file_path, perms)
                .map_err(|e| CoreError::Internal(format!("设置文件权限失败: {}", e)))?;
        }

        created_files.push(rendered_path);
    }

    let post_commands = get_post_commands(template);

    Ok(ScaffoldResult {
        project_name: vars.project_name.clone(),
        template_type: template.display_name().to_string(),
        project_dir,
        created_files,
        post_commands,
    })
}

/// 列出所有可用模板
pub fn list_templates() -> Vec<(TemplateType, &'static str)> {
    vec![
        (TemplateType::RustCli, "Rust CLI 应用（含 clap 命令行解析）"),
        (TemplateType::RustLib, "Rust 库（含单元测试）"),
        (
            TemplateType::PythonPackage,
            "Python 包（pyproject.toml + src 布局）",
        ),
        (TemplateType::NodeApp, "Node.js / TypeScript 应用"),
        (TemplateType::GoProject, "Go 项目"),
        (TemplateType::Generic, "通用项目（仅 README + .gitignore）"),
    ]
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_template_type_parse() {
        assert_eq!(TemplateType::parse("rust-cli"), Some(TemplateType::RustCli));
        assert_eq!(TemplateType::parse("rustcli"), Some(TemplateType::RustCli));
        assert_eq!(
            TemplateType::parse("python"),
            Some(TemplateType::PythonPackage)
        );
        assert_eq!(TemplateType::parse("py"), Some(TemplateType::PythonPackage));
        assert_eq!(TemplateType::parse("node"), Some(TemplateType::NodeApp));
        assert_eq!(TemplateType::parse("ts"), Some(TemplateType::NodeApp));
        assert_eq!(TemplateType::parse("go"), Some(TemplateType::GoProject));
        assert_eq!(TemplateType::parse("generic"), Some(TemplateType::Generic));
        assert_eq!(TemplateType::parse("unknown"), None);
    }

    #[test]
    fn test_template_type_display() {
        assert_eq!(TemplateType::RustCli.to_string(), "Rust CLI 应用");
        assert_eq!(TemplateType::RustLib.to_string(), "Rust 库");
        assert_eq!(TemplateType::Generic.to_string(), "通用项目");
    }

    #[test]
    fn test_template_vars_render() {
        let vars = TemplateVars::new("my-project")
            .with_description("测试项目")
            .with_author("张三");

        let rendered =
            vars.render("项目: {{project_name}}, 描述: {{description}}, 作者: {{author}}");
        assert_eq!(rendered, "项目: my-project, 描述: 测试项目, 作者: 张三");
    }

    #[test]
    fn test_template_vars_snake_case() {
        let vars = TemplateVars::new("my-cool-project");
        let rendered = vars.render("{{project_name_snake}}");
        assert_eq!(rendered, "my_cool_project");
    }

    #[test]
    fn test_template_vars_pascal_case() {
        let vars = TemplateVars::new("my-cool-project");
        let rendered = vars.render("{{project_name_pascal}}");
        assert_eq!(rendered, "MyCoolProject");
    }

    #[test]
    fn test_template_vars_extra() {
        let vars = TemplateVars::new("test").with_extra("custom", "custom_value");
        let rendered = vars.render("{{custom}}");
        assert_eq!(rendered, "custom_value");
    }

    #[test]
    fn test_rust_cli_template_files() {
        let files = rust_cli_files();
        assert!(files.iter().any(|f| f.path == "Cargo.toml"));
        assert!(files.iter().any(|f| f.path == "src/main.rs"));
        assert!(files.iter().any(|f| f.path == "README.md"));
        assert!(files.iter().any(|f| f.path == ".gitignore"));
    }

    #[test]
    fn test_rust_lib_template_files() {
        let files = rust_lib_files();
        assert!(files.iter().any(|f| f.path == "Cargo.toml"));
        assert!(files.iter().any(|f| f.path == "src/lib.rs"));
        assert!(files.iter().any(|f| f.path == "README.md"));
    }

    #[test]
    fn test_python_template_files() {
        let files = python_package_files();
        assert!(files.iter().any(|f| f.path == "pyproject.toml"));
        assert!(files.iter().any(|f| f.path.contains("__init__.py")));
        assert!(files.iter().any(|f| f.path.contains("__main__.py")));
    }

    #[test]
    fn test_node_template_files() {
        let files = node_app_files();
        assert!(files.iter().any(|f| f.path == "package.json"));
        assert!(files.iter().any(|f| f.path == "tsconfig.json"));
        assert!(files.iter().any(|f| f.path == "src/index.ts"));
    }

    #[test]
    fn test_go_template_files() {
        let files = go_project_files();
        assert!(files.iter().any(|f| f.path == "go.mod"));
        assert!(files.iter().any(|f| f.path == "main.go"));
    }

    #[test]
    fn test_get_template_files_dispatch() {
        assert!(!get_template_files(&TemplateType::RustCli).is_empty());
        assert!(!get_template_files(&TemplateType::RustLib).is_empty());
        assert!(!get_template_files(&TemplateType::PythonPackage).is_empty());
        assert!(!get_template_files(&TemplateType::NodeApp).is_empty());
        assert!(!get_template_files(&TemplateType::GoProject).is_empty());
        assert!(!get_template_files(&TemplateType::Generic).is_empty());
    }

    #[test]
    fn test_get_post_commands() {
        let rust_cmds = get_post_commands(&TemplateType::RustCli);
        assert!(rust_cmds.iter().any(|c| c.contains("cargo build")));
        assert!(rust_cmds.iter().any(|c| c.contains("cargo test")));

        let node_cmds = get_post_commands(&TemplateType::NodeApp);
        assert!(node_cmds.iter().any(|c| c.contains("npm install")));

        let generic_cmds = get_post_commands(&TemplateType::Generic);
        assert!(generic_cmds.is_empty());
    }

    #[test]
    fn test_list_templates() {
        let templates = list_templates();
        assert_eq!(templates.len(), 6);
        assert!(templates.iter().any(|(t, _)| *t == TemplateType::RustCli));
        assert!(templates.iter().any(|(t, _)| *t == TemplateType::Generic));
    }

    #[tokio::test]
    async fn test_create_scaffold_generic() {
        let temp_dir =
            std::env::temp_dir().join(format!("sinocode_test_scaffold_{}", uuid::Uuid::new_v4()));
        let vars = TemplateVars::new("test-project");

        let result = create_scaffold(&TemplateType::Generic, &vars, &temp_dir)
            .await
            .expect("脚手架创建失败");

        assert_eq!(result.project_name, "test-project");
        assert!(result.created_files.iter().any(|f| f == "README.md"));
        assert!(result.created_files.iter().any(|f| f == ".gitignore"));
        assert!(result.project_dir.exists());
        assert!(result.project_dir.join("README.md").exists());

        // 清理
        let _ = std::fs::remove_dir_all(&result.project_dir);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[tokio::test]
    async fn test_create_scaffold_rust_cli() {
        let temp_dir =
            std::env::temp_dir().join(format!("sinocode_test_rust_{}", uuid::Uuid::new_v4()));
        let vars = TemplateVars::new("my-cli").with_description("测试 CLI");

        let result = create_scaffold(&TemplateType::RustCli, &vars, &temp_dir)
            .await
            .expect("脚手架创建失败");

        assert!(result.created_files.iter().any(|f| f == "Cargo.toml"));
        assert!(result.created_files.iter().any(|f| f == "src/main.rs"));
        let cargo_toml = std::fs::read_to_string(result.project_dir.join("Cargo.toml")).unwrap();
        assert!(cargo_toml.contains("my-cli"));
        assert!(cargo_toml.contains("测试 CLI"));

        // 清理
        let _ = std::fs::remove_dir_all(&result.project_dir);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[tokio::test]
    async fn test_create_scaffold_python() {
        let temp_dir =
            std::env::temp_dir().join(format!("sinocode_test_py_{}", uuid::Uuid::new_v4()));
        let vars = TemplateVars::new("my-python-pkg");

        let result = create_scaffold(&TemplateType::PythonPackage, &vars, &temp_dir)
            .await
            .expect("脚手架创建失败");

        // Python 包使用 snake_case 目录名
        assert!(result
            .project_dir
            .join("src/my_python_pkg/__init__.py")
            .exists());
        assert!(result
            .project_dir
            .join("src/my_python_pkg/__main__.py")
            .exists());
        assert!(result
            .project_dir
            .join("tests/test_my_python_pkg.py")
            .exists());

        // 清理
        let _ = std::fs::remove_dir_all(&result.project_dir);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[tokio::test]
    async fn test_create_scaffold_dir_exists() {
        let temp_dir =
            std::env::temp_dir().join(format!("sinocode_test_exists_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(temp_dir.join("existing-project")).unwrap();

        let vars = TemplateVars::new("existing-project");
        let result = create_scaffold(&TemplateType::Generic, &vars, &temp_dir).await;

        assert!(result.is_err());

        // 清理
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_create_scaffold_go() {
        let temp_dir =
            std::env::temp_dir().join(format!("sinocode_test_go_{}", uuid::Uuid::new_v4()));
        let vars = TemplateVars::new("my-go-app");

        let result = create_scaffold(&TemplateType::GoProject, &vars, &temp_dir)
            .await
            .expect("脚手架创建失败");

        assert!(result.project_dir.join("go.mod").exists());
        assert!(result.project_dir.join("main.go").exists());
        let go_mod = std::fs::read_to_string(result.project_dir.join("go.mod")).unwrap();
        assert!(go_mod.contains("module my-go-app"));

        // 清理
        let _ = std::fs::remove_dir_all(&result.project_dir);
        let _ = std::fs::remove_dir(&temp_dir);
    }
}
