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

/// 提取选区文本：多行以 `\n` 连接（复制到剪贴板的即是它）
pub(super) fn extract(rows: &[CachedRow], sel: &Selection) -> String {
    let (start, end) = sel.normalized();
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        if i < start.row || i > end.row {
            continue;
        }
        let Some((lo, hi)) = sel.row_cols(i, row_width(row)) else {
            continue;
        };
        if i > start.row {
            out.push('\n');
        }
        out.push_str(&slice_cols(row, lo, hi));
    }
    out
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
/// 重建开销可接受）。背景色用 `SELECTION_BG`，与搜索高亮区分。
pub(super) fn highlighted_lines<'a>(rows: &'a [CachedRow], sel: &Selection) -> Vec<Line<'a>> {
    let (start, end) = sel.normalized();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            if i < start.row || i > end.row {
                // 未选中行：借用原始 span（零拷贝）
                Line::from(
                    row.spans
                        .iter()
                        .map(|s| Span::styled(s.text.as_ref(), s.style))
                        .collect::<Vec<_>>(),
                )
            } else {
                highlight_row(row, sel.row_cols(i, row_width(row)))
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

/// 收尾一段：选中段加背景
fn finish_span(style: Style, text: String, selected: bool) -> Span<'static> {
    let style = if selected {
        style.bg(SELECTION_BG)
    } else {
        style
    };
    Span::styled(text, style)
}

/// 选区高亮背景（与搜索高亮区分）
pub(super) const SELECTION_BG: Color = Color::DarkGray;

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> CachedRow {
        CachedRow::styled(Style::default(), text)
    }

    fn pos(row: usize, col: usize) -> SelPos {
        SelPos { row, col }
    }

    #[test]
    fn single_row_selection_extracts_columns() {
        let rows = vec![row("hello world")];
        let sel = Selection::new(pos(0, 0), pos(0, 4));
        assert_eq!(extract(&rows, &sel), "hello");
    }

    #[test]
    fn cjk_columns_count_as_two() {
        // "中文测试"：中(0-1) 文(2-3) 测(4-5) 试(6-7)
        let rows = vec![row("中文测试")];
        let sel = Selection::new(pos(0, 0), pos(0, 3));
        // 起始列 0(中)、2(文) 纳入；3 落在「文」的续列，「文」起始列 2 ≤ 3 纳入
        assert_eq!(extract(&rows, &sel), "中文");
    }

    #[test]
    fn multi_row_selection_joins_with_newline() {
        let rows = vec![row("first line"), row("second line"), row("third")];
        let sel = Selection::new(pos(0, 6), pos(2, 4));
        // 首行 6..→"line"；中间行整行；末行 ..4→"third"[0..=4]="third"
        assert_eq!(extract(&rows, &sel), "line\nsecond line\nthird");
    }

    #[test]
    fn reversed_selection_normalizes() {
        let rows = vec![row("hello world")];
        let sel = Selection::new(pos(0, 9), pos(0, 0));
        assert_eq!(extract(&rows, &sel), "hello worl");
    }

    #[test]
    fn highlight_marks_only_selected_columns() {
        let rows = vec![row("abcdef")];
        let sel = Selection::new(pos(0, 1), pos(0, 3));
        let lines = highlighted_lines(&rows, &sel);
        // 三段：'a'(未选) 'bcd'(选中) 'ef'(未选)
        assert_eq!(lines[0].spans.len(), 3);
        assert!(lines[0].spans[1].style.bg.is_some(), "选中段有背景");
        assert!(lines[0].spans[0].style.bg.is_none(), "未选段无背景");
    }
}
