// =============================================================================
// SinoCode Tools - .gitignore 解析器
// =============================================================================
// 解析项目 .gitignore 文件，使文件搜索工具（search_files/grep/list_directory）
// 尊重用户自定义的忽略规则，对标 Claude Code 2.1.1 的 .gitignore 自动识别。
//
// 支持的语法子集：
// - `#` 注释行
// - 空行跳过
// - `!pattern` 取反（重新包含）
// - `pattern/` 仅匹配目录
// - `*` 单层通配符
// - `?` 单字符通配符
// - `**` 递归通配符
// - `/path` 从根目录开始匹配
// - `path` 匹配任意层级
// =============================================================================

use glob::Pattern;
use std::path::{Path, PathBuf};

/// 单条 .gitignore 规则
#[derive(Debug, Clone)]
struct GitignoreRule {
    /// 编译后的 glob 模式（匹配时使用）
    pattern: Pattern,
    /// 取反规则（`!` 前缀，重新包含已忽略的文件）
    negated: bool,
    /// 仅匹配目录（`/` 后缀）
    dir_only: bool,
    /// 是否锚定到根目录（`/` 前缀或包含 `/`）
    anchored: bool,
}

impl GitignoreRule {
    /// 从一行 .gitignore 文本创建规则
    ///
    /// 返回 None 表示注释或空行。
    fn parse(line: &str) -> Option<Self> {
        // 去除首尾空白
        let trimmed = line.trim();
        // 跳过空行和注释
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }

        let mut negated = false;
        let mut working = trimmed.to_string();

        // 处理取反
        if working.starts_with('!') {
            negated = true;
            working = working[1..].to_string();
        }

        // 处理转义的 # 或 !
        if working.starts_with("\\#") || working.starts_with("\\!") {
            working = working[1..].to_string();
        }

        // 处理目录后缀
        let mut dir_only = false;
        if working.ends_with('/') {
            dir_only = true;
            working.pop(); // 移除尾部 /
        }

        // 判断是否锚定（以 / 开头或包含 /）
        let mut anchored = false;
        if working.starts_with('/') {
            anchored = true;
            working = working.trim_start_matches('/').to_string();
        } else if working.contains('/') {
            anchored = true;
        }

        // 编译 glob 模式
        // 对于非锚定模式，在前面加 **/ 使其匹配任意层级
        let glob_str = if anchored {
            working.clone()
        } else {
            format!("**/{}", working)
        };

        let pattern = Pattern::new(&glob_str).ok()?;

        Some(GitignoreRule {
            pattern,
            negated,
            dir_only,
            anchored,
        })
    }

    /// 检查相对路径是否匹配此规则
    fn matches(&self, relative_path: &str, is_dir: bool) -> bool {
        // 如果规则仅匹配目录但传入的是文件，不匹配
        if self.dir_only && !is_dir {
            return false;
        }

        // 标准化路径分隔符为 /
        let normalized = relative_path.replace('\\', "/");

        // 尝试完整路径匹配
        if self.pattern.matches(&normalized) {
            return true;
        }

        // 对于非锚定模式，还需要尝试匹配路径的最后一部分（文件名）
        if !self.anchored {
            if let Some(basename) = normalized.rsplit('/').next() {
                // 用原始 pattern（不带 **/）匹配 basename
                if let Ok(base_pattern) = Pattern::new(&self.pattern_str()) {
                    if base_pattern.matches(basename) {
                        return true;
                    }
                }
            }
        }

        false
    }

    /// 获取原始 pattern 字符串（用于 basename 匹配）
    fn pattern_str(&self) -> String {
        self.pattern
            .as_str()
            .strip_prefix("**/")
            .unwrap_or(self.pattern.as_str())
            .to_string()
    }
}

/// .gitignore 匹配器
///
/// 从项目根目录加载 .gitignore 文件并构建规则集，
/// 用于检查文件路径是否应被忽略。
#[derive(Debug, Clone, Default)]
pub struct GitignoreMatcher {
    rules: Vec<GitignoreRule>,
    root: Option<PathBuf>,
}

impl GitignoreMatcher {
    /// 创建空的匹配器
    pub fn new() -> Self {
        Self::default()
    }

    /// 从项目根目录加载 .gitignore 文件
    ///
    /// 如果 .gitignore 不存在，返回空匹配器。
    pub fn load_from_project(root: &Path) -> Self {
        let mut matcher = Self {
            rules: Vec::new(),
            root: Some(root.to_path_buf()),
        };
        let gitignore_path = root.join(".gitignore");
        // 读字节再解码：`.gitignore` 里只要有一行中文注释（中文 Windows 编辑器默认
        // GBK 保存），`read_to_string` 就整份失败，规则被**静默**清空，搜索工具随后
        // 会把用户明确忽略的目录全部扫进来（2026-11-21 实测）。与 `read_file` 共用
        // 同一套解码阶梯。
        if let Ok(bytes) = std::fs::read(&gitignore_path) {
            let content = crate::decode_output(&bytes);
            for line in content.lines() {
                if let Some(rule) = GitignoreRule::parse(line) {
                    matcher.rules.push(rule);
                }
            }
            tracing::debug!(
                "从 {} 加载了 {} 条 .gitignore 规则",
                gitignore_path.display(),
                matcher.rules.len()
            );
        }
        matcher
    }

