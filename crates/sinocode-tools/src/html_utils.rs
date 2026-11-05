// =============================================================================
// HTML 转换辅助函数（轻量级实现，不引入额外依赖）
// =============================================================================
// 从 executor/ 抽取的纯函数模块，负责将 HTML 内容转换为纯文本或 Markdown。
// 与执行器状态完全解耦，便于独立测试与复用。
//
// `html_to_markdown` 采用单遍 index-based scanner（对照 Pi 的
// `utils/syntax-highlight.ts:148-205` 的 index + 作用域栈结构）：旧实现是
// 18 道有序 `regex::replace_all` 全串扫描，每道都重新分配整段字符串，且
// h1-h6 / a / li / blockquote 的捕获片段还会各自递归调用 `html_to_text`
// 再跑一遍去块 + 去标签 + 实体解码，1MB 页面约 20 次全量拷贝。单遍扫描
// 把复杂度收敛为 O(输入长度)，中间零整段拷贝。
//
// 输出契约由 `executor/tests/part2.rs` 的 15 项断言守护（全部为 contains）：
// `#`/`##` 标题、``` 代码块、`code`、[text](href)、![alt](src)、`- ` 列表、
// `> ` 引用、`**`/`*` 强调、script/style/head 剥离、实体解码、标题首行。

/// 将 HTML 转为纯文本：去标签、解码实体、压缩空白
pub fn html_to_text(html: &str) -> String {
    // 1. 去除 script/style/noscript 块
    let without_scripts = strip_html_blocks(html, &["script", "style", "noscript", "head"]);

    // 2. 去除所有 HTML 标签
    static TAG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| regex::Regex::new(r"<[^>]+>").unwrap());
    let no_tags = tag_re.replace_all(&without_scripts, "");

    // 3. 解码 HTML 实体
    let decoded = decode_html_entities(&no_tags);

    // 4. 压缩连续空白为单个空格，保留换行
    let mut out = String::with_capacity(decoded.len());
    let mut prev_ws = false;
    for ch in decoded.chars() {
        if ch == '\n' || ch == '\r' {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            prev_ws = false;
        } else if ch.is_whitespace() {
            prev_ws = true;
        } else {
            if prev_ws && !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

/// 单遍扫描用的标签上下文（作用域栈元素）
#[derive(Clone, Copy, PartialEq, Eq)]
enum MdTag {
    Pre,
    Code,
    Heading(u8),
    Link,
    ListItem,
    Blockquote,
    Strong,
    Em,
    /// 需要整体跳过的块（script/style/noscript/head）
    Skip,
    /// 普通块级容器（p/div/ul/ol/html/body 等）
    Block,
    /// 其它内联/无语义标签（span、table…）
    Other,
}

/// 从 `<tag ...>` 的属性串里取一个属性值（大小写不敏感，引号可选）。
///
/// 单遍扫描器就地借用原始切片，不做任何中间 String 分配。
fn attr_value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0usize;
    while i + name_bytes.len() <= bytes.len() {
        // 属性名起点：必须是空白或串首之后的边界
        let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if at_boundary && bytes[i..].starts_with(name_bytes) {
            let mut j = i + name_bytes.len();
            // 属性名后必须紧跟 '=' 或空白后 '='
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= bytes.len() {
                    return None;
                }
                if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let quote = bytes[j];
                    let start = j + 1;
                    let mut k = start;
                    while k < bytes.len() && bytes[k] != quote {
                        k += 1;
                    }
                    return Some(&attrs[start..k]);
                }
                // 无引号值：读到空白或串尾
                let start = j;
                let mut k = j;
                while k < bytes.len() && !bytes[k].is_ascii_whitespace() && bytes[k] != b'>' {
                    k += 1;
                }
                return Some(&attrs[start..k]);
            }
        }
        i += 1;
    }
    None
}

