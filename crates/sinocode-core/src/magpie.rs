//! =============================================================================
//! Magpie 本地网关对接（一等公民 provider）
//! =============================================================================
//!
//! # 为什么单独一个模块
//!
//! Magpie（<https://github.com/yetone/magpie>）在本机 `127.0.0.1` 上起一个
//! OpenAI / Anthropic 兼容网关，把用户已经在 Magpie 里配好的订阅、API Key、
//! 本地模型、路由组统一成**一份模型目录**。对 SinoCode 而言它就是一个
//! OpenAI 兼容 provider —— 不需要私有协议，也不需要复制任何密钥。
//!
//! # 四条设计约束
//!
//! 1. **只读 Magpie 的配置**：只从 `~/.config/magpie/settings.json` 读端口，
//!    绝不写它（Magpie 官方集成文档明确要求 "Read that file, never write it"）。
//! 2. **加法式接入**：连接时新增一个名为 `magpie` 的 provider 并设为默认，
//!    同时把原来的默认 provider/model 记进 `general.magpie_previous_*`；
//!    断开时精确还原，**不动用户已有的任何 provider 条目**。
//! 3. **模型目录动态拉取**：`GET /v1/models` 的结果随用户在 Magpie 里的
//!    增删而变化。刷新目录时若用户当前选的模型仍在目录里就保留，否则回退到
//!    第一个 —— 绝不无条件覆盖用户的选择。
//! 4. **本机免鉴权但有署名**：Magpie 对 loopback 请求接受任意 key，但这个 key
//!    会作为「应用名」出现在 Magpie 的 Usage / 请求日志里，因此固定发送
//!    `magpie-sinocode`，让用户在 Magpie 里能一眼看出调用来自 SinoCode。
//!
//! 所有函数都不做文件 I/O（除了只读探测），配置的落盘由 GUI / CLI 调用方负责。

use crate::config::SinoCodeConfig;
use crate::provider_config::{
    remove_provider, sanitize_model_list, upsert_provider, ProviderUpsertRequest,
};
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

/// 接入后写入配置的 provider 名称
pub const MAGPIE_PROVIDER_NAME: &str = "magpie";

/// 本机请求使用的客户端 key（Magpie 用它统计调用来源）
pub const MAGPIE_CLIENT_KEY: &str = "magpie-sinocode";

/// Magpie 默认监听端口
pub const DEFAULT_MAGPIE_PORT: u16 = 3425;

/// 探测超时：本机端口正常是毫秒级，超时只说明 Magpie 没在运行
const DETECT_TIMEOUT: Duration = Duration::from_millis(1500);

/// 拉取模型目录的超时：Magpie 可能要现查各上游，给宽一点
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);

// =============================================================================
// 状态结构
// =============================================================================

/// Magpie 探测 + 接入状态（GUI / CLI 共用）
#[derive(Debug, Clone, Serialize)]
pub struct MagpieStatus {
    /// 本机是否检测到正在运行的 Magpie
    pub detected: bool,
    /// Magpie 版本（`GET /api/hello` 返回）
    pub version: Option<String>,
    /// 探测使用的端口
    pub port: u16,
    /// OpenAI 兼容基础 URL（`http://127.0.0.1:<port>/v1`）
    pub base_url: String,
    /// 是否已在 SinoCode 配置里接入（存在名为 `magpie` 的 provider 条目）
    pub configured: bool,
    /// 当前默认 provider 是否为 magpie
    pub is_default: bool,
    /// 已保存的默认模型
    pub default_model: String,
    /// 已保存的可用模型列表
    pub models: Vec<String>,
    /// 探测失败原因（检测成功时为 None）
    pub error: Option<String>,
}

/// 单次探测结果
#[derive(Debug, Clone)]
pub struct MagpieDetection {
    pub detected: bool,
    pub version: Option<String>,
    pub port: u16,
    pub base_url: String,
    pub error: Option<String>,
}

// =============================================================================
// 只读探测
// =============================================================================

/// Magpie 配置文件的路径
///
/// 官方说明：`~/.config/magpie/settings.json`；Windows 上同样是用户目录下的
/// 这一路径；设置 `$XDG_CONFIG_HOME` 时改为该目录下的 `magpie/`。
pub fn settings_path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))?;
    Some(root.join("magpie").join("settings.json"))
}

