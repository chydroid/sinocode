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
        self.push_directed(text, false, false);
    }

    /// 带方向与累积的剪切入环（Emacs kill / Pi `kill-ring.ts` 同款语义）。
    ///
    /// - `prepend`：向后删除（Ctrl+W / Ctrl+U）的片段拼在已有条目**前面**，
    ///   向前删除（Alt+D / Ctrl+K）拼在**后面**——连续剪切后 Ctrl+Y 一次
    ///   贴回的是按原文顺序拼好的整段，而不是只剩最后一小截。
    /// - `accumulate`：与最近一条合并（连续 kill）；否则新开一条。
    pub(crate) fn push_directed(&mut self, text: String, prepend: bool, accumulate: bool) {
        if text.is_empty() {
            return;
        }
        if accumulate {
            if let Some(front) = self.entries.front_mut() {
                if prepend {
                    front.insert_str(0, &text);
                } else {
                    front.push_str(&text);
                }
                return;
            }
        }
        if self.entries.len() == Self::MAX {
            self.entries.pop_back();
        }
        self.entries.push_front(text);
    }

    pub(crate) fn peek(&self) -> Option<&str> {
        self.entries.front().map(String::as_str)
    }

    /// 按环内下标取片段（`0` = 最近一条；Alt+Y 轮换粘贴用）
    pub(crate) fn get(&self, idx: usize) -> Option<&str> {
        self.entries.get(idx).map(String::as_str)
    }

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

/// 词字符分类（Pi `word-navigation.ts` 口径）：空白 / ASCII 标点 / 词。
/// CJK 归入「词」——连续的中文仍按整段一个词处理（既有约定不回退）。
#[derive(PartialEq, Eq, Clone, Copy)]
enum CharClass {
    Space,
    Punct,
    Word,
}

fn char_class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Space
    } else if matches!(
        c,
        '(' | ')'
            | '{'
            | '}'
            | '['
            | ']'
            | '<'
            | '>'
            | '.'
            | ','
            | ';'
            | ':'
            | '\''
            | '"'
            | '!'
            | '?'
            | '+'
            | '-'
            | '='
            | '*'
            | '/'
            | '\\'
            | '|'
            | '&'
            | '%'
            | '^'
            | '$'
            | '#'
            | '@'
            | '~'
            | '`'
    ) {
        CharClass::Punct
    } else {
        CharClass::Word
    }
}

