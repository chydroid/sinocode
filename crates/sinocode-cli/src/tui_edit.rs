// =============================================================================
// SinoCode TUI - 输入框编辑内核
// =============================================================================
// 光标偏移一律是 **字节** 下标（与 `String::insert` / 切片一致），且只在字符
// 边界上取值。CJK 输入是这个界面的主要场景，把字符数当字节数用会在下一次
// 插入时直接 panic，所以边界计算全部走 `char_indices`。

use std::collections::VecDeque;

use unicode_width::UnicodeWidthChar;

/// 撤销栈上限：再往上一个会话也碰不到，纯粹防止无界增长
const UNDO_LIMIT: usize = 128;

/// kill ring（被剪切掉的片段，最近一条在最前）
#[derive(Debug, Default)]
pub(crate) struct KillRing {
    entries: VecDeque<String>,
}

impl KillRing {
    const MAX: usize = 32;

    pub(crate) fn push(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        if self.entries.len() == Self::MAX {
            self.entries.pop_back();
        }
        self.entries.push_front(text);
    }

    pub(crate) fn peek(&self) -> Option<&str> {
        self.entries.front().map(String::as_str)
    }

    /// 仅测试用：断言剪切环封顶行为
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 撤销栈：每次会改动文本的操作前压一帧 `(文本, 光标)`
#[derive(Debug, Default)]
pub(crate) struct UndoStack {
    frames: VecDeque<(String, usize)>,
}

impl UndoStack {
    pub(crate) fn record(&mut self, text: &str, cursor: usize) {
        if self.frames.len() == UNDO_LIMIT {
            self.frames.pop_back();
        }
        self.frames.push_front((text.to_string(), cursor));
    }

    pub(crate) fn undo(&mut self) -> Option<(String, usize)> {
        self.frames.pop_front()
    }

