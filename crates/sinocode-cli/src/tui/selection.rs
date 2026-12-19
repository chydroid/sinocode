// =============================================================================
// SinoCode TUI - 文本选区 + 复制（借鉴 Pi 应用级 selection / copy-on-select）
// =============================================================================
// 鼠标捕获开启后终端原生选择失效（要按 Shift）。这里做**应用级**选区：
// Shift+左键拖动选中文本，松开即复制到剪贴板（OSC52），对话区高亮选中范围。
//
// 坐标口径：选区落在**对话文档的物理行**上（`CachedRow`），列为**显示列**
// （CJK/emoji 占两列）。鼠标命中由 `App` 把屏幕坐标换算成 (doc 行, 显示列) 后
// 传进来，本模块只做纯几何 + 切分/高亮，不碰终端与状态——便于单测 CJK 列算术。
//
// 选区模型：`anchor`（按下点）到 `focus`（当前点）的**闭区间**，两端都按「字符
// 起始列」判定纳入。多行选区中间行取整行；首行从 `start.col` 起、末行到
// `end.col` 止。

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use super::rows::CachedRow;

/// 选区里的一个位置：对话文档物理行 + 显示列
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SelPos {
    pub row: usize,
    pub col: usize,
}

/// 一段选区：按下点 → 当前点
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub anchor: SelPos,
    pub focus: SelPos,
}

impl Selection {
    pub fn new(anchor: SelPos, focus: SelPos) -> Self {
        Self { anchor, focus }
    }

    /// 归一化为 (起点, 终点)，起点 ≤ 终点
    pub fn normalized(&self) -> (SelPos, SelPos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    /// 某行在选区里的显示列闭区间 `[lo, hi]`；该行不在选区返回 None
    ///
    /// 首行从 `start.col` 起、末行到 `end.col` 止、中间行整行。
    fn row_cols(&self, row: usize, row_width: usize) -> Option<(usize, usize)> {
        let (start, end) = self.normalized();
        if row < start.row || row > end.row {
            return None;
        }
        let lo = if row == start.row { start.col } else { 0 };
        let hi = if row == end.row {
            end.col
        } else {
            row_width.saturating_sub(1)
        };
        if lo > hi {
            None
        } else {
            Some((lo, hi))
        }
    }
}

/// 一行的显示宽度（spans 文本宽度之和）
fn row_width(row: &CachedRow) -> usize {
    row.spans.iter().map(|s| text_width(&s.text)).sum()
}

/// 文本显示宽度（CJK/emoji 计两列）
fn text_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

/// 行首「排印补白」的显示宽度：只认首个 span——纯空白且不带任何颜色
///
/// 这是 [`chat_doc`](super::chat_doc) 里用户正文靠右补齐的那段空白。选中范围
/// 从补白之后起算，剪贴板里就只有正文。
fn leading_pad(row: &CachedRow) -> usize {
    match row.spans.first() {
        Some(span)
            if span.style.fg.is_none()
                && span.style.bg.is_none()
                && !span.text.is_empty()
                && span.text.chars().all(char::is_whitespace) =>
        {
            text_width(&span.text)
        }
        _ => 0,
    }
}

/// 提取选区文本：多行以 `\n` 连接（复制到剪贴板的即是它）
///
/// 两类东西不进剪贴板：用户消息的框线行（画出来的装饰，`rule_fg` 是它的
/// 前景色，用来把「整行 `─`」和助手正文里同样的字符区分开），以及靠右显示
/// 的行首补白。跳过框线时不补换行，否则会多出一个空行。
pub(super) fn extract(rows: &[CachedRow], sel: &Selection, rule_fg: Color) -> String {
    let (start, end) = sel.normalized();
    let mut out = String::new();
    let mut written = false;
    for (i, row) in rows.iter().enumerate() {
        if i < start.row || i > end.row {
            continue;
        }
        let Some((lo, hi)) = sel.row_cols(i, row_width(row)) else {
            continue;
        };
        // 起点抬到补白之后；整段都落在补白里则给空行（保留行结构）
        let lo = lo.max(leading_pad(row));
        let text = if lo > hi {
            String::new()
        } else {
            slice_cols(row, lo, hi)
        };
        if is_rule(&text, row, rule_fg) {
            continue;
        }
        if written {
            out.push('\n');
        }
        written = true;
        out.push_str(&text);
    }
    out
}

/// 是否为画出来的横线：整行全是 U+2500，且行首 span 用的就是框线色
fn is_rule(text: &str, row: &CachedRow, rule_fg: Color) -> bool {
    !text.is_empty()
        && text.chars().all(|c| c == '─')
        && row
            .spans
            .first()
            .is_some_and(|span| span.style.fg == Some(rule_fg))
}

/// 切出一行在显示列 `[lo, hi]`（闭区间）内的文本
fn slice_cols(row: &CachedRow, lo: usize, hi: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for span in &row.spans {
        for ch in span.text.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            // 字符起始列落在 [lo, hi] 即纳入（宽字符按起始列判定）
            if col >= lo && col <= hi && w > 0 {
                out.push(ch);
            }
            col += w;
        }
    }
    out
}

