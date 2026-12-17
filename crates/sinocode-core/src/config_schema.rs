//! 配置 JSON Schema 导出（draft 2020-12）+ 生成式配置目录。
//!
//! 数据源是各配置类型的 `schemars::JsonSchema` 派生（`SinoCodeConfig` 及其全部
//! 嵌套类型），本模块只补派生表达不了的语义：
//!
//! - 环境变量覆盖键：`x-sinocode-env`（与 [`SinoCodeConfig::apply_env_overrides`]
//!   以及沙箱的 `SINOCODE_APPROVAL_POLICY` 对齐）；
//! - 开放式映射：`x-sinocode-open-map`（`api_keys` / `agent.tool_permissions`，
//!   键名由用户自由指定，schema 里同时体现为 `additionalProperties`）；
//! - 根 schema 固定为 draft 2020-12。
//!
//! 默认值直接来自 schemars 对 `#[serde(default)]` 字段生成的 `default`。
//!
//! 产物：`docs/config-schema.json`（机器可读）、`docs/config-catalog.md`（导读）。
//! 两者都由 `crates/sinocode-cli` 的快照测试校验新鲜度，刷新方式见该测试文件头部。

use crate::config::SinoCodeConfig;
use serde_json::{Map, Value};

/// 输出 schema 使用的 JSON Schema 版本。
pub const CONFIG_SCHEMA_DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

/// 生成配置 schema 的刷新开关（普通测试只比对，不静默改写）。
pub const UPDATE_ENV: &str = "SINOCODE_UPDATE_CONFIG_SCHEMA";

/// 支持环境变量覆盖的键：(`$defs` 定义名, 属性名, 环境变量名)。
///
/// 与 `config.rs::apply_env_overrides` 和 `sinocode-sandbox::guard` 逐条对齐；
/// 新增环境变量覆盖时三处一起改，快照测试会因为 schema 变化失败提醒刷新。
/// 定义名为 `None` 表示根类型 `SinoCodeConfig` 的字段（根 `properties` 内联在 schema 顶层，
/// 不在 `$defs` 里）。
const ENV_OVERRIDES: &[(Option<&str>, &str, &str)] = &[
    (
        Some("GeneralConfig"),
        "default_provider",
        "SINOCODE_PROVIDER",
    ),
    (Some("GeneralConfig"), "default_model", "SINOCODE_MODEL"),
    (
        Some("GeneralConfig"),
        "context_window",
        "SINOCODE_CONTEXT_WINDOW",
    ),
    (
        Some("GeneralConfig"),
        "project_root",
        "SINOCODE_PROJECT_ROOT",
    ),
    (
        Some("SandboxConfig"),
        "approval_policy",
        "SINOCODE_APPROVAL_POLICY",
    ),
];

/// 开放式映射键：(`$defs` 定义名, 属性名)；`None` 表示根字段。
const OPEN_MAPS: &[(Option<&str>, &str)] = &[
    (None, "api_keys"),
    (Some("AgentLoopConfig"), "tool_permissions"),
];

/// 生成 `SinoCodeConfig` 的根 schema（已补齐扩展标注）。
pub fn config_schema() -> Value {
    let generator = schemars::generate::SchemaSettings::draft2020_12().into_generator();
    let root = generator.into_root_schema_for::<SinoCodeConfig>();
    let mut value = serde_json::to_value(root).expect("配置 schema 必须可序列化");

    for (def, prop, env) in ENV_OVERRIDES {
        annotate_property(&mut value, *def, prop, |property| {
            if let Some(obj) = property.as_object_mut() {
                obj.insert("x-sinocode-env".into(), Value::String((*env).into()));
            }
        });
    }

    for (def, prop) in OPEN_MAPS {
        annotate_property(&mut value, *def, prop, |property| {
            if let Some(obj) = property.as_object_mut() {
                obj.insert("x-sinocode-open-map".into(), Value::Bool(true));
            }
        });
    }

    value
}

/// schema 的缩进 JSON（带结尾换行，落盘到 `docs/config-schema.json`）。
pub fn config_schema_pretty() -> String {
    let mut text =
        serde_json::to_string_pretty(&config_schema()).expect("配置 schema 必须可序列化");
    text.push('\n');
    text
}