/// 从 settings.json 文本里解析端口
///
/// Magpie 的端口是顶层 `port` 字段，可以是数字或字符串（不同版本写法的兼容）。
/// 解析不出来时返回 None，由调用方回退到 [`DEFAULT_MAGPIE_PORT`]。
pub fn parse_settings_port(settings_json: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(settings_json).ok()?;
    let port = value.get("port")?;
    let parsed = if let Some(n) = port.as_u64() {
        u16::try_from(n).ok()
    } else {
        port.as_str().and_then(|s| s.trim().parse::<u16>().ok())
    }?;
    if parsed == 0 {
        None
    } else {
        Some(parsed)
    }
}

/// 读取 Magpie 配置里记录的端口（文件不存在/损坏时 None）
pub fn configured_port() -> Option<u16> {
    let text = std::fs::read_to_string(settings_path()?).ok()?;
    parse_settings_port(&text)
}

/// 构造只访问本机的 HTTP 客户端
///
/// 必须 `no_proxy()`：企业环境常见的 `HTTP_PROXY` 会把 `127.0.0.1` 也送进代理，
/// 导致本机明明在跑的 Magpie 被判定为「未检测到」。
fn local_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))
}

/// 构造 OpenAI 兼容基础 URL
pub fn base_url_for_port(port: u16) -> String {
    format!("http://127.0.0.1:{}/v1", port)
}

/// 探测本机 Magpie
///
/// 端口优先取 Magpie 的 settings.json，其次用默认 3425。
/// `GET /api/hello` 返回 `{"name":"magpie","version":"…"}` 才算检测到 ——
/// 只看端口能不能连上会把其它本地服务误判成 Magpie。
pub async fn detect() -> MagpieDetection {
    let port = configured_port().unwrap_or(DEFAULT_MAGPIE_PORT);
    let base_url = base_url_for_port(port);

    let client = match local_client(DETECT_TIMEOUT) {
        Ok(c) => c,
        Err(e) => {
            return MagpieDetection {
                detected: false,
                version: None,
                port,
                base_url,
                error: Some(e),
            }
        }
    };

    let url = format!("http://127.0.0.1:{}/api/hello", port);
    let result = client.get(&url).send().await;
    let response = match result {
        Ok(r) => r,
        Err(e) => {
            return MagpieDetection {
                detected: false,
                version: None,
                port,
                base_url,
                error: Some(format!("未连接到 {}: {}", url, e)),
            }
        }
    };

    if !response.status().is_success() {
        return MagpieDetection {
            detected: false,
            version: None,
            port,
            base_url,
            error: Some(format!("{} 返回 HTTP {}", url, response.status())),
        };
    }

    let body = match response.text().await {
        Ok(b) => b,
        Err(e) => {
            return MagpieDetection {
                detected: false,
                version: None,
                port,
                base_url,
                error: Some(format!("读取 {} 响应失败: {}", url, e)),
            }
        }
    };

    match parse_hello(&body) {
        Some(version) => MagpieDetection {
            detected: true,
            version,
            port,
            base_url,
            error: None,
        },
        None => MagpieDetection {
            detected: false,
            version: None,
            port,
            base_url,
            error: Some(format!(
                "{} 有响应但不是 Magpie（缺少 name=magpie 标识）",
                url
            )),
        },
    }
}

/// 解析 `/api/hello`，返回版本号；不是 Magpie 时返回 None
fn parse_hello(body: &str) -> Option<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value.get("name")?.as_str()? != "magpie" {
        return None;
    }
    Some(
        value
            .get("version")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    )
}

