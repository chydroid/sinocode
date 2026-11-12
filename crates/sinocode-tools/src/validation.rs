// =============================================================================
// SinoCode Tools - 工具参数运行时校验器（P0-2 ）
// =============================================================================
// 此前 executor/ 在每次工具调用入口直接 `JSONSchema::compile(params_schema)`：
// 每次调用重新编译 schema，且无法控制 additionalProperties 策略（严格/宽松）。
//
// 本模块提供：
// 1. `SchemaValidator`：按工具名缓存已编译的 `jsonschema::JSONSchema`，
//    同一工具的多次调用只编译一次（对齐 Pi TypeBox Compile 缓存校验器）。
// 2. `AdditionalPropertiesPolicy`：策略枚举（Strict / Lenient / 默认按 schema 原样），
//    Strict 模式下若 schema 未显式声明 additionalProperties，则注入
//    `additionalProperties: false` 后校验（TypeBox 风格默认严格）。
// 3. `validate_params`：统一入口，返回结构化校验错误列表。
//
// 默认行为为 Lenient（不改变现有工具行为），executor 可按需启用 Strict。
// =============================================================================

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// additionalProperties 策略
///
/// - `Lenient`（默认）：完全按 schema 原样校验，不做注入。
///   JSON Schema 默认允许额外属性，现有工具行为不变。
/// - `Strict`：若 schema 顶层未显式声明 `additionalProperties`，
///   注入 `additionalProperties: false` 后再校验（TypeBox 风格默认严格，
///   未声明的额外属性被拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdditionalPropertiesPolicy {
    /// 按 schema 原样校验（默认，行为不变）
    #[default]
    Lenient,
    /// 未显式声明时注入 additionalProperties: false
    Strict,
}

/// 参数校验结果
#[derive(Debug, Clone)]
pub enum ValidationResult {
    /// 校验通过
    Ok,
    /// 校验失败，携带结构化错误列表（供 executor 生成模型可读的错误信息）
    Failed(Vec<ValidationError>),
    /// 该工具无参数 schema（非对象类型），跳过校验
    NoSchema,
}

/// 单条参数校验错误
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// JSON 路径（如 `/file_path`、`/intent/0`）
    pub instance_path: String,
    /// 人类可读的错误描述
    pub message: String,
}

impl ValidationResult {
    /// 校验是否通过
    pub fn is_ok(&self) -> bool {
        matches!(self, ValidationResult::Ok | ValidationResult::NoSchema)
    }

    /// 若校验失败，返回错误列表
    pub fn errors(&self) -> Option<&Vec<ValidationError>> {
        match self {
            ValidationResult::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// 编译 schema 缓存
///
/// key: 工具名 + 策略 + schema 内容指纹（防止同一工具 schema 更新后命中旧编译结果）
/// value: 已编译的 `jsonschema::JSONSchema`（以 `Arc` 共享，因 JSONSchema 不可 Clone）
///
/// 使用 `std::sync::Mutex`（编译耗时极短且无 await，不需要 tokio 锁）。
/// 缓存整体再包一层 `Arc`：`SchemaValidator` 的克隆（如 executor 的
/// `clone_isolated` / `clone_shared_with_fresh_token`）共享同一份编译缓存，
/// 任何实例新编译的 schema 立即可被其它实例复用。
#[derive(Default, Clone)]
pub struct SchemaValidator {
    cache: Arc<Mutex<HashMap<String, Arc<jsonschema::JSONSchema>>>>,
    policy: AdditionalPropertiesPolicy,
}

impl SchemaValidator {
    /// 创建 Lenient（默认）策略的校验器
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(HashMap::new())),
            policy: AdditionalPropertiesPolicy::default(),
        }
    }

    /// 创建指定策略的校验器
    pub fn with_policy(policy: AdditionalPropertiesPolicy) -> Self {
        Self {
            cache: Arc::new(Mutex::new(HashMap::new())),
            policy,
        }
    }

    /// 当前策略
    pub fn policy(&self) -> AdditionalPropertiesPolicy {
        self.policy
    }

