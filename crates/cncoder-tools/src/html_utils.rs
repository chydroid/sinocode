// =============================================================================
// HTML 转换辅助函数（轻量级实现，不引入额外依赖）
// =============================================================================
// 从 executor.rs 抽取的纯函数模块，负责将 HTML 内容转换为纯文本或 Markdown。
// 与执行器状态完全解耦，便于独立测试与复用。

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

/// 将 HTML 转为简易 Markdown：保留标题、列表、链接、代码块、段落结构
pub fn html_to_markdown(html: &str) -> String {
    // 1. 去除 script/style/head
    let without_scripts = strip_html_blocks(html, &["script", "style", "noscript", "head"]);

    // 2. 提取 <title> 用于首行（若有）
    let title = extract_first_match(html, &["title"]).map(|t| format!("# {}\n\n", t.trim()));

    // 3. 逐标签替换为 Markdown 等价物
    //    注意：顺序很重要，先处理块级元素
    let mut s = without_scripts;

    // 代码块 <pre><code>...</code></pre>
    static PRE_CODE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pre_code_re = PRE_CODE_RE.get_or_init(|| {
        regex::Regex::new(r"(?is)<pre[^>]*>[\s\S]*?<code[^>]*>([\s\S]*?)</code>[\s\S]*?</pre>")
            .unwrap()
    });
    s = pre_code_re
        .replace_all(&s, |c: &regex::Captures| {
            format!("\n```\n{}\n```\n", decode_html_entities(&c[1]))
        })
        .to_string();
    // 独立 <pre>
    static PRE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pre_re =
        PRE_RE.get_or_init(|| regex::Regex::new(r"(?is)<pre[^>]*>([\s\S]*?)</pre>").unwrap());
    s = pre_re
        .replace_all(&s, |c: &regex::Captures| {
            format!("\n```\n{}\n```\n", decode_html_entities(&c[1]))
        })
        .to_string();
    // 行内 <code>
    static CODE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let code_re =
        CODE_RE.get_or_init(|| regex::Regex::new(r"(?is)<code[^>]*>([\s\S]*?)</code>").unwrap());
    s = code_re
        .replace_all(&s, |c: &regex::Captures| {
            format!("`{}`", decode_html_entities(&c[1]))
        })
        .to_string();

    // 标题 h1-h6
    static H_RE: [std::sync::OnceLock<regex::Regex>; 6] = [
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
    ];
    for (i, (tag, prefix)) in [
        ("h1", "# "),
        ("h2", "## "),
        ("h3", "### "),
        ("h4", "#### "),
        ("h5", "##### "),
        ("h6", "###### "),
    ]
    .iter()
    .enumerate()
    {
        let re = H_RE[i].get_or_init(|| {
            regex::Regex::new(&format!(r"(?is)<{}[^>]*>([\s\S]*?)</{}>", tag, tag)).unwrap()
        });
        s = re
            .replace_all(&s, |c: &regex::Captures| {
                format!("\n{}{}\n", prefix, html_to_text(&c[1]))
            })
            .to_string();
    }

    // 链接 <a href="...">text</a>
    static A_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let a_re = A_RE.get_or_init(|| {
        regex::Regex::new(r#"(?is)<a\s+[^>]*href=["']([^"']+)["'][^>]*>([\s\S]*?)</a>"#).unwrap()
    });
    s = a_re
        .replace_all(&s, |c: &regex::Captures| {
            let href = &c[1];
            let text = html_to_text(&c[2]);
            if text.is_empty() {
                format!("[{}]({})", href, href)
            } else {
                format!("[{}]({})", text, href)
            }
        })
        .to_string();

    // 图片 <img src="..." alt="...">
    static IMG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let img_re = IMG_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?is)<img\s+[^>]*src=["']([^"']+)["'][^>]*alt=["']([^"']*)["'][^>]*/??>"#,
        )
        .unwrap()
    });
    s = img_re
        .replace_all(&s, |c: &regex::Captures| format!("![{}]({})", &c[2], &c[1]))
        .to_string();
    static IMG_RE2: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let img_re2 = IMG_RE2.get_or_init(|| {
        regex::Regex::new(r#"(?is)<img\s+[^>]*src=["']([^"']+)["'][^>]*/??>"#).unwrap()
    });
    s = img_re2
        .replace_all(&s, |c: &regex::Captures| format!("![]({})", &c[1]))
        .to_string();

    // 列表 <ul>/<ol> + <li>
    static LI_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let li_re = LI_RE.get_or_init(|| regex::Regex::new(r"(?is)<li[^>]*>([\s\S]*?)</li>").unwrap());
    s = li_re
        .replace_all(&s, |c: &regex::Captures| {
            format!("\n- {}", html_to_text(&c[1]).replace('\n', " "))
        })
        .to_string();
    static UL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ul_re = UL_RE.get_or_init(|| regex::Regex::new(r"(?is)</?[uo]l[^>]*>").unwrap());
    s = ul_re.replace_all(&s, "\n").to_string();

    // 引用 <blockquote>
    static BQ_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let bq_re = BQ_RE.get_or_init(|| {
        regex::Regex::new(r"(?is)<blockquote[^>]*>([\s\S]*?)</blockquote>").unwrap()
    });
    s = bq_re
        .replace_all(&s, |c: &regex::Captures| {
            let inner = html_to_text(&c[1]);
            let quoted: Vec<String> = inner.lines().map(|l| format!("> {}", l)).collect();
            format!("\n{}\n", quoted.join("\n"))
        })
        .to_string();

    // 段落 <p> 和 <br>
    static P_CLOSE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let p_re = P_CLOSE_RE.get_or_init(|| regex::Regex::new(r"(?is)</p>").unwrap());
    s = p_re.replace_all(&s, "\n\n").to_string();
    static P_OPEN_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let p_open_re = P_OPEN_RE.get_or_init(|| regex::Regex::new(r"(?is)<p[^>]*>").unwrap());
    s = p_open_re.replace_all(&s, "").to_string();
    static BR_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let br_re = BR_RE.get_or_init(|| regex::Regex::new(r"(?is)<br\s*/?>").unwrap());
    s = br_re.replace_all(&s, "\n").to_string();

    // 强调 <strong>/<b> → **, <em>/<i> → *
    static STRONG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let strong_re =
        STRONG_RE.get_or_init(|| regex::Regex::new(r"(?is)</?(?:strong|b)[^>]*>").unwrap());
    s = strong_re.replace_all(&s, "**").to_string();
    static EM_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let em_re = EM_RE.get_or_init(|| regex::Regex::new(r"(?is)</?(?:em|i)[^>]*>").unwrap());
    s = em_re.replace_all(&s, "*").to_string();

    // 去除剩余所有 HTML 标签
    static TAG_RE2: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tag_re = TAG_RE2.get_or_init(|| regex::Regex::new(r"<[^>]+>").unwrap());
    s = tag_re.replace_all(&s, "").to_string();

    // 解码 HTML 实体
    s = decode_html_entities(&s);

    // 压缩 3+ 连续换行为 2 个
    static BLANK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let blank_re = BLANK_RE.get_or_init(|| regex::Regex::new(r"\n{3,}").unwrap());
    s = blank_re.replace_all(&s, "\n\n").to_string();

    let body = s.trim().to_string();
    if let Some(t) = title {
        format!("{}\n{}", t, body)
    } else {
        body
    }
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
