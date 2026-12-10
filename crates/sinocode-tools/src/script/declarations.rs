//! JSON Schema → 紧凑 TypeScript 类型声明
//!
//! 移植自 pi `packages/codemode/src/declarations.ts` 的 `schemaToType` /
//! `resolveSchemaRef` / `constraintTags`。只依赖 `serde_json` 的纯函数：
//! 供 `tools.describe` 给模型返回比原始 schema 更省 token 的声明文本。
//!
//! 口径（与 pi 一致）：
//! - 对象按属性名排序、`required` 决定 `?`、`additionalProperties` → 索引签名；
//! - 属性描述与类型表达不了的约束（`@integer @minimum ... @default`）转 `//` 注释，
//!   有注释多行、无注释单行；
//! - 本地 `$ref`（`#`、`#/$defs/...`、`#/definitions/...`）解析：URI 解码 +
//!   JSON Pointer 转义（`~1`→`/`、`~0`→`~`），环保护 + 32 次展开上限；
//! - 渲染结果超过 `max_chars` 时先去约束标签重渲染，仍超 → `unknown`。

use serde_json::Value;

/// 输入 schema 渲染的默认字符上限（pi `DEFAULT_INPUT_SCHEMA_MAX_CHARS`）
pub const DEFAULT_INPUT_SCHEMA_MAX_CHARS: usize = 16_000;

/// 单次渲染允许的本地 `$ref` 展开次数（pi `MAX_REF_EXPANSIONS`）
const MAX_REF_EXPANSIONS: usize = 32;

/// 单个属性标签的最大长度，过长（大默认值、长 pattern）直接省略
const MAX_TAG_CHARS: usize = 80;

const INDENT: &str = "  ";