    /// 缓存条目数（诊断用）
    pub fn cache_len(&self) -> usize {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 按策略构造实际用于编译的 schema。
    ///
    /// Strict 模式且 schema 顶层未显式声明 additionalProperties 时，
    /// 注入 `additionalProperties: false`。Lenient 模式原样返回。
    fn prepare_schema(&self, schema: &Value) -> Value {
        if self.policy == AdditionalPropertiesPolicy::Strict {
            let obj = match schema.as_object() {
                Some(o) => o,
                None => return schema.clone(),
            };
            // 已显式声明 additionalProperties（false / true / 子 schema）则不覆盖
            if !obj.contains_key("additionalProperties") {
                let mut modified = obj.clone();
                modified.insert("additionalProperties".to_string(), Value::Bool(false));
                return Value::Object(modified);
            }
            schema.clone()
        } else {
            schema.clone()
        }
    }

    /// 获取（或编译并缓存）指定工具的 schema 校验器
    ///
    /// 返回缓存的 `Arc<JSONSchema>` 句柄（JSONSchema 不可 Clone，
    /// 以 `Arc` 共享避免深拷贝；每次调用 `validate` 仍是对同一编译产物的复用）。
    fn compiled(
        &self,
        tool_name: &str,
        schema: &Value,
    ) -> Option<std::sync::Arc<jsonschema::JSONSchema>> {
        let prepared = self.prepare_schema(schema);
        // 仅对象类型 schema 才编译（与 executor 现有行为一致：非对象跳过校验）
        prepared.as_object()?;

        // 缓存 key：工具名 + 策略 + schema 指纹（序列化结果即可作为内容指纹）
        let key = format!(
            "{}|{}|{}",
            tool_name,
            match self.policy {
                AdditionalPropertiesPolicy::Lenient => "L",
                AdditionalPropertiesPolicy::Strict => "S",
            },
            prepared
        );

        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&key) {
            return Some(std::sync::Arc::clone(cached));
        }
        match jsonschema::JSONSchema::compile(&prepared) {
            Ok(compiled) => {
                // 简单容量保护：超过 256 条直接重建（工具注册表规模远小于此）
                if cache.len() >= 256 {
                    cache.clear();
                }
                let shared = std::sync::Arc::new(compiled);
                cache.insert(key, std::sync::Arc::clone(&shared));
                Some(shared)
            }
            Err(_) => None,
        }
    }

    /// 校验工具调用参数是否符合 schema
    ///
    /// # 参数
    /// - `tool_name`: 工具名（用于缓存 key）
    /// - `schema`: 工具的参数 JSON Schema（`Tool.parameters`）
    /// - `args`: 实际调用参数
    ///
    /// # 返回
    /// `ValidationResult`；schema 非对象 / 编译失败时返回 `NoSchema`（跳过校验，
    /// 保持宽松，不破坏现有工具）。
    pub fn validate_params(
        &self,
        tool_name: &str,
        schema: &Value,
        args: &Value,
    ) -> ValidationResult {
        let Some(compiled) = self.compiled(tool_name, schema) else {
            return ValidationResult::NoSchema;
        };
        // Arc<JSONSchema>：validate 借用 compiled，结果在块内立即物化为 Vec，
        // 避免跨块借用临时对象。
        let validation = compiled.validate(args);
        match validation {
            Ok(()) => ValidationResult::Ok,
            Err(errors) => {
                let errs: Vec<ValidationError> = errors
                    .take(10)
                    .map(|e| ValidationError {
                        instance_path: e.instance_path.to_string(),
                        message: e.to_string(),
                    })
                    .collect();
                ValidationResult::Failed(errs)
            }
        }
    }

    /// 校验失败时生成模型可读的错误文本（executor 直接用于 failure 消息）
    pub fn format_errors(tool_name: &str, result: &ValidationResult) -> Option<String> {
        let errors = result.errors()?;
        let lines: Vec<String> = errors
            .iter()
            .map(|e| {
                // v1.0.456：缺失 required 属性时 instance_path 为空（错误定位在根上），
                // 旧写法渲染成「: "todos" is a required property」的孤立冒号。
                // 路径为空时省略前缀，只留 message。
                if e.instance_path.trim().is_empty() {
                    e.message.clone()
                } else {
                    format!("{}: {}", e.instance_path, e.message)
                }
            })
            .collect();
        Some(format!(
            "工具 '{}' 参数校验失败:\n{}",
            tool_name,
            lines.join("\n")
        ))
    }
}