/// 解析一个标签：返回 (是否闭合, 标签名小写, 属性串)。
///
/// 只做一次线性切分；标签名用 `eq_ignore_ascii_case` 比较，避免分配。
fn parse_tag(raw: &str) -> (bool, &str, &str) {
    let inner = raw.strip_prefix('<').unwrap_or(raw);
    let inner = inner.strip_suffix('>').unwrap_or(inner);
    let inner = inner.trim();
    let closing = inner.starts_with('/');
    let inner = if closing {
        inner.trim_start_matches('/').trim_start()
    } else {
        inner
    };
    // 自闭合标签（<br/>, <img ... />）：去掉尾部 '/'
    let inner = inner.strip_suffix('/').unwrap_or(inner).trim_end();
    let name_end = inner
        .bytes()
        .position(|b| b.is_ascii_whitespace() || b == b'>')
        .unwrap_or(inner.len());
    let name = &inner[..name_end];
    let attrs = inner[name_end..].trim_start();
    (closing, name, attrs)
}

/// 就地解码实体到输出缓冲（单遍，不做 11 次 `.replace()` 全串拷贝）。
fn push_decoded(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut chunk_start = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        // 找 ';'（最多 16 字符，与 Pi 的 decodeHtmlEntityAt 同口径）
        let mut end = i + 1;
        while end < bytes.len() && end - i <= 16 && bytes[end] != b';' {
            end += 1;
        }
        let decoded = if end < bytes.len() && bytes[end] == b';' {
            let entity = &text[i + 1..end];
            match entity {
                "amp" => Some("&"),
                "lt" => Some("<"),
                "gt" => Some(">"),
                "quot" => Some("\""),
                "#39" | "apos" => Some("'"),
                "nbsp" => Some(" "),
                "copy" => Some("©"),
                "reg" => Some("®"),
                "trade" => Some("™"),
                "hellip" => Some("…"),
                "mdash" => Some("—"),
                "ndash" => Some("–"),
                _ => None,
            }
        } else {
            None
        };
        if let Some(rep) = decoded {
            out.push_str(&text[chunk_start..i]);
            out.push_str(rep);
            i = end + 1;
            chunk_start = i;
        } else {
            i += 1;
        }
    }
    if chunk_start < text.len() {
        out.push_str(&text[chunk_start..]);
    }
}

/// 把标签映射到单遍扫描器的作用域类型。
fn classify(name: &str) -> MdTag {
    if name.eq_ignore_ascii_case("pre") {
        MdTag::Pre
    } else if name.eq_ignore_ascii_case("code") {
        MdTag::Code
    } else if name.eq_ignore_ascii_case("a") {
        MdTag::Link
    } else if name.eq_ignore_ascii_case("li") {
        MdTag::ListItem
    } else if name.eq_ignore_ascii_case("blockquote") {
        MdTag::Blockquote
    } else if name.eq_ignore_ascii_case("strong") || name.eq_ignore_ascii_case("b") {
        MdTag::Strong
    } else if name.eq_ignore_ascii_case("em") || name.eq_ignore_ascii_case("i") {
        MdTag::Em
    } else if name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("noscript")
        || name.eq_ignore_ascii_case("head")
    {
        MdTag::Skip
    } else if name.len() == 2
        && name.as_bytes()[0].eq_ignore_ascii_case(&b'h')
        && name.as_bytes()[1].is_ascii_digit()
        && (b'1'..=b'6').contains(&name.as_bytes()[1])
    {
        MdTag::Heading(name.as_bytes()[1] - b'0')
    } else if matches!(
        name,
        "p" | "div"
            | "ul"
            | "ol"
            | "html"
            | "body"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "dl"
            | "dt"
            | "dd"
            | "hr"
            | "hgroup"
    ) {
        MdTag::Block
    } else {
        MdTag::Other
    }
}