/// 数字/字符串约束关键字（pi `TAG_KEYWORDS`）
const TAG_KEYWORDS: [&str; 11] = [
    "minimum",
    "exclusiveMinimum",
    "maximum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];

/// 同时出现的下界取最大者，上界取最小者
const LOWER_BOUNDS: [&str; 4] = ["minimum", "exclusiveMinimum", "minLength", "minItems"];
const UPPER_BOUNDS: [&str; 4] = ["maximum", "exclusiveMaximum", "maxLength", "maxItems"];

/// 渲染一个工具的声明：`name(args: <type>): string;`
///
/// 输出类型恒为 `string` —— 本项目工具没有 output schema，脚本经
/// `tools.result(i)` 读到的就是文本，如实渲染而不臆造结构化输出。
pub fn render_tool_signature(name: &str, parameters: &Value) -> String {
    format!(
        "{}(args: {}): string;",
        name,
        schema_to_type(parameters, DEFAULT_INPUT_SCHEMA_MAX_CHARS)
    )
}

/// JSON Schema → 紧凑类型表达式
///
/// 结果超过 `max_chars` 时先去约束标签重渲染，仍超则退化为 `unknown`。
pub fn schema_to_type(schema: &Value, max_chars: usize) -> String {
    let mut ctx = Context {
        root: schema,
        resolving: Vec::new(),
        expansions: 0,
        tags: true,
    };
    let rendered = to_type(schema, &mut ctx);
    if char_len(&rendered) <= max_chars {
        return rendered;
    }
    ctx.resolving.clear();
    ctx.expansions = 0;
    ctx.tags = false;
    let untagged = to_type(schema, &mut ctx);
    if char_len(&untagged) <= max_chars {
        untagged
    } else {
        "unknown".to_string()
    }
}

struct Context<'a> {
    root: &'a Value,
    /// 当前路径上正在展开的 `$ref`，用于在递归类型处停下
    resolving: Vec<String>,
    expansions: usize,
    /// 属性注释是否包含约束标签
    tags: bool,
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn to_type(schema: &Value, ctx: &mut Context<'_>) -> String {
    let map = match schema {
        Value::Bool(true) => return "unknown".to_string(),
        Value::Bool(false) => return "never".to_string(),
        Value::Object(map) => map,
        // 非对象/布尔 schema（如数组、标量）无类型可表达
        _ => return "unknown".to_string(),
    };

    if let Some(Value::String(reference)) = map.get("$ref") {
        if ctx.resolving.iter().any(|r| r == reference) || ctx.expansions >= MAX_REF_EXPANSIONS {
            return "unknown".to_string();
        }
        let Some(target) = resolve_schema_ref(reference, ctx.root) else {
            return "unknown".to_string();
        };
        ctx.expansions += 1;
        ctx.resolving.push(reference.clone());
        let rendered = to_type(target, ctx);
        ctx.resolving.pop();
        return rendered;
    }

    if let Some(value) = map.get("const") {
        return json_literal(value);
    }
    if let Some(Value::Array(values)) = map.get("enum") {
        return union(values.iter().map(json_literal).collect());
    }

    let variants = match map.get("anyOf") {
        Some(Value::Array(v)) => Some(v),
        _ => match map.get("oneOf") {
            Some(Value::Array(v)) => Some(v),
            _ => None,
        },
    };
    if let Some(variants) = variants {
        return union(variants.iter().map(|v| to_type(v, ctx)).collect());
    }
    if let Some(Value::Array(parts)) = map.get("allOf") {
        let parts: Vec<String> = parts
            .iter()
            .map(|part| to_type(part, ctx))
            .filter(|part| part != "unknown")
            .collect();
        if parts.is_empty() {
            return "unknown".to_string();
        }
        return parts
            .into_iter()
            .map(|part| {
                if part.contains(" | ") {
                    format!("({part})")
                } else {
                    part
                }
            })
            .collect::<Vec<_>>()
            .join(" & ");
    }

    match map.get("type") {
        Some(Value::Array(types)) => {
            let sub_types: Vec<String> = types
                .iter()
                .map(|entry| {
                    let mut sub = map.clone();
                    sub.insert("type".to_string(), entry.clone());
                    to_type(&Value::Object(sub), ctx)
                })
                .collect();
            union(sub_types)
        }
        Some(Value::String(t)) => match t.as_str() {
            "string" => "string".to_string(),
            "number" | "integer" => "number".to_string(),
            "boolean" => "boolean".to_string(),
            "null" => "null".to_string(),
            "array" => array_type(map, ctx),
            "object" => object_type(map, ctx),
            _ => "unknown".to_string(),
        },
        Some(_) => "unknown".to_string(),
        None => {
            if map.contains_key("properties")
                || map.contains_key("additionalProperties")
                || map.contains_key("required")
            {
                object_type(map, ctx)
            } else if map.contains_key("items") || map.contains_key("prefixItems") {
                array_type(map, ctx)
            } else {
                "unknown".to_string()
            }
        }
    }
}

/// 数组：单 item schema → `Array<T>`；元组 → `[A, B]`；否则 `unknown[]`
fn array_type(map: &serde_json::Map<String, Value>, ctx: &mut Context<'_>) -> String {
    if let Some(items) = map.get("items") {
        if !items.is_array() {
            return format!("Array<{}>", to_type(items, ctx));
        }
    }
    let tuple: &[Value] = match map.get("prefixItems") {
        Some(Value::Array(items)) => items,
        _ => match map.get("items") {
            Some(Value::Array(items)) => items,
            _ => &[],
        },
    };
    if !tuple.is_empty() {
        return format!(
            "[{}]",
            tuple
                .iter()
                .map(|item| to_type(item, ctx))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    "unknown[]".to_string()
}

/// 对象：属性按名排序，`required` 决定 `?`，约束/描述转 `//` 注释
fn object_type(map: &serde_json::Map<String, Value>, ctx: &mut Context<'_>) -> String {
    let empty = serde_json::Map::new();
    let properties = map
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let required: Vec<&str> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort();

    let mut members: Vec<String> = names
        .iter()
        .map(|name| {
            let optional = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            format!(
                "{}{}: {};",
                property_key(name),
                optional,
                to_type(&properties[*name], ctx)
            )
        })
        .collect();

    match map.get("additionalProperties") {
        Some(Value::Bool(false)) => {}
        Some(value) => {
            let extra = if *value == Value::Bool(true) {
                "unknown".to_string()
            } else {
                to_type(value, ctx)
            };
            members.push(format!("[key: string]: {};", extra));
        }
        None => {
            if names.is_empty() {
                members.push("[key: string]: unknown;".to_string());
            }
        }
    }

    if members.is_empty() {
        return "{}".to_string();
    }

    let comments: Vec<Vec<String>> = names
        .iter()
        .map(|name| {
            let mut lines: Vec<String> = description_of(&properties[*name])
                .split(line_terminator)
                .map(|line| line.trim().to_string())
                .filter(|line| !line.is_empty())
                .collect();
            let tags = if ctx.tags {
                constraint_tags(&properties[*name])
            } else {
                String::new()
            };
            if !tags.is_empty() {
                lines.push(tags);
            }
            lines
        })
        .collect();

    if !comments.iter().any(|comment| !comment.is_empty()) {
        return format!("{{ {} }}", members.join(" "));
    }

    let mut lines = vec!["{".to_string()];
    for (index, comment) in comments.iter().enumerate() {
        for line in comment {
            lines.push(format!("{INDENT}// {line}"));
        }
        let member = members[index].replace('\n', &format!("\n{INDENT}"));
        lines.push(format!("{INDENT}{member}"));
    }
    for member in &members[names.len()..] {
        lines.push(format!("{INDENT}{member}"));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

/// 本地 `$ref`（`#`、`#/$defs/Item`）在 `root` 中命中的子 schema
///
/// 远端引用、命名不到任何东西、中转非对象节点时返回 `None`。
/// 指针段先 URI 解码，再按 JSON Pointer 反转义（`~1` → `/`、`~0` → `~`）。
fn resolve_schema_ref<'a>(reference: &str, root: &'a Value) -> Option<&'a Value> {
    if reference != "#" && !reference.starts_with("#/") {
        return None;
    }
    let mut current = root;
    let path = if reference == "#" {
        ""
    } else {
        &reference[2..]
    };
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        let decoded = percent_decode(segment)?;
        let key = decoded.replace("~1", "/").replace("~0", "~");
        current = current.as_object()?.get(&key)?;
    }
    match current {
        Value::Bool(_) | Value::Object(_) => Some(current),
        _ => None,
    }
}

/// `decodeURIComponent` 的等价物：`%XX` 按 UTF-8 字节解码，非法转义返回 `None`
fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_digit(*bytes.get(i + 1)?)?;
            let lo = hex_digit(*bytes.get(i + 2)?)?;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 合法 TypeScript 标识符直接作键名，否则 JSON 引号转义
fn property_key(name: &str) -> String {
    if is_identifier(name) {
        name.to_string()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn union(types: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for t in types {
        if !unique.contains(&t) {
            unique.push(t);
        }
    }
    if unique.iter().any(|t| t == "unknown") {
        return "unknown".to_string();
    }
    if unique.is_empty() {
        return "never".to_string();
    }
    unique.join(" | ")
}

fn json_literal(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "unknown".to_string())
}

fn description_of(property: &Value) -> String {
    property
        .as_object()
        .and_then(|map| map.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn line_terminator(c: char) -> bool {
    c == '\r' || c == '\n' || c == '\u{2028}' || c == '\u{2029}'
}

/// 类型表达不了的约束，渲染为 JSDoc 风格标签（pi `constraintTags`）
///
/// 可选字段（如 Pydantic 的 `int | None`）约束在非 null 分支里，
/// 分支约束与属性自身约束同时成立，故两者都读取。
fn constraint_tags(schema: &Value) -> String {
    let Some(map) = schema.as_object() else {
        return String::new();
    };

    let variants = match map.get("anyOf") {
        Some(Value::Array(v)) => Some(v),
        _ => match map.get("oneOf") {
            Some(Value::Array(v)) => Some(v),
            _ => None,
        },
    };
    let non_null: Vec<&Value> = variants
        .map(|list| {
            list.iter()
                .filter(|v| v.get("type") != Some(&Value::String("null".to_string())))
                .collect()
        })
        .unwrap_or_default();
    let branch = if non_null.len() == 1 {
        non_null[0].as_object()
    } else {
        None
    };

    let mut branches: Vec<serde_json::Map<String, Value>> = vec![map.clone()];
    if let Some(branch) = branch {
        branches.push(branch.clone());
    }

    // Draft-04 / OpenAPI 3.0：布尔 exclusiveMinimum/Maximum 与 minimum/maximum 组合
    for branch in branches.iter_mut() {
        if branch.get("exclusiveMinimum") == Some(&Value::Bool(true)) {
            if let Some(minimum) = branch.get("minimum").cloned() {
                branch.insert("minimum".to_string(), Value::Null);
                branch.insert("exclusiveMinimum".to_string(), minimum);
            }
        }
        if branch.get("exclusiveMaximum") == Some(&Value::Bool(true)) {
            if let Some(maximum) = branch.get("maximum").cloned() {
                branch.insert("maximum".to_string(), Value::Null);
                branch.insert("exclusiveMaximum".to_string(), maximum);
            }
        }
    }

    let mut tags: Vec<String> = Vec::new();
    let is_integer = |value: Option<&Value>| match value {
        Some(Value::String(t)) => t == "integer",
        Some(Value::Array(types)) => types.iter().any(|t| t == "integer"),
        _ => false,
    };
    if branches.iter().any(|b| is_integer(b.get("type"))) {
        tags.push("@integer".to_string());
    }
    for keyword in TAG_KEYWORDS {
        let values: Vec<&Value> = branches.iter().filter_map(|b| b.get(keyword)).collect();
        if LOWER_BOUNDS.contains(&keyword) || UPPER_BOUNDS.contains(&keyword) {
            let numbers: Vec<f64> = values.iter().filter_map(|v| v.as_f64()).collect();
            if numbers.is_empty() {
                continue;
            }
            let number = if LOWER_BOUNDS.contains(&keyword) {
                numbers.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
            } else {
                numbers.iter().cloned().fold(f64::INFINITY, f64::min)
            };
            tags.push(format!("@{} {}", keyword, format_number(number)));
            continue;
        }
        let mut seen: Vec<String> = Vec::new();
        for value in values {
            let rendered = match value {
                Value::Number(_) => value.to_string(),
                Value::String(s) => s.clone(),
                _ => continue,
            };
            if !seen.contains(&rendered) {
                seen.push(rendered);
            }
        }
        for rendered in seen {
            tags.push(format!("@{} {}", keyword, rendered));
        }
    }
    if branches
        .iter()
        .any(|b| b.get("uniqueItems") == Some(&Value::Bool(true)))
    {
        tags.push("@uniqueItems".to_string());
    }
    // 注解（而非约束）只看属性本身
    if let Some(default) = map.get("default") {
        if !default.is_null() {
            tags.push(format!(
                "@default {}",
                serde_json::to_string(default).unwrap_or_default()
            ));
        }
    }
    if map.get("deprecated") == Some(&Value::Bool(true)) {
        tags.push("@deprecated".to_string());
    }

    tags.into_iter()
        .filter(|tag| char_len(tag) <= MAX_TAG_CHARS)
        .map(|tag| escape_line_terminators(&tag))
        .collect::<Vec<_>>()
        .join(" ")
}

fn escape_line_terminators(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\r' => "\\u000d".to_string(),
            '\n' => "\\u000a".to_string(),
            '\u{2028}' => "\\u2028".to_string(),
            '\u{2029}' => "\\u2029".to_string(),
            other => other.to_string(),
        })
        .collect()
}

/// JS `Math.max(...)` / 模板字符串的数字格式：整数值不带 `.0`
fn format_number(number: f64) -> String {
    if number.is_finite() && number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn primitives_and_null() {
        assert_eq!(schema_to_type(&json!({"type":"string"}), 100), "string");
        assert_eq!(schema_to_type(&json!({"type":"integer"}), 100), "number");
        assert_eq!(schema_to_type(&json!({"type":"boolean"}), 100), "boolean");
        assert_eq!(schema_to_type(&json!({"type":"null"}), 100), "null");
    }

    #[test]
    fn const_and_enum() {
        assert_eq!(schema_to_type(&json!({"const":"go"}), 100), "\"go\"");
        assert_eq!(
            schema_to_type(&json!({"enum":["a","b"]}), 100),
            "\"a\" | \"b\""
        );
        assert_eq!(schema_to_type(&json!({"enum":[]}), 100), "never");
    }

    #[test]
    fn unions_and_intersections() {
        assert_eq!(
            schema_to_type(&json!({"type":["string","null"]}), 100),
            "string | null"
        );
        assert_eq!(
            schema_to_type(&json!({"anyOf":[{"type":"string"},{"type":"number"}]}), 100),
            "string | number"
        );
        assert_eq!(
            schema_to_type(
                &json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":"object","properties":{"b":{"type":"number"}}}]}),
                200
            ),
            "{ a?: string; } & { b?: number; }"
        );
    }

    #[test]
    fn object_single_line_without_comments() {
        assert_eq!(
            schema_to_type(
                &json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
                200
            ),
            "{ path: string; }"
        );
    }

    #[test]
    fn object_multiline_with_description_and_tags() {
        let schema = json!({
            "type":"object",
            "properties":{
                "count":{"type":"integer","description":"命中条数","minimum":1,"default":20}
            }
        });
        let rendered = schema_to_type(&schema, 200);
        assert!(rendered.starts_with("{\n"), "有注释应多行: {rendered}");
        assert!(rendered.contains("// 命中条数"), "{rendered}");
        assert!(
            rendered.contains("// @integer @minimum 1 @default 20"),
            "{rendered}"
        );
        assert!(rendered.contains("count?: number;"), "{rendered}");
    }

    #[test]
    fn array_and_tuple() {
        assert_eq!(
            schema_to_type(&json!({"type":"array","items":{"type":"string"}}), 100),
            "Array<string>"
        );
        assert_eq!(
            schema_to_type(
                &json!({"type":"array","prefixItems":[{"type":"string"},{"type":"number"}]}),
                100
            ),
            "[string, number]"
        );
        assert_eq!(schema_to_type(&json!({"type":"array"}), 100), "unknown[]");
    }

    #[test]
    fn additional_properties() {
        assert_eq!(
            schema_to_type(
                &json!({"type":"object","additionalProperties":{"type":"number"}}),
                100
            ),
            "{ [key: string]: number; }"
        );
        assert_eq!(
            schema_to_type(&json!({"type":"object"}), 100),
            "{ [key: string]: unknown; }"
        );
        assert_eq!(
            schema_to_type(&json!({"type":"object","additionalProperties":false}), 100),
            "{}"
        );
    }

    #[test]
    fn local_ref_resolves_and_cycle_is_unknown() {
        let schema = json!({
            "$defs":{"Item":{"type":"object","properties":{"id":{"type":"string"}}}},
            "type":"object",
            "properties":{"item":{"$ref":"#/$defs/Item"}}
        });
        let rendered = schema_to_type(&schema, 200);
        assert!(rendered.contains("id?: string;"), "{rendered}");

        let cyclic = json!({"$ref":"#"});
        assert_eq!(schema_to_type(&cyclic, 100), "unknown");
    }

    #[test]
    fn draft04_boolean_exclusive_bound() {
        let schema = json!({
            "type":"object",
            "properties":{"n":{"type":"number","minimum":1,"exclusiveMinimum":true}}
        });
        let rendered = schema_to_type(&schema, 200);
        assert!(rendered.contains("@exclusiveMinimum 1"), "{rendered}");
    }

    #[test]
    fn property_key_quotes_non_identifiers() {
        let schema = json!({
            "type":"object",
            "properties":{"has-dash":{"type":"string"}}
        });
        let rendered = schema_to_type(&schema, 100);
        assert!(rendered.contains("\"has-dash\"?: string;"), "{rendered}");
    }

    #[test]
    fn oversized_schema_falls_back_to_unknown() {
        let schema = json!({
            "type":"object",
            "properties":{"very_long_name_that_cannot_fit_in_a_tiny_budget":{"type":"string"}}
        });
        assert_eq!(schema_to_type(&schema, 5), "unknown");
    }

    #[test]
    fn render_signature_shape() {
        let signature = render_tool_signature(
            "read_file",
            &json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        );
        assert_eq!(signature, "read_file(args: { path: string; }): string;");
    }
}
