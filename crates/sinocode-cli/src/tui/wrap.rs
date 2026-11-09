// =============================================================================
// SinoCode TUI - 自管折行（§9.2 #5 渲染内核：wrap 归属定案）
// =============================================================================
// 折行此前全交 ratatui `Paragraph::Wrap`：滚动与卡片行号只能按**逻辑行**
// 计（wrap 后的物理行数外部不可见），长中文消息下「滚到底没到底」
// （§9.13 边界 1）、聚焦联动滚过头（§9.12 边界 1）。本模块把折行收进来：
// 构建期按区域宽度预折，行数、行号、视口全部回到物理行口径。
//
// 折行语义（自管后的定义，与 ratatui `Wrap { trim: false }` 行为接近）：
// - **word wrap**：优先在空白处断行，断点的那个空白被吃掉（不进任何行），
//   连续空白的其余部分留在行尾；行首因此不会以断点空白开头；
// - **CJK 标点断点**（对标 Pi `fa1685152`：bare URL 在 CJK 标点处停）：全角
//   闭合标点（。，、；：！？等）之后是一个可断点——标点留在行尾（行首禁则），
//   URL/长 token 后接中文标点时不再把标点并进长词硬折；
// - **CJK 硬折**：无断点机会（连续中文/长 token）时按显示宽度硬折，
//   宽字符（2 列）不跨断点；
// - **样式保持**：Span 切片跨断点时两侧各带原样式（折行不改任何着色）；
// - 宽度 0 视为不可折（原样返回——终端尺寸未知的防御，不 panic）。
//
// 行类型是自管的 [`CachedRow`]（`Rc<str>` span，rows.rs）：整行放得下时
// **直接共享原行的 span（Rc 计数 +1，零字符串拷贝）**；折行产物在重建时
// 一次性分配（`Rc::from` 切片串），缓存后同样共享。
//
// 性能口径：折行只在内容签名**或宽度**变化时跑（`ChatCacheKey` 把 width
// 计入签名，resize 触发一次重折）；断行后从断点重扫当前行，每次断行
// O(width)，总代价 O(字符数 + 断行数 × width)。

use std::rc::Rc;

use ratatui::style::Style;
use unicode_width::UnicodeWidthChar;

use super::rows::{CachedRow, CachedSpan};

/// 把逻辑行序列折成物理行序列
///
/// 返回 (物理行, 每逻辑行的物理起始行号)。物理行数 ≥ 逻辑行数；空序列进
/// 空序列出。行号映射供卡片挂靠（`card_rows`）从逻辑行换算到物理行。
pub(super) fn wrap_rows(rows: &[CachedRow], width: usize) -> (Vec<CachedRow>, Vec<usize>) {
    let mut physical: Vec<CachedRow> = Vec::with_capacity(rows.len());
    let mut mapping: Vec<usize> = Vec::with_capacity(rows.len());
    for row in rows {
        mapping.push(physical.len());
        physical.extend(wrap_row(row, width));
    }
    (physical, mapping)
}

/// 单行折行（整行放得下时**共享原行**——Rc 计数 +1，零拷贝）
pub(super) fn wrap_row(row: &CachedRow, width: usize) -> Vec<CachedRow> {
    wrap_row_indexed(row, width)
        .into_iter()
        .map(|(row, _, _)| row)
        .collect()
}

/// 折行中间态：物理行字符 + 它在原行扁平字符流里的 `[start, end)`
type WrappedChars = (Vec<(Style, char)>, usize, usize);

