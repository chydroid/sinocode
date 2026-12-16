// =============================================================================
// SinoCode Core - 生图 / 视频工具装配
// =============================================================================
// 文本推理模型通过工具调用任务型模型：spawn_image / spawn_video 返回结果，
// 素材路径以结构化 JSON 与工具图片两种形态交还模型，形成「规划 → 生成 →
// 查看 → 交付」闭环。

use crate::config::SinoCodeConfig;
use crate::media::{MediaGeneration, MediaModelConfig};
use crate::media_generation::{self, GenerateRequest};
use sinocode_tools::registry::{ToolHandler, ToolHandlerRegistration};
use sinocode_tools::types::{
    PermissionPolicy, RiskLevel, Tool, ToolContext, ToolExecutionResult, ToolImage,
};
use std::path::PathBuf;
use std::sync::Arc;

/// 生图工具名。
pub const IMAGE_TOOL: &str = "spawn_image";
/// 视频工具名。
pub const VIDEO_TOOL: &str = "spawn_video";

/// 工具执行所需的生成配置快照（应用启动时从 SinoCodeConfig 构造）。
#[derive(Clone, Debug, Default)]
pub struct MediaToolConfig {
    pub image: MediaModelConfig,
    pub video: MediaModelConfig,
    pub api_keys: std::collections::HashMap<String, Vec<String>>,
    pub api_key_envs: std::collections::HashMap<String, Vec<String>>,
}

impl MediaToolConfig {
    /// 从全局配置构建快照。凭据只取已配置的 provider，避免任意环境变量读取。
    ///
    /// 两个与「保存成功但生成失败」直接相关的口径在这里收口：
    /// - 凭据表按**小写** provider 名建索引，避免用户填 `OpenAI` 而条目叫 `openai` 时静默拿空 key；
    /// - 槽位 `base_url` 留空时用所属 provider 的 base_url 补齐，与 GUI「测试连接」同口径。
    pub fn from_config(config: &SinoCodeConfig) -> Self {
        let mut api_keys = std::collections::HashMap::new();
        let mut api_key_envs = std::collections::HashMap::new();
        for entry in &config.general.providers {
            let slot = entry.name.trim().to_lowercase();
            api_keys.insert(slot.clone(), config.get_api_keys(&entry.name));
            api_key_envs.insert(slot, entry.env_var_names());
        }
        let mut image = config.image_model.clone();
        let mut video = config.video_model.clone();
        for slot in [&mut image, &mut video] {
            if slot.base_url.trim().is_empty() {
                if let Some(provider) = config
                    .general
                    .providers
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(slot.provider.trim()))
                {
                    slot.base_url = provider.base_url.clone().unwrap_or_default();
                }
            }
        }
        Self {
            image,
            video,
            api_keys,
            api_key_envs,
        }
    }

    /// 创建供 ToolRegistry 注册的执行体。
    pub fn handler(self, working_dir: PathBuf) -> Arc<dyn ToolHandler> {
        Arc::new(MediaToolHandler {
            config: self,
            working_dir,
        })
    }
}

struct MediaToolHandler {
    config: MediaToolConfig,
    working_dir: PathBuf,
}

fn string_arg<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(serde_json::Value::as_str)
}

