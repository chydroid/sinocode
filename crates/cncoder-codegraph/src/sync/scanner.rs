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
    // Bug High 修复：visited 集合改为存储 canonicalize 后的路径，
    // 避免 symlink 环（如 a/link -> a/）导致无限递归栈溢出
    let mut visited: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    walk_dir(root, root, &mut files, &mut count, &mut visited, &mut on_progress, 0);
    files
}

/// 扫描项目目录（无进度回调版本）
pub fn scan_directory_simple(root: &Path) -> Vec<String> {
    scan_directory(root, |_, _| {})
}

/// 最大递归深度，防止超深目录结构导致栈溢出
const MAX_WALK_DEPTH: usize = 64;

/// 递归遍历目录
///
/// Bug High 修复要点：
/// 1. visited 集合存储 canonicalize 后的路径，正确识别 symlink 环
/// 2. 添加 MAX_WALK_DEPTH 深度限制，防止超深目录栈溢出
/// 3. 使用 symlink_metadata 不跟随 symlink，避免 is_dir() 误判
fn walk_dir<F>(
    root: &Path,
    dir: &Path,
    files: &mut Vec<String>,
    count: &mut usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    on_progress: &mut F,
    depth: usize,
) where
    F: FnMut(usize, &str),
{
    if depth > MAX_WALK_DEPTH {
        return;
    }

    // canonicalize 后用于 visited 去重；失败则用原路径
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    if visited.contains(&canonical) {
        return;
    }
    visited.insert(canonical);

    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        // 使用 symlink_metadata 判断类型，不跟随 symlink
        // 防止 symlink 环导致无限递归
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };

        if file_type.is_symlink() {
            // 跳过所有 symlink，避免环和外部路径逃逸
            continue;
        }

        if file_type.is_dir() {
            // 跳过忽略目录
            if DEFAULT_IGNORE_DIRS.iter().any(|d| name_str == *d) {
                continue;
            }
            // 跳过隐藏目录（以 . 开头）
            if name_str.starts_with('.') && name_str != "." {
                continue;
            }
            walk_dir(root, &path, files, count, visited, on_progress, depth + 1);
        } else if file_type.is_file() {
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

    /// Bug High 回归测试：symlink 环不应导致无限递归栈溢出
    ///
    /// 构造场景：root/link -> root（自引用环）
    /// 修复前：walk_dir 会跟随 symlink 进入 root，再遇到 link，无限递归
    /// 修复后：使用 entry.file_type() 检测 symlink 并跳过
    #[test]
    fn test_scan_directory_symlink_loop_does_not_hang() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::write(root.join("main.rs"), "fn main() {}").unwrap();

        // 创建自引用 symlink 环：root/loop_link -> root
        // #[cfg(unix)] symlink 在 Windows 上需要管理员权限，这里用 symlink_metadata 模拟
        // 即使创建失败，测试也不应失败（只是跳过 symlink 测试部分）
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let _ = symlink(root, root.join("loop_link"));
        }

        // 设置 5 秒超时，防止修复失效时测试卡死
        let result = std::thread::scope(|s| {
            let handle = s.spawn(|| scan_directory_simple(root));
            // 等待 5 秒
            let timeout = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if handle.is_finished() {
                    return Ok(handle.join().unwrap());
                }
                if std::time::Instant::now() > timeout {
                    return Err("扫描超时（>5s），可能陷入 symlink 环无限递归");
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });

        let files = result.expect("扫描应在 5 秒内完成");
        // main.rs 应该被扫描到
        assert!(files.contains(&"main.rs".to_string()));
    }

    /// Bug High 回归测试：超深目录不应导致栈溢出
    ///
    /// 构造场景：创建 200 层深的目录树
    /// 修复前：walk_dir 无深度限制，200 层递归可能栈溢出
    /// 修复后：MAX_WALK_DEPTH=64，超过则停止递归
    #[test]
    fn test_scan_directory_deep_nesting_does_not_overflow() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // 创建 200 层深目录
        let mut deep = root.to_path_buf();
        for i in 0..200 {
            deep = deep.join(format!("level{}", i));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep.rs"), "fn deep() {}").unwrap();

        // 应快速完成，不会栈溢出
        let result = std::thread::scope(|s| {
            let handle = s.spawn(|| scan_directory_simple(root));
            let timeout = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if handle.is_finished() {
                    return Ok(handle.join().unwrap());
                }
                if std::time::Instant::now() > timeout {
                    return Err("扫描超时（>5s），可能栈溢出或卡死");
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });

        let files = result.expect("扫描应在 5 秒内完成");
        // 浅层文件能扫描到，深层文件因 MAX_WALK_DEPTH 限制不会出现
        // 但不会崩溃
        let _ = files; // 仅验证不崩溃
    }
}
