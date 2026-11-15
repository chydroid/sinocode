// =============================================================================
// SinoCode CLI - 轻量代码块语法高亮（对标 Pi：highlight.js 主题着色 + 块级缓存）
// =============================================================================
// Pi 的 TUI 用 highlight.js 给围栏代码块着色（`syntax-highlight.ts`），并把渲染
// 结果按块缓存（2026-11-04 `0f21a3319`）。SinoCode 此前 TUI 代码块整块单色
// （`chat_doc.rs` 的 `t.code`）、REPL 整块压暗（`formatter.rs` 的 `\x1b[90m`）
// ——模型输出的代码可读性明显落后。
//
// 不引 syntect 这类全量引擎（依赖重、编译慢），自写**单遍状态机 tokenizer**：
// 一行进 → token 序列出，跨行状态（块注释、Python 三引号）由调用方携带。
// 覆盖主流语言的注释/字符串/数字/关键字/常量/函数调用/类型七类语义，未识别
// 语言退化为通用模式（仅注释/字符串/数字/常量）。两个前端共用：
// - TUI：`tui/chat_doc.rs` 把 token 映射到主题色（`Theme::code_token_style`）；
// - REPL：`formatter.rs` 把 token 映射到 ANSI 转义。
//
// 设计取舍：
// - **保守优先于聪明**：识别错只是颜色难看，绝不能改变文本内容——所有路径
//   只切 token 边界，token 拼接与原文逐字符相等（测试逐条钉住）；
// - 关键字表只收高频词（每语言 ~40 个），生僻词靠大小写启发式兜底；
// - 行内未闭合的字符串/注释吃满本行，跨行状态交调用方。

/// 支持的语言（fence info 首个 token 归一化后命中；未命中退化为 [`Lang::Generic`]）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Rust,
    Js,
    Ts,
    Python,
    Go,
    Java,
    C,
    Cpp,
    CSharp,
    Json,
    Toml,
    Yaml,
    Shell,
    Sql,
    Html,
    Css,
    Ruby,
    Generic,
}

/// `rust`/`rs`、`c++`、`ts,no_run` 这类 fence 别名归一化到同一语言；未识别返回
/// Generic（仍做注释/字符串/数字/常量着色）。
pub(crate) fn lang_from_fence(info: &str) -> Lang {
    let first = info
        .split([',', ' ', '\t', ':'])
        .next()
        .unwrap_or("")
        .trim();
    lang_from_alias(first)
}

/// 目标文件路径 → 语言（diff 卡片按目标文件扩展名高亮；未识别退化为
/// [`Lang::Generic`]）。取最后一段路径的扩展名，目录名含点不影响。
pub(crate) fn lang_from_path(path: &str) -> Lang {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    lang_from_alias(ext)
}

/// fence 别名与文件扩展名共用一张表：两批别名高度重叠（`rs`/`py`/`ts`/`hpp`…），
/// 表里同时收录 fence 全名（`rust`/`python`…）与扩展名，两种入口各取所需。
fn lang_from_alias(first: &str) -> Lang {
    let first = first.trim().to_ascii_lowercase();
    match first.as_str() {
        "rust" | "rs" => Lang::Rust,
        "js" | "javascript" | "jsx" | "mjs" | "cjs" | "node" => Lang::Js,
        "ts" | "typescript" | "tsx" | "mts" | "cts" => Lang::Ts,
        "python" | "py" | "py3" | "python3" => Lang::Python,
        "go" | "golang" => Lang::Go,
        "java" => Lang::Java,
        "c" | "h" => Lang::C,
        "cpp" | "c++" | "cc" | "cxx" | "hpp" | "h++" => Lang::Cpp,
        "cs" | "csharp" | "c#" => Lang::CSharp,
        "json" | "jsonc" | "json5" => Lang::Json,
        "toml" => Lang::Toml,
        "yaml" | "yml" => Lang::Yaml,
        "sh" | "bash" | "shell" | "zsh" | "console" | "shell-session" => Lang::Shell,
        "sql" => Lang::Sql,
        "html" | "xml" | "vue" | "svelte" => Lang::Html,
        "css" | "scss" | "less" => Lang::Css,
        "ruby" | "rb" => Lang::Ruby,
        _ => Lang::Generic,
    }
}

/// token 语义类别（两个前端各自映射到主题色 / ANSI）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tok {
    /// 普通标识符/文本
    Plain,
    /// 语言关键字
    Keyword,
    /// 常量与字面量（true/false/None/NULL/全大写宏）
    Const,
    /// 字符串/字符
    String,
    /// 注释
    Comment,
    /// 数字
    Number,
    /// 函数调用（标识符后紧跟 `(`）、装饰器、宏
    Fn,
    /// 类型（首字母大写标识符）
    Type,
    /// 标点/运算符/空白
    Punct,
}

/// 跨行高亮状态（块注释、Python 三引号字符串）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HlState {
    /// 未闭合的块注释：结束标记（`*/` 或 `-->`）+ 嵌套深度（Rust 块注释可嵌套）
    pub block: Option<(&'static str, u32)>,
    /// 未闭合的三引号字符串（Python）：引号串（`"""` 或 `'''`）
    pub triple: Option<&'static str>,
}

