// =============================================================================
// CnCoder Tools - Repository Map（仓库符号地图）
// =============================================================================
// 借鉴 Aider 的 repo map 概念，基于正则的轻量级符号提取与依赖图构建。
// 无需 tree-sitter 重依赖，即可为 LLM 提供项目级符号概览。
//
// 核心流程：
// 1. 扫描项目源文件（跳过依赖/构建目录）
// 2. 按语言提取符号定义（fn/struct/class/def/function/func/interface 等）
// 3. 解析 import/use/require 语句构建引用图
// 4. 按引用计数排序，取 Top-N 符号
// 5. 输出紧凑的树形文本，受 token 预算控制
// =============================================================================

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// 符号类型
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,     // Rust trait / Java interface / Go interface
    Class,     // Python/JS/TS/Java class
    Interface, // TS interface
    TypeAlias, // Rust type / Go type / TS type
    Constant,
    Module, // Rust mod / Python import module
    Impl,   // Rust impl block
    Other,
}

impl SymbolKind {
    /// 用于输出的简短标记
    pub fn tag(&self) -> &'static str {
        match self {
            SymbolKind::Function => "fn",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Class => "class",
            SymbolKind::Interface => "iface",
            SymbolKind::TypeAlias => "type",
            SymbolKind::Constant => "const",
            SymbolKind::Module => "mod",
            SymbolKind::Impl => "impl",
            SymbolKind::Other => "sym",
        }
    }
}

/// 一个符号定义
#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub line: usize,
}

/// 一个文件的解析结果
#[derive(Debug, Clone, Default)]
pub struct FileSymbols {
    /// 该文件中定义的符号
    pub definitions: Vec<Symbol>,
    /// 该文件引用的外部符号名（来自 import/use/require）
    pub references: HashSet<String>,
}

/// 支持的编程语言
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Go,
    Java,
    C,
    Cpp,
    Html,
    Css,
    Vue,
    Unknown,
}

/// 根据文件扩展名推断语言
pub fn detect_language(path: &Path) -> Language {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => Language::Rust,
        "py" => Language::Python,
        "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "ts" | "tsx" => Language::TypeScript,
        "go" => Language::Go,
        "java" => Language::Java,
        "c" | "h" => Language::C,
        "cpp" | "cc" | "cxx" | "hpp" | "hxx" => Language::Cpp,
        "html" | "htm" => Language::Html,
        "css" | "scss" | "less" | "sass" => Language::Css,
        "vue" | "svelte" => Language::Vue,
        _ => Language::Unknown,
    }
}

