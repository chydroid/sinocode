//! 模型选择的归属判定（纯函数）
//!
//! 聊天框下拉与 `/model` 保存的值统一为 `provider/model`：第一段是本地配置的
//! 提供商分组，余下部分才是该提供商目录里的模型名（聚合网关里可能是
//! `baidu/...` 这类上游前缀，不能被当成第二段本地分组误判）。

use crate::config::GeneralConfig;

/// 带显式分组前缀的值是否属于该分组。
///
/// 只接受整串目录名相等，不用 `contains` / 前缀模糊匹配。`AGNES/agnes-3.0-flash`
/// 对 AGNES 为真；`OpenRouter/baidu/ernie-...` 对 AGNES 为假。
pub fn qualified_model_belongs_to(value: &str, provider_name: &str, model: &str) -> bool {
    value == format!("{provider_name}/{model}")
}

/// 把已限定分组的模型选择原子地写入配置。
///
/// 原来前端并行下发 `default_model` + `default_provider`，后者与 `set_config`
/// 内部的自动推测互相竞态；这里一次修改所有相关字段，由调用方一次落盘。
pub fn select_qualified_model(
    general: &mut GeneralConfig,
    provider_name: &str,
    model: &str,
) -> Result<(), String> {
    let provider_name = provider_name.trim();
    let model = model.trim();
    if provider_name.is_empty() || model.is_empty() {
        return Err("模型归属分组和模型名都不能为空".to_string());
    }
    let value = format!("{provider_name}/{model}");
    let Some(entry) = general
        .providers
        .iter_mut()
        .find(|p| p.name == provider_name)
    else {
        return Err(format!("提供商 '{provider_name}' 不存在"));
    };
    entry.model = model.to_string();
    general.default_provider = provider_name.to_string();
    general.default_model = value;
    if !entry
        .available_models
        .iter()
        .any(|candidate| candidate == model)
    {
        entry.available_models.push(model.to_string());
    }
    for item in general
        .auto_select_models
        .iter_mut()
        .chain(general.fallback_models.iter_mut())
    {
        if item.starts_with(&format!("{provider_name}/")) {
            *item = format!("{provider_name}/{model}");
        }
    }
    if general
        .auto_fallback_model
        .starts_with(&format!("{provider_name}/"))
    {
        general.auto_fallback_model = format!("{provider_name}/{model}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderEntry, SinoCodeConfig};

    fn provider(name: &str, model: &str, models: &[&str]) -> ProviderEntry {
        ProviderEntry {
            name: name.to_string(),
            provider_type: "custom".to_string(),
            api: None,
            model: model.to_string(),
            available_models: models.iter().map(|m| m.to_string()).collect(),
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        }
    }

    #[test]
    fn qualified_value_only_belongs_to_exact_provider_and_catalog_name() {
        assert!(qualified_model_belongs_to(
            "AGNES/agnes-3.0-flash",
            "AGNES",
            "agnes-3.0-flash"
        ));
        assert!(!qualified_model_belongs_to(
            "OpenRouter/baidu/ernie-5.5-flash-preview:free",
            "AGNES",
            "agnes-3.0-flash"
        ));
        assert!(!qualified_model_belongs_to(
            "小红书dots/dots3-note-prev",
            "OpenRouter",
            "dots-studio/dots-3-note-preview:free"
        ));
    }

    #[test]
    fn selecting_qualified_model_writes_one_consistent_snapshot() {
        let mut config = SinoCodeConfig::default();
        config.general.providers = vec![
            provider("AGNES", "agnes-3.0-flash", &["agnes-3.0-flash"]),
            provider(
                "OpenRouter",
                "dots-studio/dots-3-note-preview:free",
                &["baidu/ernie-5.5-flash-preview:free"],
            ),
        ];
        select_qualified_model(
            &mut config.general,
            "OpenRouter",
            "baidu/ernie-5.5-flash-preview:free",
        )
        .unwrap();
        assert_eq!(config.general.default_provider, "OpenRouter");
        assert_eq!(
            config.general.default_model,
            "OpenRouter/baidu/ernie-5.5-flash-preview:free"
        );
        assert_eq!(
            config.general.providers[1].model,
            "baidu/ernie-5.5-flash-preview:free"
        );
        assert_eq!(config.general.providers[0].model, "agnes-3.0-flash");
        assert_eq!(
            config.general.providers[0].available_models,
            vec!["agnes-3.0-flash".to_string()]
        );
    }
}
