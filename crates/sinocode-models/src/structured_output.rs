//! 结构化输出增强
//!
//! 提供 LLM 结构化输出能力，包括：
//! - JSON 模式：强制模型输出合法 JSON
//! - Schema 验证：基于 JSON Schema 验证模型输出
//! - 格式修复：自动修复常见的 JSON 格式错误
//! - 结构化提取：从自由文本中提取结构化数据
//! - 响应格式约束：确保输出符合预期格式

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 结构化输出模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructuredOutputMode {
    /// 无结构化约束
    None,
    /// JSON 模式：模型必须输出 JSON
    Json,
    /// JSON Schema 模式：输出必须符合指定 Schema
    JsonSchema,
    /// 结构化文本：按模板格式输出
    StructuredText,
    /// 工具调用模式：输出应为工具调用
    ToolUse,
}

/// JSON Schema 定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonSchemaDefinition {
    /// Schema 名称
    pub name: String,
    /// Schema 描述
    #[serde(default)]
    pub description: String,
    /// 是否严格模式
    #[serde(default)]
    pub strict: bool,
    /// JSON Schema 对象
    pub schema: Value,
}

/// 结构化输出配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuredOutputConfig {
    /// 输出模式
    pub mode: StructuredOutputMode,
    /// JSON Schema（当 mode 为 JsonSchema 时使用）
    #[serde(default)]
    pub json_schema: Option<JsonSchemaDefinition>,
    /// 结构化文本模板
    #[serde(default)]
    pub text_template: Option<String>,
    /// 最大重试次数（格式修复）
    #[serde(default = "default_max_retries")]
    pub max_retries: usize,
    /// 是否自动修复格式错误
    #[serde(default = "default_true")]
    pub auto_fix: bool,
}

fn default_max_retries() -> usize {
    3
}

fn default_true() -> bool {
    true
}

impl Default for StructuredOutputConfig {
    fn default() -> Self {
        Self {
            mode: StructuredOutputMode::None,
            json_schema: None,
            text_template: None,
            max_retries: 3,
            auto_fix: true,
        }
    }
}

/// 结构化输出验证结果
#[derive(Debug, Clone)]
pub struct ValidationResult {
    /// 是否有效
    pub valid: bool,
    /// 错误信息列表
    pub errors: Vec<String>,
    /// 修复后的内容（如果有修复）
    pub fixed_content: Option<String>,
    /// 提取的结构化数据
    pub extracted: Option<Value>,
}

/// 结构化输出解析器
///
/// 处理 LLM 输出的解析、验证和修复。
pub struct StructuredOutputParser {
    config: StructuredOutputConfig,
}

impl StructuredOutputParser {
    /// 创建新的解析器
    pub fn new(config: StructuredOutputConfig) -> Self {
        Self { config }
    }

    /// 解析并验证模型输出
    pub fn parse(&self, response: &str) -> ValidationResult {
        match self.config.mode {
            StructuredOutputMode::None => ValidationResult {
                valid: true,
                errors: Vec::new(),
                fixed_content: None,
                extracted: None,
            },
            StructuredOutputMode::Json => self.parse_json(response),
            StructuredOutputMode::JsonSchema => self.parse_json_with_schema(response),
            StructuredOutputMode::StructuredText => self.parse_structured_text(response),
            StructuredOutputMode::ToolUse => self.parse_tool_use(response),
        }
    }

