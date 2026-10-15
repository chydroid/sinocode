// =============================================================================
// SinoCode Tools - 工具参数运行时校验器（P0-2 借鉴 Pi ai/validation.ts）
// =============================================================================
// 此前 executor.rs 在每次工具调用入口直接 `JSONSchema::compile(params_schema)`：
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
        assert!(
            !text.contains(": :"),
            "不得出现孤立冒号，实际: {text}"
        );
        assert!(text.contains("\"todos\" is a required property"));
    }
}
