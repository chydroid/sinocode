// =============================================================================
// SinoCode Models - 模型接入认证层（差距 E：认证抽象 + token 持久化）
// =============================================================================
// 目标：把"可经 OAuth/登录取得的访问令牌"这类拨号模型统一抽象，摆脱仅靠
// api_key 字符串的接入方式。本模块先交付通用 OAuth token 模型与本地持久化
// （AuthTokenStore），为 device-code 登录流与多账号铺路；特殊签名类认证
// （Bedrock SigV4、Gemini ?key=）不属于"可经 OAuth 取得的 Bearer token"，不并入。
//
// 现状参考：文心一言（provider.rs::WenxinProvider）已有 OAuth2 换取 + 进程内
// 缓存逻辑，但只存内存、不落盘，冷启动每次都要重新换取。本模块把令牌模型
// 与"跨进程持久化"独立出来，文心改用它即可复用，也是 device-code 登录流的
// 存储根基。
//
// 安全：access_token/refresh_token 属敏感长期凭据。落盘到 ~/.sinocode/auth/，
// 由 core 的 harden_permissions 流程统一收紧权限，本模块不额外造权。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// OAuth 访问令牌（OAuth 2.0 / device-code 流取得的令牌）
///
/// - `access_token`：用于请求鉴权的短期令牌。
/// - `refresh_token`：可选，用于过期后静默换取新 access_token。
/// - `issued_at`/`expires_in`：令牌出生与存活时长，用于判断是否需刷新/重登。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthToken {
    /// 访问令牌（用于 Authorization 鉴权）
    pub access_token: String,
    /// 刷新令牌（可选，用于静默续期）
    pub refresh_token: Option<String>,
    /// 令牌发放时刻（Unix 秒）
    pub issued_at: i64,
    /// 过期时长（秒）；`None` 表示服务端未给定时长（按"无法提前续期"处理）
    pub expires_in: Option<i64>,
}

impl OAuthToken {
    /// 构造一个新令牌
    pub fn new(
        access_token: impl Into<String>,
        refresh_token: Option<String>,
        issued_at: i64,
        expires_in: Option<i64>,
    ) -> Self {
        Self {
            access_token: access_token.into(),
            refresh_token,
            issued_at,
            expires_in,
        }
    }

    /// 绝地到期时刻（Unix 秒）；`None` 表示未知
    pub fn expires_at(&self) -> Option<i64> {
        self.expires_in.map(|ttl| self.issued_at + ttl)
    }

    /// 当前令牌是否仍有效
    ///
    /// - `now_secs`：当前 Unix 秒。
    /// - `skew_secs`：提前续期窗口（避免恰好卡在过期边界）；为 0 表示精确按到期判定。
    ///
    /// 未给定时长的令牌一律视为"需重新换取"（返回 `false`），交由上层走刷新/重登，
    /// 不冒险携带可能已失效的明文令牌。
    pub fn is_valid(&self, now_secs: i64, skew_secs: i64) -> bool {
        match self.expires_at() {
            Some(exp) => now_secs < exp - skew_secs,
            None => false,
        }
    }
}

/// OAuth 令牌的本地持久化（按 provider 落盘到 `~/.sinocode/auth/<provider>.json`）
///
/// 提供 load/save/remove，供认证流"读回已保存会话"避免每次冷启动重新换取，
/// 也是后续 device-code 登录（access+refresh 多账号）的存储基座。
#[derive(Debug, Clone)]
pub struct AuthTokenStore {
    /// 令牌存放目录
    dir: PathBuf,
}

impl Default for AuthTokenStore {
    fn default() -> Self {
        Self::new(Self::default_dir())
    }
}

impl AuthTokenStore {
    /// 默认令牌目录：`~/.sinocode/auth`
    pub fn default_dir() -> PathBuf {
        dirs::home_dir()
            .map(|h| h.join(".sinocode").join("auth"))
            .unwrap_or_default()
    }

    /// 用指定目录创建 store
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// 令牌目录（只读）
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 序列化后的令牌文件路径：`<dir>/<provider>.json`
    fn token_path(&self, provider_id: &str) -> PathBuf {
        let provider = provider_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        self.dir.join(format!("{provider}.json"))
    }

    /// 读取某 provider 的已保存令牌；不存在或解析失败返回 `None`
    pub fn load(&self, provider_id: &str) -> Option<OAuthToken> {
        let path = self.token_path(provider_id);
        let raw = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// 保存某 provider 的令牌（自动创建目录）
    pub fn save(&self, provider_id: &str, token: &OAuthToken) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let raw = serde_json::to_string(token)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let path = self.token_path(provider_id);
        // 先写临时文件再改名，避免进程中断留下半截 JSON
        let tmp = self.dir.join(format!("{provider_id}.json.tmp"));
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// 删除某 provider 的已保存令牌（登出）
    pub fn remove(&self, provider_id: &str) -> std::io::Result<()> {
        let path = self.token_path(provider_id);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> (AuthTokenStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let store = AuthTokenStore::new(dir.path().to_path_buf());
        (store, dir)
    }

    #[test]
    fn test_oauth_token_is_valid_with_skew() {
        let now = 1_000_000;
        let token = OAuthToken::new("abc", None, now, Some(3600));
        assert!(token.is_valid(now + 1000, 300), "未到期应有效");
        assert!(!token.is_valid(now + 3400, 300), "落入续期窗口应判无效");
        assert!(!token.is_valid(now + 3700, 0), "已过期应判无效");
    }

    #[test]
    fn test_oauth_token_unknown_ttl_is_invalid() {
        let token = OAuthToken::new("abc", None, 1_000_000, None);
        assert!(!token.is_valid(1_000_000, 0), "无到期时长应视为需重取");
        assert_eq!(token.expires_at(), None);
    }

    #[test]
    fn test_store_roundtrip_and_overwrite() {
        let (store, _dir) = tmp_store();
        let t1 = OAuthToken::new("tok-1", Some("refresh-1".into()), 100, Some(120));
        store.save("testp", &t1).unwrap();
        let loaded = store.load("testp").expect("应读回令牌");
        assert_eq!(loaded.access_token, "tok-1");
        assert_eq!(loaded.refresh_token.as_deref(), Some("refresh-1"));
        assert_eq!(loaded.issued_at, 100);
        assert_eq!(loaded.expires_in, Some(120));

        let t2 = OAuthToken::new("tok-2", None, 200, Some(60));
        store.save("testp", &t2).unwrap();
        let reloaded = store.load("testp").expect("覆盖后应读到新令牌");
        assert_eq!(reloaded.access_token, "tok-2");
        assert_eq!(reloaded.expires_in, Some(60));
    }

    #[test]
    fn test_store_load_missing_and_remove() {
        let (store, _dir) = tmp_store();
        assert!(store.load("nope").is_none(), "未保存应返回 None");

        store
            .save("kp", &OAuthToken::new("abc", None, 0, Some(1)))
            .unwrap();
        assert!(store.load("kp").is_some());

        store.remove("kp").unwrap();
        assert!(store.load("kp").is_none(), "登出后应无令牌");
        // 幂等：删除不存在的键也成功
        store.remove("kp").unwrap();
    }
}