    /// 解析 JSON 输出
    fn parse_json(&self, response: &str) -> ValidationResult {
        let trimmed = response.trim();
        let json_str = extract_json_from_text(trimmed);

        match serde_json::from_str::<Value>(&json_str) {
            Ok(value) => ValidationResult {
                valid: true,
                errors: Vec::new(),
                fixed_content: Some(serde_json::to_string_pretty(&value).unwrap_or_default()),
                extracted: Some(value),
            },
            Err(e) => {
                if self.config.auto_fix {
                    // 尝试修复常见的 JSON 格式错误
                    if let Some(fixed) = fix_json_errors(&json_str) {
                        if let Ok(value) = serde_json::from_str::<Value>(&fixed) {
                            return ValidationResult {
                                valid: true,
                                errors: vec![format!("JSON 已自动修复: {}", e)],
                                fixed_content: Some(
                                    serde_json::to_string_pretty(&value).unwrap_or_default(),
                                ),
                                extracted: Some(value),
                            };
                        }
                    }
                }

                ValidationResult {
                    valid: false,
                    errors: vec![format!("JSON 解析失败: {}", e)],
                    fixed_content: None,
                    extracted: None,
                }
            }
        }
    }

    /// 解析 JSON 输出并验证 Schema
    fn parse_json_with_schema(&self, response: &str) -> ValidationResult {
        let json_result = self.parse_json(response);
        if !json_result.valid {
            return json_result;
        }

        let value = json_result.extracted.as_ref().unwrap();
        let schema = match &self.config.json_schema {
            Some(s) => &s.schema,
            None => {
                return ValidationResult {
                    valid: true,
                    errors: Vec::new(),
                    fixed_content: json_result.fixed_content,
                    extracted: json_result.extracted,
                };
            }
        };

        let validation_errors = validate_json_schema(value, schema);
        if validation_errors.is_empty() {
            ValidationResult {
                valid: true,
                errors: Vec::new(),
                fixed_content: json_result.fixed_content,
                extracted: json_result.extracted,
            }
        } else {
            ValidationResult {
                valid: false,
                errors: validation_errors,
                fixed_content: json_result.fixed_content,
                extracted: json_result.extracted,
            }
        }
    }

    /// 解析结构化文本输出
    fn parse_structured_text(&self, response: &str) -> ValidationResult {
        let template = match &self.config.text_template {
            Some(t) => t,
            None => {
                return ValidationResult {
                    valid: true,
                    errors: Vec::new(),
                    fixed_content: None,
                    extracted: None,
                };
            }
        };

        // 提取模板中的占位符
        let placeholders = extract_placeholders(template);
        let mut extracted = serde_json::Map::new();

        for placeholder in &placeholders {
            let value = extract_placeholder_value(response, placeholder);
            extracted.insert(placeholder.clone(), Value::String(value));
        }

        ValidationResult {
            valid: true,
            errors: Vec::new(),
            fixed_content: None,
            extracted: Some(Value::Object(extracted)),
        }
    }

    /// 解析工具调用输出
    fn parse_tool_use(&self, response: &str) -> ValidationResult {
        let trimmed = response.trim();

        // 尝试解析为工具调用 JSON 数组
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            // 检查是否为工具调用格式
            if let Some(tool_calls) = extract_tool_calls(&value) {
                return ValidationResult {
                    valid: true,
                    errors: Vec::new(),
                    fixed_content: Some(
                        serde_json::to_string_pretty(&tool_calls).unwrap_or_default(),
                    ),
                    extracted: Some(tool_calls),
                };
            }
        }

        // 尝试从文本中提取工具调用 XML 格式
        if let Some(tool_calls) = extract_tool_calls_from_xml(trimmed) {
            return ValidationResult {
                valid: true,
                errors: Vec::new(),
                fixed_content: Some(serde_json::to_string_pretty(&tool_calls).unwrap_or_default()),
                extracted: Some(tool_calls),
            };
        }

        ValidationResult {
            valid: false,
            errors: vec!["未找到有效的工具调用格式".to_string()],
            fixed_content: None,
            extracted: None,
        }
    }
}