/// 单行折行，同时给出每个物理行在**原行字符流**（spans 顺序拼接）里的
/// 扁平下标区间 `[start, end)`——鼠标命中反查（屏幕坐标 → 字符下标）用。
///
/// 断点处被吃掉的空白不属于任何物理行，所以区间之间可能有空洞；调用方
/// 按「行区间 → 显示列」走同一条扁平流即可得到与渲染一致的位置。
pub(super) fn wrap_row_indexed(row: &CachedRow, width: usize) -> Vec<(CachedRow, usize, usize)> {
    if width == 0 || row_width(row) <= width {
        let chars = row.spans.iter().map(|s| s.text.chars().count()).sum();
        return vec![(row.clone(), 0, chars)];
    }

    // 展平为 (style, char)：断点回退需要扁平下标，跨 span 的状态机没有
    // 干净写法。文本从 Rc<str> 借用读取；组合字符/控制符按 char 宽度 0
    // 处理（不构成断点也不占宽）。
    let flat: Vec<(Style, char)> = row
        .spans
        .iter()
        .flat_map(|s| s.text.chars().map(move |c| (s.style, c)))
        .collect();

    let mut out: Vec<WrappedChars> = Vec::new();
    let mut cur: Vec<(Style, char)> = Vec::new();
    let mut cur_w = 0usize;
    // cur[0] 在 flat 里的下标（每行一个，凹口处跳过被吃掉的空白）
    let mut row_start = 0usize;
    // 最近一次可断点：(cur 里的扁平下标, 断点字符是否吃掉)。空白断点指向
    // **空白字符本身**（前段不含它，后段从它之后开始——空白被吃掉）；CJK
    // 标点断点指向**标点本身**，断在标点之后（标点留行尾，符合行首禁则）
    let mut break_at: Option<(usize, bool)> = None;

    for (flat_idx, &(style, c)) in flat.iter().enumerate() {
        let cw = c.width().unwrap_or(0);
        if cur_w + cw > width && !cur.is_empty() {
            // 必须断行：优先断在最后一个机会（空白/CJK 标点），没有就硬折
            match break_at {
                Some((at, eat)) => {
                    let split = if eat { at } else { at + 1 };
                    let tail = cur.split_off(split);
                    let mut rest = tail;
                    let mut dropped = 0usize;
                    // 丢掉后段开头的空白（断点空白不进任何行；标点断点后
                    // 恰好跟空白时同样不吃进行首）
                    while rest.first().is_some_and(|(_, ch)| ch.is_whitespace()) {
                        rest.remove(0);
                        dropped += 1;
                    }
                    let end = row_start + split;
                    out.push((std::mem::take(&mut cur), row_start, end));
                    cur = rest;
                    row_start = end + dropped;
                    cur_w = cur.iter().map(|(_, ch)| ch.width().unwrap_or(0)).sum();
                }
                None => {
                    let end = row_start + cur.len();
                    out.push((std::mem::take(&mut cur), row_start, end));
                    // 当前字符将成为新一行的首字符
                    row_start = flat_idx;
                    cur_w = 0;
                }
            }
            break_at = None;
        }
        cur.push((style, c));
        cur_w += cw;
        if c.is_whitespace() {
            break_at = Some((cur.len() - 1, true));
        } else if is_cjk_break_punct(c) {
            break_at = Some((cur.len() - 1, false));
        }
    }
    if !cur.is_empty() || out.is_empty() {
        let end = row_start + cur.len();
        out.push((cur, row_start, end));
    }

    // 重建 CachedRow：相邻同样式合并（折行不改着色，只切位置）
    out.into_iter()
        .map(|(chars, start, end)| (rebuild_row(chars), start, end))
        .collect()
}

/// 相邻同样式合并重建为 CachedRow
fn rebuild_row(chars: Vec<(Style, char)>) -> CachedRow {
    // 累积用 (style, String)；收尾一次性 Rc::from（折行产物的一次性分配）
    let mut parts: Vec<(Style, String)> = Vec::new();
    for (style, c) in chars {
        match parts.last_mut() {
            Some((last_style, buf)) if *last_style == style => buf.push(c),
            _ => parts.push((style, c.to_string())),
        }
    }
    CachedRow {
        spans: parts
            .into_iter()
            .map(|(style, text)| CachedSpan {
                style,
                text: Rc::from(text.as_str()),
            })
            .collect(),
    }
}

fn row_width(row: &CachedRow) -> usize {
    row.spans
        .iter()
        .flat_map(|s| s.text.chars())
        .map(|c| c.width().unwrap_or(0))
        .sum()
}

