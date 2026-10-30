// =============================================================================
// SinoCode TUI - 输入补全（借鉴 Pi `autocomplete.ts` + `fuzzy.ts`）
// =============================================================================
// 编辑态 Tab 的「斜杠命令 / 文件路径」补全。候选匹配是纯函数（只读输入与
// 目录列表），与按键分发解耦，便于独立单测；`App` 只负责把选中的候选写回
// 输入框并循环切换。
//
// 匹配语义（fuzzy）：候选按「前缀命中 > 子序列命中」排序——输入 `sw` 能命中
// `scroll_up`（子序列），输入 `scro` 同样命中且排在更靠后的位置之前。
// 大小写不敏感。

use std::path::Path;

/// 当前补全会话：记录被替换的 token 区间与候选列表，供 Tab 循环切换
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Completion {
    /// 被替换 token 在输入中的字节区间 `[start, end)`
    pub span: (usize, usize),
    /// 候选（已排序、去重）
    pub candidates: Vec<String>,
    /// 当前选中的候选下标
    pub index: usize,
}

impl Completion {
    /// 当前候选
    pub fn current(&self) -> &str {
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

/// 从候选池筛选（fuzzy）并排序
pub fn filter_candidates<'a, I>(pool: I, query: &str) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out: Vec<String> = pool
        .into_iter()
        .filter(|c| fuzzy_match(c, query))
        .map(|c| c.to_string())
        .collect();
    out.sort_by_key(|c| rank(c, query));
    out.dedup();
    out
}

/// 文件路径补全：把 `token` 的目录前缀与文件名前缀拆开，列目录后 fuzzy 匹配
///
/// 候选带上目录前缀（补全结果仍是完整路径片段）。目录不可读/不存在时返回空。
pub fn path_candidates(token: &str, cwd: &Path) -> Vec<String> {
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
}

/// 斜杠命令补全：候选池是命令名，token 应以 `/` 开头
pub fn slash_candidates(token: &str, commands: &[&str]) -> Vec<String> {
    let query = token.trim_start_matches('/');
    filter_candidates(commands.iter().copied(), query)
        .into_iter()
        .map(|c| format!("/{c}"))
        .collect()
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
    fn filter_ranks_prefix_matches_before_subsequence() {
        let pool = ["scroll_up", "search_user", "su"];
        let out = filter_candidates(pool, "su");
        // "su" 是前缀命中（最短）→ 排最前；scroll_up / search_user 是子序列
        assert_eq!(out[0], "su");
        assert!(out.contains(&"scroll_up".to_string()));
    }

    #[test]
    fn slash_candidates_prefix_with_slash_and_ranks() {
        let commands = ["help", "hotkeys", "clear"];
        let out = slash_candidates("/h", &commands);
        assert!(out.contains(&"/help".to_string()));
        assert!(out.contains(&"/hotkeys".to_string()));
        assert!(!out.contains(&"/clear".to_string()));
        assert!(out.iter().all(|c| c.starts_with('/')));
    }

    #[test]
    fn path_candidates_complete_dirs_and_files() {
        let base = std::env::temp_dir().join(format!("sinocode-complete-{}", std::process::id()));
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("alpha.txt"), "x").unwrap();
        std::fs::write(base.join("beta.rs"), "x").unwrap();

        let out = path_candidates("a", &base);
        assert!(out.contains(&"alpha.txt".to_string()), "{out:?}");

        let out = path_candidates("sub", &base);
        assert!(out.iter().any(|c| c.starts_with("sub")), "{out:?}");

        let out = path_candidates("s/", &base.join("sub"));
        let _ = out; // 空目录：返回空但不 panic

        let _ = std::fs::remove_dir_all(&base);
    }
}