/// 拉取 Magpie 的模型目录（`GET /v1/models`）
///
/// 返回的 id 形如 `provider/model` 或路由组名 `group/<id>`，原样保留 ——
/// 这些就是调用时要发送的 model 名。空目录视为错误：一个模型都没有的
/// provider 接进来只会让后续对话全部失败。
pub async fn fetch_models(base_url: &str) -> Result<Vec<String>, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Err("Magpie 端点为空".to_string());
    }
    let url = format!("{}/models", base_url);
    let client = local_client(MODELS_TIMEOUT)?;
    let response = client
        .get(&url)
        .bearer_auth(MAGPIE_CLIENT_KEY)
        .header("User-Agent", "SinoCode")
        .send()
        .await
        .map_err(|e| format!("请求 {} 失败: {}", url, e))?;
    if !response.status().is_success() {
        return Err(format!(
            "请求 {} 失败：HTTP {}（请确认 Magpie 正在运行）",
            url,
            response.status()
        ));
    }
    let body = response
        .text()
        .await
        .map_err(|e| format!("读取 {} 响应失败: {}", url, e))?;
    let models = parse_models(&body)?;
    if models.is_empty() {
        return Err(
            "Magpie 返回的模型目录为空。请先在 Magpie 里连接并启用至少一个模型".to_string(),
        );
    }
    Ok(models)
}

/// 解析 `/v1/models` 响应
///
/// 兼容三种形态：OpenAI 标准的 `{"data":[{id}]}`、`{"models":[...]}`、根数组。
/// id 为空、重复的条目会被清洗掉。
pub fn parse_models(body: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("解析模型目录失败: {}", e))?;

    let items = if let Some(data) = value.get("data").and_then(|v| v.as_array()) {
        data.clone()
    } else if let Some(models) = value.get("models").and_then(|v| v.as_array()) {
        models.clone()
    } else if let Some(arr) = value.as_array() {
        arr.clone()
    } else {
        return Err("模型目录格式无法识别（缺少 data/models 数组）".to_string());
    };

    let mut ids: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let id = if let Some(s) = item.as_str() {
            s.to_string()
        } else {
            item.get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        if !id.trim().is_empty() {
            ids.push(id);
        }
    }
    Ok(sanitize_model_list(&ids))
}

// =============================================================================
// 配置编排：接入 / 断开 / 刷新 / 选模型
// =============================================================================

/// 当前配置里是否已接入 Magpie
pub fn is_configured(config: &SinoCodeConfig) -> bool {
    config
        .general
        .providers
        .iter()
        .any(|p| p.name == MAGPIE_PROVIDER_NAME)
}

/// 取当前 Magpie 条目
pub fn entry(config: &SinoCodeConfig) -> Option<&crate::config::ProviderEntry> {
    config
        .general
        .providers
        .iter()
        .find(|p| p.name == MAGPIE_PROVIDER_NAME)
}

/// 端点是否指向本机
fn is_local_url(url: &str) -> bool {
    let u = url.trim().to_lowercase();
    u.starts_with("http://127.0.0.1")
        || u.starts_with("http://localhost")
        || u.starts_with("http://[::1]")
}