struct LangCfg {
    line_comment: &'static [&'static str],
    /// (开始, 结束)
    block_comment: Option<(&'static str, &'static str)>,
    /// 块注释可嵌套（Rust）
    nested_block: bool,
    /// Python 风格三引号字符串
    triple_string: bool,
    keywords: &'static [&'static str],
    /// 关键字大小写不敏感（SQL：表内统一大写，匹配时转大写）
    upper_kw: bool,
    /// 大小写启发式：首字母大写 → Type（Generic/配置类关闭，避免噪声）
    case_types: bool,
}

const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "union",
    "unsafe", "use", "where", "while",
];
const JS_KW: &[&str] = &[
    "abstract",
    "any",
    "as",
    "async",
    "await",
    "boolean",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "implements",
    "import",
    "in",
    "infer",
    "instanceof",
    "interface",
    "is",
    "keyof",
    "let",
    "namespace",
    "new",
    "null",
    "number",
    "object",
    "of",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "satisfies",
    "set",
    "static",
    "string",
    "super",
    "switch",
    "symbol",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "unknown",
    "var",
    "void",
    "while",
    "yield",
];
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while",
    "with", "yield",
];
const GO_KW: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "false",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "iota",
    "map",
    "nil",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "true",
    "type",
    "var",
];
const JAVA_KW: &[&str] = &[
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "null",
    "package",
    "permits",
    "private",
    "protected",
    "public",
    "record",
    "return",
    "sealed",
    "short",
    "static",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "var",
    "void",
    "volatile",
    "while",
    "yield",
];
const C_KW: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
    "enum", "extern", "false", "float", "for", "goto", "if", "inline", "int", "long", "NULL",
    "register", "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch",
    "true", "typedef", "union", "unsigned", "void", "volatile", "while",
];
const CPP_KW: &[&str] = &[
    "alignas",
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constexpr",
    "continue",
    "decltype",
    "default",
    "delete",
    "do",
    "double",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "false",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "mutable",
    "namespace",
    "new",
    "nullptr",
    "operator",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
];
const CS_KW: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "base",
    "bool",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "decimal",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "event",
    "explicit",
    "extern",
    "false",
    "finally",
    "fixed",
    "float",
    "for",
    "foreach",
    "get",
    "goto",
    "if",
    "implicit",
    "in",
    "int",
    "interface",
    "internal",
    "is",
    "lock",
    "long",
    "namespace",
    "new",
    "null",
    "object",
    "operator",
    "out",
    "override",
    "params",
    "private",
    "protected",
    "public",
    "readonly",
    "record",
    "ref",
    "return",
    "sealed",
    "set",
    "short",
    "sizeof",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "uint",
    "ulong",
    "unsafe",
    "ushort",
    "using",
    "var",
    "virtual",
    "void",
    "volatile",
    "while",
    "yield",
];
const SQL_KW: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "CREATE",
    "TABLE",
    "ALTER",
    "DROP",
    "INDEX",
    "VIEW",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "FULL",
    "CROSS",
    "ON",
    "GROUP",
    "BY",
    "ORDER",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "AS",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IN",
    "EXISTS",
    "BETWEEN",
    "LIKE",
    "UNION",
    "ALL",
    "DISTINCT",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "DEFAULT",
    "CONSTRAINT",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "WITH",
    "RECURSIVE",
    "RETURNING",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "ASC",
    "DESC",
    "USING",
];
const SHELL_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "function", "return", "exit", "export", "local", "readonly", "set", "unset", "shift", "trap",
    "source", "alias", "echo", "cd", "eval", "exec", "in",
];
const RUBY_KW: &[&str] = &[
    "def",
    "end",
    "class",
    "module",
    "if",
    "elsif",
    "else",
    "unless",
    "while",
    "until",
    "for",
    "do",
    "begin",
    "rescue",
    "ensure",
    "raise",
    "return",
    "yield",
    "require",
    "require_relative",
    "attr_accessor",
    "attr_reader",
    "attr_writer",
    "nil",
    "true",
    "false",
    "self",
    "super",
    "new",
    "lambda",
    "proc",
    "and",
    "or",
    "not",
    "then",
    "case",
    "when",
];
const CSS_KW: &[&str] = &[
    "important",
    "media",
    "supports",
    "keyframes",
    "import",
    "font-face",
];
const GENERIC_KW: &[&str] = &["true", "false", "null", "nil", "None", "NULL", "undefined"];

