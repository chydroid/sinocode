// =============================================================================
// CnCoder Tools - 高性能模糊匹配
// =============================================================================
// 借鉴 jcode `jcode-fuzzy`：
// - 字符级 DP 模糊匹配算法
// - 支持中英文混合匹配
// - O(n*m) 时间复杂度，O(m) 空间复杂度（滚动数组优化）
// - 支持 Unicode 字符（CJK、Emoji 等）
// =============================================================================

/// 判断字符是否位于单词边界之后（前一个字符是分隔符或大写字母）
fn is_word_boundary(prev: char) -> bool {
    prev == '_'
        || prev == '-'
        || prev == '.'
        || prev == '/'
        || prev == '\\'
        || prev == ' '
        || prev.is_uppercase()
}

/// 过滤掉空白字符，返回字符 Vec
fn normalize_chars(s: &str) -> Vec<char> {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

// =============================================================================
// a. 核心匹配算法
// =============================================================================

/// 模糊匹配得分（0.0 ~ 1.0，越高越匹配）
///
/// 使用字符级 DP 的变体，支持：
/// - 连续匹配加分（奖励连续字符匹配）
/// - 首字符匹配加分
/// - 大小写不敏感
/// - 忽略空白字符
pub fn fuzzy_match(pattern: &str, target: &str) -> f64 {
    let p = normalize_chars(pattern);
    let t = normalize_chars(target);

    let n = p.len();
    let m = t.len();

    if n == 0 {
        return if m == 0 { 1.0 } else { 0.0 };
    }
    if m == 0 {
        return 0.0;
    }

    // 小写版本用于大小写不敏感比较
    // char::to_lowercase() 对任何有效 char 至少返回一个字符，使用 expect 明确语义
    let p_lower: Vec<char> = p
        .iter()
        .map(|c| {
            c.to_lowercase()
                .next()
                .expect("char::to_lowercase 应至少返回一个字符")
        })
        .collect();
    let t_lower: Vec<char> = t
        .iter()
        .map(|c| {
            c.to_lowercase()
                .next()
                .expect("char::to_lowercase 应至少返回一个字符")
        })
        .collect();

    let neg = f64::NEG_INFINITY;
    let mut prev = vec![neg; m];
    let mut curr = vec![neg; m];

    for i in 0..n {
        let mut best_prev = neg;
        for j in 0..m {
            if p_lower[i] == t_lower[j] {
                // 计算当前字符匹配的基础得分
                let mut char_score = 1.0;

                // 大小写精确匹配加分
                if p[i] == t[j] {
                    char_score += 0.5;
                }

                // 首字符匹配加分
                if i == 0 {
                    char_score += 1.0;
                }

                // 单词边界匹配加分
                if j == 0 || is_word_boundary(t[j - 1]) {
                    char_score += 0.5;
                }

                if i == 0 {
                    curr[j] = char_score;
                } else {
                    let mut best = neg;

                    // 连续匹配：前一个模式字符匹配了前一个目标字符
                    if j > 0 && prev[j - 1] > neg + 0.5 {
                        best = prev[j - 1] + char_score + 2.0;
                    }

                    // 非连续匹配（有间隔）：从前一个模式字符的最佳匹配位置跳跃过来
                    if best_prev > neg + 0.5 {
                        let gap_score = best_prev + char_score;
                        if gap_score > best {
                            best = gap_score;
                        }
                    }

                    curr[j] = best;
                }
            }

            // 更新 best_prev：prev[0..j] 中的最大值
            if prev[j] > best_prev {
                best_prev = prev[j];
            }
        }

        std::mem::swap(&mut prev, &mut curr);
        curr.fill(neg);
    }

    // 从最后一行取出最佳得分
    let best = prev.iter().fold(neg, |a, &b| if b > a { b } else { a });
    if best.is_infinite() {
        return 0.0;
    }

    // 归一化到 0.0~1.0
    // 理论最大分：首字符 3.0 + 后续每字符 4.0 = 4n - 1
    let max_possible = (n as f64) * 4.0 - 1.0;
    let raw = (best / max_possible.max(1.0)).min(1.0);

    // 长度惩罚：匹配覆盖目标的比例越高，得分越高
    // 使用 Dice 系数风格：2 * |pattern| / (|pattern| + |target|)
    let length_factor = (2.0 * n as f64) / (n + m) as f64;
    (raw * length_factor).min(1.0)
}

// =============================================================================
// b. 批量匹配和排序
// =============================================================================

/// 模糊匹配候选项列表，返回排序后的结果
///
/// 返回 `Vec<(index, score, highlights)>` 按得分降序排列。
/// - `index`: 候选项在原始列表中的索引
/// - `score`: 匹配得分 (0.0 ~ 1.0)
/// - `highlights`: 匹配高亮区间列表，每个区间为 `(start, end)` —
///   原始字符串中的字节偏移量
#[allow(clippy::type_complexity)]
pub fn fuzzy_match_list(
    pattern: &str,
    candidates: &[String],
    max_results: usize,
) -> Vec<(usize, f64, Vec<(usize, usize)>)> {
    let mut results: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, target)| {
            let score = fuzzy_match(pattern, target);
            if score > 0.0 {
                let highlights = match_highlights(pattern, target);
                Some((idx, score, highlights))
            } else {
                None
            }
        })
        .collect();

    results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    results.truncate(max_results);
    results
}

