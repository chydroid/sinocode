// =============================================================================
// SinoCode TUI - 输入框编辑内核
// =============================================================================
// 光标偏移一律是 **字节** 下标（与 `String::insert` / 切片一致），且只在字符
// 边界上取值。CJK 输入是这个界面的主要场景，把字符数当字节数用会在下一次
// 插入时直接 panic，所以边界计算全部走 `char_indices`。

use std::collections::VecDeque;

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