fn cfg(lang: Lang) -> LangCfg {
    let mut c = LangCfg {
        line_comment: &["//"],
        block_comment: Some(("/*", "*/")),
        nested_block: false,
        triple_string: false,
        keywords: &[],
        upper_kw: false,
        case_types: true,
    };
    match lang {
        Lang::Rust => {
            c.keywords = RUST_KW;
            c.nested_block = true;
        }
        Lang::Js | Lang::Ts => c.keywords = JS_KW,
        Lang::Go => c.keywords = GO_KW,
        Lang::Java => c.keywords = JAVA_KW,
        Lang::C => c.keywords = C_KW,
        Lang::Cpp => c.keywords = CPP_KW,
        Lang::CSharp => c.keywords = CS_KW,
        Lang::Python => {
            c.line_comment = &["#"];
            c.block_comment = None;
            c.triple_string = true;
            c.keywords = PY_KW;
        }
        Lang::Json => {
            c.line_comment = &[];
            c.block_comment = None;
            c.keywords = GENERIC_KW;
            c.case_types = false;
        }
        Lang::Toml => {
            c.line_comment = &["#"];
            c.block_comment = None;
            c.keywords = &["true", "false"];
            c.case_types = false;
        }
        Lang::Yaml => {
            c.line_comment = &["#"];
            c.block_comment = None;
            c.keywords = &["true", "false", "null", "yes", "no", "on", "off"];
            c.case_types = false;
        }
        Lang::Shell => {
            c.line_comment = &["#"];
            c.block_comment = None;
            c.keywords = SHELL_KW;
            c.case_types = false;
        }
        Lang::Sql => {
            c.line_comment = &["--"];
            c.keywords = SQL_KW;
            c.upper_kw = true;
            c.case_types = false;
        }
        Lang::Html => {
            c.line_comment = &[];
            c.block_comment = Some(("<!--", "-->"));
            c.keywords = &[];
            c.case_types = false;
        }
        Lang::Css => {
            c.line_comment = &[];
            c.block_comment = Some(("/*", "*/"));
            c.keywords = CSS_KW;
            c.case_types = false;
        }
        Lang::Ruby => {
            c.line_comment = &["#"];
            c.block_comment = None;
            c.keywords = RUBY_KW;
        }
        Lang::Generic => {
            // 无标注 fence：只做注释（#/）+字符串+数字+常量的保守着色
            c.line_comment = &["#", "//"];
            c.block_comment = None;
            c.keywords = GENERIC_KW;
            c.case_types = false;
        }
    }
    c
}

/// 高亮一行：token 顺序追加到 `out`，跨行状态更新到 `state`
///
/// `out` 的元素是 `(类别, 文本)`，相邻同类合并；全部拼接后与输入逐字符相等
/// （只切边界不改内容）。
pub(crate) fn highlight_line(
    lang: Lang,
    line: &str,
    state: &mut HlState,
    out: &mut Vec<(Tok, String)>,
) {
    let c = cfg(lang);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    // HTML：上一个非空白字符是 '<'（或 '</'）→ 正在读标签名
    let mut after_lt = false;
    fn push(out: &mut Vec<(Tok, String)>, tok: Tok, text: String) {
        if let Some((last, buf)) = out.last_mut() {
            if *last == tok {
                buf.push_str(&text);
                return;
            }
        }
        out.push((tok, text));
    }

    // 1) 延续上一行的块注释
    if state.block.is_some() {
        let (start, end) = c.block_comment.unwrap_or(("/*", "*/"));
        let depth0 = state.block.unwrap().1;
        let (take, depth) = scan_block(&chars, i, start, end, c.nested_block, depth0);
        push(out, Tok::Comment, chars[i..take].iter().collect());
        if depth > 0 {
            state.block = Some((end, depth));
            return;
        }
        state.block = None;
        i = take;
    }
    // 2) 延续上一行的三引号字符串
    if let Some(q) = state.triple {
        match find_seq(&chars, i, q) {
            Some(pos) => {
                let take = pos + q.len();
                push(out, Tok::String, chars[i..take].iter().collect());
                i = take;
                state.triple = None;
            }
            None => {
                push(out, Tok::String, chars[i..].iter().collect());
                return;
            }
        }
    }

    while i < chars.len() {
        let ch = chars[i];

        // 行注释：到行尾
        if c.line_comment.iter().any(|m| starts_seq(&chars, i, m)) {
            push(out, Tok::Comment, chars[i..].iter().collect());
            return;
        }
        // 块注释开始
        if let Some((start, end)) = c.block_comment {
            if starts_seq(&chars, i, start) {
                let (take, depth) = scan_block(&chars, i, start, end, c.nested_block, 1);
                push(out, Tok::Comment, chars[i..take].iter().collect());
                i = take;
                if depth > 0 {
                    state.block = Some((end, depth));
                    return;
                }
                continue;
            }
        }
        // Python 三引号
        if c.triple_string
            && (ch == '"' || ch == '\'')
            && starts_seq(&chars, i, &ch.to_string().repeat(3))
        {
            let q: &'static str = if ch == '"' { "\"\"\"" } else { "'''" };
            match find_seq(&chars, i + 3, q) {
                Some(pos) => {
                    let take = pos + 3;
                    push(out, Tok::String, chars[i..take].iter().collect());
                    i = take;
                }
                None => {
                    push(out, Tok::String, chars[i..].iter().collect());
                    state.triple = Some(q);
                    return;
                }
            }
            continue;
        }
        // Rust 生命周期 'a 不是字符串（字符字面量 'a' / 转义 '\'' 仍是）
        if lang == Lang::Rust && ch == '\'' {
            let next_ident =
                i + 1 < chars.len() && (chars[i + 1].is_alphabetic() || chars[i + 1] == '_');
            let char_lit = i + 2 < chars.len() && chars[i + 2] == '\'';
            if next_ident && !char_lit {
                push(out, Tok::Punct, "'".to_string());
                i += 1;
                continue;
            }
        }
        // 字符串（含可选前缀 r/b/f/u/c、rust 原始串 r#"..."#）
        if ch == '"' || ch == '\'' {
            let take = scan_string(&chars, i, false, 0);
            push(out, Tok::String, chars[i..take].iter().collect());
            i = take;
            continue;
        }
        // 数字
        if ch.is_ascii_digit() {
            let take = scan_number(&chars, i);
            push(out, Tok::Number, chars[i..take].iter().collect());
            i = take;
            continue;
        }
        // 标识符/关键字
        if ch.is_alphabetic() || ch == '_' || ch == '$' || ch == '@' {
            let take = scan_ident(&chars, i);
            let word: String = chars[i..take].iter().collect();
            // 字符串前缀（r"..."、f"..."、b"..."、rust 原始串 r"..."）：
            // 与引号合并为一个 String token；rust 的 r/br 是原始串（无转义）
            if take < chars.len()
                && (chars[take] == '"' || chars[take] == '\'')
                && !word.is_empty()
                && word.len() <= 2
                && word
                    .chars()
                    .all(|p| matches!(p, 'r' | 'R' | 'b' | 'B' | 'f' | 'F' | 'u' | 'U' | 'c' | 'C'))
            {
                let is_rust_raw = lang == Lang::Rust && (word == "r" || word == "br");
                let s_take = scan_string(&chars, take, is_rust_raw, 0);
                push(
                    out,
                    Tok::String,
                    format!("{word}{}", chars[take..s_take].iter().collect::<String>()),
                );
                i = s_take;
                continue;
            }
            // rust 原始串 r#"..."#（可多层 #）：# 不在前缀合并分支的射程内
            if lang == Lang::Rust
                && (word == "r" || word == "br")
                && take < chars.len()
                && chars[take] == '#'
            {
                let mut j2 = take;
                let mut h = 0usize;
                while j2 < chars.len() && chars[j2] == '#' {
                    h += 1;
                    j2 += 1;
                }
                if h > 0 && j2 < chars.len() && (chars[j2] == '"' || chars[j2] == '\'') {
                    let s_take = scan_string(&chars, j2, true, h);
                    push(
                        out,
                        Tok::String,
                        format!("{word}{}", chars[take..s_take].iter().collect::<String>()),
                    );
                    i = s_take;
                    continue;
                }
            }
            // rust 宏 foo!() → 函数色
            if take < chars.len() && chars[take] == '!' && lang == Lang::Rust {
                push(out, Tok::Fn, format!("{word}!"));
                i = take + 1;
                continue;
            }
            let followed_by_paren = take < chars.len() && chars[take] == '(';
            let tok = if after_lt {
                Tok::Keyword // HTML 标签名
            } else {
                classify_word(&word, followed_by_paren, &c)
            };
            push(out, tok, word);
            after_lt = false;
            i = take;
            continue;
        }
        // 其余按标点单字符（相邻同类由 push 合并）
        push(out, Tok::Punct, ch.to_string());
        after_lt = ch == '<' || (ch == '/' && after_lt);
        i += 1;
    }
}