// =============================================================================
// 参数类型强制转换（coerce）
// =============================================================================
// 对标 Pi `packages/schema/src/coerce.ts`：校验之前先按 schema 做确定性类型还原。
// 模型（尤其国内 provider）常把数字/布尔写成字符串、把数组写成单值、给可选字段
// 塞 null —— 这些都能按 schema 无损还原，不该浪费一轮「校验失败 → 模型重发」。
//
// 与 Pi 的有意偏差：required 字段的 null **不**静默转成 0 / "" / false。那会把
// 「模型没给值」变成「给了个 0」，属于静默改语义；这里保留 null 交校验报错。
// =============================================================================

/// 递归深度上限：防御病态 schema（自引用 / 超深嵌套）把调用栈打爆
const MAX_COERCE_DEPTH: usize = 32;

/// 按 schema 强制转换参数类型。
///
/// 返回 `None` 表示无需改动 —— 调用方沿用原参数，校验失败文案仍反映模型真实
/// 发送的内容（不把「我们改过的值」当成「模型给的值」回灌）。
pub fn coerce_args(schema: &Value, args: &Value) -> Option<Value> {
    let dropped = drop_optional_nulls(schema, args, 0);
    let mut converted = convert_types(schema, &dropped, 0);

    // 路径类参数不做「单值 → 数组」包装：对外部进程声明的 schema，本地不改写
    // 路径形态（fail closed）。内置工具的路径键都声明为 string，走不到这里；
    // 能走到的只有 MCP 工具。
    // 注：原理由「审批/沙箱的路径提取只认字符串」已修掉——提取统一走
    // `ToolExecutor::path_arg_values`，字符串与数组两形态都认。护栏因此不再是
    // 安全必需，保留为保守默认；放开它可让「远端把 path 声明成 array、模型给了
    // 单值」这类合法调用通过校验，属产品决策，未擅自放开。
    if let (Some(orig), Some(out)) = (args.as_object(), converted.as_object_mut()) {
        for key in crate::executor::ToolExecutor::PATH_ARG_KEYS {
            let was_string = orig.get(*key).is_some_and(|v| v.is_string());
            let now_array = out.get(*key).is_some_and(|v| v.is_array());
            if was_string && now_array {
                out.insert((*key).to_string(), orig[*key].clone());
            }
        }
    }

    if &converted == args {
        None
    } else {
        Some(converted)
    }
}

/// schema 声明的类型列表（`type` 可以是字符串或字符串数组）
fn declared_types(schema: &serde_json::Map<String, Value>) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str()).collect(),
        _ => Vec::new(),
    }
}

