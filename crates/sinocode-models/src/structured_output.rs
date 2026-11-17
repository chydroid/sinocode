//! 结构化输出（JSON / JSON Schema）请求约束与只读校验
//!
//! 职责边界（见 `docs/plan-structured-output-wiring.md` 末尾评审结论）：
//! - 只生成 provider 的 `response_format`（OpenAI 兼容）与 `generationConfig`
//!   片段（Gemini），并对响应做**只读**校验；不注入 system prompt、不改写
//!   响应内容、不触发重试。
//! - 不提供 `StructuredText` / `ToolUse` 这类猜测式模式：原生工具调用已覆盖。
//! - 自动修复只删除**字符串之外**的尾随逗号（`,}` / `,]`）；修复结果必须仍是
//!   合法 JSON，否则视为解析失败——绝不把改坏内容的半成品当成功。
//! - Schema 校验委托 `jsonschema` crate，不再维护手写子集。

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
}

/// JSON Schema 定义（对应 OpenAI `response_format.json_schema`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonSchemaDefinition {
    /// Schema 名称
    pub name: String,
    /// Schema 描述
    #[serde(default)]
    pub description: String,
    /// 是否启用严格模式
    #[serde(default)]
    pub strict: bool,
    /// JSON Schema 对象
    pub schema: Value,
}

/// 结构化输出配置（请求级）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuredOutputConfig {
    /// 输出模式
    pub mode: StructuredOutputMode,
    /// JSON Schema（`mode` 为 `JsonSchema` 时必需）
    #[serde(default)]
    pub json_schema: Option<JsonSchemaDefinition>,
    /// 是否尝试安全的尾随逗号修复
    #[serde(default = "default_true")]
    pub auto_fix: bool,
}

fn default_true() -> bool {
    true
}

impl Default for StructuredOutputConfig {
    fn default() -> Self {
        Self {
            mode: StructuredOutputMode::None,
            json_schema: None,
            auto_fix: true,
        }
    }
}

impl StructuredOutputConfig {
    /// JSON 模式配置
    pub fn json() -> Self {
        Self {
            mode: StructuredOutputMode::Json,
            ..Default::default()
        }
    }

    /// JSON Schema 模式配置
    pub fn with_schema(definition: JsonSchemaDefinition) -> Self {
        Self {
            mode: StructuredOutputMode::JsonSchema,
            json_schema: Some(definition),
            ..Default::default()
        }
    }
}

/// 只读校验结果
#[derive(Debug, Clone)]
pub struct ValidationResult {
    /// 输出是否满足约束
    pub valid: bool,
    /// 失败原因（"已自动修复"也会记录在这里）
    pub errors: Vec<String>,
    /// 提取出的 JSON 值
    pub extracted: Option<Value>,
}

/// provider 对结构化输出的支持档位
///
/// 逐家确认，不靠猜：档位由各 provider 自己声明（`ModelProvider::structured_output_support`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StructuredOutputSupport {
    /// 不支持：携带约束的请求必须在发送前报 `UnsupportedFeature`
    None,
    /// 只支持 JSON 模式（`response_format: {"type":"json_object"}`）
    Json,
    /// 支持严格 JSON Schema（`response_format.json_schema`）
    JsonSchema,
}

/// 检查请求配置是否落在 provider 能力范围内
///
/// 返回 `Err(说明)` 时调用方应显式报错（`UnsupportedFeature`），不得静默丢弃约束。
pub fn ensure_supported(
    support: StructuredOutputSupport,
    config: Option<&StructuredOutputConfig>,
) -> Result<(), String> {
    let Some(config) = config else {
        return Ok(());
    };
    match config.mode {
        StructuredOutputMode::None => Ok(()),
        StructuredOutputMode::Json => {
            if support >= StructuredOutputSupport::Json {
                Ok(())
            } else {
                Err("该 provider 不支持结构化输出（response_format）".to_string())
            }
        }
        StructuredOutputMode::JsonSchema => {
            if support >= StructuredOutputSupport::JsonSchema {
                Ok(())
            } else if support >= StructuredOutputSupport::Json {
                Err("该 provider 只支持 JSON 模式，不支持 JSON Schema 约束".to_string())
            } else {
                Err("该 provider 不支持结构化输出（response_format）".to_string())
            }
        }
    }
}