/// 向后移动一个词的起点（Pi `findWordBackward` 语义）
///
/// 先吃掉光标前的空白，再按类别退回：词段退到词首（内部标点仍是边界，
/// `foo(bar` 从末尾退到 `bar` 开头而不是整段）；标点连段整段退回。
/// 换行是硬边界：退到行首即停，不把上一行卷进来（Pi 按逻辑行编辑同款）。
pub(crate) fn word_start(text: &str, cursor: usize) -> usize {
    let mut pos = cursor.min(text.len());
    while let Some((i, c)) = prev_char(text, pos) {
        if c == '\n' || !c.is_whitespace() {
            break;
        }
        pos = i;
    }
    let Some((_, c)) = prev_char(text, pos) else {
        return pos;
    };
    if c == '\n' {
        return pos;
    }
    let class = char_class(c);
    while let Some((i, c)) = prev_char(text, pos) {
        if c == '\n' || char_class(c) != class {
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

/// 外部编辑器读回文本的归一（§9.29，Ctrl+G 读回路径共用）
///
/// - 剥 UTF-8 BOM：Windows 记事本「UTF-8 with BOM」档会写，不剥则输入框
///   开头多一个不可见字符，发送给模型的是带 BOM 的文本；
/// - `\r\n` / 孤立 `\r` 统一成 `\n`：记事本等编辑器可能落 CRLF，缓冲里
///   残留 `\r` 会被渲染成乱码控制符；
/// - 剥**一个**尾换行：编辑器惯例——文件以换行结尾是格式要求，不算用户
///   输入的一部分（Pi `external-editor.ts` 同款三步）。
pub fn normalize_editor_readback(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}

/// 向前移动一个词的终点（Pi `findWordForward` 语义，与 [`word_start`] 对称）
pub(crate) fn word_end(text: &str, cursor: usize) -> usize {
    let mut pos = cursor.min(text.len());
    // 先吃掉光标后的空白（换行是硬边界，不跨行）
    while let Some(c) = char_at(text, pos) {
        if c == '\n' || !c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    let Some(c) = char_at(text, pos) else {
        return pos;
    };
    if c == '\n' {
        return pos;
    }
    let class = char_class(c);
    while let Some(c) = char_at(text, pos) {
        if c == '\n' || char_class(c) != class {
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
///
/// 走 [`PasteStore::project`] 的显示投影：占位符按 `[粘贴 N 行]` 的宽度
/// 参与列计算——与渲染同源，光标不会因为标记的原始字节宽度而漂移。
pub(crate) fn move_line(
    text: &str,
    cursor: usize,
    delta: isize,
    pasted: &PasteStore,
) -> Option<usize> {
    let cursor = cursor.min(text.len());
    let proj = pasted.project(text);
    let display_cursor = display_offset(&proj, cursor);
    let display_pos = move_display_line(&proj.text, display_cursor, delta)?;
    Some(proj.map[display_pos])
}

/// 显示文本上的移行（纯文本内核，列口径同 [`move_line`]）
fn move_display_line(text: &str, cursor: usize, delta: isize) -> Option<usize> {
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

// ─── 粘贴折叠（§9.23）────────────────────────────────────────────────────────
// 大段粘贴折成占位符留在缓冲里，原文寄存进 [`PasteStore`]，发送时才展开。
// 缓冲里的形态是 `\u{E000}{id}:{nonce}\u{E001}`（私用区哨兵 + 十进制 id +
// 会话口令）：正常输入/粘贴不会产生哨兵字符，而口令保证用户内容里即使出现
// 同形序列也不会被误认成本会话的标记；渲染、光标列、折行、移行全部走同一
// 条**显示投影**（标记 → `[粘贴 N 行]`）。

/// 标记开/闭哨兵（私用区，各 3 字节）
const MARK_OPEN: char = '\u{E000}';
const MARK_CLOSE: char = '\u{E001}';
const MARK_OPEN_BYTES: usize = 3;
const MARK_CLOSE_BYTES: usize = 3;

/// 标记体分隔符：`{id}:{nonce}` 中的 `:`
const MARK_SEP: char = ':';

/// 折叠阈值：3 行及以上、或 800 字节及以上（两行短文本直接可见更好改）
const FOLD_MIN_LINES: usize = 3;
const FOLD_MIN_BYTES: usize = 800;

#[derive(Debug)]
struct PastedBlock {
    text: String,
    label: String,
}

/// 折叠粘贴的寄存区（只增不删）
///
/// 撤销栈和剪切环都可能把旧标记重新放回缓冲，删块会让这些标记变成无法
/// 展开的死标记；代价是会话内所有粘贴原文常驻内存（与 `tool_calls` 同口径）。
#[derive(Debug, Default)]
pub(crate) struct PasteStore {
    blocks: Vec<PastedBlock>,
    /// 本会话的标记口令：标记体是 `{id}:{nonce}`，expand/project 只认口令
    /// 匹配的标记。用户粘贴的内容理论上可以包含与标记同形的私用区序列——
    /// 没有口令时（纯 `{id}` 形态），恰好运气的序列会被误认成标记整体替换
    /// 成块原文（静默内容损坏）；口令是会话级随机值，撞上它等于猜密码。
    nonce: Option<String>,
}

impl PasteStore {
    /// 会话口令（首次折叠时生成；时间戳 + 进程 id 足够防撞，非安全用途）
    fn nonce(&mut self) -> &str {
        self.nonce.get_or_insert_with(|| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            format!(
                "{:06}",
                (nanos ^ ((std::process::id() as u64) << 20)) % 1_000_000
            )
        })
    }

    /// 是否值得折叠；含哨兵字符的文本一律不折叠——它们会与标记混淆
    pub(crate) fn should_fold(text: &str) -> bool {
        !text.contains(MARK_OPEN)
            && !text.contains(MARK_CLOSE)
            && (text.lines().count() >= FOLD_MIN_LINES || text.len() >= FOLD_MIN_BYTES)
    }

    /// 登记一段粘贴，返回写入缓冲的标记串
    pub(crate) fn fold(&mut self, text: &str) -> String {
        let id = self.blocks.len();
        let lines = text.lines().count().max(1);
        let label = if lines > 1 {
            format!("[粘贴 {lines} 行]")
        } else {
            format!("[粘贴 {} 字符]", text.chars().count())
        };
        self.blocks.push(PastedBlock {
            text: text.to_string(),
            label,
        });
        let marker = format!("{MARK_OPEN}{id}{MARK_SEP}{}{MARK_CLOSE}", self.nonce());
        marker
    }

    fn block(&self, id: usize) -> Option<&PastedBlock> {
        self.blocks.get(id)
    }

    /// 发送前展开：缓冲里仍在的**本会话签发**（口令匹配）的标记换成原文
    /// （无标记时是原文副本）。与用户粘贴进来的同形私用区序列不混淆——
    /// 那不是标记，是内容。
    pub(crate) fn expand(&self, text: &str) -> String {
        let expected_nonce = self.nonce.as_deref().unwrap_or("");
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < text.len() {
            if let Some((_, end, id, nonce)) = marker_at(text, i) {
                if nonce == expected_nonce {
                    if let Some(block) = self.block(id) {
                        out.push_str(&block.text);
                        i = end;
                        continue;
                    }
                }
            }
            let c = char_at(text, i).expect("cursor must stay on char boundaries");
            out.push(c);
            i += c.len_utf8();
        }
        out
    }

    /// 显示投影：本会话签发的标记替换成占位符文案，并给出显示下标 ↔ 原文下标的映射
    pub(crate) fn project(&self, text: &str) -> Projection {
        let expected_nonce = self.nonce.as_deref().unwrap_or("");
        let mut display = String::with_capacity(text.len());
        let mut map: Vec<usize> = Vec::with_capacity(text.len() + 1);
        let mut marks: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < text.len() {
            if let Some((start, end, id, nonce)) = marker_at(text, i) {
                if nonce == expected_nonce {
                    if let Some(block) = self.block(id) {
                        let from = display.len();
                        display.push_str(&block.label);
                        marks.push((from, display.len()));
                        // 占位符内部的显示下标一律映射回标记起点：光标不落进去
                        map.extend(std::iter::repeat_n(start, display.len() - from));
                        i = end;
                        continue;
                    }
                }
            }
            let c = char_at(text, i).expect("cursor must stay on char boundaries");
            display.push(c);
            for _ in 0..c.len_utf8() {
                map.push(i);
            }
            i += c.len_utf8();
        }
        map.push(text.len());
        Projection {
            text: display,
            map,
            marks,
        }
    }
}

/// 显示投影：渲染与光标列共用（`text` 是可直接显示的文本）
pub(crate) struct Projection {
    /// 标记替换成占位符文案后的文本
    pub text: String,
    /// `text` 的每个字节边界 → 原文下标（长度 = `text.len() + 1`）
    pub map: Vec<usize>,
    /// 每个占位符在 `text` 里的字节区间
    pub marks: Vec<(usize, usize)>,
}

/// 解析原文 `pos` 处的标记：返回 (起点, 终点, id, nonce)
///
/// 标记体形如 `{id}:{nonce}`（nonce 由 [`PasteStore`] 按会话签发）。调用方
/// 若在意真伪（展开/投影）必须核对 nonce；仅做光标整段跨越的调用方可以忽略。
fn marker_at(text: &str, pos: usize) -> Option<(usize, usize, usize, &str)> {
    let rest = text.get(pos..)?;
    if !rest.starts_with(MARK_OPEN) {
        return None;
    }
    let body = pos + MARK_OPEN_BYTES;
    let close_rel = text.get(body..)?.find(MARK_CLOSE)?;
    let body_str = &text[body..body + close_rel];
    let (id_str, nonce) = body_str.split_once(MARK_SEP)?;
    if id_str.is_empty()
        || nonce.is_empty()
        || !id_str.bytes().all(|b| b.is_ascii_digit())
        || !nonce.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((
        pos,
        body + close_rel + MARK_CLOSE_BYTES,
        id_str.parse().ok()?,
        nonce,
    ))
}

/// 恰在 `pos` 结束的标记（退格按整段删除）
pub(crate) fn marker_ending_at(text: &str, pos: usize) -> Option<(usize, usize)> {
    let end = pos.min(text.len());
    if !text.is_char_boundary(end) {
        return None;
    }
    let open = text[..end].rfind(MARK_OPEN)?;
    let (start, marker_end, _, _) = marker_at(text, open)?;
    (marker_end == end).then_some((start, marker_end))
}

/// 恰在 `pos` 开始的标记（右移按整段跳过）
pub(crate) fn marker_starting_at(text: &str, pos: usize) -> Option<(usize, usize)> {
    let (_, end, _, _) = marker_at(text, pos)?;
    Some((pos, end))
}

/// 光标左移一步：标记整体跨过
pub(crate) fn step_left(text: &str, pos: usize) -> usize {
    if let Some((start, _)) = marker_ending_at(text, pos) {
        return start;
    }
    prev_char(text, pos).map(|(i, _)| i).unwrap_or(0)
}

/// 光标右移一步：标记整体跨过
pub(crate) fn step_right(text: &str, pos: usize) -> usize {
    let pos = pos.min(text.len());
    if let Some((_, end)) = marker_starting_at(text, pos) {
        return end;
    }
    text[pos..]
        .char_indices()
        .nth(1)
        .map(|(i, _)| pos + i)
        .unwrap_or(text.len())
}

/// 把落在标记内部的偏移收回标记起点（光标不进标记内部的不变量）
///
/// `pos` 允许不是字符边界（调用方在字符边界上取值，但这是个安全网）
pub(crate) fn snap_out_of_marker(text: &str, pos: usize) -> usize {
    let pos = pos.min(text.len());
    let mut floor = pos;
    while floor > 0 && !text.is_char_boundary(floor) {
        floor -= 1;
    }
    // 搜索窗口要比 floor 多一个字符：标记可能恰好从 floor 开始
    let limit = text[floor..]
        .chars()
        .next()
        .map(|c| floor + c.len_utf8())
        .unwrap_or(floor);
    match text[..limit].rfind(MARK_OPEN) {
        Some(open) => match marker_at(text, open) {
            Some((start, end, _, _)) if pos < end => start,
            _ => pos,
        },
        None => pos,
    }
}

/// 原文边界 → 显示边界的反查（落在占位符内部时收敛到占位符之后）
fn display_offset(proj: &Projection, raw: usize) -> usize {
    (0..=proj.text.len())
        .find(|&d| proj.text.is_char_boundary(d) && proj.map[d] >= raw)
        .unwrap_or(proj.text.len())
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
    fn normalize_editor_readback_strips_bom_crlf_and_trailing_newline() {
        // BOM + CRLF + 尾换行（Windows 记事本「UTF-8 with BOM」档的落盘形态）
        assert_eq!(
            normalize_editor_readback("\u{feff}第一行\r\n第二行\r\n"),
            "第一行\n第二行"
        );
        // 孤立 \r 也归一成 \n
        assert_eq!(normalize_editor_readback("a\rb"), "a\nb");
        // 无尾换行原样保留；BOM 独立出现也剥
        assert_eq!(normalize_editor_readback("plain"), "plain");
        assert_eq!(normalize_editor_readback("\u{feff}plain"), "plain");
        // 只剥**一个**尾换行：两个尾换行=用户真的输了一个空行
        assert_eq!(normalize_editor_readback("x\n\n"), "x\n");
        // 空文件读回
        assert_eq!(normalize_editor_readback(""), "");
        assert_eq!(normalize_editor_readback("\n"), "");
    }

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
        assert_eq!(
            move_line(text, 7, -1, &PasteStore::default()),
            Some(3),
            "第二行行中→上一行行尾"
        );
        assert_eq!(
            move_line(text, 3, 1, &PasteStore::default()),
            Some(7),
            "回到原列，不漂移"
        );
        assert_eq!(
            move_line(text, 4, -1, &PasteStore::default()),
            Some(0),
            "行首上行到上一行行首"
        );
        // 光标恰停在 `\n` 上算作上一行的行尾（列 3），下行落到第二行列 3
        assert_eq!(move_line(text, 3, 1, &PasteStore::default()), Some(7));
        assert_eq!(
            move_line(text, 7, 1, &PasteStore::default()),
            Some(11),
            "下一行更短：落到该行末尾"
        );
    }

    #[test]
    fn move_line_aligns_by_display_width_not_char_index() {
        // 下标：ab(0-1) \n(2) 汉(3-5)(6-8)(9-11) \n(12) z(13)
        let text = "ab\n汉汉汉\nz";
        // 列 1 放不下宽字符（不能拆半），收在行首
        assert_eq!(move_line(text, 1, 1, &PasteStore::default()), Some(3));
        // 从宽字符行回到拉丁行：列 2 对齐到「ab」之后
        assert_eq!(move_line(text, 6, -1, &PasteStore::default()), Some(2));
        assert_eq!(
            move_line(text, 2, 1, &PasteStore::default()),
            Some(6),
            "列 2 回到第一个汉字的起点"
        );
        assert_eq!(
            move_line(text, 3, 1, &PasteStore::default()),
            Some(13),
            "列 0 到下一行仍是行首"
        );
    }

    #[test]
    fn move_line_reports_edges_where_no_line_exists() {
        assert_eq!(
            move_line("单行", 3, -1, &PasteStore::default()),
            None,
            "单行上/下都没有邻行"
        );
        assert_eq!(move_line("单行", 3, 1, &PasteStore::default()), None);
        assert_eq!(
            move_line("", 0, -1, &PasteStore::default()),
            None,
            "空输入不移行"
        );
        assert_eq!(
            move_line("\n", 0, 1, &PasteStore::default()),
            Some(1),
            "两个空行之间仍可移动"
        );
        assert_eq!(
            move_line("aaa\nbbb", 0, 1, &PasteStore::default()),
            Some(4),
            "第一行下行到第二行行首"
        );
        assert_eq!(
            move_line("aaa\nbbb", 4, -1, &PasteStore::default()),
            Some(0)
        );
        assert_eq!(
            move_line("aaa\nbbb", 4, 0, &PasteStore::default()),
            Some(4),
            "delta 0 是原地不动"
        );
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
    fn kill_ring_accumulates_consecutive_kills_by_direction() {
        let mut ring = KillRing::default();
        // 向前删（Ctrl+K / Alt+D）：片段拼在后面
        ring.push_directed("a".to_string(), false, false);
        ring.push_directed("b".to_string(), false, true);
        assert_eq!(ring.peek(), Some("ab"));
        assert_eq!(ring.len(), 1, "连续 kill 合并为一条");
        // 向后删（Ctrl+W / Ctrl+U）：片段拼在前面，保持原文顺序
        ring.push_directed("Z".to_string(), true, true);
        assert_eq!(ring.peek(), Some("Zab"));
        // accumulate=false 新开一条；空片段不进环也不破坏合并链
        ring.push_directed(String::new(), false, true);
        ring.push_directed("c".to_string(), false, false);
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.peek(), Some("c"));
        assert_eq!(ring.get(1), Some("Zab"));
    }

    #[test]
    fn word_boundaries_split_punctuation_runs_and_stop_at_newline() {
        // 词段与标点段分别成词（Pi word-navigation 口径）
        let text = "foo(bar)";
        assert_eq!(word_start(text, text.len()), 7, "末尾 `)` 是独立标点段");
        assert_eq!(word_start(text, 7), 4, "`bar` 词段退到 `(` 之后");
        assert_eq!(word_start(text, 4), 3, "`(` 是独立标点段");
        assert_eq!(word_start(text, 3), 0, "`foo` 词段");
        assert_eq!(word_end(text, 0), 3);
        assert_eq!(word_end(text, 3), 4);
        assert_eq!(word_end(text, 4), 7);
        assert_eq!(word_end(text, 7), 8);
        // 换行是硬边界：行首不再后退、行尾不再前进
        let text = "ab\ncd";
        assert_eq!(word_start(text, 3), 3, "行首 Ctrl+W 不吞上一行");
        assert_eq!(word_end(text, 2), 2, "行尾 Alt+D 不吞换行");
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

    // ── 粘贴折叠（§9.23）──

    #[test]
    fn paste_fold_roundtrips_and_labels_by_lines_or_chars() {
        let mut store = PasteStore::default();
        assert!(!PasteStore::should_fold("ab"), "小段粘贴不折叠");
        assert!(!PasteStore::should_fold("a\nb"), "两行短文本不折叠");
        assert!(PasteStore::should_fold("a\nb\nc"), "三行起折叠");
        assert!(
            PasteStore::should_fold(&"x".repeat(FOLD_MIN_BYTES)),
            "长单行按字节数折叠"
        );
        assert!(
            !PasteStore::should_fold("\u{E000}0\u{E001}"),
            "含哨兵字符的文本不折叠（会与标记混淆）"
        );

        let marker = store.fold("a\nb\nc");
        let text = format!("前{marker}后");
        assert_eq!(
            store.expand(&text),
            "前a\nb\nc后",
            "展开后原文完整、位置不变"
        );
        // 无标记时展开是原文副本
        assert_eq!(store.expand("纯文本"), "纯文本");

        // 单行长粘贴按字符数标注
        let mut store = PasteStore::default();
        let marker = store.fold(&"长".repeat(900));
        assert!(store.project(&marker).text.contains("字符"));
    }

    #[test]
    fn projection_replaces_marker_and_maps_back_to_raw_offsets() {
        let mut store = PasteStore::default();
        let marker = store.fold("a\nb\nc");
        let prefix = "前".len();
        let text = format!("前{marker}后");
        let proj = store.project(&text);

        assert_eq!(proj.text, "前[粘贴 3 行]后");
        assert_eq!(proj.marks.len(), 1);
        let (from, to) = proj.marks[0];
        assert_eq!(&proj.text[from..to], "[粘贴 3 行]");
        // 占位符内部的显示下标 → 标记起点（光标不会落进占位符）
        assert_eq!(proj.map[from + 1], prefix);
        // 占位符之后的下标 → 原文标记终点
        assert_eq!(proj.map[to], prefix + marker.len());
        assert_eq!(proj.map[proj.text.len()], text.len());

        // 未知 id 的伪标记按普通文本处理（不展开、不折叠）
        let forged = "\u{E000}99\u{E001}";
        assert_eq!(store.expand(forged), forged);
        assert!(!store.project(forged).marks.iter().any(|(f, _)| *f == 0));
    }

    #[test]
    fn cursor_moves_treat_placeholder_as_one_unit() {
        let mut store = PasteStore::default();
        let marker = store.fold("a\nb\nc");
        let text = format!("x{marker}y");
        let start = 1;
        let end = 1 + marker.len();

        assert_eq!(marker_ending_at(&text, end), Some((start, end)));
        assert_eq!(marker_ending_at(&text, end - 1), None);
        assert_eq!(marker_starting_at(&text, start), Some((start, end)));

        assert_eq!(step_left(&text, end), start, "左移到标记前");
        assert_eq!(step_left(&text, start), 0);
        assert_eq!(step_left(&text, text.len()), end, "左移从标记后跨到标记前");
        assert_eq!(step_right(&text, 0), start);
        assert_eq!(step_right(&text, start), end, "右移整段跳过标记");
        assert_eq!(step_right(&text, end), text.len());

        // 落在标记内部的偏移收回到标记起点；边界偏移不受影响
        assert_eq!(snap_out_of_marker(&text, start + 1), start);
        assert_eq!(snap_out_of_marker(&text, start), start);
        assert_eq!(snap_out_of_marker(&text, end), end);
    }

    #[test]
    fn move_line_uses_placeholder_display_width() {
        let mut store = PasteStore::default();
        let marker = store.fold("a\nb\nc");
        // 第一行 = 占位符（显示宽 11）+ "ab"；第二行 = "xyz"
        let text = format!("{marker}ab\nxyz");

        // 第一行行尾（列 13）下行→第二行列 3 → 行尾
        assert_eq!(
            move_line(&text, marker.len() + 2, 1, &store),
            Some(text.len())
        );
        // 第二行列 3 上行：列 3 落在占位符内部 → 收到标记起点
        assert_eq!(move_line(&text, text.len(), -1, &store), Some(0));
        // 第一行列 0 下行 → 第二行列 0
        assert_eq!(move_line(&text, 0, 1, &store), Some(marker.len() + 3));
        // 光标紧贴占位符之后（列 11）上行：没有上一行
        assert_eq!(move_line(&text, marker.len(), -1, &store), None);
    }
}
