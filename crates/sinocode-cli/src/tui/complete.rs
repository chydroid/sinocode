// =============================================================================
// SinoCode TUI - 输入补全（借鉴 Pi `autocomplete.ts` + `fuzzy.ts` + SelectList）
// =============================================================================
// 编辑态的「斜杠命令 / 文件路径 / `@` 附件」补全。候选匹配是纯函数（只读输入
// 与目录列表），与按键分发解耦，便于独立单测；`App` 只负责把选中的候选写回
// 输入框、驱动候选下拉（渲染层按 `Completion` 画列表）。
//
// 匹配语义（fuzzy）：候选按「前缀命中 > 子序列命中」排序——输入 `sw` 能命中
// `scroll_up`（子序列），输入 `scro` 同样命中且排在更靠后的位置之前。
// 大小写不敏感。`@` 触发的递归搜索对「相对路径整体」做子序列匹配
// （对齐 Pi `resolveScopedFuzzyQuery`：`@src/ma` 能命中 `src/main.rs`）。

use std::path::{Path, PathBuf};

use sinocode_core::slash_catalog::COMMANDS;

/// `@` 递归搜索的封顶：候选数、遍历节点数、目录深度
/// （大仓库不扫穿——对标 Pi `fd --max-results 100` 的上限语义）
const AT_MAX_CANDIDATES: usize = 100;
const AT_MAX_VISITED: usize = 4000;
const AT_MAX_DEPTH: usize = 8;

/// 一个补全候选：`label` 是写回输入的文本，`desc` 是下拉列表右列的说明（可空）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub label: String,
    pub desc: String,
}

/// 当前补全会话：记录被替换的 token 区间与候选列表，供下拉展示与 Tab 循环切换
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Completion {
    /// 被替换 token 在输入中的字节区间 `[start, end)`
    pub span: (usize, usize),
    /// 候选（已排序、去重）
    pub candidates: Vec<Candidate>,
    /// 当前选中的候选下标
    pub index: usize,
}

impl Completion {
    /// 当前候选
    pub fn current(&self) -> &Candidate {
        &self.candidates[self.index % self.candidates.len()]
    }

    /// 前进到下一个候选（循环）
    pub fn advance(&mut self) {
        if !self.candidates.is_empty() {
            self.index = (self.index + 1) % self.candidates.len();
        }
    }
}

/// 光标前的 token（空白分隔）字节区间 `[start, end)`；end = cursor
///
/// 光标落在 token 中间时只补全光标左侧那一段（到下一个空白为止），避免把
/// 光标右侧的已有文本卷进候选。
pub fn token_span(input: &str, cursor: usize) -> (usize, usize) {
    let cursor = cursor.min(input.len());
    let bytes = input.as_bytes();
    let mut start = cursor;
    while start > 0 && !bytes[start - 1].is_ascii_whitespace() {
        start -= 1;
    }
    (start, cursor)
}

/// 大小写不敏感的子序列命中（fuzzy）
pub fn fuzzy_match(candidate: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut q = query.chars().flat_map(char::to_lowercase);
    let mut next = q.next();
    for c in candidate.chars().flat_map(char::to_lowercase) {
        if let Some(t) = next {
            if c == t {
                next = q.next();
            }
        } else {
            return true;
        }
    }
    next.is_none()
}

/// 排序键：前缀命中优先于子序列命中，同级按长度/字典序稳定排序
fn rank(candidate: &str, query: &str) -> (u8, usize, String) {
    let lower_c = candidate.to_lowercase();
    let lower_q = query.to_lowercase();
    let prefix = lower_c.starts_with(&lower_q) as u8; // 1 = 前缀，更优
    (1 - prefix, candidate.len(), candidate.to_lowercase())
}

// 从候选池筛选（fuzzy）并排序的旧入口已并入 slash_candidates /
// path_candidates / at_candidates：三者的排序键同为 rank。

/// 文件路径补全：把 `token` 的目录前缀与文件名前缀拆开，列目录后 fuzzy 匹配
///
/// 候选带上目录前缀（补全结果仍是完整路径片段）。目录不可读/不存在时返回空。
pub fn path_candidates(token: &str, cwd: &Path) -> Vec<Candidate> {
    let (dir_part, name_prefix) = match token.rfind(['/', '\\']) {
        Some(i) => token.split_at(i + 1),
        None => ("", token),
    };
    let dir = if dir_part.is_empty() {
        cwd.to_path_buf()
    } else {
        Path::new(dir_part).to_path_buf()
    };
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !fuzzy_match(&name, name_prefix) {
            continue;
        }
        let mut candidate = String::from(dir_part);
        candidate.push_str(&name);
        // 目录补全后加路径分隔符，方便连续补全
        if entry.path().is_dir() {
            let sep = if token.contains('\\') && !token.contains('/') {
                '\\'
            } else {
                '/'
            };
            candidate.push(sep);
        }
        names.push(candidate);
    }
    names.sort_by(|a, b| {
        rank(a.trim_end_matches(['/', '\\']), name_prefix)
            .cmp(&rank(b.trim_end_matches(['/', '\\']), name_prefix))
    });
    names.dedup();
    names
        .into_iter()
        .map(|label| Candidate {
            label,
            desc: String::new(),
        })
        .collect()
}