/// 结构化输出解析器
///
/// 只读：不修改模型输出、不触发重试；是否重试由宿主决定。
pub struct StructuredOutputParser {
    config: StructuredOutputConfig,
}

impl StructuredOutputParser {
    /// 创建解析器
    pub fn new(config: StructuredOutputConfig) -> Self {
        Self { config }
    }

    /// 解析并校验模型输出
    pub fn parse(&self, response: &str) -> ValidationResult {
        match self.config.mode {
            StructuredOutputMode::None => ValidationResult {
                valid: true,
                errors: Vec::new(),
                extracted: None,
            },
            StructuredOutputMode::Json => self.parse_json(response),
            StructuredOutputMode::JsonSchema => self.parse_json_with_schema(response),
        }
    }

    /// 解析 JSON 输出（允许安全的尾随逗号修复）
    fn parse_json(&self, response: &str) -> ValidationResult {
        let json_str = extract_json_from_text(response);
        match serde_json::from_str::<Value>(&json_str) {
            Ok(value) => ValidationResult {
                valid: true,
                errors: Vec::new(),
                extracted: Some(value),
            },
            Err(err) => {
                if self.config.auto_fix {
                    if let Some(repaired) = repair_trailing_commas(&json_str) {
                        if let Ok(value) = serde_json::from_str::<Value>(&repaired) {
                            return ValidationResult {
                                valid: true,
                                errors: vec![format!("JSON 已自动修复（删除尾随逗号）: {}", err)],
                                extracted: Some(value),
                            };
                        }
                    }
                }
                ValidationResult {
                    valid: false,
                    errors: vec![format!("JSON 解析失败: {}", err)],
                    extracted: None,
                }
            }
        }
    }

    /// 解析 JSON 输出并校验 Schema
    fn parse_json_with_schema(&self, response: &str) -> ValidationResult {
        let mut result = self.parse_json(response);
        if !result.valid {
            return result;
        }
        let Some(definition) = &self.config.json_schema else {
            result.valid = false;
            result
                .errors
                .push("JSON Schema 模式缺少 json_schema 定义".to_string());
            return result;
        };
        let value = result.extracted.clone().unwrap_or(Value::Null);
        let schema_errors = validate_json_schema(&value, &definition.schema);
        if !schema_errors.is_empty() {
            result.valid = false;
            result.errors.extend(schema_errors);
        }
        result
    }
}

/// 从文本中提取 JSON 内容
///
/// 处理 LLM 输出中常见的 JSON 包裹（markdown 代码块、前后缀文本）。
pub fn extract_json_from_text(text: &str) -> String {
    let trimmed = text.trim();

    if let Some(json_str) = extract_from_markdown_code_block(trimmed, "json") {
        return json_str;
    }
    if let Some(json_str) = extract_from_markdown_code_block(trimmed, "") {
        return json_str;
    }

    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end >= start {
            let candidate = &trimmed[start..=end];
            if serde_json::from_str::<Value>(candidate).is_ok() {
                return candidate.to_string();
            }
        }
    }

    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if end >= start {
            let candidate = &trimmed[start..=end];
            if serde_json::from_str::<Value>(candidate).is_ok() {
                return candidate.to_string();
            }
        }
    }

    trimmed.to_string()
}

/// 从 markdown 代码块中提取内容
fn extract_from_markdown_code_block(text: &str, lang: &str) -> Option<String> {
    let start_marker = if lang.is_empty() {
        "```".to_string()
    } else {
        format!("```{}", lang)
    };

    let start = text.find(&start_marker)?;
    let content_start = start + start_marker.len();
    let after_start = &text[content_start..];
    let after_start = after_start.trim_start_matches(['\n', '\r']);
    let end = after_start.find("```")?;
    Some(after_start[..end].trim().to_string())
}

/// 只删除字符串之外的尾随逗号（`,}` / `,]`）
///
/// 返回 `None` 表示没有可安全修复的内容，或修复后仍不是合法 JSON。
fn repair_trailing_commas(json_str: &str) -> Option<String> {
    let chars: Vec<char> = json_str.chars().collect();
    let mut out = String::with_capacity(json_str.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut changed = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];

        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }

        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if matches!(chars.get(j), Some('}') | Some(']')) {
                changed = true;
                i += 1;
                continue;
            }
        }

        out.push(c);
        i += 1;
    }

    if !changed {
        return None;
    }
    serde_json::from_str::<Value>(&out)
        .ok()
        .map(|_| out.trim().to_string())
}