fn matches_type(value: &Value, ty: &str) -> bool {
    match ty {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn accepts_null(schema: &Value) -> bool {
    schema
        .as_object()
        .map(|o| declared_types(o).contains(&"null"))
        .unwrap_or(false)
}

/// `$ref` 子树不在本地解析（缺少根 schema 的 `$defs`），原样保留交校验判定
fn is_unresolved_ref(schema: &serde_json::Map<String, Value>) -> bool {
    schema.contains_key("$ref")
}

/// Pi pass 1：丢弃「可选且 schema 不接受 null」的 null 属性
fn drop_optional_nulls(schema: &Value, value: &Value, depth: usize) -> Value {
    if depth >= MAX_COERCE_DEPTH {
        return value.clone();
    }
    let Some(obj) = schema.as_object() else {
        return value.clone();
    };
    if is_unresolved_ref(obj) {
        return value.clone();
    }

    if let Some(arr) = value.as_array() {
        if let Some(items) = obj.get("items").filter(|i| !i.is_array()) {
            return Value::Array(
                arr.iter()
                    .map(|v| drop_optional_nulls(items, v, depth + 1))
                    .collect(),
            );
        }
        return value.clone();
    }

    let Some(map) = value.as_object() else {
        return value.clone();
    };
    let Some(props) = obj.get("properties").and_then(|p| p.as_object()) else {
        return value.clone();
    };
    let required: std::collections::HashSet<&str> = obj
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    let mut out = map.clone();
    let mut changed = false;
    for (key, val) in map {
        let Some(prop_schema) = props.get(key) else {
            continue;
        };
        if val.is_null() && !required.contains(key.as_str()) && !accepts_null(prop_schema) {
            out.remove(key);
            changed = true;
            continue;
        }
        let next = drop_optional_nulls(prop_schema, val, depth + 1);
        if &next != val {
            out.insert(key.clone(), next);
            changed = true;
        }
    }
    if changed {
        Value::Object(out)
    } else {
        value.clone()
    }
}

/// Pi pass 2：按声明类型还原标量、单值包成数组、递归进对象/数组成员
fn convert_types(schema: &Value, value: &Value, depth: usize) -> Value {
    if depth >= MAX_COERCE_DEPTH {
        return value.clone();
    }
    let Some(obj) = schema.as_object() else {
        return value.clone();
    };
    if is_unresolved_ref(obj) {
        return value.clone();
    }

    let types = declared_types(obj);
    // 已符合声明类型（或未声明类型）：只做结构递归，不动标量
    if types.is_empty() || types.iter().any(|t| matches_type(value, t)) {
        return convert_structural(obj, value, depth);
    }

    // 数组：单值包一层。tuple（`prefixItems` / 数组式 `items`）语义是定长元组，
    // 包装会改变元数，Pi 同样不包。
    if types.contains(&"array") && !value.is_array() {
        let is_tuple = obj.contains_key("prefixItems")
            || obj.get("items").map(|i| i.is_array()).unwrap_or(false);
        if !is_tuple {
            let inner = match obj.get("items") {
                Some(item_schema) => convert_types(item_schema, value, depth + 1),
                None => value.clone(),
            };
            return Value::Array(vec![inner]);
        }
    }

    for ty in &types {
        if let Some(converted) = coerce_scalar(value, ty) {
            return converted;
        }
    }
    value.clone()
}

/// 递归进已声明的对象属性与数组成员（值本身类型已正确时走这里）
fn convert_structural(
    schema: &serde_json::Map<String, Value>,
    value: &Value,
    depth: usize,
) -> Value {
    if let (Some(props), Some(map)) = (
        schema.get("properties").and_then(|p| p.as_object()),
        value.as_object(),
    ) {
        let mut out = map.clone();
        let mut changed = false;
        for (key, val) in map {
            if let Some(prop_schema) = props.get(key) {
                let next = convert_types(prop_schema, val, depth + 1);
                if &next != val {
                    out.insert(key.clone(), next);
                    changed = true;
                }
            }
        }
        if changed {
            return Value::Object(out);
        }
    }

    if let (Some(items), Some(arr)) = (
        schema.get("items").filter(|i| !i.is_array()),
        value.as_array(),
    ) {
        let mut out = Vec::with_capacity(arr.len());
        let mut changed = false;
        for val in arr {
            let next = convert_types(items, val, depth + 1);
            if &next != val {
                changed = true;
            }
            out.push(next);
        }
        if changed {
            return Value::Array(out);
        }
    }

    value.clone()
}

/// 标量还原：只在能无损表达目标类型时返回 Some
fn coerce_scalar(value: &Value, target: &str) -> Option<Value> {
    match target {
        "integer" | "number" => {
            if let Some(b) = value.as_bool() {
                return Some(Value::from(if b { 1 } else { 0 }));
            }
            let text = value.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            if target == "integer" {
                if let Ok(i) = text.parse::<i64>() {
                    return Some(Value::from(i));
                }
                // "5.0" 这类整值浮点串也算整数
                let f = text.parse::<f64>().ok()?;
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64
                {
                    return Some(Value::from(f as i64));
                }
                return None;
            }
            let f = text.parse::<f64>().ok()?;
            if f.is_finite() {
                serde_json::Number::from_f64(f).map(Value::Number)
            } else {
                None
            }
        }
        "boolean" => match value {
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(Value::Bool(true)),
                "false" | "0" => Some(Value::Bool(false)),
                _ => None,
            },
            Value::Number(n) => match n.as_i64() {
                Some(1) => Some(Value::Bool(true)),
                Some(0) => Some(Value::Bool(false)),
                _ => None,
            },
            _ => None,
        },
        "string" => match value {
            Value::Number(n) => Some(Value::String(n.to_string())),
            Value::Bool(b) => Some(Value::String(b.to_string())),
            _ => None,
        },
        _ => None,
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn object_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string" },
                "count": { "type": "integer", "minimum": 1 }
            },
            "required": ["file_path"],
            "additionalProperties": false
        })
    }

    #[test]
    fn valid_args_pass() {
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "read_file",
            &object_schema(),
            &serde_json::json!({ "file_path": "a.txt", "count": 5 }),
        );
        assert!(result.is_ok(), "合法参数应通过: {:?}", result);
    }

    #[test]
    fn missing_required_fails() {
        let v = SchemaValidator::new();
        let result = v.validate_params("read_file", &object_schema(), &serde_json::json!({}));
        assert!(!result.is_ok(), "缺必填参数应失败");
        let errs = result.errors().unwrap();
        assert!(errs.iter().any(|e| e.message.contains("file_path")));
    }

    #[test]
    fn wrong_type_fails() {
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "read_file",
            &object_schema(),
            &serde_json::json!({ "file_path": "a.txt", "count": "not-a-number" }),
        );
        assert!(!result.is_ok(), "类型错误应失败");
    }

    #[test]
    fn additional_property_rejected_when_schema_says_false() {
        // schema 显式 additionalProperties: false（Lenient 模式也拒绝，因为 schema 原样生效）
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "read_file",
            &object_schema(),
            &serde_json::json!({ "file_path": "a.txt", "extra_field": 1 }),
        );
        assert!(!result.is_ok(), "额外属性（schema 禁止）应失败");
    }

    #[test]
    fn additional_property_allowed_when_schema_silent() {
        // schema 未声明 additionalProperties（JSON Schema 默认允许）
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "file_path": { "type": "string" } },
            "required": ["file_path"]
        });
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "read_file",
            &schema,
            &serde_json::json!({ "file_path": "a.txt", "extra_field": 1 }),
        );
        assert!(result.is_ok(), "Lenient 模式下额外属性应允许");
    }

    #[test]
    fn strict_policy_rejects_undeclared_properties() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "file_path": { "type": "string" } },
            "required": ["file_path"]
        });
        let v = SchemaValidator::with_policy(AdditionalPropertiesPolicy::Strict);
        let result = v.validate_params(
            "read_file",
            &schema,
            &serde_json::json!({ "file_path": "a.txt", "intent": "演示" }),
        );
        assert!(!result.is_ok(), "Strict 模式下未声明的额外属性应被拒绝");
    }

    #[test]
    fn strict_policy_respects_explicit_declaration() {
        // schema 显式声明 additionalProperties: true 时，Strict 也不覆盖
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "file_path": { "type": "string" } },
            "additionalProperties": true
        });
        let v = SchemaValidator::with_policy(AdditionalPropertiesPolicy::Strict);
        let result = v.validate_params(
            "read_file",
            &schema,
            &serde_json::json!({ "file_path": "a.txt", "extra_field": 1 }),
        );
        assert!(
            result.is_ok(),
            "显式 additionalProperties: true 应优先于 Strict"
        );
    }

    #[test]
    fn non_object_schema_skips_validation() {
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "no_param_tool",
            &Value::Null,
            &serde_json::json!({ "anything": 1 }),
        );
        assert!(matches!(result, ValidationResult::NoSchema));
    }

    #[test]
    fn empty_object_schema_skips_validation() {
        // Tool::new 默认 parameters = {}（对象但无 type/properties），
        // jsonschema 能编译但 {} 匹配任何 JSON 值 → 实际等价于跳过
        let v = SchemaValidator::new();
        let result = v.validate_params(
            "plain_tool",
            &serde_json::json!({}),
            &serde_json::json!({ "anything": 1 }),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn compiled_schema_is_cached() {
        let v = SchemaValidator::new();
        let schema = object_schema();
        assert_eq!(v.cache_len(), 0);
        v.validate_params("t", &schema, &serde_json::json!({ "file_path": "a" }));
        assert_eq!(v.cache_len(), 1, "同一工具+schema 应命中缓存");
        // 再次调用不增加缓存条目
        v.validate_params("t", &schema, &serde_json::json!({ "file_path": "b" }));
        assert_eq!(v.cache_len(), 1);
        // 不同工具独立缓存
        v.validate_params("other", &schema, &serde_json::json!({ "file_path": "a" }));
        assert_eq!(v.cache_len(), 2);
    }

    #[test]
    fn clone_shares_compiled_cache() {
        // 回归：手动 Clone 曾深拷贝 HashMap（注释却声称共享），
        // 导致 clone_isolated 出来的执行器无法复用已编译 schema。
        let v = SchemaValidator::new();
        let schema = object_schema();
        v.validate_params("t", &schema, &serde_json::json!({ "file_path": "a" }));
        assert_eq!(v.cache_len(), 1);

        let cloned = v.clone();
        // 克隆后立即可见原实例的编译产物（共享同一份缓存）
        assert_eq!(cloned.cache_len(), 1, "克隆应共享而非复制缓存");

        // 经由克隆实例新编译的 schema，原实例同样可见（Arc 句柄共享）
        cloned.validate_params("other", &schema, &serde_json::json!({ "file_path": "a" }));
        assert_eq!(cloned.cache_len(), 2);
        assert_eq!(v.cache_len(), 2, "克隆实例写入的编译结果应反映到原实例");
        // 策略随克隆复制
        let strict = SchemaValidator::with_policy(AdditionalPropertiesPolicy::Strict);
        assert_eq!(strict.clone().policy(), AdditionalPropertiesPolicy::Strict);
    }

    #[test]
    fn format_errors_produces_readable_message() {
        let v = SchemaValidator::new();
        let result = v.validate_params("read_file", &object_schema(), &serde_json::json!({}));
        let text = SchemaValidator::format_errors("read_file", &result).unwrap();
        assert!(text.contains("read_file"));
        assert!(text.contains("参数校验失败"));
    }

    /// 回归（v1.0.456 实测）：缺失 required 属性时 instance_path 为空，
    /// 旧写法渲染成「: "todos" is a required property」的孤立冒号，
    /// 模型侧看到的是「参数校验失败: : ...」。路径为空时必须省略前缀。
    #[test]
    fn format_errors_omits_empty_instance_path() {
        let v = SchemaValidator::new();
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "todos": { "type": "array" } },
            "required": ["todos"]
        });
        let result = v.validate_params("todo_write", &schema, &serde_json::json!({}));
        let text = SchemaValidator::format_errors("todo_write", &result).unwrap();
        assert!(!text.contains(": :"), "不得出现孤立冒号，实际: {text}");
        assert!(text.contains("\"todos\" is a required property"));
    }

    // ── 参数类型强制转换（coerce）──

    fn coerce_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "count": { "type": "integer" },
                "ratio": { "type": "number" },
                "recursive": { "type": "boolean" },
                "paths": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path"]
        })
    }

    #[test]
    fn coerce_string_to_integer_and_number() {
        let out = coerce_args(
            &coerce_schema(),
            &serde_json::json!({"path": "a.txt", "count": "42", "ratio": "1.5"}),
        )
        .expect("应发生转换");
        assert_eq!(out["count"], serde_json::json!(42));
        assert_eq!(out["ratio"], serde_json::json!(1.5));
    }

    #[test]
    fn coerce_integral_float_string_to_integer() {
        let out = coerce_args(
            &coerce_schema(),
            &serde_json::json!({"path": "a.txt", "count": " 7.0 "}),
        )
        .expect("整值浮点串应还原为整数");
        assert_eq!(out["count"], serde_json::json!(7));
    }

    #[test]
    fn coerce_leaves_non_numeric_string_alone() {
        // 还原不了就原样保留，让校验给出精确错误，不静默改成 0
        let args = serde_json::json!({"path": "a.txt", "count": "not-a-number"});
        assert!(coerce_args(&coerce_schema(), &args).is_none());
        let v = SchemaValidator::new();
        assert!(!v
            .validate_params("read_file", &coerce_schema(), &args)
            .is_ok());
    }

    #[test]
    fn coerce_string_to_boolean() {
        for (text, expected) in [("true", true), ("FALSE", false), ("1", true), ("0", false)] {
            let out = coerce_args(
                &coerce_schema(),
                &serde_json::json!({"path": "a.txt", "recursive": text}),
            )
            .unwrap_or_else(|| panic!("{text} 应被还原"));
            assert_eq!(out["recursive"], serde_json::json!(expected));
        }
    }

    #[test]
    fn coerce_number_to_string() {
        let out = coerce_args(
            &coerce_schema(),
            &serde_json::json!({"path": 123, "count": 5}),
        )
        .expect("数字路径应还原为字符串");
        assert_eq!(out["path"], serde_json::json!("123"));
    }

    #[test]
    fn coerce_wraps_single_value_into_array() {
        let out = coerce_args(
            &coerce_schema(),
            &serde_json::json!({"path": "a.txt", "paths": "b.txt"}),
        )
        .expect("单值应包成数组");
        assert_eq!(out["paths"], serde_json::json!(["b.txt"]));
    }

    #[test]
    fn coerce_does_not_wrap_tuple_schema() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "pair": { "type": "array", "prefixItems": [{"type": "string"}, {"type": "integer"}] }
            }
        });
        let args = serde_json::json!({"pair": "x"});
        assert!(coerce_args(&schema, &args).is_none(), "元组不得被包装");
    }

    #[test]
    fn coerce_drops_optional_null_but_keeps_required_null() {
        let out = coerce_args(
            &coerce_schema(),
            &serde_json::json!({"path": "a.txt", "count": null}),
        )
        .expect("可选 null 应被丢弃");
        assert!(out.get("count").is_none(), "可选 null 属性应消失");

        // required 的 null 保留：不静默转成 0/""，交校验报错
        let args = serde_json::json!({"path": null});
        assert!(coerce_args(&coerce_schema(), &args).is_none());
    }

    #[test]
    fn coerce_keeps_null_when_schema_accepts_null() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "note": { "type": ["string", "null"] } }
        });
        let args = serde_json::json!({"note": null});
        assert!(
            coerce_args(&schema, &args).is_none(),
            "schema 接受 null 时不得丢弃"
        );
    }

    #[test]
    fn coerce_recurses_into_nested_objects_and_array_items() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "line": { "type": "integer" },
                            "flags": { "type": "array", "items": { "type": "boolean" } }
                        }
                    }
                }
            }
        });
        let out = coerce_args(
            &schema,
            &serde_json::json!({"edits": [{"line": "12", "flags": ["true", "false"]}]}),
        )
        .expect("嵌套成员应被还原");
        assert_eq!(out["edits"][0]["line"], serde_json::json!(12));
        assert_eq!(out["edits"][0]["flags"], serde_json::json!([true, false]));
    }

    #[test]
    fn coerce_is_noop_for_correct_args() {
        let args = serde_json::json!({"path": "a.txt", "count": 3, "paths": ["b.txt"]});
        assert!(coerce_args(&coerce_schema(), &args).is_none());
    }

    #[test]
    fn coerce_skips_unresolved_ref_subtree() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "node": { "$ref": "#/$defs/Node" } }
        });
        let args = serde_json::json!({"node": {"count": "5"}});
        assert!(coerce_args(&schema, &args).is_none(), "$ref 子树原样保留");
    }

    #[test]
    fn coerced_args_pass_validation() {
        // 端到端：模型把 count 写成字符串、recursive 写成 "true"，
        // 还原后应直接通过校验（这就是省下的那一轮）
        let v = SchemaValidator::new();
        let raw = serde_json::json!({"path": "a.txt", "count": "5", "recursive": "true"});
        assert!(!v
            .validate_params("read_file", &coerce_schema(), &raw)
            .is_ok());
        let coerced = coerce_args(&coerce_schema(), &raw).expect("应发生转换");
        assert!(v
            .validate_params("read_file", &coerce_schema(), &coerced)
            .is_ok());
    }

    /// 保守护栏：路径类参数的形态不被本地改写。
    ///
    /// MCP 工具的 schema 来自外部进程，可能把 path 声明成 array；模型给单值时
    /// 宁可校验失败（fail closed），也不由本地改写成数组再发给远端。
    /// 注：审批/沙箱的提取已两形态都认（`path_arg_values`），本护栏不再是安全
    /// 必需，钉住的是「不改写外部声明的路径形态」这条保守默认。
    #[test]
    fn coerce_never_wraps_path_args_into_array() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "array", "items": { "type": "string" } },
                "count": { "type": "integer" }
            }
        });
        let raw = serde_json::json!({"path": ".env", "count": "3"});
        let out = coerce_args(&schema, &raw).expect("count 仍应被还原");
        assert_eq!(
            out["path"],
            serde_json::json!(".env"),
            "路径参数形态不被本地改写（保守默认）"
        );
        assert_eq!(out["count"], serde_json::json!(3));

        // 全部路径键都受护栏保护
        for key in crate::executor::ToolExecutor::PATH_ARG_KEYS {
            let schema = serde_json::json!({
                "type": "object",
                "properties": { *key: { "type": "array", "items": { "type": "string" } } }
            });
            let raw = serde_json::json!({ *key: "secret.txt" });
            assert!(coerce_args(&schema, &raw).is_none(), "{key} 不得被包成数组");
        }
    }
}