    /// 仅测试用：断言快照栈的初始/封顶状态
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

/// 光标前一个字符的字节下标；已在开头时返回 `None`
fn prev_char(text: &str, cursor: usize) -> Option<(usize, char)> {
    text[..cursor].char_indices().next_back()
}

/// 向后移动一个词的起点（bash `backward-word` 语义）
///
/// 先吃掉光标前的空白，再吃掉词字符——所以「停在词首」和「停在词中」
/// 都回到当前词的开头，不会像按下 Backspace 那样只退一个字符。
pub(crate) fn word_start(text: &str, cursor: usize) -> usize {
    let mut pos = cursor.min(text.len());
    while let Some((i, c)) = prev_char(text, pos) {
        if !c.is_whitespace() {
            break;
        }
        pos = i;
    }
    while let Some((i, c)) = prev_char(text, pos) {
        if c.is_whitespace() {
            break;
        }
        pos = i;
    }
    pos
}

/// 光标处的字符；`at` 必须是字符边界
fn char_at(text: &str, at: usize) -> Option<char> {
    text[at..].chars().next()
}

/// 向前移动一个词的终点（bash `forward-word` 语义）
pub(crate) fn word_end(text: &str, cursor: usize) -> usize {
    let mut pos = cursor.min(text.len());
    // 先吃掉光标后的空白，再吃掉整段词字符
    while let Some(c) = char_at(text, pos) {
        if !c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    while let Some(c) = char_at(text, pos) {
        if c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    pos
}

/// 上下移行：在逻辑行（`\n` 分隔）之间移动光标，列按**显示宽度**对齐
///
/// 返回 `None` 表示已在首/末行——由调用方决定回退行为（编辑态回退成滚动
/// 对话，因此单行输入下 ↑↓ 与移行实现之前逐字节一致）。
/// 列用显示宽度而不是字符下标：中英混排时按下标对齐会每次横向漂移，
/// 而宽字符不能拆半，落点收在不超过目标列的最后一个字符之后。
pub(crate) fn move_line(text: &str, cursor: usize, delta: isize) -> Option<usize> {
    let cursor = cursor.min(text.len());
    let head = &text[..cursor];
    let line_start = head.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[cursor..]
        .find('\n')
        .map(|i| cursor + i)
        .unwrap_or(text.len());
    let col = display_width(&text[line_start..cursor]);
    if delta < 0 {
        if line_start == 0 {
            return None;
        }
        // 上一行的行尾就是本行前的那个 `\n` 的下标（不含它）
        let prev_end = line_start - 1;
        let prev_start = text[..prev_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
        Some(pos_at_col(text, prev_start, prev_end, col))
    } else if delta > 0 {
        if line_end == text.len() {
            return None;
        }
        let next_start = line_end + 1;
        let next_end = text[next_start..]
            .find('\n')
            .map(|i| next_start + i)
            .unwrap_or(text.len());
        Some(pos_at_col(text, next_start, next_end, col))
    } else {
        Some(cursor)
    }
}

/// `[start, end)` 内累计显示宽度不超过 `col` 的最远字符下标
fn pos_at_col(text: &str, start: usize, end: usize, col: usize) -> usize {
    let mut pos = start;
    let mut width = 0usize;
    for c in text[start..end].chars() {
        let cw = c.width().unwrap_or(0);
        if width + cw > col {
            break;
        }
        width += cw;
        pos += c.len_utf8();
    }
    pos
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// 在光标处插入文本并把光标移到插入内容之后
pub(crate) fn insert(text: &mut String, cursor: &mut usize, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    text.insert_str(*cursor, chunk);
    *cursor += chunk.len();
}

/// 切除 `[from, to)` 并返回被切掉的内容（调用方保证在字符边界上）
pub(crate) fn cut(text: &mut String, cursor: &mut usize, from: usize, to: usize) -> String {
    if from >= to || to > text.len() {
        return String::new();
    }
    let removed = text[from..to].to_string();
    text.drain(from..to);
    if *cursor > from {
        *cursor = from;
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_start_walks_back_over_whitespace_then_the_word() {
        // 下标：fix(0-2) _(3) the(4-6) _(7) login(8-12) _(13) bug(14-16)
        let text = "fix the login bug";
        assert_eq!(text.len(), 17);
        assert_eq!(word_start(text, text.len()), 14, "词尾→该词开头");
        assert_eq!(word_start(text, 11), 8, "词中→该词开头");
        assert_eq!(word_start(text, 14), 8, "紧邻词前→跨过空格回上一词开头");
        assert_eq!(word_start(text, 0), 0, "开头不再后退");
    }

    #[test]
    fn word_start_treats_cjk_runs_as_one_word() {
        let text = "改 登录流程";
        // 「登录流程」是一个词：从末尾退回它的起点（跳过中间空格）
        let login_start = word_start(text, text.len());
        assert_eq!(login_start, "改 ".len());
        // 词首再退一格落到「改」的起点
        assert_eq!(word_start(text, login_start), 0);
    }

    #[test]
    fn word_end_matches_word_start() {
        let text = "fix the login bug";
        let mut pos = 0;
        let mut stops = Vec::new();
        while pos < text.len() {
            pos = word_end(text, pos);
            stops.push(pos);
        }
        assert_eq!(stops, vec![3, 7, 13, 17], "逐个落在词尾");

        // 词尾→词首往返：从每个词尾退回起点应落在词首，不漂移
        for stop in &stops[..stops.len() - 1] {
            let start = word_start(text, *stop - 1);
            assert!(
                start < *stop,
                "退回一步必须缩短，实际 stop={stop} start={start}"
            );
        }
    }

    #[test]
    fn move_line_roundtrips_between_logical_lines() {
        // 下标：aaa(0-2) \n(3) bbbb(4-7) \n(8) cc(9-10)
        let text = "aaa\nbbbb\ncc";
        assert_eq!(move_line(text, 7, -1), Some(3), "第二行行中→上一行行尾");
        assert_eq!(move_line(text, 3, 1), Some(7), "回到原列，不漂移");
        assert_eq!(move_line(text, 4, -1), Some(0), "行首上行到上一行行首");
        // 光标恰停在 `\n` 上算作上一行的行尾（列 3），下行落到第二行列 3
        assert_eq!(move_line(text, 3, 1), Some(7));
        assert_eq!(move_line(text, 7, 1), Some(11), "下一行更短：落到该行末尾");
    }

    #[test]
    fn move_line_aligns_by_display_width_not_char_index() {
        // 下标：ab(0-1) \n(2) 汉(3-5)(6-8)(9-11) \n(12) z(13)
        let text = "ab\n汉汉汉\nz";
        // 列 1 放不下宽字符（不能拆半），收在行首
        assert_eq!(move_line(text, 1, 1), Some(3));
        // 从宽字符行回到拉丁行：列 2 对齐到「ab」之后
        assert_eq!(move_line(text, 6, -1), Some(2));
        assert_eq!(move_line(text, 2, 1), Some(6), "列 2 回到第一个汉字的起点");
        assert_eq!(move_line(text, 3, 1), Some(13), "列 0 到下一行仍是行首");
    }

    #[test]
    fn move_line_reports_edges_where_no_line_exists() {
        assert_eq!(move_line("单行", 3, -1), None, "单行上/下都没有邻行");
        assert_eq!(move_line("单行", 3, 1), None);
        assert_eq!(move_line("", 0, -1), None, "空输入不移行");
        assert_eq!(move_line("\n", 0, 1), Some(1), "两个空行之间仍可移动");
        assert_eq!(
            move_line("aaa\nbbb", 0, 1),
            Some(4),
            "第一行下行到第二行行首"
        );
        assert_eq!(move_line("aaa\nbbb", 4, -1), Some(0));
        assert_eq!(move_line("aaa\nbbb", 4, 0), Some(4), "delta 0 是原地不动");
    }

    #[test]
    fn insert_and_cut_keep_cursor_on_char_boundaries() {
        let mut text = "改登录".to_string();
        let mut cursor = text.len();
        insert(&mut text, &mut cursor, "流程");
        assert_eq!(text, "改登录流程");
        assert_eq!(cursor, text.len());

        // 切掉最后一个词（4 字节一个汉字）
        let cut_start = "改登录".len();
        let text_len = text.len();
        let removed = cut(&mut text, &mut cursor, cut_start, text_len);
        assert_eq!(removed, "流程");
        assert_eq!(text, "改登录");
        assert_eq!(cursor, text.len(), "切到末尾时光标跟着收");

        // 空区间与越界请求都被挡下，不会切出半个汉字
        let len = text.len();
        assert_eq!(cut(&mut text, &mut cursor, len, len), "");
        assert_eq!(cut(&mut text, &mut cursor, "改登".len(), len + 3), "");
        assert_eq!(text, "改登录", "被挡下的请求不该改动文本");
    }

    #[test]
    fn kill_ring_keeps_newest_first_and_drops_oldest() {
        let mut ring = KillRing::default();
        ring.push(String::new());
        assert_eq!(ring.len(), 0, "空剪切不进 ring");
        ring.push("a".to_string());
        ring.push("b".to_string());
        assert_eq!(ring.peek(), Some("b"));

        for i in 0..(KillRing::MAX + 5) {
            ring.push(format!("x{i}"));
        }
        assert_eq!(ring.len(), KillRing::MAX, "ring 有界");
        assert_eq!(
            ring.peek(),
            Some(format!("x{}", KillRing::MAX + 4).as_str())
        );
    }

    #[test]
    fn undo_restores_last_frame_and_is_bounded() {
        let mut undo = UndoStack::default();
        assert!(undo.is_empty());
        undo.record("one", 3);
        undo.record("two", 3);
        let (text, cursor) = undo.undo().expect("应有快照");
        assert_eq!(text, "two");
        assert_eq!(cursor, 3);
        let (text, _) = undo.undo().expect("还有上一帧");
        assert_eq!(text, "one");
        assert!(undo.undo().is_none(), "栈空后返回 None");

        for i in 0..(UNDO_LIMIT + 10) {
            undo.record(format!("f{i}").as_str(), 0);
        }
        let (text, _) = undo.undo().expect("栈仍有内容");
        assert_eq!(text, format!("f{}", UNDO_LIMIT + 9), "最新帧在栈顶");
        let mut depth = 1;
        while undo.undo().is_some() {
            depth += 1;
        }
        assert_eq!(depth, UNDO_LIMIT, "快照数量封顶");
    }
}