/// 从文本中提取 JSON 内容
///
/// 处理 LLM 输出中常见的 JSON 包裹（如 markdown 代码块、前后缀文本等）。
pub fn extract_json_from_text(text: &str) -> String {
    let trimmed = text.trim();

    // 尝试提取 markdown 代码块中的 JSON
    if let Some(json_str) = extract_from_markdown_code_block(trimmed, "json") {
        return json_str;
    }

    // 尝试提取任意代码块
    if let Some(json_str) = extract_from_markdown_code_block(trimmed, "") {
        return json_str;
    }

    // 尝试找到第一个 { 到最后一个 } 的 JSON 对象
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        let candidate = &trimmed[start..=end];
        if serde_json::from_str::<Value>(candidate).is_ok() {
            return candidate.to_string();
        }
    }

    // 尝试找到第一个 [ 到最后一个 ] 的 JSON 数组
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        let candidate = &trimmed[start..=end];
        if serde_json::from_str::<Value>(candidate).is_ok() {
            return candidate.to_string();
        }
    }

    trimmed.to_string()
}

/// 从 markdown 代码块中提取内容
fn extract_from_markdown_code_block(text: &str, lang: &str) -> Option<String> {
    let start_marker = if lang.is_empty() {
        "```"
    } else {
        &format!("```{}", lang)
    };

    let start = text.find(start_marker)?;
    let content_start = start + start_marker.len();
    let after_start = &text[content_start..];

    // 跳过开头的换行
    let after_start = after_start.trim_start_matches(['\n', '\r']);

    let end = after_start.find("```")?;
    Some(after_start[..end].trim().to_string())
}

/// 修复常见的 JSON 格式错误
fn fix_json_errors(json_str: &str) -> Option<String> {
    let mut fixed = json_str.to_string();

    // 1. 修复尾部逗号（对象和数组）
    fixed = regex_replace_all(&fixed, r",\s*(\}|\])", r"$1");

    // 2. 修复单引号（替换为双引号，但保留字符串内的转义）
    // 简化处理：只替换键和值外层的单引号
    fixed = fix_single_quotes(&fixed);

    // 3. 修复缺少引号的键名
    fixed = fix_unquoted_keys(&fixed);

    // 4. 修复 JavaScript 风格的注释
    fixed = regex_replace_all(&fixed, r"//[^\n]*", "");
    fixed = regex_replace_all(&fixed, r"/\*[\s\S]*?\*/", "");

    // 5. 修复末尾多余的逗号或分号
    fixed = fixed.trim_end_matches(',').to_string();
    fixed = fixed.trim_end_matches(';').to_string();

    // 验证修复后的 JSON
    if serde_json::from_str::<Value>(&fixed).is_ok() {
        Some(fixed)
    } else {
        None
    }
}

/// 正则替换辅助函数
fn regex_replace_all(text: &str, pattern: &str, replacement: &str) -> String {
    match regex::Regex::new(pattern) {
        Ok(re) => re.replace_all(text, replacement).to_string(),
        Err(_) => text.to_string(),
    }
}

/// 修复单引号
fn fix_single_quotes(text: &str) -> String {
    // 简单策略：如果字符串中单引号比双引号多，将单引号替换为双引号
    let single_count = text.chars().filter(|&c| c == '\'').count();
    let double_count = text.chars().filter(|&c| c == '"').count();

    if single_count > double_count {
        // 替换外层的单引号为双引号（简化处理）
        let mut result = String::with_capacity(text.len());
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '\'' {
                // 检查是否是字符串边界（前一个字符是空格、冒号、逗号、括号等）
                let prev = if i > 0 { chars[i - 1] } else { ' ' };
                let next = if i + 1 < chars.len() {
                    chars[i + 1]
                } else {
                    ' '
                };
                if prev.is_whitespace()
                    || prev == ':'
                    || prev == ','
                    || prev == '{'
                    || prev == '['
                    || prev == '\n'
                    || next.is_whitespace()
                    || next == ':'
                    || next == ','
                    || next == '}'
                    || next == ']'
                    || next == '\n'
                {
                    result.push('"');
                } else {
                    result.push('\'');
                }
            } else {
                result.push(chars[i]);
            }
            i += 1;
        }
        result
    } else {
        text.to_string()
    }
}

