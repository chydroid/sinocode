// =============================================================================
// SinoCode - 工具参数 JSON Schema 深度归一化
// =============================================================================
//
// 对齐 Reasonix `CanonicalizeSchema`（internal/provider/schema_canonicalize.go）：
// 递归稳定化 JSON Schema，使「同一逻辑 schema 永远产生相同字节表示」，同时修复
// MCP 服务器常见的非规范输出，避免严格 provider（Anthropic / OpenAI）拒绝请求：
//
// 1. 空 / `null` 参数 → `{"type":"object","properties":{}}`
//    （`parameters: null` 会让部分严格 provider 直接 HTTP 400，空 RawMessage 甚至
//     会让整个请求 JSON 序列化失败）
// 2. 根节点缺失 `type` → 注入 `"object"`（工具参数必然是 JSON 对象）
// 3. 根节点 `type=="object"` 缺失 `properties` → 注入空对象
// 4. `required` 数组 → 排序（确定性字节）；`required` 非数组
//    （OpenAPI 风格 `{"required":true}`）→ 删除，避免整表被拒
// 5. `dependentRequired` 非对象 → 删除；内部数组排序
// 6. 递归处理 `properties` / `patternProperties` / `$defs` / `definitions` /
//    `dependentSchemas`（MCP 嵌套 schema 的 key 顺序同样不确定）
//
// 与 `deduplicate_tools` 的三级排序配合：先归一化 schema 内部字节，再按
// 「名称 → 描述 → 参数」排序，最终工具列表字节序列完全确定 —— 最大化跨会话
// provider 自动前缀缓存的命中率。
// =============================================================================

use serde_json::Value;

/// 空参数 schema（严格 provider 可接受的最小 object schema）
fn empty_object_schema() -> Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// 归一化一个工具参数 JSON Schema（递归稳定化 + 修复非规范形式）
pub fn canonicalize_schema(value: Value) -> Value {
    // 空 / null：MCP 工具常无参数，产出空对象 schema 而非 null / 空原始消息
    if value.is_null() {
        return empty_object_schema();
    }
    let mut v = canonicalize_schema_value(value);
    ensure_root_object(&mut v);
    v
}

/// 递归归一化 schema 值（不动根节点的 type/properties 注入，由外层 ensure 处理）
fn canonicalize_schema_value(v: Value) -> Value {
    match v {
        Value::Object(mut map) => {
            // 先收集 key 再取值，避免借用冲突
            let keys: Vec<String> = map.keys().cloned().collect();
            for k in keys {
                if let Some(inner) = map.remove(&k) {
                    let canon = match k.as_str() {
                        // 具名 schema 容器：逐项归一化
                        "properties" | "patternProperties" | "$defs" | "definitions"
                        | "dependentSchemas" => canonicalize_named_schemas(inner),
                        // dependentRequired 值必须是字符串数组
                        "dependentRequired" => canonicalize_dependent_required(inner),
                        _ => canonicalize_schema_value(inner),
                    };
                    map.insert(k, canon);
                }
            }

            // required 必须是字符串数组：数组则排序保证确定性，非数组（OpenAPI
            // 风格 `{"required":true}`）直接删除，避免整表被严格 provider 拒绝
            if let Some(req) = map.get("required") {
                match req {
                    Value::Array(arr) => {
                        let mut sorted = arr.clone();
                        sorted.sort_by_key(schema_json_string);
                        map.insert("required".to_string(), Value::Array(sorted));
                    }
                    _ => {
                        map.remove("required");
                    }
                }
            }
            if let Some(dr) = map.get("dependentRequired") {
                if !dr.is_object() {
                    map.remove("dependentRequired");
                }
            }
            Value::Object(map)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(canonicalize_schema_value).collect()),
        other => other,
    }
}

/// 具名 schema 容器（properties / $defs / definitions 等）的归一化：
/// 对象按 name→schema 逐项归一化；非对象则按普通 schema 递归
fn canonicalize_named_schemas(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (name, schema) in map {
                out.insert(name, canonicalize_schema_value(schema));
            }
            Value::Object(out)
        }
        other => canonicalize_schema_value(other),
    }
}