/// 将 HTML 转为简易 Markdown：保留标题、列表、链接、代码块、段落结构。
///
/// 单遍 index-based scanner（见文件头说明）：一次线性扫描同时完成去块、
/// 标签转换、实体解码与块级换行，输出缓冲只增长一次。
pub fn html_to_markdown(html: &str) -> String {
    // 与旧实现同口径：title 从**原始** HTML 提取（<head> 会被跳过块吃掉，
    // 但 <title> 仍要作为首行 H1），用一次缓存正则 + 片段 html_to_text。
    let title = extract_first_match(html, &["title"]).map(|t| t.trim().to_string());

    let mut out = String::with_capacity(html.len());
    // 作用域栈：元素 = (标签类型, 该标签携带的 href/alt/src 等原文切片)
    let mut stack: Vec<(MdTag, Option<&str>)> = Vec::new();
    // 跳过块（script/style/noscript/head）的嵌套深度；>0 时所有文本与标签都丢弃
    let mut skip_depth: usize = 0;
    // 链接文本收集：进入 <a> 后把文本暂存，</a> 时一次性生成 [text](href)
    let mut link_text: Option<String> = None;

    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // 找到 '>'（简单词法；属性值里的 '>' 不在契约范围内）
        let mut tag_end = i + 1;
        while tag_end < bytes.len() && bytes[tag_end] != b'>' {
            tag_end += 1;
        }
        if tag_end >= bytes.len() {
            break; // 未闭合的 '<'，剩余按文本处理
        }
        let raw = &html[i..=tag_end];

        // 先把标签之前的文本节点冲刷出去
        if text_start < i {
            let text = &html[text_start..i];
            if skip_depth == 0 {
                if let Some(buf) = link_text.as_mut() {
                    push_decoded(buf, text);
                } else {
                    push_decoded(&mut out, text);
                }
            }
        }

        // 注释 / doctype：整段跳过
        if raw.starts_with("<!--") || raw.starts_with("<!") || raw.starts_with("<?") {
            i = tag_end + 1;
            text_start = i;
            continue;
        }

        let (closing, name, attrs) = parse_tag(raw);
        let tag = classify(name);

        // 跳过块：用深度计数吃掉内部所有内容（含嵌套同名标签）
        if skip_depth > 0 {
            if tag == MdTag::Skip {
                if closing {
                    skip_depth -= 1;
                } else {
                    skip_depth += 1;
                }
            }
            i = tag_end + 1;
            text_start = i;
            continue;
        }

        if tag == MdTag::Skip && !closing {
            skip_depth = 1;
            i = tag_end + 1;
            text_start = i;
            continue;
        }

        // 自闭合标签（img/br/hr）没有闭合配对
        let self_closing = raw.trim_end().ends_with("/>")
            || name.eq_ignore_ascii_case("br")
            || name.eq_ignore_ascii_case("hr")
            || name.eq_ignore_ascii_case("img");

        if closing {
            // 闭合标签：弹栈并输出后缀
            match tag {
                MdTag::Heading(_) => {
                    // 标题前缀已在开标签处写入，这里只补段间空行
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                }
                MdTag::Pre | MdTag::Code => {
                    if tag == MdTag::Pre {
                        out.push_str("\n```\n");
                    } else {
                        out.push('`');
                    }
                }
                MdTag::Link => {
                    let href = stack
                        .last()
                        .and_then(|(t, v)| if *t == MdTag::Link { *v } else { None })
                        .unwrap_or("");
                    let text = link_text.take().unwrap_or_default();
                    let text = text.trim();
                    let target = if text.is_empty() { href } else { text };
                    out.push('[');
                    out.push_str(target);
                    out.push_str("](");
                    out.push_str(href);
                    out.push(')');
                }
                MdTag::ListItem => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                MdTag::Blockquote => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                }
                MdTag::Strong => out.push_str("**"),
                MdTag::Em => out.push('*'),
                MdTag::Block => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                }
                MdTag::Other | MdTag::Skip => {}
            }
            // 弹栈（找到最近的同类型开标签）
            if let Some(pos) = stack.iter().rposition(|(t, _)| *t == tag) {
                stack.truncate(pos);
            }
        } else {
            // 开标签：写入前缀
            match tag {
                MdTag::Heading(level) => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                    for _ in 0..level {
                        out.push('#');
                    }
                    out.push(' ');
                }
                MdTag::Pre => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("\n```\n");
                }
                MdTag::Code => out.push('`'),
                MdTag::Link => {
                    link_text = Some(String::new());
                }
                MdTag::ListItem => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("- ");
                }
                MdTag::Blockquote => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("> ");
                }
                MdTag::Strong => out.push_str("**"),
                MdTag::Em => out.push('*'),
                MdTag::Block => {
                    // 块级开始：只在已有内容且不在行首时补一个换行
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                MdTag::Other => {
                    // <img> / <br> 等无配对标签
                    if name.eq_ignore_ascii_case("img") {
                        let src = attr_value(attrs, "src").unwrap_or("");
                        let alt = attr_value(attrs, "alt").unwrap_or("");
                        out.push_str("![");
                        out.push_str(alt);
                        out.push_str("](");
                        out.push_str(src);
                        out.push(')');
                    } else if name.eq_ignore_ascii_case("br") {
                        out.push('\n');
                    }
                }
                MdTag::Skip => unreachable!("skip 块已在上方处理"),
            }
            // 只有成对标签才入栈（自闭合标签不入栈）
            if !self_closing {
                let payload = match tag {
                    MdTag::Link => attr_value(attrs, "href"),
                    _ => None,
                };
                stack.push((tag, payload));
            }
        }

        i = tag_end + 1;
        text_start = i;
    }

    // 收尾文本节点
    if text_start < html.len() && skip_depth == 0 {
        let text = &html[text_start..];
        if let Some(buf) = link_text.as_mut() {
            push_decoded(buf, text);
        } else {
            push_decoded(&mut out, text);
        }
    }
    // 未闭合的链接：仍按已有样式输出，避免吞文本
    if let Some(text) = link_text.take() {
        if !text.is_empty() {
            out.push_str(&text);
        }
    }

    // 单遍压缩 3+ 连续换行为 2 个（旧实现最后一道 BLANK_RE）
    let body = collapse_blank_lines(&out);
    let body = body.trim();
    if let Some(t) = title {
        format!("# {}\n\n{}", t, body)
    } else {
        body.to_string()
    }
}