/// 单词分类：关键字 > 整型后缀类型 > 常量（true/全大写宏）> 类型（大写开头）
/// > 函数调用（跟 `(`，小写）> 普通
fn classify_word(word: &str, followed_by_paren: bool, c: &LangCfg) -> Tok {
    if c.upper_kw {
        // SQL：关键字大小写不敏感（表内统一大写）
        if c.keywords.contains(&word.to_ascii_uppercase().as_str()) {
            return match word.to_ascii_uppercase().as_str() {
                "NULL" => Tok::Const,
                _ => Tok::Keyword,
            };
        }
    } else if c.keywords.contains(&word) {
        return match word {
            "true" | "false" | "null" | "nil" | "None" | "NULL" | "undefined" | "iota" => {
                Tok::Const
            }
            _ => Tok::Keyword,
        };
    }
    // Rust/C 整型后缀类型（u32/i64/f64/usize…）
    if matches!(
        word,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f16"
            | "f32"
            | "f64"
            | "f128"
    ) {
        return Tok::Type;
    }
    let first = word.chars().next().unwrap_or(' ');
    if first == '@' {
        return Tok::Fn; // 装饰器/注解
    }
    if word.len() >= 2
        && word
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch == '_' || ch.is_ascii_digit())
        && word.chars().any(|ch| ch.is_ascii_uppercase())
    {
        return Tok::Const; // MAX_SIZE 类宏常量
    }
    if c.case_types && first.is_uppercase() {
        // 大写开头优先按类型（Foo() 是构造调用，不是函数）
        return Tok::Type;
    }
    if followed_by_paren {
        return Tok::Fn;
    }
    Tok::Plain
}