/// 为选区渲染高亮：选中行内按列切分 span，命中段加背景
///
/// 未选中的行走零拷贝借用（`Cow::Borrowed`）；选中行重建 span（选区是瞬态，
/// 重建开销可接受）。选中段用 `SELECTION_BG` 底 + `SELECTION_FG` 字，与搜索
/// 高亮区分，且不与原文里的银灰色正文撞色。
/// `rows` 是整份文档的**可见窗口**：`base` 是窗口首行在整份文档里的物理行号。
///
/// 选区坐标始终是整份文档的绝对行号；渲染层只把可见窗口交给 ratatui
/// （长历史不再受 `Paragraph::scroll` 的 u16 上限约束），所以这里要把
/// 窗口内下标换算回绝对行号再判命中——否则上滚到第 70000 行时，选区
/// 会按 0 起的窗口下标错位。
pub(super) fn highlighted_lines_at<'a>(
    rows: &'a [CachedRow],
    sel: &Selection,
    base: usize,
) -> Vec<Line<'a>> {
    let (start, end) = sel.normalized();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let abs = base + i;
            if abs < start.row || abs > end.row {
                // 未选中行：借用原始 span（零拷贝）
                Line::from(
                    row.spans
                        .iter()
                        .map(|s| Span::styled(s.text.as_ref(), s.style))
                        .collect::<Vec<_>>(),
                )
            } else {
                highlight_row(row, sel.row_cols(abs, row_width(row)))
            }
        })
        .collect()
}

/// 一行的选中高亮：按字符起始列归属，连续同段合并成 span
fn highlight_row(row: &CachedRow, cols: Option<(usize, usize)>) -> Line<'static> {
    let Some((lo, hi)) = cols else {
        // 不该发生（调用方已判定在选区内），退回普通行
        return Line::from(
            row.spans
                .iter()
                .map(|s| Span::styled(s.text.to_string(), s.style))
                .collect::<Vec<_>>(),
        );
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    // 当前累积段：(style, 文本, 是否选中)
    let mut cur: Option<(Style, String, bool)> = None;
    let mut col = 0usize;
    for span in &row.spans {
        for ch in span.text.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            let selected = col >= lo && col <= hi && w > 0;
            let style = span.style;
            let need_new = match &cur {
                Some((s, _, sel)) => *s != style || *sel != selected,
                None => true,
            };
            if need_new {
                if let Some((s, t, sel)) = cur.take() {
                    spans.push(finish_span(s, t, sel));
                }
                cur = Some((style, String::new(), selected));
            }
            if let Some((_, t, _)) = cur.as_mut() {
                t.push(ch);
            }
            col += w;
        }
    }
    if let Some((s, t, sel)) = cur.take() {
        spans.push(finish_span(s, t, sel));
    }
    Line::from(spans)
}