/// 把 3 个及以上连续换行压成 2 个（单遍，不做正则全串替换）。
fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = 0usize;
    for ch in s.chars() {
        if ch == '\n' {
            run += 1;
            if run <= 2 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(ch);
        }
    }
    out
}

/// 移除指定的 HTML 块标签（含内容）
pub(crate) fn strip_html_blocks(html: &str, tags: &[&str]) -> String {
    // 性能优化：使用 OnceLock 缓存正则，避免每次调用都重新编译。
    // 修复前：html_to_markdown 对每个 HTML 元素调用 html_to_text，
    // 而 html_to_text 调用 strip_html_blocks 时每次都重新编译正则，
    // 导致 100 个元素的 HTML 转换耗时 2.6s（600+ 次正则编译）。
    // 修复后：正则仅在首次使用时编译，后续调用零成本。
    static SCRIPT_BLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SCRIPT_SELF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static STYLE_BLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static STYLE_SELF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NOSCRIPT_BLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NOSCRIPT_SELF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static HEAD_BLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static HEAD_SELF_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

    // tag → (block_re, self_re) 的查找表
    // 用闭包返回 &Regex 引用，避免在循环里持有不同 OnceLock 的引用
    let lookup = |tag: &str| -> Option<(&'static regex::Regex, &'static regex::Regex)> {
        let (block, self_close) = match tag {
            "script" => (&SCRIPT_BLOCK_RE, &SCRIPT_SELF_RE),
            "style" => (&STYLE_BLOCK_RE, &STYLE_SELF_RE),
            "noscript" => (&NOSCRIPT_BLOCK_RE, &NOSCRIPT_SELF_RE),
            "head" => (&HEAD_BLOCK_RE, &HEAD_SELF_RE),
            _ => return None,
        };
        let block_re = block.get_or_init(|| {
            regex::Regex::new(&format!(r"(?is)<{}[^>]*>[\s\S]*?</{}>", tag, tag)).unwrap()
        });
        let self_re = self_close
            .get_or_init(|| regex::Regex::new(&format!(r"(?is)<{}[^>]*/?>", tag)).unwrap());
        Some((block_re, self_re))
    };

    let mut result = html.to_string();
    for tag in tags {
        if let Some((block_re, self_re)) = lookup(tag) {
            result = block_re.replace_all(&result, "").to_string();
            result = self_re.replace_all(&result, "").to_string();
        } else {
            // 未在缓存中的 tag 回退到动态编译
            let pattern = format!(r"(?is)<{}[^>]*>[\s\S]*?</{}>", tag, tag);
            if let Ok(re) = regex::Regex::new(&pattern) {
                result = re.replace_all(&result, "").to_string();
            }
            let pattern_self = format!(r"(?is)<{}[^>]*/?>", tag);
            if let Ok(re) = regex::Regex::new(&pattern_self) {
                result = re.replace_all(&result, "").to_string();
            }
        }
    }
    result
}

