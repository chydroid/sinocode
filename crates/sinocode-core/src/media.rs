// =============================================================================
// SinoCode Core - 多模态生成模型配置
// =============================================================================
// 文本推理、生图、视频是三类不同的任务：推理模型负责规划与验收，生图/视频
// 模型负责产出素材。生图/视频配置因此独立于聊天 router，避免把非聊天模型
// 塞进 /chat/completions 路由。

use serde::{Deserialize, Serialize};

/// 生图或视频模型的连接配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaModelConfig {
    /// 供应商实例名（对应 `general.providers[].name`）
    #[serde(default)]
    pub provider: String,
    /// 生成端点；留空时由 GUI 根据所属 provider 的 base_url 补齐。
    #[serde(default)]
    pub base_url: String,
    /// 生图 / 视频模型名（发送给 API 的 `model` 字段）
    #[serde(default)]
    pub model: String,
    /// 生成端点路径；为空时按任务类型使用默认路径。
    #[serde(default)]
    pub endpoint: String,
    /// 生成请求超时（秒）。0 时回退到 300（生图）/ 900（视频）。
    #[serde(default)]
    pub timeout_secs: u64,
    /// 额外请求体字段（例如 `response_format`、`size`、`quality`）。
    #[serde(default)]
    pub extra_body: Option<serde_json::Value>,
}

impl Default for MediaModelConfig {
    fn default() -> Self {
        Self {
            provider: String::new(),
            base_url: String::new(),
            model: String::new(),
            endpoint: String::new(),
            timeout_secs: 0,
            extra_body: None,
        }
    }
}

impl MediaModelConfig {
    /// 清空配置，使对应任务回落为「未配置」。
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 该槽位是否已填写了可发起请求的最小信息。
    pub fn is_configured(&self) -> bool {
        !self.model.trim().is_empty() && self.resolved_base_url().is_some()
    }

    /// 配置显式 base_url 优先；否则返回空串（凭据解析另走已配置 provider）。
    pub fn resolved_base_url(&self) -> Option<&str> {
        let url = self.base_url.trim();
        (!url.is_empty()).then_some(url)
    }

    /// 读取 endpoint，空值时返回给定任务类型的默认路径。
    pub fn resolved_endpoint<'a>(&'a self, default: &'a str) -> &'a str {
        let endpoint = self.endpoint.trim();
        if endpoint.is_empty() {
            default
        } else {
            endpoint
        }
    }

    /// 合并额外请求体字段（provider 级默认 + 用户配置覆盖）。
    pub fn merged_body(&self, mut body: serde_json::Value) -> serde_json::Value {
        if let (Some(object), Some(extra)) = (body.as_object_mut(), self.extra_body.as_ref()) {
            if let Some(extra_object) = extra.as_object() {
                for (key, value) in extra_object {
                    object.insert(key.clone(), value.clone());
                }
            }
        }
        body
    }
}

/// 生图/视频生成的统一结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaGeneration {
    /// 任务类型标识：`image` / `video`
    pub kind: &'static str,
    /// 实际使用的模型
    pub model: String,
    /// 生成素材的本地路径
    pub output_path: String,
    /// 生成端点返回的原始 id（若有）
    pub remote_id: Option<String>,
    /// 供模型验收的提示文本
    pub note: String,
}

/// 生图默认端点（OpenAI 兼容）。
pub const DEFAULT_IMAGE_ENDPOINT: &str = "/images/generations";
/// 视频默认端点（常见 OpenAI 兼容异步任务接口）。
pub const DEFAULT_VIDEO_ENDPOINT: &str = "/videos/generations";

/// 合并 provider 默认 base_url 与槽位显式 base_url。
pub fn join_api_url(base_url: &str, endpoint: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let endpoint = endpoint.trim();
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        return endpoint.to_string();
    }
    if base.is_empty() {
        return endpoint.trim_start_matches('/').to_string();
    }
    if endpoint.is_empty() {
        return base.to_string();
    }
    format!("{}/{}", base, endpoint.trim_start_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_config_roundtrip_and_clear() {
        let mut config = MediaModelConfig {
            provider: "openai".into(),
            base_url: "https://api.example.com/v1".into(),
            model: "gpt-image-1".into(),
            ..Default::default()
        };
        assert!(config.is_configured());
        let json = serde_json::to_string(&config).expect("serialize");
        let decoded: MediaModelConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, config);
        config.clear();
        assert!(!config.is_configured());
    }

    #[test]
    fn join_api_url_accepts_full_endpoint_and_trims_slashes() {
        assert_eq!(
            join_api_url("https://api.example.com/v1/", "/images/generations"),
            "https://api.example.com/v1/images/generations"
        );
        assert_eq!(
            join_api_url("https://ignored.example/v1", "https://other.example/videos"),
            "https://other.example/videos"
        );
    }
}