/// 收尾一段：选中段加背景 + **覆盖前景**
///
/// 只换背景不够：`muted` / `code_border` 等正文色本身是 `SELECTION_BG`
/// （DarkGray），`thinking` / `code_comment` 则是近色的 MID_GRAY（#999），
/// 沿用原文前景就是「银灰底 + 灰字」，选中的部分字会看不清。选中段统一改成
/// [`SELECTION_FG`]，保证任何原文颜色下都能读清；`fg(...)` 只改前景，bold/italic
/// 等 modifier 原样保留。
fn finish_span(style: Style, text: String, selected: bool) -> Span<'static> {
    let style = if selected {
        style.fg(SELECTION_FG).bg(SELECTION_BG)
    } else {
        style
    };
    Span::styled(text, style)
}

/// 选区高亮背景（与搜索高亮区分）
pub(super) const SELECTION_BG: Color = Color::DarkGray;

/// 选中文字的固定前景：绝不再沿用原文前景，避免与选区背景撞色。
///
/// 深色主题下 DarkGray 底 + White 字有足够对比；浅色主题下选区底经
/// `theme::light_bg_override` 变成浅灰蓝、这里写的 White 经
/// `theme::light_fg_override` 变成深色正文，同样清晰。两个 override 都在
/// 整帧最后统一执行，所以同一个常量对两套主题都成立。
pub(super) const SELECTION_FG: Color = Color::White;

#[cfg(test)]
mod tests {
    use super::*;

    /// 框线色（生产代码里是 `Theme.user`）；普通正文行不带这个色
    const RULE_FG: Color = Color::Green;

    fn row(text: &str) -> CachedRow {
        CachedRow::styled(Style::default(), text)
    }

    fn ruled(text: &str) -> CachedRow {
        CachedRow::styled(Style::default().fg(RULE_FG), text)
    }

    /// 用户正文行的形态：无样式补白 span + 着色正文 span
    fn padded(pad: usize, text: &str) -> CachedRow {
        CachedRow::of(vec![
            (Style::default(), " ".repeat(pad)),
            (Style::default().fg(RULE_FG), text.to_string()),
        ])
    }

    fn pos(row: usize, col: usize) -> SelPos {
        SelPos { row, col }
    }

    #[test]
    fn single_row_selection_extracts_columns() {
        let rows = vec![row("hello world")];
        let sel = Selection::new(pos(0, 0), pos(0, 4));
        assert_eq!(extract(&rows, &sel, RULE_FG), "hello");
    }

    #[test]
    fn cjk_columns_count_as_two() {
        // "中文测试"：中(0-1) 文(2-3) 测(4-5) 试(6-7)
        let rows = vec![row("中文测试")];
        let sel = Selection::new(pos(0, 0), pos(0, 3));
        // 起始列 0(中)、2(文) 纳入；3 落在「文」的续列，「文」起始列 2 ≤ 3 纳入
        assert_eq!(extract(&rows, &sel, RULE_FG), "中文");
    }

    #[test]
    fn multi_row_selection_joins_with_newline() {
        let rows = vec![row("first line"), row("second line"), row("third")];
        let sel = Selection::new(pos(0, 6), pos(2, 4));
        // 首行 6..→"line"；中间行整行；末行 ..4→"third"[0..=4]="third"
        assert_eq!(extract(&rows, &sel, RULE_FG), "line\nsecond line\nthird");
    }

    #[test]
    fn reversed_selection_normalizes() {
        let rows = vec![row("hello world")];
        let sel = Selection::new(pos(0, 9), pos(0, 0));
        assert_eq!(extract(&rows, &sel, RULE_FG), "hello worl");
    }

