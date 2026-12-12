// =============================================================================
// SinoCode CLI - 终端 Markdown 渲染
// =============================================================================

use super::*;

use crate::markdown_table::{self, Align, RowKind};

// =============================================================================
// MarkdownFormatter - 终端流式 markdown 渲染器
// =============================================================================
/// 把模型输出的 Markdown 源码转换为终端友好的格式化文本（ANSI 颜色）。
///
/// 交互模式采用真正的流式输出（Token 逐个到达），无法等整段结束再渲染，
/// 因此这里**按行缓冲**：Token 累积到换行即将该行排版输出，既保持实时性，
/// 又能正确处理标题、列表、引用、分割线与代码块等行级 markdown 结构。
///
/// 表格是唯一的例外：列宽要等表体结束才能确定。识别到「表头 + 分隔行」
/// 后整块缓冲，遇到空行 / 非表体行 / 流结束时一次性排版输出（见
/// [`TableDraft`]）；未确认成表的行仍按普通文本即时输出。
pub(crate) struct MarkdownFormatter {
    /// 尚未遇到换行的缓冲内容
    buf: String,
    /// 是否处于代码块内（由 ``` 围栏切换）
    in_code: bool,
    /// 当前代码块语言（围栏 info 归一化；未识别退化为通用模式）
    code_lang: crate::syntax_highlight::Lang,
    /// 代码块跨行高亮状态（块注释、Python 三引号）
    hl_state: crate::syntax_highlight::HlState,
    /// HTML 注释跨行状态（`<!--` 未闭合；代码块内不剥离）
    in_html_comment: bool,
    /// 是否为纯文本模式（stdout 非终端/管道时开启：不输出 ANSI 转义，仅剥离 markdown 符号）
    plain: bool,
    /// 表格排版可用宽度（TTY 取终端宽度；plain 输出不折行）
    width: usize,
    /// 尚未收尾的表格：表头等待分隔行确认，确认后收集表体
    table: TableDraft,
}

/// 表格缓冲状态
enum TableDraft {
    /// 当前没有表格
    None,
    /// 像表头的一行，等下一行分隔行确认（不是表就按普通文本补输出）
    Header { raw: String, cells: Vec<String> },
    /// 已确认的表格，正在收集表体原始行
    Table {
        header_raw: String,
        delimiter: String,
        aligns: Vec<Align>,
        rows_raw: Vec<String>,
    },
}

impl MarkdownFormatter {
    pub(crate) fn new() -> Self {
        // 仅当 stdout 是真实终端时才注入 ANSI 颜色；管道/重定向时输出干净纯文本
        let plain = !std::io::stdout().is_terminal();
        Self {
            buf: String::new(),
            in_code: false,
            code_lang: crate::syntax_highlight::Lang::Generic,
            hl_state: crate::syntax_highlight::HlState::default(),
            in_html_comment: false,
            plain,
            width: output_width(plain),
            table: TableDraft::None,
        }
    }

    #[cfg(test)]
    fn for_test(width: usize) -> Self {
        Self {
            buf: String::new(),
            in_code: false,
            code_lang: crate::syntax_highlight::Lang::Generic,
            hl_state: crate::syntax_highlight::HlState::default(),
            in_html_comment: false,
            plain: true,
            width,
            table: TableDraft::None,
        }
    }

    /// 任意染色的通用包装：plain 时返回无 ANSI 版本
    pub(crate) fn paint(&self, ansi: &str, body: &str) -> String {
        if self.plain {
            body.to_string()
        } else {
            format!("{}{}\x1b[0m", ansi, body)
        }
    }