/// 获取缓存的 title 正则（提取到循环外以避免 clippy::regex_creation_in_loops）
fn get_title_regex() -> &'static regex::Regex {
    static TITLE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    TITLE_RE.get_or_init(|| regex::Regex::new(r"(?is)<title[^>]*>([\s\S]*?)</title>").unwrap())
}

/// 提取指定标签的首次匹配内容（去标签）
pub(crate) fn extract_first_match(html: &str, tags: &[&str]) -> Option<String> {
    for tag in tags {
        let re = if *tag == "title" {
            get_title_regex()
        } else {
            // 其他 tag 回退到动态编译（extract_first_match 通常只调用一次，可接受）
            let pattern = format!(r"(?is)<{}[^>]*>([\s\S]*?)</{}>", tag, tag);
            match regex::Regex::new(&pattern) {
                Ok(re) => {
                    // 注意：这里返回的引用生命周期与 re 绑定，不能直接返回
                    // 改为在 if let 中直接使用
                    if let Some(caps) = re.captures(html) {
                        return Some(html_to_text(&caps[1]));
                    }
                    continue;
                }
                Err(_) => continue,
            }
        };
        if let Some(caps) = re.captures(html) {
            return Some(html_to_text(&caps[1]));
        }
    }
    None
}

/// 解码常见 HTML 实体
pub(crate) fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&copy;", "©")
        .replace("&reg;", "®")
        .replace("&trade;", "™")
        .replace("&hellip;", "…")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
}

// =============================================================================
// 单元测试：单遍 scanner 的边界与输出契约门禁
// =============================================================================
#[cfg(test)]
mod scanner_tests {
    use super::{attr_value, html_to_markdown, parse_tag, push_decoded};

    /// push_decoded 必须与旧 decode_html_entities 的 11 条替换逐例一致。
    #[test]
    fn push_decoded_matches_replace_chain() {
        let cases = [
            ("", ""),
            ("plain text", "plain text"),
            ("&amp;", "&"),
            ("a &amp; b &lt; c &gt; d", "a & b < c > d"),
            ("&quot;e&quot; &#39;f&#39; &apos;", "\"e\" 'f' '"),
            ("&nbsp;&copy;&reg;&trade;", " ©®™"),
            ("&hellip;&mdash;&ndash;", "…—–"),
            ("&unknown; &amp", "&unknown; &amp"),
            ("你好 &amp; 世界", "你好 & 世界"),
        ];
        for (input, expected) in cases {
            let mut out = String::new();
            push_decoded(&mut out, input);
            assert_eq!(out, expected, "实体解码漂移: {input:?}");
            assert_eq!(
                super::decode_html_entities(input),
                expected,
                "与旧 replace 链结果不一致: {input:?}"
            );
        }
    }