/// 修复缺少引号的键名
fn fix_unquoted_keys(text: &str) -> String {
    // 简单策略：匹配形如 `key:` 的模式，如果 key 没有引号，添加引号
    let re = regex::Regex::new(r#"([{,]\s*)([A-Za-z_]\w*)(\s*:)"#).unwrap();
    re.replace_all(text, r#"$1"$2"$3"#).to_string()
}

/// 验证 JSON 是否符合 Schema（简化版）
///
/// 支持基本的 Schema 验证：
/// - type 检查
/// - required 字段检查
/// - properties 检查
fn validate_json_schema(value: &Value, schema: &Value) -> Vec<String> {
    let mut errors = Vec::new();

    if let Some(schema_type) = schema.get("type").and_then(|v| v.as_str()) {
        match schema_type {
            "object" => {
                if !value.is_object() {
                    errors.push("期望 object 类型".to_string());
                    return errors;
                }

                // 检查 required 字段
                if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
                    let obj = value
                        .as_object()
                        .expect("validate_json_schema: 已检查 value.is_object()");
                    for field in required {
                        if let Some(field_name) = field.as_str() {
                            if !obj.contains_key(field_name) {
                                errors.push(format!("缺少必需字段: {}", field_name));
                            }
                        }
                    }
                }

                // 检查 properties
                if let Some(properties) = schema.get("properties").and_then(|v| v.as_object()) {
                    let obj = value
                        .as_object()
                        .expect("validate_json_schema: 已检查 value.is_object()");
                    for (key, prop_schema) in properties {
                        if let Some(prop_value) = obj.get(key) {
                            let prop_errors = validate_json_schema(prop_value, prop_schema);
                            for e in prop_errors {
                                errors.push(format!("字段 '{}' 验证失败: {}", key, e));
                            }
                        }
                    }
                }
            }
            "array" => {
                if !value.is_array() {
                    errors.push("期望 array 类型".to_string());
                    return errors;
                }

                // 检查 items schema
                if let Some(items_schema) = schema.get("items") {
                    let arr = value
                        .as_array()
                        .expect("validate_json_schema: 已检查 value.is_array()");
                    for (i, item) in arr.iter().enumerate() {
                        let item_errors = validate_json_schema(item, items_schema);
                        for e in item_errors {
                            errors.push(format!("数组元素 [{}] 验证失败: {}", i, e));
                        }
                    }
                }
            }
            "string" => {
                if !value.is_string() {
                    errors.push("期望 string 类型".to_string());
                }
            }
            "number" | "integer" => {
                if !value.is_number() {
                    errors.push(format!("期望 {} 类型", schema_type));
                }
            }
            "boolean" if !value.is_boolean() => {
                errors.push("期望 boolean 类型".to_string());
            }
            _ => {}
        }
    }

    errors
}

/// 提取模板占位符
fn extract_placeholders(template: &str) -> Vec<String> {
    let re = regex::Regex::new(r"\{\{(\w+)\}\}").unwrap();
    re.captures_iter(template)
        .map(|cap| cap[1].to_string())
        .collect()
}

/// 从文本中提取占位符的值
fn extract_placeholder_value(text: &str, placeholder: &str) -> String {
    // 简单的模式匹配：寻找 "placeholder: value" 或 "placeholder = value" 格式
    let patterns = [
        format!("{}:", placeholder),
        format!("{}=", placeholder),
        format!("{} :", placeholder),
        format!("{} =", placeholder),
    ];

    for pattern in &patterns {
        if let Some(pos) = text.to_lowercase().find(&pattern.to_lowercase()) {
            let after = &text[pos + pattern.len()..];
            let value = after.lines().next().unwrap_or("").trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }

    String::new()
}

/// 从 JSON 值中提取工具调用
fn extract_tool_calls(value: &Value) -> Option<Value> {
    // 直接是工具调用数组
    if let Some(arr) = value.as_array() {
        if arr.iter().any(|item| {
            item.get("name").is_some()
                || item.get("tool").is_some()
                || item.get("function").is_some()
        }) {
            return Some(value.clone());
        }
    }

    // 包含 tool_calls 字段
    if let Some(tool_calls) = value.get("tool_calls") {
        return Some(tool_calls.clone());
    }

    // 包含 tools 字段
    if let Some(tools) = value.get("tools") {
        return Some(tools.clone());
    }

    None
}

/// 从 XML 格式文本中提取工具调用
fn extract_tool_calls_from_xml(text: &str) -> Option<Value> {
    let re = regex::Regex::new(
        r"<tool_call>\s*<name>(.*?)</name>\s*<arguments>(.*?)</arguments>\s*</tool_call>",
    )
    .ok()?;

    let mut calls = Vec::new();
    for cap in re.captures_iter(text) {
        let name = cap[1].trim().to_string();
        let args_str = cap[2].trim().to_string();

        let arguments =
            serde_json::from_str::<Value>(&args_str).unwrap_or_else(|_| json!({"raw": args_str}));

        calls.push(json!({
            "name": name,
            "arguments": arguments,
        }));
    }

    if calls.is_empty() {
        None
    } else {
        Some(Value::Array(calls))
    }
}

/// 为 API 请求生成结构化输出参数
///
/// 生成可以传递给 LLM API 的 response_format 参数。
pub fn build_response_format(config: &StructuredOutputConfig) -> Option<Value> {
    match config.mode {
        StructuredOutputMode::None => None,
        StructuredOutputMode::Json => Some(json!({"type": "json_object"})),
        StructuredOutputMode::JsonSchema => {
            let schema_def = config.json_schema.as_ref()?;
            Some(json!({
                "type": "json_schema",
                "json_schema": {
                    "name": schema_def.name,
                    "strict": schema_def.strict,
                    "schema": schema_def.schema,
                }
            }))
        }
        StructuredOutputMode::StructuredText => None,
        StructuredOutputMode::ToolUse => None,
    }
}

/// 为系统提示词添加结构化输出指令
///
/// 生成注入到系统提示词中的格式约束文本。
pub fn build_format_instruction(config: &StructuredOutputConfig) -> Option<String> {
    match config.mode {
        StructuredOutputMode::None => None,
        StructuredOutputMode::Json => {
            Some("你必须以有效的 JSON 格式回复。不要在 JSON 之外添加任何其他文本。".to_string())
        }
        StructuredOutputMode::JsonSchema => {
            let schema_def = match &config.json_schema {
                Some(s) => s,
                None => return None,
            };
            let schema_str = serde_json::to_string_pretty(&schema_def.schema).unwrap_or_default();
            Some(format!(
                "你必须以有效的 JSON 格式回复，且必须符合以下 JSON Schema：\n\n```json\n{}\n```\n\n不要在 JSON 之外添加任何其他文本。",
                schema_str
            ))
        }
        StructuredOutputMode::StructuredText => {
            let template = match &config.text_template {
                Some(t) => t,
                None => return None,
            };
            Some(format!(
                "请按以下模板格式回复，替换模板中的占位符：\n\n```\n{}\n```",
                template
            ))
        }
        StructuredOutputMode::ToolUse => Some(
            "请以 JSON 数组格式回复，每个元素是一个工具调用对象，包含 'name' 和 'arguments' 字段。"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_json_from_markdown() {
        let text = "```json\n{\"key\": \"value\"}\n```";
        let result = extract_json_from_text(text);
        assert_eq!(result, "{\"key\": \"value\"}");

        let text2 = "Here is the result:\n```\n{\"key\": \"value\"}\n```\nDone.";
        let result2 = extract_json_from_text(text2);
        assert_eq!(result2, "{\"key\": \"value\"}");
    }

    #[test]
    fn test_extract_json_object() {
        let text = "Some text before {\"key\": \"value\"} and after";
        let result = extract_json_from_text(text);
        assert_eq!(result, "{\"key\": \"value\"}");
    }

    #[test]
    fn test_parse_json_valid() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::Json,
            ..Default::default()
        });

        let result = parser.parse("{\"key\": \"value\"}");
        assert!(result.valid);
        assert!(result.extracted.is_some());
    }

    #[test]
    fn test_parse_json_auto_fix_trailing_comma() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::Json,
            auto_fix: true,
            ..Default::default()
        });

        let result = parser.parse("{\"key\": \"value\",}");
        assert!(
            result.valid,
            "Should fix trailing comma: {:?}",
            result.errors
        );
        assert_eq!(result.extracted.unwrap()["key"], "value");
    }

    #[test]
    fn test_parse_json_auto_fix_unquoted_keys() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::Json,
            auto_fix: true,
            ..Default::default()
        });

        let result = parser.parse("{key: \"value\"}");
        assert!(
            result.valid,
            "Should fix unquoted keys: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_parse_json_schema_valid() {
        let schema = json!({
            "type": "object",
            "required": ["name", "age"],
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer"}
            }
        });

        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::JsonSchema,
            json_schema: Some(JsonSchemaDefinition {
                name: "Person".to_string(),
                description: "A person".to_string(),
                strict: true,
                schema,
            }),
            ..Default::default()
        });

        let result = parser.parse("{\"name\": \"Alice\", \"age\": 30}");
        assert!(
            result.valid,
            "Schema validation failed: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_parse_json_schema_missing_required() {
        let schema = json!({
            "type": "object",
            "required": ["name", "age"],
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer"}
            }
        });

        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::JsonSchema,
            json_schema: Some(JsonSchemaDefinition {
                name: "Person".to_string(),
                description: "A person".to_string(),
                strict: true,
                schema,
            }),
            ..Default::default()
        });

        let result = parser.parse("{\"name\": \"Alice\"}");
        assert!(!result.valid);
        assert!(result.errors.iter().any(|e| e.contains("age")));
    }

    #[test]
    fn test_extract_placeholders() {
        let template = "Name: {{name}}\nAge: {{age}}\nCity: {{city}}";
        let placeholders = extract_placeholders(template);
        assert_eq!(placeholders, vec!["name", "age", "city"]);
    }

    #[test]
    fn test_build_response_format_json() {
        let config = StructuredOutputConfig {
            mode: StructuredOutputMode::Json,
            ..Default::default()
        };
        let result = build_response_format(&config);
        assert_eq!(result.unwrap()["type"], "json_object");
    }

    #[test]
    fn test_build_response_format_json_schema() {
        let schema = json!({"type": "object", "properties": {}});
        let config = StructuredOutputConfig {
            mode: StructuredOutputMode::JsonSchema,
            json_schema: Some(JsonSchemaDefinition {
                name: "test".to_string(),
                description: String::new(),
                strict: true,
                schema,
            }),
            ..Default::default()
        };
        let result = build_response_format(&config);
        assert!(result.is_some());
        assert_eq!(result.unwrap()["type"], "json_schema");
    }

    #[test]
    fn test_extract_tool_calls_from_xml() {
        let text = r#"<tool_call>
<name>read_file</name>
<arguments>{"path": "/tmp/test.txt"}</arguments>
</tool_call>"#;

        let result = extract_tool_calls_from_xml(text);
        assert!(result.is_some());
        let calls = result.unwrap();
        assert_eq!(calls[0]["name"], "read_file");
    }

    #[test]
    fn test_fix_json_errors_trailing_comma() {
        let result = fix_json_errors("{\"a\": 1,}");
        assert!(result.is_some());
        let parsed: Value = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(parsed["a"], 1);
    }

    #[test]
    fn test_fix_json_errors_comments() {
        let result = fix_json_errors("{\n// comment\n\"a\": 1\n}");
        assert!(result.is_some());
        let parsed: Value = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(parsed["a"], 1);
    }
}