fn annotate_property(
    schema: &mut Value,
    def: Option<&str>,
    prop: &str,
    f: impl FnOnce(&mut Value),
) {
    let properties = match def {
        Some(name) => schema
            .get_mut("$defs")
            .and_then(|defs| defs.get_mut(name))
            .and_then(|def| def.get_mut("properties")),
        None => schema.get_mut("properties"),
    };
    let Some(property) = properties.and_then(|properties| properties.get_mut(prop)) else {
        // 定义名或属性名漂移（重命名/删除字段）时宁可 panic，也不要静默丢标注：
        // 快照测试会因此失败，提醒同步 ENV_OVERRIDES / OPEN_MAPS。
        panic!("配置 schema 缺少 {def:?}.{prop}（标注表与类型定义已漂移）");
    };
    f(property);
}

/// 由 schema 渲染 `docs/config-catalog.md`（生成文件，勿手改）。
pub fn render_catalog(schema: &Value) -> String {
    let empty = Map::new();
    let defs = schema
        .get("$defs")
        .and_then(|defs| defs.as_object())
        .unwrap_or(&empty);

    let mut out = String::new();
    out.push_str("<!-- 生成文件：由 `sinocode config schema` 派生，请勿手改。 -->\n");
    out.push_str("<!-- 刷新：SINOCODE_UPDATE_CONFIG_SCHEMA=1 cargo test -p sinocode-cli --bins config_schema -->\n\n");
    out.push_str("# 配置目录（config.toml）\n\n");
    out.push_str(
        "本页是 `config.toml` 的字段导读，来源于同目录的 `config-schema.json`\n（JSON Schema draft 2020-12），由代码里的 `schemars` 派生自动生成。\n\n",
    );
    out.push_str("说明：\n\n");
    out.push_str(
        "- **类型**：JSON 类型；`对象` / `数组` 指向下表里同名小节，`枚举(...)` 列出全部合法值。\n",
    );
    out.push_str(
        "- **默认**：`config.toml` 缺省该键时的生效值；空表示无默认（`Option`，缺省即关闭）。\n",
    );
    out.push_str("- **环境变量**：设置后覆盖配置文件里的对应键。\n");
    out.push_str("- **开放式映射**：键名由用户自定义（例如 `[api_keys.\"deepseek\"]`），值结构见同名的值类型小节。\n\n");

    // 顶层：SinoCodeConfig 的 properties 内联在 schema 根部（不在 $defs 里）
    if let Some(root) = schema.as_object() {
        if root.get("properties").is_some() {
            out.push_str("## 顶层字段\n\n");
            if let Some(description) = root.get("description").and_then(|d| d.as_str()) {
                out.push_str(&format!("{}\n\n", first_line(description)));
            }
            out.push_str(&render_table(schema));
            out.push('\n');
        }
    }

    // 其余定义按名字排序（serde_json 默认 BTreeMap 顺序本就字典序，这里显式排序防依赖实现）。
    let mut names: Vec<&String> = defs.keys().collect();
    names.sort();
    for name in names {
        let Some(def) = defs.get(name) else { continue };
        out.push_str(&format!("## {name}\n\n"));
        if let Some(description) = def.get("description").and_then(|d| d.as_str()) {
            out.push_str(&format!("{}\n\n", first_line(description)));
        }
        out.push_str(&render_table(def));
        out.push('\n');
    }

    out
}