/// 用 `jsonschema` crate 校验（关键字覆盖由 crate 决定）
fn validate_json_schema(value: &Value, schema: &Value) -> Vec<String> {
    let validator = match jsonschema::JSONSchema::compile(schema) {
        Ok(validator) => validator,
        Err(err) => return vec![format!("Schema 无效: {}", err)],
    };
    let errors: Vec<String> = match validator.validate(value) {
        Ok(()) => Vec::new(),
        Err(errors) => errors.map(|e| e.to_string()).collect(),
    };
    errors
}

/// 生成 OpenAI 兼容的 `response_format` 参数
pub fn build_response_format(config: &StructuredOutputConfig) -> Option<Value> {
    match config.mode {
        StructuredOutputMode::None => None,
        StructuredOutputMode::Json => Some(json!({"type": "json_object"})),
        StructuredOutputMode::JsonSchema => {
            let definition = config.json_schema.as_ref()?;
            Some(json!({
                "type": "json_schema",
                "json_schema": {
                    "name": definition.name,
                    "strict": definition.strict,
                    "schema": definition.schema,
                }
            }))
        }
    }
}

/// 生成 Gemini `generationConfig` 的结构化输出片段
pub fn build_gemini_response_config(config: &StructuredOutputConfig) -> Option<Value> {
    match config.mode {
        StructuredOutputMode::None => None,
        StructuredOutputMode::Json => Some(json!({"responseMimeType": "application/json"})),
        StructuredOutputMode::JsonSchema => {
            let definition = config.json_schema.as_ref()?;
            Some(json!({
                "responseMimeType": "application/json",
                "responseSchema": sanitize_gemini_schema(&definition.schema),
            }))
        }
    }
}