// =============================================================================
// c. 高亮区间计算
// =============================================================================

/// 计算匹配高亮区间（用于 UI 展示）
///
/// 返回 `Vec<(start, end)>`，每个区间表示原始字符串中匹配的字节范围。
/// 区间为左闭右开，可直接用于 `&target[start..end]` 切片。
pub fn match_highlights(pattern: &str, target: &str) -> Vec<(usize, usize)> {
    let p = normalize_chars(pattern);
    let t_all: Vec<char> = target.chars().collect();

    if p.is_empty() || t_all.is_empty() {
        return Vec::new();
    }

    let p_lower: Vec<char> = p
        .iter()
        .map(|c| {
            c.to_lowercase()
                .next()
                .expect("char::to_lowercase 应至少返回一个字符")
        })
        .collect();

    // 贪心查找最佳匹配位置：对每个模式字符，在目标中查找匹配位置
    let mut matched_positions: Vec<usize> = Vec::new();
    let mut search_start = 0usize;

    for pc_lower in &p_lower {
        let mut found = false;
        // 先尝试从 search_start 开始找（优先连续匹配）
        for (idx, tc) in t_all.iter().enumerate().skip(search_start) {
            if !tc.is_whitespace()
                && tc
                    .to_lowercase()
                    .next()
                    .expect("char::to_lowercase 应至少返回一个字符")
                    == *pc_lower
            {
                matched_positions.push(idx);
                search_start = idx + 1;
                found = true;
                break;
            }
        }
        // 如果没找到，从头开始找（允许回退匹配）
        if !found {
            for (idx, tc) in t_all.iter().enumerate() {
                if !tc.is_whitespace()
                    && tc
                        .to_lowercase()
                        .next()
                        .expect("char::to_lowercase 应至少返回一个字符")
                        == *pc_lower
                    && !matched_positions.contains(&idx)
                {
                    matched_positions.push(idx);
                    search_start = idx + 1;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Vec::new();
        }
    }

    // 合并连续的匹配位置为区间
    if matched_positions.is_empty() {
        return Vec::new();
    }

    let mut highlights: Vec<(usize, usize)> = Vec::new();
    let mut range_start = matched_positions[0];
    let mut range_end = matched_positions[0] + 1;

    for &pos in &matched_positions[1..] {
        if pos == range_end {
            // 连续，扩展当前区间
            range_end = pos + 1;
        } else {
            // 不连续，保存当前区间，开始新区间
            highlights.push((
                char_to_byte_offset(target, range_start),
                char_to_byte_offset(target, range_end),
            ));
            range_start = pos;
            range_end = pos + 1;
        }
    }
    highlights.push((
        char_to_byte_offset(target, range_start),
        char_to_byte_offset(target, range_end),
    ));

    highlights
}

/// 将字符索引转换为字节偏移量
fn char_to_byte_offset(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(byte_offset, _)| byte_offset)
        .unwrap_or(s.len())
}

// =============================================================================
// d. 字符串相似度
// =============================================================================

/// 计算两个字符串的相似度（0.0 ~ 1.0）
///
/// 基于 Levenshtein 距离，使用滚动数组优化空间。
/// 1.0 表示完全相同，0.0 表示完全不同。
pub fn string_similarity(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();

    let n = a_chars.len();
    let m = b_chars.len();

    if n == 0 && m == 0 {
        return 1.0;
    }
    if n == 0 || m == 0 {
        return 0.0;
    }

    // 使用单行滚动数组计算 Levenshtein 距离
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];

    for i in 1..=n {
        curr[0] = i;
        for j in 1..=m {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            curr[j] = (prev[j] + 1) // 删除
                .min(curr[j - 1] + 1) // 插入
                .min(prev[j - 1] + cost); // 替换
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    let distance = prev[m];
    let max_len = n.max(m) as f64;
    1.0 - (distance as f64 / max_len)
}

// =============================================================================
// e. 模糊搜索（类似 fzf）
// =============================================================================

/// fzf 风格的模糊搜索
///
/// 按字符顺序匹配，允许中间跳过字符。
/// 返回匹配得分和匹配位置列表（目标字符串中的字符索引）。
///
/// 得分规则：
/// - 每个匹配字符的基础得分随位置递减（越靠前得分越高）
/// - 连续匹配获得额外加分
/// - 首字符匹配获得加分
/// - 单词边界匹配获得加分
/// - 未匹配返回 `None`
pub fn fzf_match(pattern: &str, target: &str) -> Option<(f64, Vec<usize>)> {
    let p = normalize_chars(pattern);
    let t_all: Vec<char> = target.chars().collect();

    if p.is_empty() {
        return Some((1.0, Vec::new()));
    }
    if t_all.is_empty() {
        return None;
    }

    let p_lower: Vec<char> = p
        .iter()
        .map(|c| {
            c.to_lowercase()
                .next()
                .expect("char::to_lowercase 应至少返回一个字符")
        })
        .collect();

    let mut positions: Vec<usize> = Vec::new();
    let mut score = 0.0f64;
    let mut search_start = 0usize;
    let mut prev_pos: Option<usize> = None;

    for (pi, pc_lower) in p_lower.iter().enumerate() {
        let mut found = false;

        for (idx, tc) in t_all.iter().enumerate().skip(search_start) {
            if tc.is_whitespace() {
                continue;
            }
            if tc
                .to_lowercase()
                .next()
                .expect("char::to_lowercase 应至少返回一个字符")
                == *pc_lower
            {
                positions.push(idx);

                // 基础得分：位置越靠前分越高
                let pos_factor = 1.0 / (1.0 + idx as f64 * 0.1);
                let mut char_score = pos_factor;

                // 首字符匹配
                if pi == 0 {
                    char_score += 0.5;
                }

                // 连续匹配加分
                if let Some(prev) = prev_pos {
                    if idx == prev + 1 {
                        char_score += 1.0;
                    }
                }

                // 单词边界匹配加分
                if idx == 0 || is_word_boundary(t_all[idx - 1]) {
                    char_score += 0.5;
                }

                // 大小写精确匹配加分
                if p[pi] == *tc {
                    char_score += 0.3;
                }

                score += char_score;
                prev_pos = Some(idx);
                search_start = idx + 1;
                found = true;
                break;
            }
        }

        if !found {
            return None;
        }
    }

    // 归一化得分
    let max_possible = p.len() as f64 * (1.0 + 0.5 + 1.0 + 0.5 + 0.3);
    let normalized = (score / max_possible.max(1.0)).min(1.0);

    Some((normalized, positions))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // --- fuzzy_match 测试 ---

    #[test]
    fn test_fuzzy_match_exact() {
        let score = fuzzy_match("hello", "hello");
        assert!(score > 0.85, "精确匹配得分应接近 1.0，实际: {}", score);
    }

    #[test]
    fn test_fuzzy_match_partial() {
        let score = fuzzy_match("hel", "hello world");
        assert!(score > 0.0, "部分匹配得分应 > 0");
        assert!(score < 1.0, "部分匹配得分应 < 1.0");
    }

    #[test]
    fn test_fuzzy_match_case_insensitive() {
        let score_lower = fuzzy_match("hello", "HelloWorld");
        let score_upper = fuzzy_match("HELLO", "HelloWorld");
        // 大小写不敏感都能匹配，但得分因大小写精确匹配数量不同而略有差异
        assert!(score_lower > 0.0, "小写模式应能匹配");
        assert!(score_upper > 0.0, "大写模式应能匹配");
    }

    #[test]
    fn test_fuzzy_match_case_exact_bonus() {
        let score_exact = fuzzy_match("Hello", "HelloWorld");
        let score_inexact = fuzzy_match("hello", "HelloWorld");
        assert!(
            score_exact > score_inexact,
            "精确大小写匹配得分应更高: exact={}, inexact={}",
            score_exact,
            score_inexact
        );
    }

    #[test]
    fn test_fuzzy_match_chinese() {
        let score = fuzzy_match("你好", "你好世界");
        assert!(score > 0.0, "中文字符匹配得分应 > 0");

        let score_partial = fuzzy_match("世界", "你好世界");
        assert!(score_partial > 0.0, "中文部分匹配得分应 > 0");
    }

    #[test]
    fn test_fuzzy_match_chinese_mixed() {
        let score = fuzzy_match("中文test", "中英文test混合");
        assert!(score > 0.0, "中英混合匹配得分应 > 0");
    }

    #[test]
    fn test_fuzzy_match_empty_pattern() {
        assert_eq!(fuzzy_match("", "hello"), 0.0, "空模式匹配非空目标应返回 0");
        assert_eq!(fuzzy_match("", ""), 1.0, "空模式匹配空目标应返回 1");
    }

    #[test]
    fn test_fuzzy_match_empty_target() {
        assert_eq!(fuzzy_match("hello", ""), 0.0, "非空模式匹配空目标应返回 0");
    }

    #[test]
    fn test_fuzzy_match_no_match() {
        assert_eq!(fuzzy_match("xyz", "hello"), 0.0, "无匹配应返回 0");
    }

    #[test]
    fn test_fuzzy_match_whitespace_ignored() {
        let score_with = fuzzy_match("hello", "hello world");
        let score_without = fuzzy_match("hello", "helloworld");
        // 忽略空白，两者得分应相近
        assert!(
            (score_with - score_without).abs() < 0.3,
            "忽略空白后得分应相近: with={}, without={}",
            score_with,
            score_without
        );
    }

    #[test]
    fn test_fuzzy_match_consecutive_bonus() {
        let score_consecutive = fuzzy_match("abc", "abc");
        let score_spread = fuzzy_match("abc", "axbyc");
        assert!(
            score_consecutive > score_spread,
            "连续匹配得分应高于分散匹配: consecutive={}, spread={}",
            score_consecutive,
            score_spread
        );
    }

    #[test]
    fn test_fuzzy_match_word_boundary_bonus() {
        let score_boundary = fuzzy_match("fb", "foo_bar"); // f 在开头，b 在 _ 后
        let score_mid = fuzzy_match("oo", "foo_bar"); // oo 不在边界
                                                      // 不能直接比较不同 pattern，但 word_boundary 有内部加分
        assert!(score_boundary > 0.0);
        assert!(score_mid > 0.0);
    }

    // --- fuzzy_match_list 测试 ---

    #[test]
    fn test_fuzzy_match_list_sorting() {
        let candidates = vec![
            "hello_world".to_string(),
            "hello".to_string(),
            "world_hello".to_string(),
            "xyz".to_string(),
        ];
        let results = fuzzy_match_list("hello", &candidates, 10);
        assert!(!results.is_empty());
        // "hello" 应排在第一位（精确匹配）
        assert_eq!(results[0].0, 1, "精确匹配 'hello' 应排第一");
        // "xyz" 不应出现在结果中
        assert!(!results.iter().any(|r| r.0 == 3));
    }

    #[test]
    fn test_fuzzy_match_list_max_results() {
        let candidates = vec![
            "a1".to_string(),
            "a2".to_string(),
            "a3".to_string(),
            "a4".to_string(),
            "a5".to_string(),
        ];
        let results = fuzzy_match_list("a", &candidates, 3);
        assert_eq!(results.len(), 3, "应只返回 max_results 条结果");
    }

    #[test]
    fn test_fuzzy_match_list_empty_pattern() {
        let candidates = vec!["hello".to_string()];
        let results = fuzzy_match_list("", &candidates, 10);
        assert!(results.is_empty(), "空模式应返回空结果");
    }

    // --- match_highlights 测试 ---

    #[test]
    fn test_match_highlights_basic() {
        let highlights = match_highlights("hel", "hello");
        assert!(!highlights.is_empty());
        // 高亮区间应覆盖 "hel" 在 "hello" 中的位置
        let (start, end) = highlights[0];
        assert_eq!(&"hello"[start..end], "hel");
    }

    #[test]
    fn test_match_highlights_multi_range() {
        let highlights = match_highlights("hw", "hello world");
        assert!(!highlights.is_empty());
        // 应该有两个区间：h 和 w
        // h 在 "hello" 中，w 在 "world" 中
        let mut matched = String::new();
        for (start, end) in &highlights {
            matched.push_str(&"hello world"[*start..*end]);
        }
        assert_eq!(matched.to_lowercase(), "hw");
    }

    #[test]
    fn test_match_highlights_chinese() {
        let highlights = match_highlights("你好", "你好世界");
        assert!(!highlights.is_empty());
        let (start, end) = highlights[0];
        assert_eq!(&"你好世界"[start..end], "你好");
    }

    #[test]
    fn test_match_highlights_no_match() {
        let highlights = match_highlights("xyz", "hello");
        assert!(highlights.is_empty());
    }

    #[test]
    fn test_match_highlights_empty() {
        assert!(match_highlights("", "hello").is_empty());
        assert!(match_highlights("hello", "").is_empty());
    }

    // --- string_similarity 测试 ---

    #[test]
    fn test_string_similarity_identical() {
        assert_eq!(string_similarity("hello", "hello"), 1.0);
    }

    #[test]
    fn test_string_similarity_completely_different() {
        let sim = string_similarity("abc", "xyz");
        assert!(sim < 0.5, "完全不同字符串相似度应较低");
    }

    #[test]
    fn test_string_similarity_partial() {
        let sim = string_similarity("kitten", "sitting");
        assert!(
            sim > 0.4 && sim < 0.9,
            "kitten/sitting 相似度应中等: {}",
            sim
        );
    }

    #[test]
    fn test_string_similarity_empty() {
        assert_eq!(string_similarity("", ""), 1.0);
        assert_eq!(string_similarity("hello", ""), 0.0);
        assert_eq!(string_similarity("", "hello"), 0.0);
    }

    #[test]
    fn test_string_similarity_chinese() {
        let sim = string_similarity("你好世界", "你好");
        assert!(sim > 0.3 && sim < 1.0, "中文相似度应合理: {}", sim);
    }

    // --- fzf_match 测试 ---

    #[test]
    fn test_fzf_match_exact() {
        let result = fzf_match("hello", "hello");
        assert!(result.is_some());
        let (score, positions) = result.unwrap();
        assert!(score > 0.6, "fzf 精确匹配得分应较高，实际: {}", score);
        assert_eq!(positions, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn test_fzf_match_skip_chars() {
        let result = fzf_match("hl", "hello");
        assert!(result.is_some());
        let (score, positions) = result.unwrap();
        assert!(score > 0.0);
        // h 在位置 0，l 在位置 2（跳过 e）
        assert_eq!(positions[0], 0);
        assert_eq!(positions[1], 2);
    }

    #[test]
    fn test_fzf_match_case_insensitive() {
        let result = fzf_match("HELLO", "hello");
        assert!(result.is_some());
        let (score, _) = result.unwrap();
        assert!(score > 0.0, "fzf 大小写不敏感匹配");
    }

    #[test]
    fn test_fzf_match_no_match() {
        assert!(fzf_match("xyz", "hello").is_none());
    }

    #[test]
    fn test_fzf_match_empty_pattern() {
        let result = fzf_match("", "hello");
        assert!(result.is_some());
        assert_eq!(result.unwrap().1.len(), 0);
    }

    #[test]
    fn test_fzf_match_chinese() {
        let result = fzf_match("好世", "你好世界");
        assert!(result.is_some());
        let (score, positions) = result.unwrap();
        assert!(score > 0.0);
        // "好" 在位置 1，"世" 在位置 2
        assert_eq!(positions.len(), 2);
    }

    #[test]
    fn test_fzf_match_consecutive_bonus() {
        // 连续匹配得分应高于非连续匹配
        let r1 = fzf_match("ab", "abc");
        let r2 = fzf_match("ab", "axb");
        assert!(r1.is_some() && r2.is_some());
        assert!(r1.unwrap().0 > r2.unwrap().0, "连续匹配得分应 > 非连续匹配");
    }

    #[test]
    fn test_fzf_match_word_boundary() {
        // 匹配单词边界的得分更高
        let r1 = fzf_match("fb", "foo_bar"); // f 开头，b 在 _ 后
        let r2 = fzf_match("fb", "foobar"); // 无单词边界
        assert!(r1.is_some() && r2.is_some());
        assert!(r1.unwrap().0 > r2.unwrap().0, "单词边界匹配得分应更高");
    }
}
