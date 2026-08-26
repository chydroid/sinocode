// MiniMax 通用格式解析器补丁
// 这个补丁添加了对 <minimax:tool_call><tool_name>...</tool_name></minimax:tool_call> 格式的支持

use regex::Regex;

pub fn parse_minimax_generic_format(text: &str) -> Option<(Vec<(String, serde_json::Value)>, String)> {
    let outer_start = "<minimax:tool_call>";
    let outer_end = "</minimax:tool_call>";

    let start_pos = text.find(outer_start)?;
    let end_pos = text.find(outer_end)?;
    if end_pos <= start_pos + outer_start.len() {
        return None;
    }

    let block = &text[start_pos + outer_start.len()..end_pos];
    let mut calls: Vec<(String, serde_json::Value)> = Vec::new();

    // 尝试格式1: <invoke name="tool_name">...</invoke>
    let invoke_with_name = Regex::new(r#"<invoke\s+name="([^"]+)">(.*?)</invoke>"#).ok()?;
    for cap in invoke_with_name.captures_iter(block) {
        let name = cap.get(1)?.as_str().to_string();
        let body = cap.get(2)?.as_str();
        if let Some(args) = parse_parameters(body) {
            calls.push((name, serde_json::Value::Object(args)));
        }
    }

    // 如果格式1没有匹配，尝试格式2: <tool_name>...</tool_name>
    if calls.is_empty() {
        let generic_tool = Regex::new(r#"<([a-zA-Z_][a-zA-Z0-9_]*)>(.*?)</\1>"#).ok()?;
        let known_tags = ["invoke", "parameter", "minimax:tool_call", "minimax:tool", "dsml:tool_calls", "dsml:invoke", "dsml:parameter"];
        
        for cap in generic_tool.captures_iter(block) {
            let name = cap.get(1)?.as_str().to_string();
            let lower_name = name.to_lowercase();
            if known_tags.iter().any(|t| lower_name.contains(t)) {
                continue;
            }
            let body = cap.get(2)?.as_str();
            if let Some(args) = parse_parameters(body) {
                calls.push((name, serde_json::Value::Object(args)));
            }
        }
    }

    if calls.is_empty() {
        return None;
    }

    let cleaned = format!(
        "{}{}",
        &text[..start_pos],
        &text[end_pos + outer_end.len()..]
    );

    Some((calls, cleaned))
}

fn parse_parameters(body: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let param_pattern = Regex::new(r#"<parameter\s+name="([^"]+)">(.*?)