    #[test]
    fn box_rule_rows_are_left_out_of_the_copy() {
        // 用户消息形如「框线 / 正文 / 框线」：整段拖选只该拿到正文
        let rows = vec![ruled("──────"), row("hello"), ruled("──────"), row("")];
        let sel = Selection::new(pos(0, 0), pos(3, 0));
        assert_eq!(
            extract(&rows, &sel, RULE_FG),
            "hello\n",
            "框线不进剪贴板，空行仍保留"
        );

        // 只框到框线 → 空选区（调用方据此提示「选区为空」）
        let sel = Selection::new(pos(0, 0), pos(0, 3));
        assert_eq!(extract(&rows, &sel, RULE_FG), "");
    }

    #[test]
    fn assistant_dash_line_is_not_a_rule() {
        // 助手正文里真出现整行 ─：着色不是框线色，照常复制
        let rows = vec![row("──────")];
        let sel = Selection::new(pos(0, 0), pos(0, 5));
        assert_eq!(extract(&rows, &sel, RULE_FG), "──────");
    }

    #[test]
    fn leading_print_padding_is_left_out_of_the_copy() {
        let rows = vec![padded(30, "hi")];
        // 从第 0 列（补白里）起拖，拿到的也该是正文本身
        let sel = Selection::new(pos(0, 0), pos(0, 31));
        assert_eq!(extract(&rows, &sel, RULE_FG), "hi");

        // 整段都落在补白里 → 空文本，但行位不丢
        let sel = Selection::new(pos(0, 0), pos(0, 3));
        assert_eq!(extract(&rows, &sel, RULE_FG), "");
    }

    #[test]
    fn non_rule_box_drawing_is_kept() {
        // 代码块/表格的边框混着 └ │ ┼ 等字符，不是横线，照常复制
        let rows = vec![row("└──"), row("├───┼───┤")];
        let sel = Selection::new(pos(0, 0), pos(1, 9));
        assert_eq!(extract(&rows, &sel, RULE_FG), "└──\n├───┼───┤");
    }

    #[test]
    fn highlight_marks_only_selected_columns() {
        let rows = vec![row("abcdef")];
        let sel = Selection::new(pos(0, 1), pos(0, 3));
        let lines = highlighted_lines_at(&rows, &sel, 0);
        // 三段：'a'(未选) 'bcd'(选中) 'ef'(未选)
        assert_eq!(lines[0].spans.len(), 3);
        assert!(lines[0].spans[1].style.bg.is_some(), "选中段有背景");
        assert!(lines[0].spans[0].style.bg.is_none(), "未选段无背景");
    }

    /// 回归：原文前景与选区背景同为灰系（muted/边框是 DarkGray，
    /// thinking/注释是近色 MID_GRAY）时，选中后必须换成高对比前景，
    /// 否则那几个字在选区里直接消失。
    #[test]
    fn selected_text_overrides_foreground_that_matches_selection_bg() {
        use ratatui::style::Modifier;
        let gray = Style::default()
            .fg(SELECTION_BG)
            .add_modifier(Modifier::ITALIC);
        let rows = vec![CachedRow::styled(gray, "灰字")];
        let sel = Selection::new(pos(0, 0), pos(0, 3));
        let lines = highlighted_lines_at(&rows, &sel, 0);
        assert_eq!(lines[0].spans.len(), 1);
        let style = lines[0].spans[0].style;
        assert_eq!(style.bg, Some(SELECTION_BG));
        assert_eq!(style.fg, Some(SELECTION_FG), "选中灰字必须换成高对比前景");
        assert_ne!(style.fg, style.bg, "前景不得与选区背景同色");
        assert!(
            style.add_modifier.contains(Modifier::ITALIC),
            "只换颜色，保留原文 modifier"
        );
    }

    #[test]
    fn unselected_text_keeps_its_original_foreground() {
        let green = Style::default().fg(Color::Green);
        let rows = vec![CachedRow::styled(green, "abc")];
        let sel = Selection::new(pos(0, 4), pos(0, 5));
        let lines = highlighted_lines_at(&rows, &sel, 0);
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Green));
        assert_eq!(lines[0].spans[0].style.bg, None);
    }
}
