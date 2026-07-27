// =============================================================================
// CnCoder CLI - 自动更新检查
// =============================================================================
// 从 GitHub API 获取最新 release 信息，与当前版本比较。
// =============================================================================

use serde::{Deserialize, Serialize};

/// 版本信息
#[derive(Debug, Serialize, Deserialize)]
pub struct ReleaseInfo {
    /// 版本号
    pub version: String,
    /// Git 标签
    pub tag: String,
    /// 发布页面 URL
    pub url: String,
    /// 更新说明
    pub notes: String,
}

/// 检查更新
///
/// 从 GitHub API 获取最新 release，与当前版本比较。
/// 如果有新版本返回 Some(ReleaseInfo)，否则返回 None。
pub async fn check_for_updates(current_version: &str) -> anyhow::Result<Option<ReleaseInfo>> {
    let url = "https://api.github.com/repos/cncoder-community/cncoder/releases/latest";
    let client = reqwest::Client::builder()
        .user_agent("cncoder")
        // R14-DEEP-019: 添加总请求超时，防止 GitHub API 端点
        // TCP 连接建立后慢速不响应时导致 CLI 进程无限期挂死。
        // 30s 足以完成 GitHub API release 查询（通常 < 2s）。
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let resp = client.get(url).send().await;

    match resp {
        Ok(resp) => {
            if !resp.status().is_success() {
                // GitHub API 不可用或没有 release，静默返回
                return Ok(None);
            }

            let release: serde_json::Value = match resp.json().await {
                Ok(v) => v,
                // R13-DEEP-008: 不再静默丢弃 JSON 解析失败。
                // GitHub 返回 HTML 错误页或被劫持内容时解析会失败，
                // 用户可能错过安全更新。记录日志便于诊断。
                Err(e) => {
                    tracing::debug!("更新检查: GitHub API 响应 JSON 解析失败: {}", e);
                    return Ok(None);
                }
            };

            let latest_version = release["tag_name"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches('v');

            if latest_version.is_empty() {
                return Ok(None);
            }

            // 简单的版本比较（按字符串比较，适用于 semver 格式）
            if is_newer_version(latest_version, current_version) {
                Ok(Some(ReleaseInfo {
                    version: latest_version.to_string(),
                    tag: release["tag_name"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                    url: release["html_url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                    notes: release["body"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                }))
            } else {
                Ok(None)
            }
        }
        Err(_) => {
            // 网络不可用，静默返回
            Ok(None)
        }
    }
}

/// 简单的版本比较
///
/// 比较两个 semver 格式的版本号，判断 latest 是否比 current 新。
fn is_newer_version(latest: &str, current: &str) -> bool {
    let latest_parts: Vec<u32> = latest
        .split('.')
        .filter_map(|s| s.parse().ok())
        .collect();
    let current_parts: Vec<u32> = current
        .split('.')
        .filter_map(|s| s.parse().ok())
        .collect();

    // 补齐版本号长度
    let max_len = latest_parts.len().max(current_parts.len());
    let mut latest_extended = latest_parts.clone();
    let mut current_extended = current_parts.clone();

    while latest_extended.len() < max_len {
        latest_extended.push(0);
    }
    while current_extended.len() < max_len {
        current_extended.push(0);
    }

    for (l, c) in latest_extended.iter().zip(current_extended.iter()) {
        if l > c {
            return true;
        }
        if l < c {
            return false;
        }
    }

    false
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_newer_version() {
        // 基本比较
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(is_newer_version("0.1.1", "0.1.0"));

        // 相同版本
        assert!(!is_newer_version("0.1.0", "0.1.0"));

        // 旧版本
        assert!(!is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.9.9", "1.0.0"));

        // 不同长度但等价版本
        assert!(is_newer_version("1.0", "0.9"));
        assert!(!is_newer_version("0.1.0", "0.1")); // 0.1.0 不比 0.1 新
    }

    #[test]
    fn test_release_info_serialization() {
        let info = ReleaseInfo {
            version: "0.2.0".to_string(),
            tag: "v0.2.0".to_string(),
            url: "https://github.com/cncoder-community/cncoder/releases/tag/v0.2.0".to_string(),
            notes: "新增 Hook 系统增强".to_string(),
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("0.2.0"));
        assert!(json.contains("Hook"));

        let deserialized: ReleaseInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.version, "0.2.0");
        assert_eq!(deserialized.tag, "v0.2.0");
    }
}