fn parse_output_path(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[async_trait::async_trait]
impl ToolHandler for MediaToolHandler {
    async fn execute(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        _context: &ToolContext,
    ) -> Result<ToolExecutionResult, sinocode_tools::error::ToolError> {
        let is_image = tool_name == IMAGE_TOOL;
        let config = if is_image {
            &self.config.image
        } else {
            &self.config.video
        };
        let slot = config.provider.trim().to_lowercase();
        if slot.is_empty() {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                "未指定所属提供商：请在设置页为该槽位选择提供商，否则无法解析 API Key",
            ));
        }
        let empty: Vec<String> = Vec::new();
        let keys = self.config.api_keys.get(&slot).unwrap_or(&empty);
        let envs = self.config.api_key_envs.get(&slot).unwrap_or(&empty);
        let prompt = string_arg(args, "prompt").unwrap_or("").trim().to_string();
        if prompt.is_empty() {
            return Ok(ToolExecutionResult::failure(tool_name, "prompt 不能为空"));
        }
        let request = GenerateRequest {
            config,
            api_keys: keys,
            api_key_envs: envs,
            working_dir: &self.working_dir,
            prompt,
            negative_prompt: string_arg(args, "negative_prompt").map(str::to_string),
            size: string_arg(args, "size").map(str::to_string),
            duration_secs: args
                .get("duration_secs")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok()),
            output_path: parse_output_path(string_arg(args, "output_path")),
        };
        let generated: MediaGeneration = if is_image {
            media_generation::generate_image(request)
                .await
                .map_err(|e| sinocode_tools::error::ToolError::ExecutionFailed {
                    tool: tool_name.to_string(),
                    message: e.to_string(),
                })?
        } else {
            media_generation::generate_video(request)
                .await
                .map_err(|e| sinocode_tools::error::ToolError::ExecutionFailed {
                    tool: tool_name.to_string(),
                    message: e.to_string(),
                })?
        };
        let structured = serde_json::json!({
            "kind": generated.kind,
            "model": generated.model,
            "output_path": generated.output_path,
            "remote_id": generated.remote_id,
        });
        let mut result = ToolExecutionResult::success(tool_name, generated.note)
            .with_structured_content(structured);
        if is_image {
            if let Ok(image) = ToolImage::from_file(&PathBuf::from(&generated.output_path)) {
                result = result.with_images(vec![image]);
            }
        }
        Ok(result)
    }
}

fn image_tool_definition() -> Tool {
    Tool::new(
        IMAGE_TOOL,
        "生图任务优先使用本工具——它调用项目内已配置的生图模型，返回本地图片路径。\
         这是工具调用、不是 shell 命令：不要用 run_command 执行 `spawn_image ...`，\
         也不要写脚本/curl 直连生图 API。网页/PPT 交付物需要配图时使用；\
         生成后用 read_file 查看图片再继续交付。",
        sinocode_tools::types::ToolCategory::Network,
        RiskLevel::Medium,
    )
    .with_parallelizable(true)
    .with_timeout(300)
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "prompt": {"type": "string", "description": "生图提示词（必填）"},
            "negative_prompt": {"type": "string", "description": "负面提示词（可选）"},
            "size": {"type": "string", "description": "图片尺寸（如 1024x1024），可选"},
            "output_path": {"type": "string", "description": "相对项目根的输出路径，可选"}
        },
        "required": ["prompt"]
    }))
    .with_permission_policy(PermissionPolicy::Confirm)
    .with_approval(true)
    .with_system_prompt_snippet(
        "生图优先用 spawn_image 工具（项目配置模型，非 shell 命令）；生成后 read_file 查看",
    )
    .with_deferred()
}

fn video_tool_definition() -> Tool {
    Tool::new(
        VIDEO_TOOL,
        "视频生成任务优先使用本工具——它调用项目内已配置的视频模型，返回本地视频路径。\
         这是工具调用、不是 shell 命令：不要用 run_command 执行 `spawn_video ...`，\
         也不要写脚本/curl 直连视频 API。小短剧/演示动画需要片段时使用；\
         生成后用 read_file 查看产物再继续交付。",
        sinocode_tools::types::ToolCategory::Network,
        RiskLevel::Medium,
    )
    .with_parallelizable(true)
    .with_timeout(900)
    .with_parameters(serde_json::json!({
        "type": "object",
        "properties": {
            "prompt": {"type": "string", "description": "视频提示词（必填）"},
            "negative_prompt": {"type": "string", "description": "负面提示词（可选）"},
            "duration_secs": {"type": "integer", "description": "视频时长（秒），可选"},
            "output_path": {"type": "string", "description": "相对项目根的输出路径，可选"}
        },
        "required": ["prompt"]
    }))
    .with_permission_policy(PermissionPolicy::Confirm)
    .with_approval(true)
    .with_system_prompt_snippet(
        "视频生成优先用 spawn_video 工具（项目配置模型，非 shell 命令）；返回路径后再剪辑交付",
    )
    .with_deferred()
}