fn render_table(def: &Value) -> String {
    let Some(properties) = def.get("properties").and_then(|p| p.as_object()) else {
        return format!("{}\n", type_label(def));
    };
    let required: Vec<&str> = def
        .get("required")
        .and_then(|r| r.as_array())
        .map(|list| list.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    let mut out = String::from("| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for (name, property) in properties {
        let env = property
            .get("x-sinocode-env")
            .and_then(|v| v.as_str())
            .map(|v| format!("`{v}`"))
            .unwrap_or_default();
        let default = property
            .get("default")
            .map(|v| format!("`{}`", truncate_json(v, 60)))
            .unwrap_or_default();
        let description = property
            .get("description")
            .and_then(|d| d.as_str())
            .map(first_line)
            .unwrap_or_default()
            .replace('|', "\\|");
        out.push_str(&format!(
            "| `{name}` | {} | {} | {} | {} | {} |\n",
            type_label(property),
            if required.contains(&name.as_str()) {
                "是"
            } else {
                "否"
            },
            default,
            env,
            description,
        ));
    }
    out
}

fn type_label(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(|r| r.as_str()) {
        if let Some(name) = reference.rsplit('/').next() {
            return format!("[{name}](#{})", name.to_lowercase());
        }
        return reference.to_string();
    }
    if let Some(values) = schema.get("enum").and_then(|e| e.as_array()) {
        let list: Vec<String> = values
            .iter()
            .map(|v| match v {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect();
        return format!("枚举({})", list.join(" / "));
    }
    if let Some(list) = schema.get("anyOf").and_then(|a| a.as_array()) {
        let joined: Vec<String> = list.iter().map(type_label).collect();
        return joined.join(" 或 ");
    }
    let Some(kind) = schema.get("type") else {
        return "任意".into();
    };
    match kind {
        Value::String(text) => match text.as_str() {
            "object" => {
                if schema.get("x-sinocode-open-map").is_some() {
                    "开放式映射".into()
                } else {
                    "对象".into()
                }
            }
            "array" => match schema.get("items") {
                Some(items) => format!("数组[{}]", type_label(items)),
                None => "数组".into(),
            },
            "integer" => "整数".into(),
            "number" => "数字".into(),
            "boolean" => "布尔".into(),
            "string" => "字符串".into(),
            "null" => "空".into(),
            other => other.into(),
        },
        Value::Array(list) => {
            let joined: Vec<String> = list
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect();
            joined.join(" 或 ")
        }
        _ => "任意".into(),
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

fn truncate_json(value: &Value, limit: usize) -> String {
    let text = value.to_string();
    if text.chars().count() <= limit {
        text
    } else {
        let mut truncated: String = text.chars().take(limit).collect();
        truncated.push('…');
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_draft_2020_12() {
        let schema = config_schema();
        assert_eq!(
            schema.get("$schema").and_then(|v| v.as_str()),
            Some(CONFIG_SCHEMA_DRAFT)
        );
    }

    #[test]
    fn schema_contains_top_level_sections() {
        let schema = config_schema();
        let def = &schema["properties"];
        for key in [
            "general",
            "agent",
            "sandbox",
            "server",
            "api_keys",
            "memory",
            "email",
            "ambient",
            "custom_tools",
        ] {
            assert!(def.get(key).is_some(), "顶层字段缺少 {key}");
        }
    }

    #[test]
    fn env_overrides_are_annotated() {
        let schema = config_schema();
        let general = &schema["$defs"]["GeneralConfig"]["properties"];
        assert_eq!(
            general["default_model"]["x-sinocode-env"],
            Value::String("SINOCODE_MODEL".into())
        );
        assert_eq!(
            general["default_provider"]["x-sinocode-env"],
            Value::String("SINOCODE_PROVIDER".into())
        );
        assert_eq!(
            schema["$defs"]["SandboxConfig"]["properties"]["approval_policy"]["x-sinocode-env"],
            Value::String("SINOCODE_APPROVAL_POLICY".into())
        );
    }

    #[test]
    fn open_maps_are_marked_and_typed() {
        let schema = config_schema();
        let api_keys = &schema["properties"]["api_keys"];
        assert_eq!(api_keys["x-sinocode-open-map"], Value::Bool(true));
        assert!(
            api_keys.get("additionalProperties").is_some(),
            "开放式映射必须保留 additionalProperties"
        );
    }

    #[test]
    fn defaults_come_from_serde_default() {
        let schema = config_schema();
        let general = &schema["$defs"]["GeneralConfig"]["properties"];
        // 默认模型/提供商有意为空串（首次启动交给 ModelRouter 引导），
        // 上下文窗口默认 200_000。
        assert_eq!(
            general["default_model"]["default"],
            Value::String(String::new())
        );
        assert_eq!(general["context_window"]["default"], Value::from(200_000));
    }

    #[test]
    fn catalog_lists_sections_and_markers() {
        let schema = config_schema();
        let catalog = render_catalog(&schema);
        assert!(catalog.contains("请勿手改"));
        assert!(catalog.contains("## 顶层字段"));
        assert!(catalog.contains("## GeneralConfig"));
        assert!(catalog.contains("`SINOCODE_MODEL`"));
        assert!(catalog.contains("开放式映射"));
    }

    #[test]
    fn schema_is_deterministic() {
        assert_eq!(config_schema_pretty(), config_schema_pretty());
    }
}