/// dependentRequired 的归一化：值必须为字符串数组（排序），非法项丢弃
fn canonicalize_dependent_required(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, inner) in map {
                match inner {
                    Value::Array(mut arr) => {
                        arr.sort_by_key(schema_json_string);
                        out.insert(key, Value::Array(arr));
                    }
                    _ => { /* 丢弃非数组项 */ }
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// 元素的确定性比较键（对齐 Reasonix `schemaJSONString`：按 JSON 序列化排序）
fn schema_json_string(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// 根节点补齐：缺失 `type` 注入 "object"；object 型缺失 `properties` 注入空对象
fn ensure_root_object(v: &mut Value) {
    if let Value::Object(map) = v {
        if !map.contains_key("type") {
            map.insert("type".to_string(), Value::String("object".to_string()));
        }
        if map.get("type").and_then(|t| t.as_str()) == Some("object")
            && !map.contains_key("properties")
        {
            map.insert(
                "properties".to_string(),
                Value::Object(serde_json::Map::new()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_null_becomes_empty_object_schema() {
        let canon = canonicalize_schema(Value::Null);
        assert_eq!(
            serde_json::to_string(&canon).unwrap(),
            r#"{"properties":{},"type":"object"}"#
        );
    }

    #[test]
    fn test_empty_object_gets_type_and_properties() {
        let canon = canonicalize_schema(serde_json::json!({}));
        assert_eq!(
            serde_json::to_string(&canon).unwrap(),
            r#"{"properties":{},"type":"object"}"#
        );
    }

    #[test]
    fn test_missing_type_injected() {
        let canon = canonicalize_schema(serde_json::json!({
            "properties": {"path": {"type": "string"}}
        }));
        assert_eq!(canon["type"], "object");
        assert!(canon["properties"].is_object());
    }

    #[test]
    fn test_non_object_root_untouched() {
        let canon = canonicalize_schema(serde_json::json!({"type": "array"}));
        assert_eq!(canon["type"], "array");
    }

    #[test]
    fn test_required_sorted() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "required": ["b", "a"]
        }));
        assert_eq!(canon["required"], serde_json::json!(["a", "b"]));
    }

    #[test]
    fn test_openapi_boolean_required_removed() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}},
            "required": true
        }));
        assert!(canon.get("required").is_none());
    }

    #[test]
    fn test_invalid_dependent_required_removed() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}},
            "dependentRequired": "not-an-object"
        }));
        assert!(canon.get("dependentRequired").is_none());
    }

    #[test]
    fn test_dependent_required_arrays_sorted() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "dependentRequired": {"a": ["b", "c"], "b": 3}
        }));
        assert_eq!(
            canon["dependentRequired"]["a"],
            serde_json::json!(["b", "c"])
        );
        assert!(canon["dependentRequired"].get("b").is_none());
    }

    #[test]
    fn test_nested_named_schemas_canonicalized() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "inner": {
                    "properties": {"x": {"type": "string"}, "y": {"type": "string"}},
                    "required": ["y", "x"]
                }
            },
            "$defs": {
                "sub": {
                    "type": "object",
                    "properties": {"z": {"type": "string"}},
                    "required": ["z"]
                }
            }
        }));
        assert_eq!(
            canon["properties"]["inner"]["required"],
            serde_json::json!(["x", "y"])
        );
        assert_eq!(canon["$defs"]["sub"]["required"], serde_json::json!(["z"]));
    }

    #[test]
    fn test_array_schemas_recursed() {
        let canon = canonicalize_schema(serde_json::json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {"a": {"type": "string"}},
                "required": ["a"]
            }
        }));
        assert_eq!(canon["items"]["required"], serde_json::json!(["a"]));
    }

    #[test]
    fn test_canonicalization_is_byte_deterministic() {
        // 同一逻辑 schema 的不同 key 书写顺序 → 归一化后字节完全一致
        let a = serde_json::json!({
            "properties": {"x": {"type": "string"}},
            "required": ["x"],
        });
        let b = serde_json::json!({
            "required": ["x"],
            "properties": {"x": {"type": "string"}},
        });
        assert_eq!(
            canonicalize_schema(a).to_string(),
            canonicalize_schema(b).to_string()
        );
    }

    #[test]
    fn test_plain_string_passthrough() {
        assert_eq!(
            canonicalize_schema(Value::String("s".into())),
            Value::String("s".into())
        );
    }
}