    /// 检查路径是否被 .gitignore 忽略
    ///
    /// `path` 是相对于项目根的路径。`is_dir` 表示是否为目录。
    pub fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        let root = match &self.root {
            Some(r) => r,
            None => return false,
        };

        // 计算相对路径
        let relative = if path.is_absolute() {
            path.strip_prefix(root).unwrap_or(path)
        } else {
            path
        };

        let relative_str = relative.to_string_lossy();
        if relative_str.is_empty() {
            return false;
        }

        // 按顺序应用规则，后面的规则覆盖前面的
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matches(&relative_str, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }

    /// 获取规则数量
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_parse_comment_and_blank() {
        assert!(GitignoreRule::parse("# comment").is_none());
        assert!(GitignoreRule::parse("").is_none());
        assert!(GitignoreRule::parse("   ").is_none());
    }

    #[test]
    fn test_parse_simple_pattern() {
        let rule = GitignoreRule::parse("*.log").unwrap();
        assert!(!rule.negated);
        assert!(!rule.dir_only);
        assert!(!rule.anchored);
    }

    #[test]
    fn test_parse_negated() {
        let rule = GitignoreRule::parse("!important.log").unwrap();
        assert!(rule.negated);
    }

    #[test]
    fn test_parse_dir_only() {
        let rule = GitignoreRule::parse("build/").unwrap();
        assert!(rule.dir_only);
    }

    #[test]
    fn test_parse_anchored() {
        let rule = GitignoreRule::parse("/secret.txt").unwrap();
        assert!(rule.anchored);
    }

    #[test]
    fn test_matcher_basic() {
        let dir = tempfile::tempdir().unwrap();
        let gitignore = dir.path().join(".gitignore");
        let mut f = std::fs::File::create(&gitignore).unwrap();
        writeln!(f, "*.log").unwrap();
        writeln!(f, "node_modules/").unwrap();
        writeln!(f, "!important.log").unwrap();
        writeln!(f, "/secret.txt").unwrap();
        drop(f);

        let matcher = GitignoreMatcher::load_from_project(dir.path());

        assert!(matcher.is_ignored(Path::new("debug.log"), false));
        assert!(matcher.is_ignored(Path::new("logs/error.log"), false));
        assert!(!matcher.is_ignored(Path::new("important.log"), false));
        assert!(matcher.is_ignored(Path::new("node_modules"), true));
        assert!(!matcher.is_ignored(Path::new("node_modules"), false)); // dir_only
        assert!(matcher.is_ignored(Path::new("secret.txt"), false));
        assert!(!matcher.is_ignored(Path::new("src/secret.txt"), false)); // anchored
    }

    #[test]
    fn test_matcher_empty() {
        let matcher = GitignoreMatcher::new();
        assert!(!matcher.is_ignored(Path::new("foo.txt"), false));
        assert_eq!(matcher.rule_count(), 0);
    }

    #[test]
    fn test_matcher_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let matcher = GitignoreMatcher::load_from_project(dir.path());
        assert_eq!(matcher.rule_count(), 0);
    }

    /// `.gitignore` 是非 UTF-8 编码（GBK）时，规则不能静默全部失效。
    ///
    /// 2026-11-21 实测：`load_from_project` 用 `read_to_string`，只要文件里有一行
    /// 中文注释（GBK 字节）整份读取就失败，`rules` 保持为空——`list_grep` 随后
    /// 会把用户明确忽略的目录/文件全部扫进来。规则失效是**静默**的，用户无感知。
    #[test]
    fn test_matcher_loads_gbk_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let gitignore = dir.path().join(".gitignore");
        // 「# 中文」的 GBK 字节 + 规则行
        let mut bytes = vec![b'#', b' ', 0xD6, 0xD0, 0xCE, 0xC4, b'\n'];
        bytes.extend_from_slice(b"*.log\nbuild/\n");
        std::fs::write(&gitignore, bytes).unwrap();

        let matcher = GitignoreMatcher::load_from_project(dir.path());

        assert_eq!(
            matcher.rule_count(),
            2,
            "GBK 编码的 .gitignore 规则被静默丢弃了"
        );
        assert!(matcher.is_ignored(Path::new("debug.log"), false));
        assert!(matcher.is_ignored(Path::new("build"), true));
    }
}
