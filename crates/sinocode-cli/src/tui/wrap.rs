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
// - **CJK 硬折**：无断点机会（连续中文/长 token）时按显示宽度硬折，
//   宽字符（2 列）不跨断点；
// - **样式保持**：Span 切片跨断点时两侧各带原样式（折行不改任何着色）；
// - 宽度 0 视为不可折（原样返回——终端尺寸未知的防御，不 panic）。
//
// 宽度口径与 ratatui 同源：`unicode-width 0.2`（workspace 直接依赖与
// ratatui 0.29 内部同版本），控制字符/零宽字符宽度 0、不构成断点。
//
// 性能口径：折行只在内容签名或宽度变化时跑（`ChatCacheKey` 把 width
// 计入签名，resize 触发一次重折）；断行后从断点重扫当前行，每次断行
// O(width)，总代价 O(字符数 + 断行数 × width)。

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// 把逻辑行序列折成物理行序列
///
/// 返回 (物理行, 每逻辑行的物理起始行号)。物理行数 ≥ 逻辑行数；空序列进
/// 空序列出。行号映射供卡片挂靠（`card_rows`）从逻辑行换算到物理行。
pub(super) fn wrap_lines(
    lines: &[Line<'static>],
    width: usize,
) -> (Vec<Line<'static>>, Vec<usize>) {
    let mut physical: Vec<Line<'static>> = Vec::with_capacity(lines.len());
    let mut mapping: Vec<usize> = Vec::with_capacity(lines.len());
    for line in lines {
        mapping.push(physical.len());
        physical.extend(wrap_line(line, width));
    }
    (physical, mapping)
}

/// 单行折行（整行放得下时返回自身）
pub(super) fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 || line_width(line) <= width {
        return vec![line.clone()];
    }

    // 展平为 (style, char)：断点回退需要扁平下标，跨 span 的状态机没有
    // 干净写法。组合字符/控制符按 char 宽度 0 处理（不构成断点也不占宽）。
    let flat: Vec<(Style, char)> = line
        .spans
        .iter()
        .flat_map(|s| s.content.chars().map(move |c| (s.style, c)))
        .collect();

    let mut out: Vec<Vec<(Style, char)>> = Vec::new();
    let mut cur: Vec<(Style, char)> = Vec::new();
    let mut cur_w = 0usize;
    // 最近一次可断点：cur 里的扁平下标，指向**空白字符本身**
    //（断在此处：前段不含它，后段从它之后开始——空白被吃掉）
    let mut break_at: Option<usize> = None;

    for &(style, c) in &flat {
        let cw = c.width().unwrap_or(0);
        if cur_w + cw > width && !cur.is_empty() {
            // 必须断行：优先断在最后一个空白，没有就硬折在当前位置
            match break_at {
                Some(at) => {
                    let tail = cur.split_off(at);
                    // split_off(at) 留下 [0..at)（不含空白），tail 以空白开头——
                    // 丢掉开头的空白（断点空白不进任何行）
                    let mut rest = tail;
                    while rest.first().is_some_and(|(_, ch)| ch.is_whitespace()) {
                        rest.remove(0);
                    }
                    out.push(std::mem::take(&mut cur));
                    cur = rest;
                    cur_w = cur.iter().map(|(_, ch)| ch.width().unwrap_or(0)).sum();
                }
                None => {
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
            }
            break_at = None;
            // 硬折情形下当前字符还没入 cur（下面的 push 处理）；
            // word 断情形下 cur 里的尾部字符已随 rest 转移，宽度已重算
        }
        cur.push((style, c));
        cur_w += cw;
        if c.is_whitespace() {
            break_at = Some(cur.len() - 1);
        }
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }

    // 重建 Span：相邻同样式合并（折行不改着色，只切位置）
    out.into_iter().map(rebuild_line).collect()
}

/// 相邻同样式合并重建为 Line
fn rebuild_line(chars: Vec<(Style, char)>) -> Line<'static> {
    // 累积用 (style, String)；Span.content 是 Cow，收尾一次性构造
    let mut parts: Vec<(Style, String)> = Vec::new();
    for (style, c) in chars {
        match parts.last_mut() {
            Some((last_style, buf)) if *last_style == style => buf.push(c),
            _ => parts.push((style, c.to_string())),
        }
    }
    Line::from(
        parts
            .into_iter()
            .map(|(style, text)| Span::styled(text, style))
            .collect::<Vec<_>>(),
    )
}

