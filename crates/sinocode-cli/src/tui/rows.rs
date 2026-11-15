// =============================================================================
// SinoCode TUI - 自管行类型（§9.2 #5 渲染内核：零拷贝渲染的地基）
// =============================================================================
// `ChatCache` 缓存的行此前是 `Line<'static>`（Span content = Owned String）：
// 渲染时 `Paragraph::new(doc.lines.clone())` 每帧深拷贝——文本 memcpy 与
// String 分配是缓存命中路径的最大头（§9.14 边界 3）。本模块定义**自管行
// 类型**：span 文本用 `Rc<str>`，渲染时以 `Cow::Borrowed` 借用构造 ratatui
// 的 `Line`——字符串零拷贝，每帧只剩每行一个 `Vec<Span>` 骨架分配。
//
// 生命周期为什么成立：缓存活在 `App` 里，渲染函数拿 `&App`——
// `borrow_rows` 返回的 `Line<'a>`（'a = app 借用）在 `Paragraph` 构造期
// 有效，`Frame` 渲染完即释放。`Rc` 的引用计数保证多行共享同一份文本
// （折行产物、空行、徽标），`clone_row`（缓存进出）只拷 Arc 计数。
//
// 约定：`Rc` 而非 `Arc`——行构建/渲染都在 TUI 主线程（`App` 不跨线程），
// 不为用不到的原子计数付代价。

use std::rc::Rc;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// 缓存行的 span：样式 + 共享文本
#[derive(Clone, Debug)]
pub(super) struct CachedSpan {
    pub style: Style,
    pub text: Rc<str>,
}

/// 缓存行：span 序列（空 spans = 空行）
#[derive(Clone, Default, Debug)]
pub(super) struct CachedRow {
    pub spans: Vec<CachedSpan>,
}

impl CachedRow {
    /// 空行（分隔用；一个空的 span 都不放，渲染为空）
    pub fn empty() -> Self {
        Self { spans: Vec::new() }
    }

    /// 单 span 样式行（最常见形态）
    pub fn styled(style: Style, text: impl Into<String>) -> Self {
        Self {
            spans: vec![CachedSpan {
                style,
                text: Rc::from(text.into().as_str()),
            }],
        }
    }

    /// 多 span 行（徽标 + 正文等形态）
    ///
    /// 元素是 `String`（调用处字面量 `.to_string()`）——`impl Into<String>`
    /// 泛型会让整个 vec 元素被迫推断成同一类型，混用 `&str`/`String` 时
    /// 以第一个元素定锚点而报错。
    pub fn of(spans: Vec<(Style, String)>) -> Self {
        Self {
            spans: spans
                .into_iter()
                .map(|(style, text)| CachedSpan {
                    style,
                    text: Rc::from(text.as_str()),
                })
                .collect(),
        }
    }

    /// 是否视觉为空（无 span，或全部 span 文本为空）
    #[cfg(test)]
    pub fn is_blank(&self) -> bool {
        self.spans.iter().all(|s| s.text.is_empty())
    }
}

/// 借用构造 ratatui 行（渲染期零字符串拷贝）
///
/// 返回的 `Line<'a>` 以 `Cow::Borrowed` 指向缓存里的 `Rc<str>` 内容——
/// 调用方（`render_chat_area`）持有 `&App`，'a 覆盖 `Paragraph` 渲染期。
pub(super) fn borrow_rows<'a>(rows: &'a [CachedRow]) -> Vec<Line<'a>> {
    rows.iter()
        .map(|row| {
            Line::from(
                row.spans
                    .iter()
                    .map(|s| Span::styled(s.text.as_ref(), s.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn text_of(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn raw_and_styled_roundtrip() {
        let row = CachedRow::styled(Style::default().fg(Color::Red), "红色文本");
        assert_eq!(row.spans.len(), 1);
        assert_eq!(row.spans[0].style.fg, Some(Color::Red));
        assert_eq!(row.spans[0].text.as_ref(), "红色文本");
    }

    #[test]
    fn of_builds_multi_span_row() {
        let row = CachedRow::of(vec![
            (Style::default().fg(Color::Green), " 你 ".to_string()),
            (Style::default(), " ".to_string()),
        ]);
        assert_eq!(row.spans.len(), 2);
        let lines = borrow_rows(std::slice::from_ref(&row));
        assert_eq!(text_of(&lines[0]), " 你  ");
    }

    #[test]
    fn borrow_is_zero_copy_and_style_faithful() {
        let row = CachedRow::of(vec![
            (Style::default().fg(Color::Blue), "蓝字".to_string()),
            (Style::default(), "普通".to_string()),
        ]);
        let lines = borrow_rows(std::slice::from_ref(&row));
        assert_eq!(lines[0].spans.len(), 2);
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Blue));
        assert_eq!(lines[0].spans[0].content.as_ref(), "蓝字");
        // Borrowed 而非 Owned：零拷贝的关键断言
        assert!(matches!(
            lines[0].spans[0].content,
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn blank_rows_render_as_empty_lines() {
        let empty = CachedRow::empty();
        let lines = borrow_rows(std::slice::from_ref(&empty));
        assert!(text_of(&lines[0]).is_empty());
        assert!(empty.is_blank());
        let blank_text = CachedRow::styled(Style::default(), "");
        assert!(blank_text.is_blank());
    }

    #[test]
    fn clone_shares_the_same_text_allocation() {
        let row = CachedRow::styled(Style::default(), "共享文本");
        let clone = row.clone();
        // Rc 指针相等：clone 不复制字符串
        assert!(Rc::ptr_eq(&row.spans[0].text, &clone.spans[0].text));
    }
}