fn non_empty(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

/// 接入 Magpie：新增 `magpie` provider 并设为默认
///
/// - 首次接入时记住原来的默认 provider/model，供 [`disconnect`] 精确还原；
/// - 已接入时再次调用只更新端点与模型目录，**不覆盖还原点**；
/// - 若已存在同名的 `magpie` 条目但端点不是本机地址，拒绝覆盖 —— 那是
///   用户自己起的名字冲突，静默改写会丢配置。
pub fn configure(
    config: &mut SinoCodeConfig,
    base_url: &str,
    models: Vec<String>,
) -> Result<(), String> {
    let base_url = base_url.trim();
    if base_url.is_empty() {
        return Err("Magpie 端点为空".to_string());
    }

    if let Some(existing) = entry(config) {
        let existing_url = existing.base_url.as_deref().unwrap_or("");
        if !is_local_url(existing_url) {
            return Err(format!(
                "已存在名为 'magpie' 的 provider，端点为 {}。为避免覆盖你的配置，请先重命名或删除它再连接 Magpie",
                if existing_url.is_empty() { "（空）" } else { existing_url }
            ));
        }
    }

    if !is_configured(config) {
        config.general.magpie_previous_provider = non_empty(&config.general.default_provider);
        config.general.magpie_previous_model = non_empty(&config.general.default_model);
    }

    upsert_provider(
        &mut config.general.providers,
        &mut config.api_keys,
        &mut config.general.default_provider,
        &mut config.general.default_model,
        ProviderUpsertRequest {
            name: MAGPIE_PROVIDER_NAME.to_string(),
            provider_type: "openai".to_string(),
            // 空模型 → upsert 内部取清洗后列表的第一个
            model: String::new(),
            available_models: models,
            base_url: base_url.to_string(),
            // 本机固定客户端 key（非机密），让 Magpie 的 Usage 能识别来源
            api_key: Some(MAGPIE_CLIENT_KEY.to_string()),
            set_as_default: true,
            ..Default::default()
        },
    )?;
    Ok(())
}

/// 断开 Magpie：删除条目并还原接入前的默认 provider/model
///
/// 返回 `Ok(false)` 表示本来就没接入，调用方可据此提示「未连接」。
/// 还原点里的 provider 已被用户删除时，回退到列表第一个（而非留下一个
/// 指向不存在条目的 default_provider）。
pub fn disconnect(config: &mut SinoCodeConfig) -> Result<bool, String> {
    if !is_configured(config) {
        return Ok(false);
    }
    let was_default = config.general.default_provider == MAGPIE_PROVIDER_NAME;

    remove_provider(
        &mut config.general,
        &mut config.api_keys,
        MAGPIE_PROVIDER_NAME,
    )?;

    let previous_provider = config
        .general
        .magpie_previous_provider
        .take()
        .filter(|name| config.general.providers.iter().any(|p| p.name == *name));
    let previous_model = config.general.magpie_previous_model.take();

    if was_default {
        if let Some(name) = previous_provider {
            let fallback_model = config
                .general
                .providers
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.model.clone())
                .unwrap_or_default();
            let model = previous_model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(fallback_model);
            config.general.default_provider = name;
            config.general.default_model = model;
        } else if let Some(first) = config.general.providers.first() {
            config.general.default_provider = first.name.clone();
            config.general.default_model = first.model.clone();
        } else {
            config.general.default_provider = String::new();
            config.general.default_model = String::new();
        }
    }

    Ok(true)
}

/// 用最新目录更新已接入的 Magpie
///
/// 保留用户当前选中的模型（只要它还在目录里），否则回退到第一个；
/// 仅当 Magpie 仍是默认 provider 时才同步 `general.default_model`，
/// 避免用户临时切到别的 provider 后刷新目录把默认模型改掉。
pub fn apply_models(
    config: &mut SinoCodeConfig,
    models: Vec<String>,
) -> Result<Vec<String>, String> {
    let models = sanitize_model_list(&models);
    if models.is_empty() {
        return Err("Magpie 返回的模型目录为空".to_string());
    }
    let Some(entry) = config
        .general
        .providers
        .iter_mut()
        .find(|p| p.name == MAGPIE_PROVIDER_NAME)
    else {
        return Err("尚未接入 Magpie".to_string());
    };

    let selected = if models.iter().any(|m| m == &entry.model) {
        entry.model.clone()
    } else {
        models[0].clone()
    };
    entry.model = selected.clone();
    entry.available_models = models.clone();

    if config.general.default_provider == MAGPIE_PROVIDER_NAME {
        config.general.default_model = selected;
    }
    Ok(models)
}

/// 选择 Magpie 下的默认模型
///
/// 允许目录外的模型名（Magpie 的路由组可能动态出现），只做非空校验。
pub fn select_model(config: &mut SinoCodeConfig, model: &str) -> Result<String, String> {
    let model = model.trim();
    if model.is_empty() {
        return Err("模型名不能为空".to_string());
    }
    let Some(entry) = config
        .general
        .providers
        .iter_mut()
        .find(|p| p.name == MAGPIE_PROVIDER_NAME)
    else {
        return Err("尚未接入 Magpie".to_string());
    };
    if !entry.available_models.iter().any(|m| m == model) {
        entry.available_models.push(model.to_string());
    }
    entry.model = model.to_string();
    if config.general.default_provider == MAGPIE_PROVIDER_NAME {
        config.general.default_model = model.to_string();
    }
    Ok(model.to_string())
}