/// 块注释扫描：返回 (消费到的下标, 未闭合的嵌套深度)
///
/// `depth0` 是进入本函数前已打开的层数（延续行 >0，开注释行 =1）。
/// 仅 Rust 嵌套；其余语言到结束标记为止，找不到就吃满行。
fn scan_block(
    chars: &[char],
    from: usize,
    start: &str,
    end: &str,
    nested: bool,
    depth0: u32,
) -> (usize, u32) {
    let start_len = start.chars().count();
    let end_len = end.chars().count();
    let mut j = from;
    let mut depth = depth0;
    if nested {
        if depth0 == 1 {
            j = from + start_len; // 开注释行：跳过起始标记再扫
        }
        while j < chars.len() {
            if starts_seq(chars, j, start) {
                depth += 1;
                j += start_len;
            } else if starts_seq(chars, j, end) {
                depth -= 1;
                j += end_len;
                if depth == 0 {
                    return (j, 0);
                }
            } else {
                j += 1;
            }
        }
        return (chars.len(), depth);
    }
    match find_seq(
        chars,
        if depth0 == 1 { from + start_len } else { from },
        end,
    ) {
        Some(pos) => (pos + end_len, 0),
        None => (chars.len(), depth),
    }
}

/// 从 `i` 扫描标识符（至少消费 1 个字符；`@` 开头的装饰器一并吞进单词）
fn scan_ident(chars: &[char], i: usize) -> usize {
    let mut j = i + 1; // 首字符已判定为标识符字符
    while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '$') {
        j += 1;
    }
    j
}

