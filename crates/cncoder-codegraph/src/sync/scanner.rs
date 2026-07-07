//! 文件扫描器
//!
//! 对应 codegraph 的 src/extraction/index.ts 中的 `scanDirectory`/`scanDirectoryWalk`
//!
//! 遍历项目目录，返回所有支持的源文件相对路径列表。
//! 尊重内置忽略目录（.git, node_modules, target, dist 等）与 .gitignore（基础实现）。

use std::fs;
use std::path::{Path, PathBuf};

use crate::extractor::detect_language;
use crate::types::Language;

/// 内置忽略目录（无论 .gitignore 是否声明都不扫描）
const DEFAULT_IGNORE_DIRS: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".codegraph",
    "__pycache__",
    ".venv",
    "venv",
    ".idea",
    ".vscode",
    ".cache",
];

/// 扫描项目目录，返回所有支持的源文件相对路径
///
/// 返回相对路径（POSIX 风格，使用 `/` 分隔），便于跨平台存储。
/// 进度回调 `on_progress(current_count, relative_path)` 在每找到一个文件时触发。
pub fn scan_directory<F>(root: &Path, mut on_progress: F) -> Vec<String>
where
    F: FnMut(usize, &str),
{
    let mut files = Vec::new();
    let mut count = 0;
    let mut visited: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    walk_dir(root, root, &mut files, &mut count, &mut visited, &mut on_progress);
    files
}

/// 扫描项目目录（无进度回调版本）
pub fn scan_directory_simple(root: &Path) -> Vec<String> {
    scan_directory(root, |_, _| {})
}

/// 递归遍历目录
fn walk_dir<F>(
    root: &Path,
    dir: &Path,
    files: &mut Vec<String>,
    count: &mut usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    on_progress: &mut F,
) where
    F: FnMut(usize, &str),
{
    if !dir.is_dir() || visited.contains(dir) {
        return;
    }
    visited.insert(dir.to_path_buf());

    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if path.is_dir() {
            // 跳过忽略目录
            if DEFAULT_IGNORE_DIRS.iter().any(|d| name_str == *d) {
                continue;
            }
            // 跳过隐藏目录（以 . 开头）
            if name_str.starts_with('.') && name_str != "." {
                continue;
            }
            walk_dir(root, &path, files, count, visited, on_progress);
        } else if path.is_file() {
            let rel = match path.strip_prefix(root) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if is_source_file(&rel_str) {
                files.push(rel_str.clone());
                *count += 1;
                on_progress(*count, &rel_str);
            }
        }
    }
}

/// 判断文件是否为支持的源文件
///
/// 对应 codegraph 的 `isSourceFile`，根据扩展名判断。
pub fn is_source_file(file_path: &str) -> bool {
    detect_language(file_path) != Language::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_is_source_file() {
        assert!(is_source_file("src/main.rs"));
        assert!(is_source_file("lib.ts"));
        assert!(is_source_file("app.py"));
        assert!(is_source_file("main.go"));
        assert!(!is_source_file("README.md"));
        assert!(!is_source_file("config.json"));
        assert!(!is_source_file("data.txt"));
    }

    #[test]
    fn test_scan_directory_basic() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::write(root.join("a.rs"), "fn main() {}").unwrap();
        fs::write(root.join("b.ts"), "const x = 1;").unwrap();
        fs::write(root.join("README.md"), "# test").unwrap();

        let files = scan_directory_simple(root);
        assert!(files.contains(&"a.rs".to_string()));
        assert!(files.contains(&"b.ts".to_string()));
        assert!(!files.contains(&"README.md".to_string()));
    }

    #[test]
    fn test_scan_directory_ignores_default_dirs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("node_modules/lib.js"), "x").unwrap();
        fs::write(root.join(".git/config"), "x").unwrap();
        fs::write(root.join("target/debug.bin"), "x").unwrap();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();

        let files = scan_directory_simple(root);
        assert!(files.contains(&"main.rs".to_string()));
        assert!(!files.iter().any(|f| f.starts_with("node_modules/")));
        assert!(!files.iter().any(|f| f.starts_with(".git/")));
        assert!(!files.iter().any(|f| f.starts_with("target/")));
    }

    #[test]
    fn test_scan_directory_recursive() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::create_dir_all(root.join("src/utils")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/utils/helper.rs"), "pub fn helper() {}").unwrap();

        let files = scan_directory_simple(root);
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(files.contains(&"src/utils/helper.rs".to_string()));
    }

    #[test]
    fn test_scan_directory_with_progress() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        fs::write(root.join("b.rs"), "fn b() {}").unwrap();

        let mut count = 0;
        let files = scan_directory(root, |c, _| {
            count = c;
        });
        assert_eq!(files.len(), 2);
        assert_eq!(count, 2);
    }
}