/// Gemini `responseSchema` 只接受 OpenAPI 子集；移除它不认识的
/// `$schema` / `additionalProperties`（保留其余关键字）。
fn sanitize_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut sanitized = serde_json::Map::new();
            for (key, value) in map {
                if key == "$schema" || key == "additionalProperties" {
                    continue;
                }
                sanitized.insert(key.clone(), sanitize_gemini_schema(value));
            }
            Value::Object(sanitized)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_json_from_markdown() {
        let text = "```json\n{\"key\": \"value\"}\n```";
        assert_eq!(extract_json_from_text(text), "{\"key\": \"value\"}");

        let text = "Here is the result:\n```\n{\"key\": \"value\"}\n```\nDone.";
        assert_eq!(extract_json_from_text(text), "{\"key\": \"value\"}");
    }

    #[test]
    fn test_extract_json_object() {
        let text = "Some text before {\"key\": \"value\"} and after";
        assert_eq!(extract_json_from_text(text), "{\"key\": \"value\"}");
    }

    #[test]
    fn test_parse_json_valid() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::json());
        let result = parser.parse("{\"key\": \"value\"}");
        assert!(result.valid);
        assert_eq!(result.extracted.unwrap()["key"], "value");
        assert!(result.errors.is_empty());
    }

    #[test]
    fn test_parse_json_repairs_trailing_comma() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::json());
        let result = parser.parse("{\"key\": \"value\",}");
        assert!(result.valid);
        assert_eq!(result.extracted.unwrap()["key"], "value");
        assert!(result.errors.iter().any(|e| e.contains("自动修复")));
    }

    #[test]
    fn test_repair_preserves_commas_and_urls_inside_strings() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::json());
        let result = parser.parse(r#"{"s": "a,}", "url": "https://example.com/a",}"#);
        assert!(result.valid);
        let value = result.extracted.expect("应提取到 JSON");
        assert_eq!(value["s"], "a,}");
        assert_eq!(value["url"], "https://example.com/a");
    }

    #[test]
    fn test_repair_returns_none_when_no_change_or_still_invalid() {
        assert!(repair_trailing_commas(r#"{"a": 1}"#).is_none());
        assert!(repair_trailing_commas(r#"{"a": }"#).is_none());
        assert!(repair_trailing_commas(r#"{"s": "a,}"}"#).is_none());
        assert_eq!(
            repair_trailing_commas(r#"{"a": 1,}"#).as_deref(),
            Some(r#"{"a": 1}"#)
        );
        assert_eq!(
            repair_trailing_commas("[1, 2, ]").as_deref(),
            Some("[1, 2 ]")
        );
    }

    #[test]
    fn test_auto_fix_can_be_disabled() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::Json,
            auto_fix: false,
            ..Default::default()
        });
        assert!(!parser.parse("{\"key\": \"value\",}").valid);
    }

    #[test]
    fn test_parse_json_schema_valid() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::with_schema(
            JsonSchemaDefinition {
                name: "Person".to_string(),
                description: "A person".to_string(),
                strict: true,
                schema: json!({
                    "type": "object",
                    "required": ["name", "age"],
                    "additionalProperties": false,
                    "properties": {
                        "name": {"type": "string"},
                        "age": {"type": "integer"}
                    }
                }),
            },
        ));
        assert!(parser.parse(r#"{"name": "Alice", "age": 30}"#).valid);
    }

    #[test]
    fn test_parse_json_schema_rejects_invalid_values() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::with_schema(
            JsonSchemaDefinition {
                name: "Person".to_string(),
                description: String::new(),
                strict: true,
                schema: json!({
                    "type": "object",
                    "required": ["name", "age"],
                    "additionalProperties": false,
                    "properties": {
                        "name": {"type": "string"},
                        "age": {"type": "integer"}
                    }
                }),
            },
        ));

        let missing = parser.parse(r#"{"name": "Alice"}"#);
        assert!(!missing.valid);
        assert!(
            missing.errors.iter().any(|e| e.contains("age")),
            "{:?}",
            missing.errors
        );

        let float_age = parser.parse(r#"{"name": "Alice", "age": 1.5}"#);
        assert!(!float_age.valid, "integer 不应接受 1.5");

        let extra = parser.parse(r#"{"name": "Alice", "age": 30, "x": 1}"#);
        assert!(!extra.valid, "additionalProperties=false 应拒绝额外字段");
    }

    #[test]
    fn test_parse_json_schema_missing_definition() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig {
            mode: StructuredOutputMode::JsonSchema,
            json_schema: None,
            auto_fix: true,
        });
        let result = parser.parse(r#"{"a": 1}"#);
        assert!(!result.valid);
        assert!(result.errors.iter().any(|e| e.contains("缺少 json_schema")));
    }

    #[test]
    fn test_mode_none_is_always_valid() {
        let parser = StructuredOutputParser::new(StructuredOutputConfig::default());
        let result = parser.parse("not json");
        assert!(result.valid);
        assert!(result.extracted.is_none());
    }

    #[test]
    fn test_build_response_format() {
        assert!(build_response_format(&StructuredOutputConfig::default()).is_none());
        assert_eq!(
            build_response_format(&StructuredOutputConfig::json()).unwrap()["type"],
            "json_object"
        );

        let config = StructuredOutputConfig::with_schema(JsonSchemaDefinition {
            name: "person".to_string(),
            description: String::new(),
            strict: true,
            schema: json!({"type": "object"}),
        });
        let format = build_response_format(&config).unwrap();
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["json_schema"]["name"], "person");
    }

    #[test]
    fn test_build_gemini_response_config() {
        assert!(build_gemini_response_config(&StructuredOutputConfig::default()).is_none());
        assert_eq!(
            build_gemini_response_config(&StructuredOutputConfig::json()).unwrap()
                ["responseMimeType"],
            "application/json"
        );

        let config = StructuredOutputConfig::with_schema(JsonSchemaDefinition {
            name: "person".to_string(),
            description: String::new(),
            strict: true,
            schema: json!({"type": "object", "additionalProperties": false}),
        });
        let value = build_gemini_response_config(&config).unwrap();
        assert_eq!(value["responseMimeType"], "application/json");
        assert_eq!(value["responseSchema"]["type"], "object");
        assert!(value["responseSchema"]
            .get("additionalProperties")
            .is_none());
    }
}