    /// 喂入流式 Token，返回可直接 `print!` 的格式化文本（可能为空）。
    /// 尚未形成完整行的内容先缓存在内部。
    pub(crate) fn feed(&mut self, text: &str) -> String {
        use std::fmt::Write as _;
        self.buf.push_str(text);
        let mut out = String::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf.drain(..=pos).collect::<String>();
            let rendered = self.render_line(&line);
            if !rendered.is_empty() {
                let _ = writeln!(out, "{}", rendered);
            } else if line.trim().is_empty() {
                // 空行本身就是要输出的换行；表格/围栏等被吞下的行不产生空行
                out.push('\n');
            }
        }
        out
    }

    /// 刷新最后一段未换行的缓冲与未收尾的表格（通常在输出结束时调用）。
    pub(crate) fn flush(&mut self) -> String {
        let mut out = String::new();
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            let rendered = self.render_line(&line);
            if !rendered.is_empty() {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        let table = self.flush_table();
        if !table.is_empty() {
            out.push_str(&table);
            out.push('\n');
        }
        out
    }

    /// 渲染完整的一行 markdown（字符串整体渲染时使用）。
    pub(crate) fn render_once(text: &str) -> String {
        let mut md = MarkdownFormatter::new();
        let mut out = md.feed(text);
        out.push_str(&md.flush());
        out
    }

    pub(crate) fn render_line(&mut self, line: &str) -> String {
        let raw = line.trim_end_matches(['\r', '\n']);

        // 表格缓冲中：先判断本行是否仍属于这张表；结束则整表补输出，
        // 本行继续走普通渲染（可能又开启新的表头候选）。
        let pending = if matches!(self.table, TableDraft::None) {
            None
        } else if self.extend_table(raw) {
            return String::new();
        } else {
            Some(self.flush_table())
        };

        let body = self.render_line_after_table(raw);
        match pending {
            Some(table) if !table.is_empty() => format!("{table}\n{body}"),
            _ => body,
        }
    }

    /// 表格判断之外的普通行渲染（代码块/表头候选/常规 markdown）
    fn render_line_after_table(&mut self, raw: &str) -> String {
        let trim = raw.trim_start();

        // 代码围栏：切换代码块状态，围栏行本身不打印
        if trim.starts_with("```") || trim.starts_with("~~~") {
            let was_in_code = self.in_code;
            self.in_code = !self.in_code;
            if !was_in_code {
                // 开块：记录语言（`rust,no_run` 取首个 token），重置跨行状态
                let info = trim.trim_start_matches(['`', '~']).trim();
                self.code_lang = crate::syntax_highlight::lang_from_fence(info);
                self.hl_state = crate::syntax_highlight::HlState::default();
            }
            return String::new();
        }
        // 代码块内：语法高亮（非终端时退化为整体变暗，保持管道输出干净）
        if self.in_code {
            return self.paint_code(raw);
        }
        // HTML 注释：整行注释吞掉；行内注释剥离后按剩余内容走常规路径
        let stripped =
            crate::syntax_highlight::strip_html_comments_in_line(raw, &mut self.in_html_comment);
        let raw_owned: String;
        let raw = if stripped == raw {
            raw
        } else {
            if stripped.trim().is_empty() {
                return String::new();
            }
            raw_owned = stripped;
            raw_owned.as_str()
        };
        let trim = raw.trim_start();
        // 空行
        if trim.is_empty() {
            return String::new();
        }
        // 总结块边界标记：模型按契约用 <summary-start>…</summary-end> 包裹
        // 最终总结（TUI 渲染成绿色双线分隔）。REPL 此前原样打印标签——这里
        // 与 TUI 同语义：开始标记画一条分隔线，结束/方言/残缺变体整行隐藏。
        // 代码块内的标签是字面内容（上面 in_code 分支已返回），不会走到这里。
        let t = trim.trim_end();
        if t == "<summary-start>" || t == "<summary_start>" || t == "<summary>" {
            return self.paint("\x1b[32m", "════════════════════════");
        }
        if matches!(
            t,
            "</summary-end>"
                | "</summary_end>"
                | "<summary-end>"
                | "<summary_end>"
                | "</summary-start>"
                | "</summary_start>"
                | "</summary>"
        ) {
            return String::new();
        }
        // 表头候选：等下一行分隔行确认；不是表时 flush_table 按普通文本补输出
        if table_header_candidate(raw) {
            let cells = markdown_table::split_row(raw).unwrap_or_default();
            self.table = TableDraft::Header {
                raw: raw.to_string(),
                cells,
            };
            return String::new();
        }
        self.render_plain(raw)
    }

    /// 代码块行着色：token → ANSI（语义与 TUI 的 `Theme::code_token_style` 一致）
    fn paint_code(&mut self, raw: &str) -> String {
        if self.plain {
            return self.paint("\x1b[90m", raw);
        }
        let lang = self.code_lang;
        let mut toks: Vec<(crate::syntax_highlight::Tok, String)> = Vec::new();
        crate::syntax_highlight::highlight_line(lang, raw, &mut self.hl_state, &mut toks);
        let mut out = String::new();
        let mut cur = "";
        for (tok, text) in toks {
            let ansi = code_token_ansi(tok);
            if ansi != cur {
                if !cur.is_empty() {
                    out.push_str("\x1b[0m");
                }
                out.push_str(ansi);
                cur = ansi;
            }
            out.push_str(&text);
        }
        if !cur.is_empty() {
            out.push_str("\x1b[0m");
        }
        out
    }

    /// 不含表格识别的行渲染（标题/分割线/引用/列表/正文）
    fn render_plain(&self, raw: &str) -> String {
        let trim = raw.trim_start();
        if trim.is_empty() {
            return String::new();
        }
        // 标题：#+ 空格 + 内容 => 青蓝色加粗
        if trim.starts_with('#') {
            let heading = sanitize_inline(trim.trim_start_matches('#').trim_start());
            return self.paint("\x1b[1;36m", &heading);
        }
        // 分割线：仅由 -/*/_/= 组成且至少 3 个
        if is_horizontal_rule(trim) {
            return self.paint("\x1b[90m", "────────────────────────");
        }
        // 引用：以 > 开头 => 灰色 ▍ 前缀
        if let Some(rest) = trim.strip_prefix('>') {
            return self.paint(
                "\x1b[90m",
                &format!("▍{}", sanitize_inline(rest.trim_start())),
            );
        }

        // 列表 / 有序列表：仅识别行首标记
        let indent = leading_spaces(raw);
        let body = &raw[indent..];
        let mut out = String::new();
        out.push_str(&" ".repeat(indent));

        if body.len() >= 2
            && (body.starts_with("- ") || body.starts_with("+ ") || body.starts_with("* "))
        {
            out.push_str(&self.paint(
                "",
                &format!("• {}", sanitize_inline(body[2..].trim_start())),
            ));
        } else if let Some((num, rest)) = ordered_head(body) {
            out.push_str(&self.paint("\x1b[1;33m", &format!("{}.", num)));
            out.push(' ');
            out.push_str(&sanitize_inline(rest.trim_start()));
        } else {
            // 普通文本行：直接清洗内联标记
            out.push_str(&sanitize_inline(raw));
        }
        out
    }

    /// 当前行若仍属于缓冲中的表格则吞下并返回 true；否则返回 false（表格该收尾了）
    fn extend_table(&mut self, raw: &str) -> bool {
        match &self.table {
            TableDraft::None => false,
            TableDraft::Header { cells, .. } => {
                let ncols = cells.len();
                let Some(aligns) = markdown_table::parse_delimiter(raw) else {
                    return false;
                };
                if aligns.len() != ncols {
                    return false;
                }
                let TableDraft::Header {
                    raw: header_raw, ..
                } = std::mem::replace(&mut self.table, TableDraft::None)
                else {
                    unreachable!()
                };
                self.table = TableDraft::Table {
                    header_raw,
                    delimiter: raw.to_string(),
                    aligns,
                    rows_raw: Vec::new(),
                };
                true
            }
            TableDraft::Table { aligns, .. } => {
                let ncols = aligns.len();
                if raw.trim().is_empty() || !raw.contains('|') {
                    return false;
                }
                let Some(mut cells) = markdown_table::split_row(raw) else {
                    return false;
                };
                markdown_table::normalize_cells(&mut cells, ncols);
                let TableDraft::Table {
                    header_raw,
                    delimiter,
                    aligns,
                    mut rows_raw,
                } = std::mem::replace(&mut self.table, TableDraft::None)
                else {
                    unreachable!()
                };
                // 原始行也留着：宽度不足回退原文时按原样输出
                rows_raw.push(raw.to_string());
                self.table = TableDraft::Table {
                    header_raw,
                    delimiter,
                    aligns,
                    rows_raw,
                };
                true
            }
        }
    }

    /// 收尾当前表格：能排版就出表格，太窄则回退原文；返回不含末尾换行的文本
    fn flush_table(&mut self) -> String {
        match std::mem::replace(&mut self.table, TableDraft::None) {
            TableDraft::None => String::new(),
            TableDraft::Header { raw, .. } => self.render_plain(&raw),
            TableDraft::Table {
                header_raw,
                delimiter,
                aligns,
                rows_raw,
            } => {
                if let Some(block) = self.layout_table(&header_raw, &aligns, &rows_raw) {
                    return block;
                }
                // 宽度连每列 1 格都保证不了：回退原文（表头/分隔行/表体）
                let mut raws = Vec::with_capacity(rows_raw.len() + 2);
                raws.push(header_raw);
                raws.push(delimiter);
                raws.extend(rows_raw);
                raws.iter()
                    .map(|line| self.render_plain(line))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
    }

    /// 表格行套 ANSI：与 TUI 同口径——横线/竖线与正文同色（默认色），
    /// 表头只加粗不改色。
    ///
    /// 此前边框上灰（`\x1b[90m`）、表头青色（`\x1b[1;36m`），而每行内的 `│`
    /// 属于表头/正文文本，同一张表会出现两三种线色（2026-12-12 用户反馈：
    /// TUI 已改为与正文同色，REPL/headless 同步）。
    fn layout_table(
        &self,
        header_raw: &str,
        aligns: &[Align],
        rows_raw: &[String],
    ) -> Option<String> {
        let ncols = aligns.len();
        let header = markdown_table::split_row(header_raw)?
            .into_iter()
            .map(|cell| sanitize_inline(&cell))
            .collect::<Vec<_>>();
        let body = rows_raw
            .iter()
            .map(|raw| {
                let mut cells = markdown_table::split_row(raw)?;
                markdown_table::normalize_cells(&mut cells, ncols);
                Some(
                    cells
                        .into_iter()
                        .map(|cell| sanitize_inline(&cell))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Option<Vec<_>>>()?;
        let lines = markdown_table::render_table(&header, aligns, &body, self.width)?;
        Some(
            lines
                .iter()
                .map(|line| match line.kind {
                    // 横线与正文同色：只输出纯文本，不再单独上灰
                    RowKind::Border => line.text.clone(),
                    // 表头保留加粗，但颜色跟随正文（否则表头行内的 `│` 会与
                    // 其它行的竖线异色）
                    RowKind::Header => self.paint("\x1b[1m", &line.text),
                    RowKind::Body => line.text.clone(),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// 像表头的一行：含未转义竖线，且不是标题/引用/分割线（那些走块级语义）
fn table_header_candidate(raw: &str) -> bool {
    let trim = raw.trim_start();
    if trim.starts_with('#') || trim.starts_with('>') || is_horizontal_rule(trim) {
        return false;
    }
    markdown_table::split_row(raw).is_some()
}

fn is_horizontal_rule(trim: &str) -> bool {
    trim.len() >= 3 && trim.chars().all(|c| matches!(c, '-' | '*' | '_' | '='))
}

/// 表格排版宽度：TTY 用终端列数；plain（管道/重定向）按自然宽度输出。
/// 代码 token → ANSI 前缀（与 TUI `Theme::code_token_style` 语义一致）
fn code_token_ansi(tok: crate::syntax_highlight::Tok) -> &'static str {
    use crate::syntax_highlight::Tok;
    match tok {
        Tok::Comment => "\x1b[90m",
        Tok::String => "\x1b[32m",
        Tok::Number | Tok::Const => "\x1b[36m",
        Tok::Keyword => "\x1b[1;35m",
        Tok::Fn => "\x1b[1;34m",
        Tok::Type => "\x1b[1;36m",
        Tok::Plain | Tok::Punct => "",
    }
}

fn output_width(plain: bool) -> usize {
    if plain {
        return usize::MAX;
    }
    // 留一列：正好写满末列会触发终端自动换行，表格底边后多出一个空行
    crossterm::terminal::size()
        .ok()
        .map(|(w, _)| (w as usize).saturating_sub(1))
        .filter(|w| *w > 0)
        .unwrap_or(80)
}

/// 计算行首空格数（字节）。
pub(crate) fn leading_spaces(s: &str) -> usize {
    s.bytes().take_while(|b| *b == b' ').count()
}

/// 识别有序列表前缀，如 `1. ` 或 `1) `，返回 (序号, 剩余内容)。
pub(crate) fn ordered_head(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return None;
    }
    let sep = bytes[i];
    if sep != b'.' && sep != b')' {
        return None;
    }
    if i + 1 >= bytes.len() {
        return None;
    }
    Some((s[..i].to_string(), &s[i + 1..]))
}

/// 清洗行内 markdown 标记符号，保留纯文本可读性。
/// - 移除加粗/斜体星号（`**`、`*`）与加税前导`__`、反引号 `` ` ``
/// - 移除链接方括号 `[]`（目标 URL 的括号保留，便于查看地址）
pub(crate) fn sanitize_inline(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '*' | '`' | '[' | ']' => {}
            _ => out.push(c),
        }
    }
    // 移除成对出现的 `__斜体/粗体__` 标记，但保留单个 `_`（下划线常出现在文件名中）
    out = out.replace("__", "");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthChar;

    fn render(width: usize, text: &str) -> String {
        let mut md = MarkdownFormatter::for_test(width);
        let mut out = md.feed(text);
        out.push_str(&md.flush());
        out
    }

    /// 非 plain（真实终端）路径：代码高亮 / HTML 注释同源验证
    fn render_ansi(width: usize, text: &str) -> String {
        let mut md = MarkdownFormatter::for_test(width);
        md.plain = false;
        let mut out = md.feed(text);
        out.push_str(&md.flush());
        out
    }

    /// 剥掉 ANSI 转义，比较纯文本内容
    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c2 in chars.by_ref() {
                    if c2.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn width_of(line: &str) -> usize {
        line.chars().map(|c| c.width().unwrap_or(0)).sum()
    }

    fn block_widths(out: &str) -> Vec<usize> {
        out.lines()
            .filter(|l| l.starts_with(['┌', '├', '└', '│']))
            .map(width_of)
            .collect()
    }

    #[test]
    fn table_renders_aligned_box_and_hides_delimiter() {
        let out = render(
            60,
            "| 名称 | 状态 |\n|---|---|\n| alpha | OK |\n| 中文名字 | 失败 |\n",
        );
        assert!(!out.contains("|---"), "分隔行不应原样输出: {out:?}");
        assert!(out.contains('┌') && out.contains('┴'), "{out:?}");
        assert!(out.contains("│ 中文名字 │ 失败 │"), "{out:?}");
        let widths = block_widths(&out);
        assert!(!widths.is_empty());
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "表格每行显示宽度必须一致: {widths:?}\n{out}"
        );
        assert!(!out.contains('\x1b'), "plain 模式不应输出 ANSI: {out:?}");
    }

    /// 表格线与正文同色（与 TUI 同口径）：横线不再上灰、表头只加粗不改色，
    /// 表头行内的 `│` 与正文竖线一致，整张表只有一种线色。
    #[test]
    fn table_grid_lines_use_body_color() {
        let out = render_ansi(60, "| 名称 | 状态 |\n|---|---|\n| alpha | OK |\n");
        assert!(out.contains('┌'), "应渲染成框线表: {out:?}");
        assert!(!out.contains("\x1b[90m"), "表格横线不得再上灰色: {out:?}");
        assert!(
            !out.contains("36m"),
            "表头不得再上青色（会让表头内竖线异色）: {out:?}"
        );
        assert!(out.contains("\x1b[1m"), "表头保留加粗: {out:?}");
        // 表格行只允许出现「加粗」这一种 SGR，其余一律默认色
        for line in out.lines() {
            if !line.contains(['│', '┌', '├', '└', '─']) {
                continue;
            }
            let stripped = line.replace("\x1b[1m", "").replace("\x1b[0m", "");
            assert!(
                !stripped.contains('\x1b'),
                "表格行除加粗外不得再带颜色: {line:?}"
            );
        }
    }

    /// 总结块标记（2026-11-20）：REPL 与 TUI 同语义——开始标记画分隔线，
    /// 结束/方言/裸 <summary> 变体全部隐藏，正文原样保留。
    #[test]
    fn summary_markers_render_separator_and_hide_variants() {
        let out = render(
            60,
            "任务过程。\n<summary-start>\n## 任务完成\n- 修好了 A\n</summary-end>\n",
        );
        assert!(out.contains("════"), "开始标记应画分隔线: {out:?}");
        assert!(!out.contains("summary-start"), "标记不应外显: {out:?}");
        assert!(!out.contains("summary-end"), "标记不应外显: {out:?}");
        assert!(out.contains("任务完成"), "总结正文保留: {out:?}");
        assert!(out.contains("修好了 A"), "总结正文保留: {out:?}");

        // 方言与裸标签变体同样隐藏
        let out2 = render(
            60,
            "<summary_start>\n结论。\n<summary-end>\n</summary_end>\n</summary-start>\n",
        );
        for bad in [
            "<summary_start>",
            "<summary-end>",
            "</summary_end>",
            "</summary-start>",
        ] {
            assert!(!out2.contains(bad), "变体 {bad} 不应外显: {out2:?}");
        }
        assert!(out2.contains("结论。"));
        let out3 = render(60, "<summary>\n裸标签总结。\n</summary>\n");
        assert!(!out3.contains("<summary>"), "{out3:?}");
        assert!(!out3.contains("</summary>"), "{out3:?}");
        assert!(out3.contains("裸标签总结。"));
    }

    /// 代码块里的总结标签是字面示例内容，不得被隐藏/替换
    #[test]
    fn summary_markers_inside_code_block_stay_literal() {
        let out = render(60, "```text\n<summary-start>\n示例\n</summary-end>\n```\n");
        assert!(out.contains("<summary-start>"), "围栏内应保留: {out:?}");
        assert!(out.contains("</summary-end>"), "围栏内应保留: {out:?}");
    }

    #[test]
    fn alignment_from_delimiter_is_honoured() {
        let out = render(
            60,
            "| left | mid | right |\n|:---|:---:|---:|\n| a | b | c |\n",
        );
        assert!(
            out.lines().any(|l| l == "│ a    │  b  │     c │"),
            "{out:?}"
        );
    }

    #[test]
    fn table_is_buffered_until_the_block_ends() {
        let mut md = MarkdownFormatter::for_test(60);
        let mut out = String::new();
        for line in ["前文", "| a | b |", "|---|---|", "| 1 | 2 |"] {
            out.push_str(&md.feed(&format!("{line}\n")));
        }
        assert!(out.contains("前文"));
        assert!(!out.contains('┌'), "表格未结束前不应提前排版: {out:?}");
        out.push_str(&md.flush());
        assert!(out.contains('┌') && out.contains('┘'), "{out:?}");
    }

    #[test]
    fn blank_line_after_table_keeps_separation() {
        let out = render(60, "| a | b |\n|---|---|\n| 1 | 2 |\n\n结束。\n");
        assert!(out.contains("┘\n\n结束。"), "{out:?}");
    }

    #[test]
    fn pipe_text_without_delimiter_stays_plain() {
        let out = render(60, "用 a | b 表示或\n普通下一行\n");
        assert!(!out.contains('┌'), "{out:?}");
        assert!(out.contains("用 a | b 表示或"));
        assert!(out.contains("普通下一行"));
    }

    #[test]
    fn pipes_inside_code_block_are_not_tables() {
        let out = render(60, "```\n| a | b |\n|---|---|\n```\n");
        assert!(!out.contains('┌'), "{out:?}");
        assert!(out.contains("| a | b |"));
        assert!(out.contains("|---|---|"));
    }

    #[test]
    fn too_narrow_table_falls_back_to_source_lines() {
        let out = render(8, "| a | b | c |\n|---|---|---|\n| 1 | 2 | 3 |\n");
        assert!(!out.contains('┌'), "{out:?}");
        assert!(out.contains("| a | b | c |"));
        assert!(out.contains("|---|---|---|"));
        assert!(out.contains("| 1 | 2 | 3 |"));
    }

    #[test]
    fn wide_table_wraps_within_width() {
        let out = render(
            28,
            "| 名称 | 说明 |\n|---|---|\n| 中文名字 | 很长的说明文字，用来检查折行后的对齐情况 |\n",
        );
        assert!(block_widths(&out).iter().all(|w| *w <= 28), "{out:?}");
        let squeezed: String = out
            .chars()
            .filter(|c| !c.is_whitespace() && !"┌┬┐├┼┤└┴┘│─".contains(*c))
            .collect();
        assert!(
            squeezed.contains("很长的说明文字，用来检查折行后的对齐情况"),
            "{out:?}"
        );
    }

    #[test]
    fn buffered_table_lines_do_not_leak_blank_lines() {
        let out = render(
            60,
            "说明如下：\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n结束。\n",
        );
        assert!(out.starts_with("说明如下：\n\n┌"), "{out:?}");
        assert!(out.contains("┘\n\n结束。"), "{out:?}");
    }

    #[test]
    fn existing_markdown_is_unaffected() {
        let out = render(60, "# 标题\n\n- 项目\n1. 第一\n> 引用\n");
        assert!(out.contains("标题"));
        assert!(out.contains("• 项目"));
        assert!(out.contains("1. 第一"));
        assert!(out.contains("▍引用"));
        assert!(!out.contains('┌'));
    }

    #[test]
    fn code_block_gets_syntax_ansi_on_tty_and_dim_on_plain() {
        let src = "```rust\nlet x = 1;\n```\n";
        // 真实终端：关键字/数字各有 ANSI 色
        let out = render_ansi(60, src);
        assert!(out.contains("\x1b[1;35mlet\x1b[0m"), "{out:?}");
        assert!(out.contains("\x1b[36m1\x1b[0m"), "{out:?}");
        // plain（管道）路径输出无转义的干净纯文本（paint 在 plain 下剥 ANSI）
        let plain = render(60, src);
        assert_eq!(plain, "let x = 1;\n", "{plain:?}");
        // 两种路径的纯文本内容逐字一致（着色不改内容）
        assert_eq!(strip_ansi(&out), plain);
    }

    #[test]
    fn code_block_html_comments_are_literal_content() {
        // 代码块内的 `<!-- -->` 是字面内容，不剥离
        let out = render(60, "```text\n<!-- keep me -->\n```\n");
        assert!(out.contains("<!-- keep me -->"), "{out:?}");
    }

    #[test]
    fn html_comments_hidden_inline_and_across_lines() {
        let out = render(
            60,
            "before <!-- note --> after\n<!-- span\nning -->visible\n",
        );
        assert!(out.contains("before"), "{out:?}");
        assert!(out.contains("after"), "{out:?}");
        assert!(out.contains("visible"), "{out:?}");
        assert!(!out.contains("note"), "{out:?}");
        assert!(!out.contains("span"), "{out:?}");
        assert!(!out.contains("ning"), "{out:?}");
    }
}
