// =============================================================================
// SinoCode Models - 提供商：Ollama 能力探测
// =============================================================================

/// Ollama 本地模型信息（来自 `/api/tags` 端点）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OllamaModelInfo {
    /// 模型名称（如 "llama3.2-vision:latest"）
    pub name: String,
    /// 模型大小（字节）
    pub size: u64,
    /// 量化级别（如 "q4_0"）
    pub quantization_level: Option<String>,
    /// 模型参数量（如 "7B"）
    pub parameter_size: Option<String>,
    /// 模型架构（如 "llama"）
    pub family: Option<String>,
}

/// Ollama 能力探测结果
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OllamaCapabilities {
    /// Ollama 服务是否可达
    pub available: bool,
    /// 已安装的本地模型列表
    pub models: Vec<OllamaModelInfo>,
    /// 是否检测到视觉模型（名称含 llava/vision/visual 等关键字）
    pub has_vision_model: bool,
    /// Ollama 服务版本（若 `/api/tags` 返回）
    pub version: Option<String>,
}

/// 探测 Ollama 本地服务能力
///
/// 调用 `http://host:11434/api/tags` 列出已安装的本地模型，并判断是否含视觉模型。
/// 借鉴 OpenCode/Continue 的本地模型发现机制。
///
/// # 参数
/// - `base_url`: Ollama 根地址（如 `http://localhost:11434`，**不含 `/v1`**）
///
/// # 返回
/// `OllamaCapabilities`。若服务不可达，`available=false` 且 `models` 为空。
pub async fn detect_ollama_capabilities(base_url: &str) -> OllamaCapabilities {
    // 规范化：去掉末尾 /v1 或 /，得到根地址
    let root = base_url
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .trim_end_matches('/');
    let tags_url = format!("{}/api/tags", root);

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return OllamaCapabilities::default(),
    };

    let resp = match client.get(&tags_url).send().await {
        Ok(r) => r,
        Err(_) => return OllamaCapabilities::default(),
    };

    if !resp.status().is_success() {
        return OllamaCapabilities::default();
    }

    let json: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return OllamaCapabilities::default(),
    };

    let version = json
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut models = Vec::new();
    if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
        for m in arr {
            let name = m
                .get("name")
                .or_else(|| m.get("model"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let size = m.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let details = m.get("details");
            let quantization_level = details
                .and_then(|d| d.get("quantization_level"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let parameter_size = details
                .and_then(|d| d.get("parameter_size"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let family = details
                .and_then(|d| d.get("family"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            models.push(OllamaModelInfo {
                name,
                size,
                quantization_level,
                parameter_size,
                family,
            });
        }
    }

    // 视觉模型关键字检测（覆盖常见命名：llava、vision、visual、minicpm-v 等）
    let has_vision_model = models.iter().any(|m| {
        let lower = m.name.to_lowercase();
        lower.contains("llava")
            || lower.contains("vision")
            || lower.contains("visual")
            || lower.contains("minicpm-v")
            || lower.contains("moondream")
            || lower.contains("bakllava")
            || lower.contains("llama3.2-vision")
    });

    OllamaCapabilities {
        available: true,
        models,
        has_vision_model,
        version,
    }
}