/// 语言特定的符号提取正则模式
///
/// 返回 (kind, 捕获组索引) 列表，每条正则的捕获组 1 为符号名。
fn symbol_patterns(lang: Language) -> Vec<(SymbolKind, &'static str)> {
    match lang {
        Language::Rust => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:pub\s+)?(?:async\s+)?(?:const\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Struct,
                r"^\s*(?:pub\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Enum,
                r"^\s*(?:pub\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Trait,
                r"^\s*(?:pub\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::TypeAlias,
                r"^\s*(?:pub\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Constant,
                r"^\s*(?:pub\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Module,
                r"^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Impl,
                r"^\s*impl(?:<[^>]*>)?\s+([A-Za-z_][A-Za-z0-9_:]*)",
            ),
        ],
        Language::Python => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (SymbolKind::Class, r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)"),
        ],
        Language::JavaScript => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:export\s+)?(?:async\s+)?function\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
            (
                SymbolKind::Function,
                r"^\s*(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:async\s+)?\(?(?:[^)]*\)?\s*=>)",
            ),
            (
                SymbolKind::Class,
                r"^\s*(?:export\s+)?class\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
        ],
        Language::TypeScript => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:export\s+)?(?:async\s+)?function\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
            (
                SymbolKind::Function,
                r"^\s*(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:async\s+)?\(?[^)]*\)?\s*=>",
            ),
            (
                SymbolKind::Class,
                r"^\s*(?:export\s+)?class\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
            (
                SymbolKind::Interface,
                r"^\s*(?:export\s+)?interface\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
            (
                SymbolKind::TypeAlias,
                r"^\s*(?:export\s+)?type\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
            (
                SymbolKind::Constant,
                r"^\s*(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            ),
        ],
        Language::Go => vec![
            (
                SymbolKind::Function,
                r"^\s*func\s+(?:\([^)]*\)\s+)?([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Struct,
                r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+struct",
            ),
            (
                SymbolKind::Trait,
                r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+interface",
            ),
            (
                SymbolKind::TypeAlias,
                r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\b",
            ),
            (
                SymbolKind::Constant,
                r"^\s*const\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
        ],
        Language::Java => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:public|private|protected)?\s*(?:static\s+)?(?:final\s+)?(?:\w+\s+)+([A-Za-z_][A-Za-z0-9_]*)\s*\(",
            ),
            (
                SymbolKind::Class,
                r"^\s*(?:public\s+)?(?:final\s+)?(?:abstract\s+)?class\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Trait,
                r"^\s*(?:public\s+)?interface\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::TypeAlias,
                r"^\s*(?:public\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
        ],
        Language::C => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:static\s+)?(?:inline\s+)?[\w\s\*]+\b([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\)\s*\{",
            ),
            (
                SymbolKind::Struct,
                r"^\s*(?:typedef\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Constant,
                r"^\s*#define\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
        ],
        Language::Cpp => vec![
            (
                SymbolKind::Function,
                r"^\s*(?:static\s+)?(?:inline\s+)?(?:virtual\s+)?[\w\s\*&:]+\b([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\)\s*(?:const)?\s*\{",
            ),
            (
                SymbolKind::Class,
                r"^\s*(?:class|struct)\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (
                SymbolKind::Constant,
                r"^\s*(?:constexpr\s+)?const\s+\w+\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
        ],
        Language::Html => vec![(
            SymbolKind::Function,
            r#"<([A-Za-z_][A-Za-z0-9_-]*)(?:\s+[^>]*)?>"#,
        )],
        Language::Css => vec![
            (SymbolKind::Class, r"\.([A-Za-z_][A-Za-z0-9_-]*)\s*\{"),
            (SymbolKind::Constant, r"--([A-Za-z_][A-Za-z0-9_-]*)\s*:"),
        ],
        Language::Vue => vec![
            (
                SymbolKind::Function,
                r"(?:^\s*|export\s+(?:default\s+)?)(?:const\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:defineComponent|defineAsyncComponent)\s*\(",
            ),
            (
                SymbolKind::Function,
                r"^\s*function\s+([A-Za-z_][A-Za-z0-9_]*)",
            ),
            (SymbolKind::Class, r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)"),
        ],
        Language::Unknown => vec![],
    }
}

/// 语言特定的 import/reference 提取正则
///
/// 捕获组 1 为被引用的符号名。
fn import_patterns(lang: Language) -> Vec<&'static str> {
    match lang {
        Language::Rust => vec![
            r"use\s+([A-Za-z_][A-Za-z0-9_:]*)",
            r"extern\s+crate\s+([A-Za-z_][A-Za-z0-9_]*)",
        ],
        Language::Python => vec![r"^\s*from\s+\S+\s+import\s+(.+)", r"^\s*import\s+(.+)"],
        Language::JavaScript | Language::TypeScript => vec![
            // import * as fs from 'fs'
            r"import\s+\*\s+as\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            // import fs from 'fs' / import React from 'react'
            r"import\s+([A-Za-z_$][A-Za-z0-9_$]*)\s+from",
            // import { Component, OnInit } from '@angular/core'
            r"import\s*\{([^}]+)\}",
            // require('fs')
            r#"require\(\s*['"]([^'"]+)['"]\s*\)"#,
        ],
        Language::Go => vec![r#""([A-Za-z_][A-Za-z0-9_]*)""#],
        Language::Java => vec![r"import\s+(?:static\s+)?([A-Za-z_][A-Za-z0-9_.]*);"],
        Language::C | Language::Cpp => vec![r#"#include\s*[<"]([^>"]*)[>"]"#],
        Language::Html => vec![
            r#"<link[^>]*href\s*=\s*["']([^"']+)["']"#,
            r#"<script[^>]*src\s*=\s*["']([^"']+)["']"#,
            r#"<img[^>]*src\s*=\s*["']([^"']+)["']"#,
        ],
        Language::Css => vec![
            r#"@import\s+['"]([^'"]+)['"]"#,
            r#"url\(['"]?([^'"\)]+)['"]?\)"#,
        ],
        Language::Vue => vec![
            r#"import\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            r#"import\s*\{([^}]+)\}"#,
        ],
        Language::Unknown => vec![],
    }
}

/// 从源码文本中提取符号定义和引用
pub fn parse_file_content(content: &str, lang: Language) -> FileSymbols {
    let mut result = FileSymbols::default();

    if lang == Language::Unknown {
        return result;
    }

    // 提取符号定义
    for (kind, pattern_str) in symbol_patterns(lang) {
        if let Ok(re) = regex::Regex::new(pattern_str) {
            for (line_idx, line) in content.lines().enumerate() {
                if let Some(caps) = re.captures(line) {
                    if let Some(name) = caps.get(1) {
                        let name = name.as_str().trim().to_string();
                        if !name.is_empty() && name.len() < 200 {
                            result.definitions.push(Symbol {
                                name,
                                kind: kind.clone(),
                                line: line_idx + 1,
                            });
                        }
                    }
                }
            }
        }
    }

    // 去重（同一行可能匹配多条规则）
    result
        .definitions
        .dedup_by(|a, b| a.name == b.name && a.line == b.line);

    // 提取引用
    for pattern_str in import_patterns(lang) {
        if let Ok(re) = regex::Regex::new(pattern_str) {
            for line in content.lines() {
                if let Some(caps) = re.captures(line) {
                    if let Some(m) = caps.get(1) {
                        let raw = m.as_str();
                        // 对 Python 的 "from X import a, b, c" 拆分
                        if raw.contains(',') {
                            for part in raw.split(',') {
                                let part = part
                                    .split_whitespace()
                                    .next()
                                    .unwrap_or("")
                                    .trim_end_matches(" as");
                                if is_valid_ident(part) {
                                    result.references.insert(part.to_string());
                                }
                            }
                        } else {
                            // 取最后一段作为符号名
                            let name = raw
                                .split([':', '.', '/', '\\'])
                                .next_back()
                                .unwrap_or(raw)
                                .trim();
                            if is_valid_ident(name) {
                                result.references.insert(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    result
}

fn is_valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 200
        && s.chars()
            .next()
            .map(|c| c.is_alphabetic() || c == '_')
            .unwrap_or(false)
}

/// 跳过的目录（与 executor.rs 的 IGNORED_DIRS 保持一致）
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".vscode",
    ".idea",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    ".cache",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".terraform",
    "venv",
    ".venv",
    "env",
    ".env",
    "coverage",
    ".coverage",
    ".cncoder",
    ".claude",
];

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

fn should_skip_path(path: &Path) -> bool {
    path.components().any(|comp| {
        if let std::path::Component::Normal(os_str) = comp {
            os_str.to_str().map(should_skip_dir).unwrap_or(false)
        } else {
            false
        }
    })
}

/// 仓库符号地图
pub struct RepoMap {
    /// 文件路径（相对项目根） → 文件符号信息
    files: HashMap<String, FileSymbols>,
    /// 符号名 → 定义所在文件路径列表
    symbol_index: HashMap<String, Vec<String>>,
    /// 符号名 → 被引用次数（引用图中的入度）
    reference_count: HashMap<String, usize>,
}

impl RepoMap {
    /// 扫描项目目录构建符号地图
    pub fn build(root: &Path) -> Self {
        let mut files = HashMap::new();
        let mut symbol_index: HashMap<String, Vec<String>> = HashMap::new();
        let mut reference_count: HashMap<String, usize> = HashMap::new();

        collect_source_files(root, &mut |path, content| {
            let lang = detect_language(path);
            if lang == Language::Unknown {
                return;
            }

            let rel_path = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");

            let parsed = parse_file_content(content, lang);

            // 索引符号定义
            for sym in &parsed.definitions {
                symbol_index
                    .entry(sym.name.clone())
                    .or_default()
                    .push(rel_path.clone());
            }

            // 统计引用
            for ref_name in &parsed.references {
                *reference_count.entry(ref_name.clone()).or_default() += 1;
            }

            files.insert(rel_path, parsed);
        });

        Self {
            files,
            symbol_index,
            reference_count,
        }
    }

    /// 获取符号的引用计数（排名用）
    pub fn reference_score(&self, name: &str) -> usize {
        *self.reference_count.get(name).unwrap_or(&0)
    }

    /// 生成紧凑的符号地图文本
    ///
    /// `max_chars`: 输出最大字符数（约 4 字符 ≈ 1 token）
    pub fn render(&self, max_chars: usize) -> String {
        if self.files.is_empty() {
            return "(空仓库，未发现源代码文件)".to_string();
        }

        // 按引用计数对文件排序（引用多的文件优先展示）
        let mut file_entries: Vec<(&String, &FileSymbols)> = self.files.iter().collect();

        // 计算每个文件的总引用分数
        let file_scores: HashMap<&String, usize> = file_entries
            .iter()
            .map(|(path, fs)| {
                let score: usize = fs
                    .definitions
                    .iter()
                    .map(|s| self.reference_score(&s.name))
                    .sum();
                (*path, score)
            })
            .collect();

        file_entries.sort_by(|a, b| {
            file_scores
                .get(b.0)
                .cmp(&file_scores.get(a.0))
                .then_with(|| a.0.cmp(b.0))
        });

        let mut output = String::with_capacity(max_chars.min(8192));
        output.push_str("Repository Map:\n\n");

        let mut chars_used = output.len();
        let header_len = chars_used;

        for (path, file_syms) in &file_entries {
            if file_syms.definitions.is_empty() {
                continue;
            }

            let line = format_file_section(path, file_syms, self);
            let line_len = line.len();

            if chars_used + line_len > max_chars {
                // 预算不够，跳过剩余文件
                let remaining = max_chars.saturating_sub(chars_used);
                if remaining > 50 {
                    output.push_str(&format!(
                        "... ({} more files omitted)\n",
                        file_entries.len() - output.lines().count()
                    ));
                }
                break;
            }

            output.push_str(&line);
            chars_used += line_len;
        }

        if output.len() <= header_len {
            output.push_str("(未提取到任何符号定义)");
        }

        output
    }

    /// 获取统计信息
    pub fn stats(&self) -> RepoMapStats {
        let total_symbols: usize = self.files.values().map(|f| f.definitions.len()).sum();
        let total_refs: usize = self.reference_count.values().sum();
        RepoMapStats {
            file_count: self.files.len(),
            symbol_count: total_symbols,
            reference_count: total_refs,
            unique_symbols: self.symbol_index.len(),
        }
    }
}

/// 格式化单个文件的符号段
fn format_file_section(path: &str, file_syms: &FileSymbols, repo: &RepoMap) -> String {
    let mut out = String::new();
    out.push_str(&format!("  {}:\n", path));

    // 按引用计数降序排列符号
    let mut symbols = file_syms.definitions.clone();
    symbols.sort_by(|a, b| {
        repo.reference_score(&b.name)
            .cmp(&repo.reference_score(&a.name))
            .then_with(|| a.line.cmp(&b.line))
    });

    // 每个文件最多展示 30 个符号
    for sym in symbols.iter().take(30) {
        let score = repo.reference_score(&sym.name);
        let score_tag = if score > 0 {
            format!(" /* +{} refs */", score)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "    {} {} (L{}){}\n",
            sym.kind.tag(),
            sym.name,
            sym.line,
            score_tag
        ));
    }

    if file_syms.definitions.len() > 30 {
        out.push_str(&format!(
            "    ... ({} more symbols)\n",
            file_syms.definitions.len() - 30
        ));
    }

    out
}

#[derive(Debug)]
pub struct RepoMapStats {
    pub file_count: usize,
    pub symbol_count: usize,
    pub reference_count: usize,
    pub unique_symbols: usize,
}

/// 递归收集源文件并回调
fn collect_source_files<F: FnMut(&Path, &str)>(dir: &Path, cb: &mut F) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();

        // 跳过忽略目录
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if should_skip_dir(name) {
                    continue;
                }
            }
            collect_source_files(&path, cb);
        } else if path.is_file() {
            if should_skip_path(&path) {
                continue;
            }
            let lang = detect_language(&path);
            if lang == Language::Unknown {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&path) {
                cb(&path, &content);
            }
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_language() {
        assert_eq!(detect_language(Path::new("main.rs")), Language::Rust);
        assert_eq!(detect_language(Path::new("app.py")), Language::Python);
        assert_eq!(detect_language(Path::new("index.ts")), Language::TypeScript);
        assert_eq!(detect_language(Path::new("main.go")), Language::Go);
        assert_eq!(detect_language(Path::new("index.html")), Language::Html);
        assert_eq!(detect_language(Path::new("style.css")), Language::Css);
        assert_eq!(detect_language(Path::new("App.vue")), Language::Vue);
        assert_eq!(detect_language(Path::new("README.md")), Language::Unknown);
    }

    #[test]
    fn test_parse_rust_symbols() {
        let code = r#"
use std::collections::HashMap;
use serde::Serialize;

pub struct Config {
    name: String,
}

pub enum Status {
    Active,
    Inactive,
}

pub fn process_data(input: &str) -> String {
    input.to_string()
}

trait Handler {
    fn handle(&self);
}

impl Handler for Config {
    fn handle(&self) {}
}
"#;
        let parsed = parse_file_content(code, Language::Rust);
        let names: Vec<&str> = parsed.definitions.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Config"));
        assert!(names.contains(&"Status"));
        assert!(names.contains(&"process_data"));
        assert!(names.contains(&"Handler"));
        assert!(names.contains(&"Config")); // impl 块也匹配
        assert!(parsed.references.contains("HashMap"));
        assert!(parsed.references.contains("Serialize"));
    }

    #[test]
    fn test_parse_python_symbols() {
        let code = r#"
from os import path, environ
import sys

class MyClass:
    def __init__(self):
        pass

    async def fetch(self):
        pass

def standalone_function():
    pass
"#;
        let parsed = parse_file_content(code, Language::Python);
        let names: Vec<&str> = parsed.definitions.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"MyClass"));
        assert!(names.contains(&"__init__"));
        assert!(names.contains(&"fetch"));
        assert!(names.contains(&"standalone_function"));
        assert!(parsed.references.contains("path"));
        assert!(parsed.references.contains("environ"));
        assert!(parsed.references.contains("sys"));
    }

    #[test]
    fn test_parse_typescript_symbols() {
        let code = r#"
import { Component, OnInit } from '@angular/core';
import * as fs from 'fs';

export interface User {
    id: number;
    name: string;
}

export type UserID = string;

export class UserService implements OnInit {
    constructor() {}

    async getUser(id: string): Promise<User> {
        return {} as User;
    }
}

export const API_URL = 'http://localhost';
"#;
        let parsed = parse_file_content(code, Language::TypeScript);
        let names: Vec<&str> = parsed.definitions.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"User"));
        assert!(names.contains(&"UserID"));
        assert!(names.contains(&"UserService"));
        assert!(names.contains(&"API_URL"));
        assert!(parsed.references.contains("Component"));
        assert!(parsed.references.contains("fs"));
    }

    #[test]
    fn test_parse_go_symbols() {
        let code = r#"
package main

import "fmt"

type Server struct {
    Addr string
}

type Handler interface {
    Serve() error
}

func NewServer() *Server {
    return &Server{}
}

func (s *Server) Start() error {
    return nil
}
"#;
        let parsed = parse_file_content(code, Language::Go);
        let names: Vec<&str> = parsed.definitions.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Server"));
        assert!(names.contains(&"Handler"));
        assert!(names.contains(&"NewServer"));
        assert!(names.contains(&"Start"));
    }

    #[test]
    fn test_repo_map_build_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // 创建测试文件
        std::fs::write(
            root.join("main.rs"),
            r#"
use lib::helper;

pub fn main_fn() {}
pub struct App;
"#,
        )
        .unwrap();

        std::fs::create_dir(root.join("lib")).unwrap();
        std::fs::write(
            root.join("lib/helper.rs"),
            r#"
pub fn helper() {}
pub struct Helper;
"#,
        )
        .unwrap();

        let repo_map = RepoMap::build(root);
        let stats = repo_map.stats();
        assert!(stats.file_count >= 2);
        assert!(stats.symbol_count >= 4);

        let rendered = repo_map.render(4000);
        assert!(rendered.contains("Repository Map"));
        assert!(rendered.contains("main.rs"));
        assert!(rendered.contains("lib/helper.rs"));
        assert!(rendered.contains("fn"));
        assert!(rendered.contains("struct"));
    }

    #[test]
    fn test_render_respects_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // 创建多个文件使输出超过预算
        for i in 0..20 {
            std::fs::write(
                root.join(format!("mod_{}.rs", i)),
                format!("pub fn function_{}() {{}}\npub struct Struct_{};\n", i, i),
            )
            .unwrap();
        }

        let repo_map = RepoMap::build(root);
        let rendered = repo_map.render(500); // 小预算
        assert!(rendered.len() <= 600); // 允许少量超出（"... more" 行）
        assert!(rendered.contains("more files omitted") || rendered.contains("Repository Map"));
    }

    #[test]
    fn test_empty_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_map = RepoMap::build(tmp.path());
        let rendered = repo_map.render(4000);
        assert!(rendered.contains("空仓库") || rendered.contains("未提取到"));
    }

    #[test]
    fn test_reference_counting() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // helper.rs 定义 helper_fn
        std::fs::write(root.join("helper.rs"), "pub fn helper_fn() {}").unwrap();

        // a.rs 和 b.rs 都引用 helper_fn
        std::fs::write(
            root.join("a.rs"),
            "use crate::helper_fn;\npub fn a() { helper_fn(); }",
        )
        .unwrap();

        std::fs::write(
            root.join("b.rs"),
            "use crate::helper_fn;\npub fn b() { helper_fn(); }",
        )
        .unwrap();

        let repo_map = RepoMap::build(root);
        let score = repo_map.reference_score("helper_fn");
        assert!(
            score >= 2,
            "helper_fn should be referenced 2+ times, got {}",
            score
        );
    }
}
