// =============================================================================
// SinoCode CLI - 工具调用 intent 提取
// =============================================================================
// 用途：TUI 卡片与 REPL 行式输出都要在「工具名」下一行显示这次调用的目的。
//
// 字段来源：`sinocode-core::convert::ensure_intent_in_schema` 已给**所有**工具
// （含 MCP 工具）的参数 schema 注入 `intent` 必填字段，所以这里只读工具参数，
// 不需要新增事件字段或后端改动。
//
// 为什么要容错半截 JSON：TUI 的流式预览卡片在 `ToolCallDelta` 阶段只有逐片
// 累计的参数片段，`serde_json` 必然解析失败；按 JSON 字面量扫一遍 `intent`
// 字段，用户在第一眼就能看出这次调用在干什么。

/// 从工具参数（完整或半截 JSON）里提取一句话调用目的。
///
/// 完整 JSON 时只认对象里的 `intent` 字段：即使文件正文里出现
/// `"intent": "..."` 之类的字面文本，也不会被误抓成目的。
/// 解析失败（流式片段）时才退化为扫描文本，扫描长度受调用方累积缓冲限制。
pub(crate) fn extract(args: &str) -> String {
    if args.trim().is_empty() {
        return String::new();
    }
    match serde_json::from_str::<serde_json::Value>(args) {
        Ok(json) => {
            let intent = json.get("intent").and_then(|v| v.as_str()).unwrap_or("");
            normalize(intent)
        }
        // 流式片段：JSON 还没收全，从半截文本里捞已写出的 intent
        Err(_) => normalize(&scan_partial(args)),
    }
}

/// 一句话就是一行：模型偶尔写多行/重复空白，压平避免把卡片撑高。
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 从半截 JSON 文本里扫描 `"intent": "..."` 已写出的部分。
///
/// 只认双引号 JSON 字面量（模型按 schema 输出）；遇到未闭合的字符串时
/// 取到文本末尾，让流式阶段也能先看到半句话。
fn scan_partial(raw: &str) -> String {
    let Some(mut cursor) = raw.find("\"intent\"") else {
        return String::new();
    };
    cursor += "\"intent\"".len();

    let mut rest = raw[cursor..].chars().peekable();
    // 跳过空白与冒号
    loop {
        match rest.peek() {
            Some(c) if c.is_whitespace() => {
                rest.next();
            }
            Some(':') => {
                rest.next();
                break;
            }
            _ => return String::new(),
        }
    }
    // 跳过空白，期待开引号
    loop {
        match rest.peek() {
            Some(c) if c.is_whitespace() => {
                rest.next();
            }
            Some('"') => {
                rest.next();
                break;
            }
            _ => return String::new(),
        }
    }

    let mut out = String::new();
    while let Some(c) = rest.next() {
        if c == '"' {
            break;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match rest.next() {
            // 换行/制表等转义压成空格，保持单行
            Some('n') | Some('t') | Some('r') => out.push(' '),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => out.push(other),
            // 片段停在转义符中间：丢弃这个半截转义
            None => break,
        }
    }
    out
}

/// REPL 行式输出的内容：工具调用横幅 + 可选的目的行。
///
/// 抽成纯函数便于单测（事件循环里直接 `println!` 测不到）：
/// 保证「目的单独一行」「无 intent 不输出空行」两个口径可验证。
pub(crate) fn repl_lines(tool_name: &str, args_display: &str, arguments: &str) -> Vec<String> {
    let mut lines = vec![format!("\n[工具调用] {tool_name}({args_display})")];
    let intent = extract(arguments);
    if !intent.is_empty() {
        lines.push(format!("  意图：{intent}"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{extract, repl_lines};

    #[test]
    fn repl_lines_put_intent_on_its_own_line() {
        let args = r#"{"command":"cargo test","intent":"跑一遍核心单测"}"#;
        let lines = repl_lines("run_command", args, args);
        assert_eq!(lines.len(), 2, "横幅 + 目的行");
        assert!(lines[0].contains("[工具调用] run_command("), "{lines:?}");
        assert!(lines[1].starts_with("  意图：跑一遍核心单测"), "{lines:?}");
    }

    #[test]
    fn repl_lines_omit_intent_line_when_absent() {
        let lines = repl_lines("read_file", r#"{"path":"a.txt"}"#, r#"{"path":"a.txt"}"#);
        assert_eq!(lines.len(), 1, "没有 intent 时不输出空行");
    }

    #[test]
    fn reads_intent_from_complete_json() {
        assert_eq!(
            extract(r#"{"command":"cargo test","intent":"跑一遍核心单测"}"#),
            "跑一遍核心单测"
        );
    }

    #[test]
    fn empty_without_intent_or_args() {
        assert_eq!(extract(r#"{"command":"git status"}"#), "");
        assert_eq!(extract(""), "");
    }

    #[test]
    fn does_not_guess_from_content_text_when_json_is_valid() {
        // 写文件正文里出现 "intent": "..." 字面文本，不能当成调用目的
        let args = serde_json::json!({
            "file_path": "a.md",
            "content": "文档里的 \"intent\": \"示例\" 不算目的",
        })
        .to_string();
        assert_eq!(extract(&args), "");
    }

    #[test]
    fn reads_partial_intent_while_args_are_streaming() {
        assert_eq!(
            extract(r#"{"pattern":"main","intent":"查找入口函数""#),
            "查找入口函数"
        );
        assert_eq!(extract(r#"{"intent":"查找入口""#), "查找入口");
        // 还没写到 intent 时保持空，不误报
        assert_eq!(extract(r#"{"pattern":"main""#), "");
    }

    #[test]
    fn unescapes_streaming_fragment_and_collapses_whitespace() {
        assert_eq!(extract(r#"{"intent":"跑测试，\n看结果"#), "跑测试， 看结果");
    }

    #[test]
    fn non_string_intent_is_ignored() {
        assert_eq!(extract(r#"{"intent":["a","b"]}"#), "");
    }
}