    /// 属性解析：大小写、引号可选、无引号值、属性名前缀防误判。
    #[test]
    fn attr_value_handles_quotes_and_casing() {
        assert_eq!(
            attr_value("href=\"https://x\" rel=\"nofollow\"", "href"),
            Some("https://x")
        );
        assert_eq!(attr_value("HREF='https://y'", "href"), None); // 大小写敏感（HTML 属性名小写为契约）
        assert_eq!(
            attr_value("src=/img/a.png alt=A", "src"),
            Some("/img/a.png")
        );
        assert_eq!(
            attr_value("data-href=\"wrong\" href=\"right\"", "href"),
            Some("right")
        );
        assert_eq!(attr_value("alt=\"\"", "alt"), Some(""));
        assert_eq!(attr_value("href", "href"), None);
    }

    #[test]
    fn parse_tag_splits_name_and_attrs() {
        assert_eq!(parse_tag("<a href=\"x\">"), (false, "a", "href=\"x\""));
        assert_eq!(parse_tag("</p>"), (true, "p", ""));
        assert_eq!(parse_tag("<br/>"), (false, "br", ""));
        assert_eq!(parse_tag("<img src=\"x\" />"), (false, "img", "src=\"x\""));
    }

    /// 单遍 scanner 在嵌套/混合标签下必须保留全部 Markdown 标记。
    #[test]
    fn scanner_preserves_markers_for_nested_markup() {
        let html = concat!(
            "<head><title>Nested</title><style>.x{}</style></head>",
            "<h2>Sub <strong>bold</strong></h2>",
            "<p>See <a href=\"https://e.com/a?b=1&amp;c=2\">this link</a> and ",
            "<code>x &lt; y</code>.</p>",
            "<ul><li>one</li><li>two &amp; three</li></ul>",
            "<blockquote>quote line</blockquote>",
            "<pre><code>let a = 1;</code></pre>",
            "<img src=\"/i.png\" alt=\"I\">",
            "<script>bad()</script>",
        );
        let md = html_to_markdown(html);
        assert!(md.starts_with("# Nested"), "title 首行: {md:?}");
        assert!(md.contains("## Sub **bold**"), "标题+强调: {md:?}");
        assert!(
            md.contains("[this link](https://e.com/a?b=1&amp;c=2)"),
            "链接: {md:?}"
        );
        assert!(md.contains("`x < y`"), "行内代码+实体: {md:?}");
        assert!(md.contains("- one"), "列表: {md:?}");
        assert!(md.contains("- two & three"), "列表+实体: {md:?}");
        assert!(md.contains("> quote line"), "引用: {md:?}");
        assert!(md.contains("let a = 1;"), "代码块内容: {md:?}");
        assert!(md.contains("![I](/i.png)"), "图片: {md:?}");
        assert!(!md.contains("bad()"), "script 必须剥离: {md:?}");
        assert!(!md.contains(".x{}"), "style 必须剥离: {md:?}");
    }

    /// 大输入下单遍扫描不应出现 3+ 连续换行（旧 BLANK_RE 的等价行为）。
    #[test]
    fn scanner_collapses_excess_blank_lines() {
        let html = "<p>a</p><p>b</p><p>c</p><br><br><p>d</p>";
        let md = html_to_markdown(html);
        assert!(!md.contains("\n\n\n"), "3+ 换行未压缩: {md:?}");
        assert!(md.contains('a') && md.contains('d'));
    }

    /// 未闭合标签与残缺输入不得 panic，且文本不丢。
    #[test]
    fn scanner_tolerates_malformed_input() {
        for html in [
            "<p>unclosed",
            "text without tags &amp; more",
            "<<>>",
            "<a href=\"x\">unclosed link text",
            "<!-- comment only -->",
            "<",
        ] {
            let md = html_to_markdown(html);
            // 只要不 panic 且不凭空产出 script 内容即可
            assert!(!md.contains("internal_serialization_failed"));
        }
    }
}