/// 斜杠命令补全：候选池是 [`sinocode_core::slash_catalog`] 的命令目录，
/// 右列说明与 `/help` 同源（单一事实源），token 应以 `/` 开头
pub fn slash_candidates(token: &str) -> Vec<Candidate> {
    let query = token.trim_start_matches('/');
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for spec in COMMANDS {
        let mut names: Vec<&str> = vec![spec.name];
        names.extend(spec.aliases.iter().copied());
        if names.iter().any(|n| fuzzy_match(n, query)) {
            // spec.name 即规范名（别名单列）；标签统一用规范名。
            // `/tasks` 在 TUI 是被本地覆盖成只读弹窗的（目录标 Prompt 是
            // 面向 REPL/GUI 的语义），补全右列按 TUI 实际行为改一句。
            let desc = if spec.name == "tasks" {
                "查看当前任务清单（只读弹窗）"
            } else {
                spec.description
            };
            out.push((spec.name.to_string(), desc));
        }
    }
    out.sort_by_cached_key(|a| rank(&a.0, query));
    out.dedup();
    out.into_iter()
        .map(|(name, desc)| Candidate {
            label: format!("/{name}"),
            desc: desc.to_string(),
        })
        .collect()
}

/// `@` 递归搜索收集的相对路径池（一次性 `read_dir` 遍历产物）
///
/// 元素是「相对路径（目录带尾分隔符）, 是否目录」。同一工作目录下可复用该
/// 池做任意 query 的内存过滤——避免菜单实时过滤时每次击键都重扫目录树
/// （大仓库下 `read_dir` 递归是主线程卡顿源，见方案 2）。
pub type AtPool = Vec<(String, bool)>;

/// 扫描 `root` 递归收集相对路径池（IO 一次性，候选/节点双重封顶）
///
/// 对标 Pi 用 `fd` 枚举 + gitignore 过滤；跳过 [.git] 与常见构建产物目录、
/// 隐藏项。目录带尾分隔符，`@src/` 能命中 `src/main.rs`。
pub fn at_scan(root: &Path) -> AtPool {
    #[derive(Clone)]
    struct Pending {
        path: PathBuf,
        rel: String,
        depth: usize,
    }
    let mut out: Vec<(String, bool)> = Vec::new(); // (相对路径, 是否目录)
    let mut queue = vec![Pending {
        path: root.to_path_buf(),
        rel: String::new(),
        depth: 0,
    }];
    let mut visited = 0usize;
    while let Some(item) = queue.pop() {
        if out.len() >= AT_MAX_CANDIDATES || visited >= AT_MAX_VISITED {
            break;
        }
        let entries = match std::fs::read_dir(&item.path) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= AT_MAX_VISITED {
                break;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || at_skipped_dir(&name) {
                continue;
            }
            let is_dir = entry.path().is_dir();
            let rel = if item.rel.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", item.rel, name)
            };
            let matchable = if is_dir {
                format!("{rel}/")
            } else {
                rel.clone()
            };
            out.push((matchable, is_dir));
            if is_dir && item.depth + 1 < AT_MAX_DEPTH {
                queue.push(Pending {
                    path: entry.path(),
                    rel,
                    depth: item.depth + 1,
                });
            }
        }
    }
    out
}

/// 从预扫的路径池里做 query 过滤（纯内存，无 IO）
fn at_filter(query: &str, pool: &[(String, bool)]) -> Vec<Candidate> {
    let query_lower = query.to_lowercase();
    let mut out: Vec<(&str, bool)> = pool
        .iter()
        .filter(|(rel, _)| fuzzy_match(rel, &query_lower))
        .map(|(rel, is_dir)| (rel.as_str(), *is_dir))
        .collect();
    out.sort_by(|a, b| {
        let a_name = a.0.trim_end_matches('/');
        let b_name = b.0.trim_end_matches('/');
        rank(a_name, &query_lower).cmp(&rank(b_name, &query_lower))
    });
    out.truncate(AT_MAX_CANDIDATES);
    out.into_iter()
        .map(|(rel, _)| Candidate {
            label: format!("@{rel}"),
            desc: String::new(),
        })
        .collect()
}

/// `@` 触发的递归文件候选（对标 Pi 用 `fd` 枚举 + gitignore 过滤的形态）
///
/// 从 `root` 递归收集相对路径（目录带尾分隔符），`query` 对「相对路径整体」
/// 做子序列匹配——`@src/ma` 能命中 `src/main.rs`。跳过 [.git] 与常见构建产物
/// 目录、隐藏项，候选数与遍历节点数双重封顶：大仓库不扫穿。
///
/// 等价于 `at_scan(root)` 后对该池做一次过滤；调用方若在同一 root 反复补全，
/// 应自行缓存扫描池再走 [`at_candidates_from_pool`] 跳过重复 IO。
pub fn at_candidates(query: &str, root: &Path) -> Vec<Candidate> {
    at_candidates_from_pool(query, &at_scan(root))
}