/// 从 `i`（引号处）扫描字符串字面量的结束下标（行内未闭合就吃满行）
///
/// `raw`：rust 原始串——禁用 `\` 转义、关闭要求 `hashes` 个 `#`；
/// `hashes`：`r#"..."#` 中引号**前**的 `#` 数量（0 = 普通字符串）。
fn scan_string(chars: &[char], i: usize, raw: bool, hashes: usize) -> usize {
    let quote = chars[i];
    let mut j = i + 1;
    while j < chars.len() {
        let ch = chars[j];
        if ch == '\\' && !raw && j + 1 < chars.len() {
            j += 2;
            continue;
        }
        if ch == quote {
            if hashes > 0 {
                // 原始串要求等量 "#"* 结尾
                let mut k = j + 1;
                let mut seen = 0usize;
                while k < chars.len() && chars[k] == '#' && seen < hashes {
                    k += 1;
                    seen += 1;
                }
                if seen == hashes {
                    return k;
                }
                j = k;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    chars.len()
}

/// 从 `i` 扫描数字字面量（十六进制/下划线/小数/指数/类型后缀）
fn scan_number(chars: &[char], i: usize) -> usize {
    let mut j = i;
    if chars[j] == '0' && j + 1 < chars.len() && (chars[j + 1] == 'x' || chars[j + 1] == 'X') {
        j += 2;
        while j < chars.len() {
            if chars[j].is_ascii_hexdigit() {
                j += 1;
            } else if chars[j] == '_' && j + 1 < chars.len() && chars[j + 1].is_ascii_hexdigit() {
                j += 1; // 数字间分隔下划线
            } else {
                break;
            }
        }
        // rust 风格后缀 _u32 / u32 / i64 / b1010（Go 的 0x1p-2 不误伤）
        if j < chars.len()
            && matches!(
                chars[j],
                '_' | 'u' | 'i' | 'f' | 'b' | 'o' | 'U' | 'I' | 'F'
            )
        {
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
        }
        return j;
    }
    let mut seen_dot = false;
    while j < chars.len() {
        let ch = chars[j];
        if ch.is_ascii_digit() || ch == '_' {
            j += 1;
        } else if ch == '.' && !seen_dot && j + 1 < chars.len() && chars[j + 1].is_ascii_digit() {
            seen_dot = true;
            j += 1;
        } else if (ch == 'e' || ch == 'E')
            && j + 1 < chars.len()
            && (chars[j + 1].is_ascii_digit()
                || ((chars[j + 1] == '+' || chars[j + 1] == '-')
                    && j + 2 < chars.len()
                    && chars[j + 2].is_ascii_digit()))
        {
            j += 2;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '_') {
                j += 1;
            }
        } else if ch.is_ascii_alphabetic() {
            // 类型后缀 u32 / f64 / L / ul
            j += 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            return j;
        } else {
            break;
        }
    }
    j
}

fn starts_seq(chars: &[char], i: usize, marker: &str) -> bool {
    let m: Vec<char> = marker.chars().collect();
    i + m.len() <= chars.len() && chars[i..i + m.len()] == m[..]
}

/// 在 `chars[from..]` 里找 `marker` 的起始下标
fn find_seq(chars: &[char], from: usize, marker: &str) -> Option<usize> {
    let m: Vec<char> = marker.chars().collect();
    if m.is_empty() || m.len() > chars.len() {
        return None;
    }
    (from..=chars.len() - m.len()).find(|&i| chars[i..i + m.len()] == m[..])
}

// =============================================================================
// HTML 注释剥离（对标 Pi 2026-11-04 `54280c4ff`：markdown 渲染隐藏 HTML 注释）
// =============================================================================
// 模型输出里 `<!-- ... -->` 是给下游（或自己）看的批注，不是给用户看的内容。
// 此前两个前端都原样打印。流式渲染（REPL）是逐行的，跨行注释靠 `in_comment`
// 状态延续；TUI 的文档构建同样逐行调用本函数（代码块内不调用——注释在代码
// 块里是字面内容）。

/// 剥离一行的 HTML 注释；`in_comment` 携带跨行状态
///
/// 行内成对注释删除后两侧空白合并为单空格；未闭合的 `<!--` 截断本行并置
/// `in_comment`；注释期间的行整行丢弃（`-->` 之后的剩余内容保留）。
pub(crate) fn strip_html_comments_in_line(line: &str, in_comment: &mut bool) -> String {
    if *in_comment {
        return match line.find("-->") {
            Some(end) => {
                *in_comment = false;
                strip_html_comments_in_line(&line[end + 3..], in_comment)
            }
            None => String::new(),
        };
    }
    let mut out = String::new();
    let mut rest = line;
    loop {
        match rest.find("<!--") {
            None => {
                out.push_str(rest);
                return out;
            }
            Some(start) => {
                out.push_str(&rest[..start]);
                let after = &rest[start + 4..];
                match after.find("-->") {
                    Some(end) => {
                        rest = &after[end + 3..];
                        // 相邻空白清理：注释两侧至多留一个空格（Pi 同款处理）
                        let tail = rest.trim_start_matches(' ');
                        out.truncate(out.trim_end().len());
                        if !out.is_empty() && !tail.is_empty() {
                            out.push(' ');
                        }
                        rest = tail;
                    }
                    None => {
                        out.truncate(out.trim_end().len());
                        *in_comment = true;
                        return out;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(lang: Lang, line: &str) -> Vec<(Tok, String)> {
        let mut state = HlState::default();
        let mut out = Vec::new();
        highlight_line(lang, line, &mut state, &mut out);
        out
    }

    /// token 拼接必须逐字符还原原文（只切边界不改内容）
    fn assert_roundtrip(lang: Lang, line: &str) {
        let out = toks(lang, line);
        let joined: String = out.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(joined, line, "roundtrip: {out:?}");
    }

    /// 断言 token 序列里包含 (类别, 文本)
    fn assert_has(lang: Lang, line: &str, want: (Tok, &str)) {
        let out = toks(lang, line);
        assert!(
            out.iter().any(|(t, s)| *t == want.0 && s == want.1),
            "{lang:?} `{line}` 缺少 {want:?}，实际: {out:?}"
        );
    }

    #[test]
    fn fence_aliases_map_to_languages() {
        assert_eq!(lang_from_fence("rust"), Lang::Rust);
        assert_eq!(lang_from_fence("rs"), Lang::Rust);
        assert_eq!(lang_from_fence("c++ ignore"), Lang::Cpp);
        assert_eq!(lang_from_fence("ts,run"), Lang::Ts);
        assert_eq!(lang_from_fence("python3"), Lang::Python);
        assert_eq!(lang_from_fence(" totally-unknown "), Lang::Generic);
        assert_eq!(lang_from_fence(""), Lang::Generic);
    }

    #[test]
    fn paths_map_to_languages_by_extension() {
        // Windows/Unix 分隔符、目录名含点都不影响扩展名判定
        assert_eq!(lang_from_path("src/main.rs"), Lang::Rust);
        assert_eq!(
            lang_from_path("D:\\proj.v2\\tui\\render_card.rs"),
            Lang::Rust
        );
        assert_eq!(lang_from_path("/tmp/app/components/App.tsx"), Lang::Ts);
        assert_eq!(lang_from_path("gui/package.json"), Lang::Json);
        assert_eq!(lang_from_path("Cargo.toml"), Lang::Toml);
        assert_eq!(lang_from_path(".github/workflows/ci.yml"), Lang::Yaml);
        assert_eq!(lang_from_path("scripts/build.sh"), Lang::Shell);
        assert_eq!(lang_from_path("schema.sql"), Lang::Sql);
        assert_eq!(lang_from_path("lib/rb/helper.rb"), Lang::Ruby);
        // 无扩展名 / 未识别扩展名退化为 Generic
        assert_eq!(lang_from_path("Makefile"), Lang::Generic);
        assert_eq!(lang_from_path(".gitignore"), Lang::Generic);
        assert_eq!(lang_from_path("foo.xyz"), Lang::Generic);
        assert_eq!(lang_from_path(""), Lang::Generic);
    }

    #[rustfmt::skip]
    #[test]
    fn rust_tokens() {
        assert_has(Lang::Rust, "fn main() {", (Tok::Keyword, "fn"));
        assert_has(Lang::Rust, "fn main() {", (Tok::Fn, "main"));
        assert_has(Lang::Rust, "let x: u32 = MAX_SIZE;", (Tok::Keyword, "let"));
        assert_has(Lang::Rust, "let x: u32 = MAX_SIZE;", (Tok::Const, "MAX_SIZE"));
        assert_has(Lang::Rust, "let x: u32 = MAX_SIZE;", (Tok::Type, "u32"));
        assert_has(Lang::Rust, "let s = \"he\\\"llo\";", (Tok::String, "\"he\\\"llo\""));
        assert_has(Lang::Rust, "// 注释整行", (Tok::Comment, "// 注释整行"));
        assert_has(Lang::Rust, "    /// doc 注释", (Tok::Comment, "/// doc 注释"));
        assert_has(Lang::Rust, "println!(\"hi\");", (Tok::Fn, "println!"));
        assert_has(Lang::Rust, "impl Foo for Bar {}", (Tok::Type, "Foo"));
    }

    #[rustfmt::skip]
    #[test]
    fn rust_raw_strings_and_lifetimes() {
        // r#"..."# 原始串整体一个 String token（含内嵌引号）
        assert_has(Lang::Rust, r##"let s = r#"raw "inside" text"#;"##,
            (Tok::String, r##"r#"raw "inside" text"#"##));
        // 生命周期不是字符串
        let out = toks(Lang::Rust, "'a let x = 'c';");
        assert!(!out.iter().any(|(t, s)| *t == Tok::String && s.contains("'a ")),
            "生命周期被误判成字符串: {out:?}");
        assert_has(Lang::Rust, "'a let x = 'c';", (Tok::String, "'c'"));
        assert_roundtrip(Lang::Rust, "'a let x = 'c';");
    }

    #[rustfmt::skip]
    #[test]
    fn rust_block_comments_nest() {
        let mut state = HlState::default();
        let mut out = Vec::new();
        highlight_line(Lang::Rust, "/* a /* b */ still", &mut state, &mut out);
        assert_eq!(state.block, Some(("*/", 1)), "Rust 块注释嵌套计数");
        out.clear();
        highlight_line(Lang::Rust, "in comment */ after", &mut state, &mut out);
        assert!(state.block.is_none());
        assert_eq!(out[0].0, Tok::Comment);
        assert_eq!(out.last().unwrap().1.as_str(), "after");
    }

    #[rustfmt::skip]
    #[test]
    fn block_comments_span_lines_non_nested() {
        let mut state = HlState::default();
        let mut out = Vec::new();
        highlight_line(Lang::Cpp, "int x = 1; /* start", &mut state, &mut out);
        assert_eq!(state.block, Some(("*/", 1)));
        out.clear();
        highlight_line(Lang::Cpp, "still comment */ int y;", &mut state, &mut out);
        assert!(state.block.is_none());
        assert_eq!(out[0].0, Tok::Comment);
        assert_has(Lang::Cpp, "still comment */ int y;", (Tok::Keyword, "int"));
        assert_roundtrip(Lang::Cpp, "still comment */ int y;");
    }

    #[rustfmt::skip]
    #[test]
    fn python_docstrings_span_lines() {
        let mut state = HlState::default();
        let mut out = Vec::new();
        highlight_line(Lang::Python, "def f():", &mut state, &mut out);
        out.clear();
        highlight_line(Lang::Python, "\"\"\"doc", &mut state, &mut out);
        assert_eq!(state.triple, Some("\"\"\""));
        out.clear();
        highlight_line(Lang::Python, "still doc \"\"\" x = 1", &mut state, &mut out);
        assert!(state.triple.is_none());
        assert_eq!(out[0].0, Tok::String);
        // 文档串之后的代码恢复着色
        assert!(out.iter().any(|(t, s)| *t == Tok::Number && s == "1"));
    }

    #[rustfmt::skip]
    #[test]
    fn python_prefixes_and_decorators() {
        assert_has(Lang::Python, r##"x = f"{a:>10}""##, (Tok::String, r##"f"{a:>10}""##));
        assert_has(Lang::Python, "@decorator", (Tok::Fn, "@decorator"));
        assert_has(Lang::Python, "b\"bytes\"", (Tok::String, "b\"bytes\""));
        assert_has(Lang::Python, "def run(self):", (Tok::Keyword, "def"));
        assert_has(Lang::Python, "def run(self):", (Tok::Fn, "run"));
    }

    #[rustfmt::skip]
    #[test]
    fn js_ts_types_and_keywords() {
        assert_has(Lang::Ts, "const x: number = 1;", (Tok::Keyword, "const"));
        assert_has(Lang::Ts, "interface Foo {", (Tok::Keyword, "interface"));
        assert_has(Lang::Ts, "interface Foo {", (Tok::Type, "Foo"));
        assert_has(Lang::Ts, "export class Bar {", (Tok::Keyword, "class"));
        assert_has(Lang::Ts, "new Foo(bar());", (Tok::Type, "Foo"));
        assert_has(Lang::Ts, "new Foo(bar());", (Tok::Fn, "bar"));
        // JS 的 var/let/function 都进关键字
        assert_has(Lang::Js, "function f() {}", (Tok::Keyword, "function"));
    }

    #[rustfmt::skip]
    #[test]
    fn sql_keywords_case_insensitive_by_table() {
        assert_has(Lang::Sql, "select id from users where x > 1;", (Tok::Keyword, "select"));
        assert_has(Lang::Sql, "SELECT id FROM users", (Tok::Keyword, "SELECT"));
        assert_has(Lang::Sql, "SELECT id FROM users", (Tok::Plain, "id"));
        // 表名 users 不是关键字
        assert!(!toks(Lang::Sql, "FROM users").iter().any(|(t, s)| *t == Tok::Keyword && s == "users"));
    }

    #[rustfmt::skip]
    #[test]
    fn shell_yaml_hash_comments() {
        assert_has(Lang::Shell, "#!/bin/bash", (Tok::Comment, "#!/bin/bash"));
        assert_has(Lang::Yaml, "# 注释", (Tok::Comment, "# 注释"));
        assert_has(Lang::Shell, "echo \"hi\" # 尾注释", (Tok::Comment, "# 尾注释"));
    }

    #[rustfmt::skip]
    #[test]
    fn json_keys_are_strings_and_constants() {
        let t = toks(Lang::Json, r#"{"key": true, "n": 1.5}"#);
        assert!(t.contains(&(Tok::String, r#""key""#.to_string())), "{t:?}");
        assert!(t.contains(&(Tok::Const, "true".to_string())));
        assert!(t.contains(&(Tok::Number, "1.5".to_string())));
    }

    #[rustfmt::skip]
    #[test]
    fn html_comments_and_tags() {
        let t = toks(Lang::Html, r#"<div class="a">text</div>"#);
        assert!(t.contains(&(Tok::Keyword, "div".to_string())), "{t:?}");
        assert!(t.contains(&(Tok::String, "\"a\"".to_string())));
        assert!(t.contains(&(Tok::Plain, "text".to_string())));
        // HTML 块注释跨行
        let mut state = HlState::default();
        let mut out = Vec::new();
        highlight_line(Lang::Html, "<b> <!-- note", &mut state, &mut out);
        assert_eq!(state.block, Some(("-->", 1)));
        out.clear();
        highlight_line(Lang::Html, "still --> <i>x</i>", &mut state, &mut out);
        assert!(state.block.is_none());
        assert!(out.iter().any(|(t, s)| *t == Tok::Keyword && s == "i"));
    }

    #[rustfmt::skip]
    #[test]
    fn generic_stays_conservative() {
        // 无标注语言：字符串/注释/常量着色，但大写词不冒充类型
        let t = toks(Lang::Generic, "SomeWord = true # note");
        assert!(t.contains(&(Tok::Plain, "SomeWord".to_string())), "{t:?}");
        assert!(t.contains(&(Tok::Const, "true".to_string())));
        assert!(t.contains(&(Tok::Comment, "# note".to_string())));
    }

    #[rustfmt::skip]
    #[test]
    fn numbers_with_suffixes_and_hex() {
        assert_has(Lang::Rust, "0xFF_u32 1_000.5e-3 42usize", (Tok::Number, "0xFF_u32"));
        assert_has(Lang::Rust, "0xFF_u32 1_000.5e-3 42usize", (Tok::Number, "1_000.5e-3"));
        assert_has(Lang::Rust, "0xFF_u32 1_000.5e-3 42usize", (Tok::Number, "42usize"));
        assert_has(Lang::Go, "0x1p-2", (Tok::Number, "0x1"));
    }

    #[rustfmt::skip]
    #[test]
    fn adjacent_same_kind_tokens_merge() {
        // 空白与标点同为 Punct：连续标点合并为一段
        assert_eq!(toks(Lang::Rust, "{ {").len(), 1);
        assert_eq!(toks(Lang::Rust, "{ {")[0].0, Tok::Punct);
    }

    #[rustfmt::skip]
    #[test]
    fn roundtrip_on_tricky_lines() {
        for (lang, line) in [
            (Lang::Rust, r#"match x { Some(ref y) if y > &0 => println!("{:?}"; y), _ => {} }"#),
            (Lang::Ts, "const re = /[a-z]+/gi; // eslint-disable"),
            (Lang::Python, "assert x != 'a\\'b' and y == \"z\""),
            (Lang::Go, "go func() { defer close(ch) }()"),
            (Lang::Shell, "echo ${VAR:-default} | grep -e 'a b'"),
            (Lang::Css, ".a > #b { color: #fff !important; }"),
            (Lang::Html, "<!-- <b>hidden</b> --> <i>x</i>"),
            (Lang::Generic, "a\"b\"c'd'e"),
            (Lang::Java, "List<Map<String, Integer>> m = new HashMap<>();"),
            (Lang::CSharp, "var x = new { A = 1 }; // anon"),
            (Lang::Ruby, "def foo(a, b: 1) end # 注"),
            (Lang::Toml, "[section]\nkey = \"v\" # 注"),
        ] {
            assert_roundtrip(lang, line);
        }
    }

    #[rustfmt::skip]
    #[test]
    fn html_comment_stripping_inline_and_multiline() {
        let mut ic = false;
        assert_eq!(strip_html_comments_in_line("a <!-- x --> b", &mut ic), "a b");
        assert!(!ic);
        assert_eq!(strip_html_comments_in_line("a<!--x-->b", &mut ic), "a b");
        assert!(!ic);
        // 行首注释：连带缩进一起吞掉（注释不是内容）
        assert_eq!(strip_html_comments_in_line("   <!-- c --> text", &mut ic), "text");
        // 未闭合：截断本行并进入跨行状态
        assert_eq!(strip_html_comments_in_line("a <!-- x", &mut ic), "a");
        assert!(ic);
        assert_eq!(strip_html_comments_in_line("second line", &mut ic), "");
        assert_eq!(strip_html_comments_in_line("end --> rest", &mut ic), " rest");
        assert!(!ic);
        // 同一行开-关-再开
        assert_eq!(strip_html_comments_in_line("<!--a--> x <!--b", &mut ic), "x");
        assert!(ic);
    }
}