fn line_width(line: &Line<'static>) -> usize {
    line.spans
        .iter()
        .flat_map(|s| s.content.chars())
        .map(|c| c.width().unwrap_or(0))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};

    fn text_line(s: &str) -> Line<'static> {
        Line::from(s.to_string())
    }

    fn joined(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn width_of(lines: &[Line<'static>]) -> Vec<usize> {
        lines.iter().map(line_width).collect()
    }

    #[test]
    fn short_line_returns_self() {
        let line = text_line("短行");
        let out = wrap_line(&line, 40);
        assert_eq!(out.len(), 1);
        assert_eq!(joined(&out), "短行");
    }

    #[test]
    fn zero_width_is_noop() {
        let line = text_line("任何内容");
        assert_eq!(wrap_line(&line, 0).len(), 1);
    }

    #[test]
    fn cjk_hard_wraps_without_losing_chars() {
        let line = text_line(&"汉".repeat(25)); // 50 列
        let out = wrap_line(&line, 20);
        assert_eq!(width_of(&out), vec![20, 20, 10], "硬折不丢字且不越宽");
        assert_eq!(joined(&out), "汉".repeat(25));
    }

    #[test]
    fn wide_char_never_crosses_break() {
        // 11 个宽字符 = 22 列，宽 19：第 10 个放不下（18+2>19）硬折，
        // 上一行 18 列、下一行 4 列——宽字符永远整字挪行
        let line = text_line(&"九".repeat(11));
        let out = wrap_line(&line, 19);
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
        let line = text_line("alpha beta gamma");
        let out = wrap_line(&line, 11);
        // 断在 "alpha beta " 的空白：alpha beta（10 列）；断点空白被吃
        assert_eq!(joined(&out[0..1]), "alpha beta");
        assert_eq!(joined(&out[1..2]), "gamma");
        assert!(width_of(&out).iter().all(|w| *w <= 11));
    }

    #[test]
    fn consecutive_spaces_stay_on_line_tail() {
        let line = text_line("aa   bb");
        let out = wrap_line(&line, 5);
        // 断在最后一个空白：aa  （2+2 空白留在行尾）、bb
        assert_eq!(joined(&out[0..1]), "aa  ");
        assert_eq!(joined(&out[1..2]), "bb");
    }

    #[test]
    fn styles_are_preserved_across_breaks() {
        let line = Line::from(vec![
            Span::styled("红".repeat(10), Style::default().fg(Color::Red)),
            Span::styled("蓝".repeat(10), Style::default().fg(Color::Blue)),
        ]);
        let out = wrap_line(&line, 15);
        // 宽 15、无空白断点 → 硬折按序：[红7=14列] [红3+蓝4=14列] [蓝6=12列]
        assert_eq!(width_of(&out), vec![14, 14, 12], "{:?}", joined(&out));
        // 每一段 span 的样式与内容一致（折行不改着色，只切位置）
        for l in &out {
            for s in &l.spans {
                let is_red = s.style.fg == Some(Color::Red);
                assert!(
                    s.content
                        .chars()
                        .all(|c| if is_red { c == '红' } else { c == '蓝' }),
                    "样式与内容必须一致: {:?}",
                    s.content
                );
            }
        }
        // 中间行恰是红蓝两段（跨断点的样式保持）
        assert_eq!(out[1].spans.len(), 2);
        assert_eq!(out[1].spans[0].content, "红红红");
        assert_eq!(out[1].spans[1].content, "蓝蓝蓝蓝");
        // 不丢字
        assert_eq!(
            joined(&out),
            format!("{}{}", "红".repeat(10), "蓝".repeat(10))
        );
    }

    #[test]
    fn empty_line_stays_empty() {
        let out = wrap_line(&Line::from(""), 10);
        assert_eq!(out.len(), 1);
        assert_eq!(joined(&out), "");
    }

    #[test]
    fn mapping_points_at_physical_starts() {
        let lines = vec![
            text_line(&"长".repeat(10)), // 折成 2 行（宽 10）
            text_line("短"),             // 1 行
        ];
        let (physical, mapping) = wrap_lines(&lines, 10);
        assert_eq!(mapping, vec![0, 2]);
        assert_eq!(physical.len(), 3);
    }

    #[test]
    fn style_merging_in_rebuild() {
        use ratatui::style::Color;
        let line = Line::from(vec![
            Span::styled("ab", Style::default().fg(Color::Red)),
            Span::styled("cd", Style::default().fg(Color::Red)),
            Span::styled("ef", Style::default().add_modifier(Modifier::BOLD)),
        ]);
        // 不折行路径走 clone；折行路径走 rebuild——重建时段合并
        let out = wrap_line(&line, 3);
        assert!(out.len() >= 2);
        let first = &out[0];
        // ab cd 同样式合并为一段
        assert_eq!(first.spans.len(), 1);
        assert_eq!(first.spans[0].content, "abc");
        assert_eq!(joined(&out), "abcdef");
    }
}