/// 汇总当前状态（探测 + 已保存配置）
pub async fn status(config: &SinoCodeConfig) -> MagpieStatus {
    let detection = detect().await;
    let configured_entry = entry(config);
    MagpieStatus {
        detected: detection.detected,
        version: detection.version,
        port: detection.port,
        base_url: configured_entry
            .and_then(|e| e.base_url.clone())
            .unwrap_or(detection.base_url),
        configured: configured_entry.is_some(),
        is_default: config.general.default_provider == MAGPIE_PROVIDER_NAME,
        default_model: configured_entry
            .map(|e| e.model.clone())
            .unwrap_or_default(),
        models: configured_entry
            .map(|e| e.available_models.clone())
            .unwrap_or_default(),
        error: detection.error,
    }
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderEntry;

    fn provider(name: &str, model: &str) -> ProviderEntry {
        ProviderEntry {
            name: name.to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: model.to_string(),
            available_models: vec![model.to_string()],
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

    fn config_with_default() -> SinoCodeConfig {
        let mut config = SinoCodeConfig::default();
        config.general.providers = vec![provider("alpha", "a-model")];
        config.general.default_provider = "alpha".to_string();
        config.general.default_model = "a-model".to_string();
        config
    }

    // ── settings.json 端口解析 ───────────────────────────────────────────

    #[test]
    fn parses_numeric_port() {
        assert_eq!(parse_settings_port(r#"{"port": 4000}"#), Some(4000));
    }

    #[test]
    fn parses_string_port_and_ignores_invalid() {
        assert_eq!(parse_settings_port(r#"{"port": "4001"}"#), Some(4001));
        assert_eq!(parse_settings_port(r#"{"port": 0}"#), None);
        assert_eq!(parse_settings_port(r#"{"port": 99999}"#), None);
        assert_eq!(parse_settings_port("{}"), None);
        assert_eq!(parse_settings_port("not json"), None);
    }

    #[test]
    fn base_url_points_to_loopback_v1() {
        assert_eq!(base_url_for_port(3425), "http://127.0.0.1:3425/v1");
    }

    // ── /api/hello ──────────────────────────────────────────────────────

    #[test]
    fn recognizes_magpie_hello() {
        let version = parse_hello(r#"{"name":"magpie","version":"1.2.3"}"#).unwrap();
        assert_eq!(version.as_deref(), Some("1.2.3"));
        assert!(parse_hello(r#"{"name":"magpie"}"#).unwrap().is_none());
    }

    #[test]
    fn rejects_other_services_on_the_port() {
        assert!(parse_hello(r#"{"name":"something-else"}"#).is_none());
        assert!(parse_hello("<html>").is_none());
    }

    // ── 模型目录解析 ────────────────────────────────────────────────────

    #[test]
    fn parses_openai_models_response() {
        let body = r#"{"data":[
            {"id":"deepseek/deepseek-v4-pro"},
            {"id":"anthropic/claude-sonnet-5"},
            {"id":""},
            {"id":"deepseek/deepseek-v4-pro"}
        ]}"#;
        assert_eq!(
            parse_models(body).unwrap(),
            vec!["deepseek/deepseek-v4-pro", "anthropic/claude-sonnet-5"]
        );
    }

    #[test]
    fn parses_alternate_model_shapes() {
        assert_eq!(
            parse_models(r#"{"models":["a","b"]}"#).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(parse_models(r#"[{"id":"a"},"b"]"#).unwrap(), vec!["a", "b"]);
        assert!(parse_models(r#"{"unexpected":true}"#).is_err());
    }

    // ── 接入 / 断开 ─────────────────────────────────────────────────────

    #[test]
    fn configure_adds_provider_and_sets_default() {
        let mut config = config_with_default();
        configure(
            &mut config,
            "http://127.0.0.1:3425/v1",
            vec!["a".into(), "b".into()],
        )
        .unwrap();

        assert!(is_configured(&config));
        assert_eq!(config.general.default_provider, MAGPIE_PROVIDER_NAME);
        assert_eq!(config.general.default_model, "a");
        assert_eq!(
            config.general.magpie_previous_provider.as_deref(),
            Some("alpha")
        );
        assert_eq!(
            config.general.magpie_previous_model.as_deref(),
            Some("a-model")
        );
        // 原有 provider 必须保留
        assert!(config.general.providers.iter().any(|p| p.name == "alpha"));
    }

    #[test]
    fn configure_twice_keeps_original_restore_point() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        configure(
            &mut config,
            "http://127.0.0.1:3425/v1",
            vec!["a".into(), "b".into()],
        )
        .unwrap();

        assert_eq!(
            config.general.magpie_previous_provider.as_deref(),
            Some("alpha")
        );
        assert_eq!(
            config.general.magpie_previous_model.as_deref(),
            Some("a-model")
        );
    }

    #[test]
    fn configure_refuses_to_overwrite_non_local_name_clash() {
        let mut config = config_with_default();
        let mut clash = provider("magpie", "remote-model");
        clash.base_url = Some("https://api.example.com/v1".to_string());
        config.general.providers.push(clash);

        let err = configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap_err();
        assert!(err.contains("已存在名为 'magpie'"));
    }

    #[test]
    fn disconnect_restores_previous_default() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        assert!(disconnect(&mut config).unwrap());

        assert!(!is_configured(&config));
        assert_eq!(config.general.default_provider, "alpha");
        assert_eq!(config.general.default_model, "a-model");
        assert!(
            config.api_keys.is_empty(),
            "明文 key 应随 provider 一起清除"
        );
        assert!(config.general.magpie_previous_provider.is_none());
        assert!(config.general.magpie_previous_model.is_none());
    }

    #[test]
    fn disconnect_when_not_connected_is_noop() {
        let mut config = config_with_default();
        assert!(!disconnect(&mut config).unwrap());
        assert_eq!(config.general.default_provider, "alpha");
    }

    #[test]
    fn disconnect_after_user_switched_away_keeps_current_default() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        // 用户手动切回 alpha 后再断开
        config.general.default_provider = "alpha".to_string();
        config.general.default_model = "a-model".to_string();
        disconnect(&mut config).unwrap();

        assert_eq!(config.general.default_provider, "alpha");
        assert_eq!(config.general.default_model, "a-model");
    }

    #[test]
    fn disconnect_falls_back_to_first_when_previous_provider_gone() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        config.general.providers.retain(|p| p.name != "alpha");

        disconnect(&mut config).unwrap();
        assert_eq!(config.general.default_provider, "");
        assert_eq!(config.general.default_model, "");
    }

    // ── 目录刷新 / 选模型 ───────────────────────────────────────────────

    #[test]
    fn refresh_keeps_selected_model_when_still_present() {
        let mut config = config_with_default();
        configure(
            &mut config,
            "http://127.0.0.1:3425/v1",
            vec!["a".into(), "b".into()],
        )
        .unwrap();
        select_model(&mut config, "b").unwrap();

        let models = apply_models(&mut config, vec!["b".into(), "c".into()]).unwrap();
        assert_eq!(models, vec!["b", "c"]);
        assert_eq!(config.general.default_model, "b");
        assert_eq!(entry(&config).unwrap().model, "b");
    }

    #[test]
    fn refresh_falls_back_to_first_when_selection_removed() {
        let mut config = config_with_default();
        configure(
            &mut config,
            "http://127.0.0.1:3425/v1",
            vec!["a".into(), "b".into()],
        )
        .unwrap();
        select_model(&mut config, "b").unwrap();

        apply_models(&mut config, vec!["c".into(), "d".into()]).unwrap();
        assert_eq!(entry(&config).unwrap().model, "c");
        assert_eq!(config.general.default_model, "c");
    }

    #[test]
    fn refresh_does_not_touch_default_when_magpie_not_default() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        config.general.default_provider = "alpha".to_string();
        config.general.default_model = "a-model".to_string();

        apply_models(&mut config, vec!["z".into()]).unwrap();
        assert_eq!(config.general.default_model, "a-model");
        assert_eq!(entry(&config).unwrap().model, "z");
    }

    #[test]
    fn refresh_and_select_reject_when_not_connected() {
        let mut config = config_with_default();
        assert!(apply_models(&mut config, vec!["a".into()]).is_err());
        assert!(select_model(&mut config, "a").is_err());
    }

    #[test]
    fn select_model_rejects_empty() {
        let mut config = config_with_default();
        configure(&mut config, "http://127.0.0.1:3425/v1", vec!["a".into()]).unwrap();
        assert!(select_model(&mut config, "   ").is_err());
    }
}