/// 把生图/视频工具注册进共享的 ToolRegistry。
pub fn register_media_tools(
    registry: &sinocode_tools::registry::ToolRegistry,
    config: MediaToolConfig,
    working_dir: PathBuf,
) -> Result<(), sinocode_tools::error::ToolError> {
    let handler = config.handler(working_dir);
    registry.register_handler_tool(ToolHandlerRegistration {
        tool: image_tool_definition(),
        handler: handler.clone(),
    })?;
    registry.register_handler_tool(ToolHandlerRegistration {
        tool: video_tool_definition(),
        handler,
    })
}

/// 配置热重载后刷新已注册媒体工具：先移除旧定义/执行体，再用新配置注册。
pub fn refresh_media_tools(
    registry: &sinocode_tools::registry::ToolRegistry,
    config: MediaToolConfig,
    working_dir: PathBuf,
) -> Result<(), sinocode_tools::error::ToolError> {
    registry.unregister_handler_tool(IMAGE_TOOL);
    registry.unregister_handler_tool(VIDEO_TOOL);
    register_media_tools(registry, config, working_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_tools::registry::ToolRegistry;

    #[test]
    fn media_tools_are_registered_with_handler() {
        let registry = ToolRegistry::new();
        register_media_tools(&registry, MediaToolConfig::default(), PathBuf::from("."))
            .expect("register");
        let names: Vec<String> = registry
            .deferred_catalog()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.iter().any(|name| name == IMAGE_TOOL));
        assert!(names.iter().any(|name| name == VIDEO_TOOL));
        assert!(registry.handler_for(IMAGE_TOOL).is_some());
        assert!(registry.handler_for(VIDEO_TOOL).is_some());
        let image = image_tool_definition();
        let video = video_tool_definition();
        assert_eq!(image.risk_level, RiskLevel::Medium);
        assert_eq!(image.permission_policy, PermissionPolicy::Confirm);
        assert!(image.requires_approval);
        assert_eq!(video.risk_level, RiskLevel::Medium);
        assert_eq!(video.permission_policy, PermissionPolicy::Confirm);
        assert!(video.requires_approval);
    }

    /// 「保存成功但生成失败」的两个根因回归：provider 大小写、槽位 base_url 留空。
    #[test]
    fn from_config_normalizes_provider_slot_and_inherits_base_url() {
        let mut config = SinoCodeConfig::default();
        config.general.providers.push(crate::config::ProviderEntry {
            name: "OpenAI".into(),
            provider_type: "openai".into(),
            api: None,
            model: "gpt-4o".into(),
            available_models: Vec::new(),
            api_key_env: Some("SINOCODE_TEST_IMAGE_KEY".into()),
            api_key_envs: Vec::new(),
            base_url: Some("https://api.example.com/v1".into()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            compat: std::collections::BTreeMap::new(),
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
        });
        config.image_model = MediaModelConfig {
            provider: "openai".into(),
            base_url: String::new(),
            model: "gpt-image-1".into(),
            ..Default::default()
        };
        let snapshot = MediaToolConfig::from_config(&config);
        // 小写槽位能命中大写 provider 名建的表
        assert!(snapshot.api_key_envs.contains_key("openai"));
        assert_eq!(
            snapshot.api_key_envs["openai"],
            vec!["SINOCODE_TEST_IMAGE_KEY".to_string()]
        );
        // 槽位 base_url 留空时继承 provider 的 base_url，运行期不再报「未配置」
        assert_eq!(snapshot.image.base_url, "https://api.example.com/v1");
        assert!(snapshot.image.is_configured());
    }
}