/// `@` 候选的池过滤入口：复用调用方缓存的扫描池，零文件系统 IO
pub fn at_candidates_from_pool(query: &str, pool: &AtPool) -> Vec<Candidate> {
    at_filter(query, pool)
}

/// `@` 递归搜索跳过的目录名（黑名单 + `.sinocode` 运行时目录）
fn at_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".sinocode"
            | ".idea"
            | ".vscode"
    )
}

/// 按 token 前缀选择候选池：`/` 斜杠命令、`@` 递归附件、其余单层路径
pub fn token_candidates(token: &str, cwd: &Path) -> Vec<Candidate> {
    if let Some(query) = token.strip_prefix('@') {
        at_candidates(query, cwd)
    } else {
        path_candidates(token, cwd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_span_splits_on_whitespace_and_clamps_cursor() {
        assert_eq!(token_span("hello world", 11), (6, 11));
        assert_eq!(token_span("hello world", 5), (0, 5));
        // 光标在 token 中间：只取到光标
        assert_eq!(token_span("scroll", 3), (0, 3));
        // 越界光标被夹住
        assert_eq!(token_span("ab", 99), (0, 2));
    }

    #[test]
    fn fuzzy_match_is_case_insensitive_subsequence() {
        assert!(fuzzy_match("scroll_up", "su"));
        assert!(fuzzy_match("scroll_up", "scro"));
        assert!(fuzzy_match("scroll_up", ""));
        assert!(!fuzzy_match("scroll_up", "zz"));
        assert!(fuzzy_match("Scroll_Up", "sU"));
    }

    #[test]
    fn slash_candidates_prefix_with_slash_and_ranks() {
        let out = slash_candidates("/h");
        assert!(out.iter().any(|c| c.label == "/help"), "{out:?}");
        assert!(out.iter().any(|c| c.label == "/hotkeys"), "{out:?}");
        assert!(!out.iter().any(|c| c.label == "/clear"), "{out:?}");
        // 右列说明与 /help 同源：非空描述
        let help = out.iter().find(|c| c.label == "/help").unwrap();
        assert!(!help.desc.is_empty(), "斜杠候选应带描述: {help:?}");
    }

    #[test]
    fn path_candidates_complete_dirs_and_files() {
        let base = std::env::temp_dir().join(format!("sinocode-complete-{}", std::process::id()));
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("alpha.txt"), "x").unwrap();
        std::fs::write(base.join("beta.rs"), "x").unwrap();

        let out = path_candidates("a", &base);
        assert!(out.iter().any(|c| c.label == "alpha.txt"), "{out:?}");

        let out = path_candidates("sub", &base);
        assert!(out.iter().any(|c| c.label.starts_with("sub")), "{out:?}");

        let out = path_candidates("s/", &base.join("sub"));
        let _ = out; // 空目录：返回空但不 panic

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn at_candidates_searches_recursively_and_keeps_prefix() {
        let base = std::env::temp_dir().join(format!("sinocode-at-{}", std::process::id()));
        std::fs::create_dir_all(base.join("src/deep")).unwrap();
        std::fs::create_dir_all(base.join(".git")).unwrap();
        std::fs::create_dir_all(base.join("target")).unwrap();
        std::fs::write(base.join("src/main.rs"), "x").unwrap();
        std::fs::write(base.join("src/deep/util.rs"), "x").unwrap();
        std::fs::write(base.join(".git/config"), "x").unwrap();
        std::fs::write(base.join("target/out.bin"), "x").unwrap();

        // `@ma` 命中 src/main.rs（递归），label 保留 `@` 前缀
        let out = at_candidates("ma", &base);
        assert!(
            out.iter().any(|c| c.label == "@src/main.rs"),
            "递归搜索应命中子目录文件: {out:?}"
        );

        // 路径整体子序列匹配：@src/ma 命中 src/main.rs
        let out = at_candidates("src/ma", &base);
        assert!(out.iter().any(|c| c.label == "@src/main.rs"), "{out:?}");

        // .git 与 target 被跳过
        let out = at_candidates("", &base);
        assert!(!out.iter().any(|c| c.label.contains(".git/")), "{out:?}");
        assert!(!out.iter().any(|c| c.label.contains("target/")), "{out:?}");
        // 目录候选带尾分隔符
        assert!(out.iter().any(|c| c.label == "@src/"), "{out:?}");
        // 根目录名不出现在候选里（相对路径口径）
        assert!(
            !out.iter().any(|c| c.label.contains("sinocode-at-")),
            "{out:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn token_candidates_routes_by_prefix() {
        let base = std::env::temp_dir().join("sinocode-token-route");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("alpha.txt"), "x").unwrap();

        // '@' 走递归搜索（根目录下同名文件也应命中）
        let out = token_candidates("@al", &base);
        assert!(out.iter().any(|c| c.label == "@alpha.txt"), "{out:?}");
        // 裸 token 走单层补全
        let out = token_candidates("al", &base);
        assert!(out.iter().any(|c| c.label == "alpha.txt"), "{out:?}");

        let _ = std::fs::remove_dir_all(&base);
    }
}
