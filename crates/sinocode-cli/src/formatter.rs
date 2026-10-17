// =============================================================================
// SinoCode CLI - 终端 Markdown 渲染
// =============================================================================

use super::*;

// =============================================================================
// MarkdownFormatter - 终端流式 markdown 渲染器
// =============================================================================
/// 把模型输出的 Markdown 源码转换为终端友好的格式化文本（ANSI 颜色）。
///
/// 交互模式采用真正的流式输出（Token 逐个到达），无法等整段结束再渲染，
/// 因此这里**按行缓冲**：Token 累积到换行即将该行排版输出，既保持实时性，
/// 又能正确处理标题、列表、引用、分割线与代码块等行级 markdown 结构。
pub(crate) struct MarkdownFormatter {
    /// 尚未遇到换行的缓冲内容
    buf: String,
    /// 是否处于代码块内（由 ``` 围栏切换）
    in_code: bool,
    /// 是否为纯文本模式（stdout 非终端/管道时开启：不输出 ANSI 转义，仅剥离 markdown 符号）
    plain: bool,
}

impl MarkdownFormatter {
    pub(crate) fn new() -> Self {
        Self {
            buf: String::new(),
            in_code: false,
            // 仅当 stdout 是真实终端时才注入 ANSI 颜色；管道/重定向时输出干净纯文本
            plain: !std::io::stdout().is_terminal(),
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
            let _ = writeln!(out, "{}", self.render_line(&line));
        }
        out
    }

    /// 刷新最后一段未换行的缓冲（通常在输出结束时调用）。
    pub(crate) fn flush(&mut self) -> String {
        if self.buf.is_empty() {
            return String::new();
        }
        let line = std::mem::take(&mut self.buf);
        format!("{}\n", self.render_line(&line))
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
        let trim = raw.trim_start();

        // 代码围栏：切换代码块状态，围栏行本身不打印
        if trim.starts_with("```") || trim.starts_with("~~~") {
            self.in_code = !self.in_code;
            return String::new();
        }
        // 代码块内：整体变暗
        if self.in_code {
            return self.paint("\x1b[90m", raw);
        }
        // 空行
        if trim.is_empty() {
            return String::new();
        }
        // 标题：#+ 空格 + 内容 => 青蓝色加粗
        if trim.starts_with('#') {
            let heading = sanitize_inline(trim.trim_start_matches('#').trim_start());
            return self.paint("\x1b[1;36m", &heading.to_string());
        }
        // 分割线：仅由 -/*/_/= 组成且至少 3 个
        if trim.chars().next().is_some()
            && trim.len() >= 3
            && trim
                .chars()
                .all(|c| c == '-' || c == '*' || c == '_' || c == '=')
        {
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