/// CJK 闭合标点（全角）：其之后是可断点（标点留行尾——行首禁则）
///
/// 只收全角闭合类；ASCII 标点不在此列（否则 URL/路径会被从中间断开）。
/// 开括号/开引号不断（行尾禁则的另一半，Pi 也未做，登记不做的理由：
/// 收益集中在「URL 后接中文标点」这一实证场景）。
fn is_cjk_break_punct(c: char) -> bool {
    matches!(
        c,
        '，' | '。'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '…'
            | '—'
            | '～'
            | '·'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '〉'
            | '»'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};

    fn text_row(s: &str) -> CachedRow {
        CachedRow::styled(Style::default(), s)
    }

    fn joined(rows: &[CachedRow]) -> String {
        rows.iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            .collect()
    }

    fn width_of(rows: &[CachedRow]) -> Vec<usize> {
        rows.iter().map(row_width).collect()
    }

    #[test]
    fn short_row_returns_shared_self() {
        let row = text_row("短行");
        let out = wrap_row(&row, 40);
        assert_eq!(out.len(), 1);
        assert_eq!(joined(&out), "短行");
        // fits 路径共享原 span：Rc 指针相等（零拷贝）
        assert!(Rc::ptr_eq(&out[0].spans[0].text, &row.spans[0].text));
    }

    #[test]
    fn zero_width_is_noop() {
        let row = text_row("任何内容");
        assert_eq!(wrap_row(&row, 0).len(), 1);
    }

    #[test]
    fn cjk_hard_wraps_without_losing_chars() {
        let row = text_row(&"汉".repeat(25)); // 50 列
        let out = wrap_row(&row, 20);
        assert_eq!(width_of(&out), vec![20, 20, 10], "硬折不丢字且不越宽");
        assert_eq!(joined(&out), "汉".repeat(25));
    }

    #[test]
    fn wide_char_never_crosses_break() {
        // 11 个宽字符 = 22 列，宽 19：第 10 个放不下（18+2>19）硬折，
        // 上一行 18 列、下一行 4 列——宽字符永远整字挪行
        let row = text_row(&"九".repeat(11));
        let out = wrap_row(&row, 19);
        assert_eq!(
            width_of(&out),
            vec![18, 4],
            "宽字符不拆半: {:?}",
            joined(&out)
        );
        assert_eq!(joined(&out), "九".repeat(11));
    }

    #[test]
    fn word_wrap_breaks_at_whitespace_and_eats_one() {
        let row = text_row("alpha beta gamma");
        let out = wrap_row(&row, 11);
        // 断在 "alpha beta " 的空白：alpha beta（10 列）；断点空白被吃
        assert_eq!(joined(&out[0..1]), "alpha beta");
        assert_eq!(joined(&out[1..2]), "gamma");
        assert!(width_of(&out).iter().all(|w| *w <= 11));
    }

    #[test]
    fn consecutive_spaces_stay_on_row_tail() {
        let row = text_row("aa   bb");
        let out = wrap_row(&row, 5);
        // 断在最后一个空白：aa  （2+2 空白留在行尾）、bb
        assert_eq!(joined(&out[0..1]), "aa  ");
        assert_eq!(joined(&out[1..2]), "bb");
    }

    #[test]
    fn styles_are_preserved_across_breaks() {
        let row = CachedRow::of(vec![
            (Style::default().fg(Color::Red), "红".repeat(10)),
            (Style::default().fg(Color::Blue), "蓝".repeat(10)),
        ]);
        let out = wrap_row(&row, 15);
        // 宽 15、无空白断点 → 硬折按序：[红7=14列] [红3+蓝4=14列] [蓝6=12列]
        assert_eq!(width_of(&out), vec![14, 14, 12], "{:?}", joined(&out));
        // 每一段 span 的样式与内容一致（折行不改着色，只切位置）
        for r in &out {
            for s in &r.spans {
                let is_red = s.style.fg == Some(Color::Red);
                assert!(
                    s.text
                        .chars()
                        .all(|c| if is_red { c == '红' } else { c == '蓝' }),
                    "样式与内容必须一致: {:?}",
                    s.text
                );
            }
        }
        // 中间行恰是红蓝两段（跨断点的样式保持）
        assert_eq!(out[1].spans.len(), 2);
        assert_eq!(out[1].spans[0].text.as_ref(), "红红红");
        assert_eq!(out[1].spans[1].text.as_ref(), "蓝蓝蓝蓝");
        // 不丢字
        assert_eq!(
            joined(&out),
            format!("{}{}", "红".repeat(10), "蓝".repeat(10))
        );
    }

    #[test]
    fn bare_url_breaks_after_cjk_punct_not_mid_token() {
        // URL 本体放得下、后接中文标点：断点在标点之后（标点留行尾），
        // 而不是把 「URL。谢」 当一个长词硬折
        let row = text_row("abc https://x.io/p。谢谢");
        let out = wrap_row(&row, 22);
        assert_eq!(joined(&out[0..1]), "abc https://x.io/p。");
        assert_eq!(joined(&out[1..2]), "谢谢");
        assert!(width_of(&out).iter().all(|w| *w <= 22));
    }

    #[test]
    fn cjk_sentence_breaks_after_punct_kinsoku() {
        // 无空白中文句：断点在句号之后（行首禁则——句号不落行首）
        let row = text_row("短句。继续");
        let out = wrap_row(&row, 6);
        assert_eq!(joined(&out[0..1]), "短句。");
        assert_eq!(joined(&out[1..2]), "继续");
    }

    #[test]
    fn later_punct_opportunity_wins_over_earlier_space() {
        // 空白与标点都存在时取最后一个机会
        let row = text_row("a b。ccc");
        let out = wrap_row(&row, 3);
        assert_eq!(
            joined(&out),
            "ab。ccc",
            "三行 a / b。 / ccc，断点空白被吃、标点留行尾: {:?}",
            out.iter()
                .map(|r| joined(std::slice::from_ref(r)))
                .collect::<Vec<_>>()
        );
        assert_eq!(joined(&out[0..1]), "a");
        assert_eq!(joined(&out[1..2]), "b。");
        assert_eq!(joined(&out[2..3]), "ccc");
    }

    #[test]
    fn empty_row_stays_empty() {
        let out = wrap_row(&CachedRow::empty(), 10);
        assert_eq!(out.len(), 1);
        assert!(out[0].is_blank());
    }

    #[test]
    fn mapping_points_at_physical_starts() {
        let rows = vec![
            text_row(&"长".repeat(10)), // 折成 2 行（宽 10）
            text_row("短"),             // 1 行
        ];
        let (physical, mapping) = wrap_rows(&rows, 10);
        assert_eq!(mapping, vec![0, 2]);
        assert_eq!(physical.len(), 3);
    }

    #[test]
    fn indexed_ranges_cover_flat_chars_and_skip_eaten_whitespace() {
        let row = text_row("alpha beta gamma");
        let pieces = wrap_row_indexed(&row, 11);
        assert_eq!(pieces.len(), 2);
        // 首行 [0,10) = "alpha beta"；断点空白（下标 10）不属于任何行
        assert_eq!((pieces[0].1, pieces[0].2), (0, 10));
        assert_eq!((pieces[1].1, pieces[1].2), (11, 16));
    }

    #[test]
    fn indexed_ranges_tile_hard_wrapped_rows() {
        // 无空白断点：宽 4、每字 2 列 → 每物理行 2 个字符，区间首尾相接
        let row = text_row(&"汉".repeat(5));
        let pieces = wrap_row_indexed(&row, 4);
        let ranges: Vec<(usize, usize)> = pieces.iter().map(|(_, s, e)| (*s, *e)).collect();
        assert_eq!(ranges, vec![(0, 2), (2, 4), (4, 5)]);
    }

    #[test]
    fn style_merging_in_rebuild() {
        let row = CachedRow::of(vec![
            (Style::default().fg(Color::Red), "ab".to_string()),
            (Style::default().fg(Color::Red), "cd".to_string()),
            (
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                "ef".to_string(),
            ),
        ]);
        // 不折行路径走共享；折行路径走 rebuild——重建时段合并
        let out = wrap_row(&row, 3);
        assert!(out.len() >= 2);
        let first = &out[0];
        // ab cd 同样式合并为一段
        assert_eq!(first.spans.len(), 1);
        assert_eq!(first.spans[0].text.as_ref(), "abc");
        assert_eq!(joined(&out), "abcdef");
    }
}
