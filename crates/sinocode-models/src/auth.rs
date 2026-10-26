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
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// 认证层错误
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// 本地没有该 provider 的令牌，需要走一次登录流程
    #[error("未找到 {0} 的登录令牌，需要重新登录")]
    NotAuthenticated(String),
    /// 令牌已过期且没有 refresh_token，只能重新登录
    #[error("{0} 的令牌已过期且无 refresh_token，需要重新登录")]
    ReauthRequired(String),
    /// 刷新请求被服务端拒绝或响应不可解析
    #[error("刷新 {provider} 令牌失败：{message}")]
    RefreshFailed {
        /// provider 标识
        provider: String,
        /// 失败详情（HTTP 状态与响应片段）
        message: String,
    },
    /// 首次获取令牌失败（尚无本地令牌可续期，只能重新向服务端换取）
    #[error("获取 {provider} 令牌失败：{message}")]
    AcquisitionFailed {
        /// provider 标识
        provider: String,
        /// 失败详情
        message: String,
    },
    /// 缺少换取令牌所需的凭据（api key / secret 之类）
    #[error("{0}")]
    MissingCredential(String),
    /// 令牌文件读写失败
    #[error("令牌存储失败：{0}")]
    Io(#[from] std::io::Error),
}

/// 默认提前续期窗口：剩余寿命不足 5 分钟即刷新（与 Pi 的默认值一致）
pub const DEFAULT_REFRESH_SKEW_SECS: i64 = 5 * 60;

/// 锁文件超过该时长未更新即视为持有者已崩溃，允许回收
const LOCK_STALE_AFTER: Duration = Duration::from_secs(30);
/// 等待锁的轮询间隔
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// 等待锁的默认上限
const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// 刷新请求默认超时
const DEFAULT_REFRESH_TIMEOUT_SECS: u64 = 15;

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 跨进程互斥锁（以 `<dir>/<provider>.lock` 的存在性表示持有）
///
/// 采用原子 `create_new` + 过期回收，避免引入平台相关的 native lock 依赖；
/// 锁文件记录「获取时刻 + 唯一 nonce」，Drop 时只在内容仍属于自己时删除，
/// 防止被他人回收后误删新持有者的锁。
#[derive(Debug)]
pub struct StoreLock {
    path: PathBuf,
    nonce: String,
}

impl StoreLock {
    /// 锁文件路径
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        // 只有内容仍是我们写入的 nonce 才删除，避免误删后来者的锁
        let owned = std::fs::read_to_string(&self.path)
            .map(|raw| raw.split_whitespace().nth(1) == Some(self.nonce.as_str()))
            .unwrap_or(false);
        if owned {
            if let Err(e) = std::fs::remove_file(&self.path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("释放令牌锁失败（{}）: {}", self.path.display(), e);
                }
            }
        }
    }
}

/// 判断锁文件是否已过期（内容不可解析且刚创建时按未过期处理）
fn lock_is_stale(path: &Path) -> bool {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return false,
    };
    if let Some(epoch) = raw
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<i64>().ok())
    {
        return now_secs().saturating_sub(epoch) > LOCK_STALE_AFTER.as_secs() as i64;
    }
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age > Duration::from_secs(1))
        .unwrap_or(false)
}

fn unique_nonce() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{}-{}", std::process::id(), nanos, seq)
}

/// 尝试立即获取锁；返回 `Ok(None)` 表示锁被他人持有
fn try_create_lock(path: &Path) -> std::io::Result<Option<StoreLock>> {
    // 发现过期锁后可能与其它进程竞争回收，重试几次即可
    for _ in 0..3 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut file) => {
                let nonce = unique_nonce();
                let _ = writeln!(file, "{} {}", now_secs(), nonce);
                let _ = file.flush();
                return Ok(Some(StoreLock {
                    path: path.to_path_buf(),
                    nonce,
                }));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !lock_is_stale(path) {
                    return Ok(None);
                }
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

fn lock_timeout_error(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("等待令牌文件锁超时（{}）", path.display()),
    )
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

    /// 跨进程锁文件路径：`<dir>/<provider>.lock`
    fn lock_path(&self, provider_id: &str) -> PathBuf {
        self.token_path(provider_id).with_extension("lock")
    }

    /// 尝试立即加锁；`Ok(None)` 表示锁被其它进程/线程持有
    pub fn try_lock(&self, provider_id: &str) -> std::io::Result<Option<StoreLock>> {
        std::fs::create_dir_all(&self.dir)?;
        try_create_lock(&self.lock_path(provider_id))
    }

    /// 阻塞式加锁（最长等待 [`DEFAULT_LOCK_TIMEOUT`]）
    pub fn lock(&self, provider_id: &str) -> std::io::Result<StoreLock> {
        self.lock_with_timeout(provider_id, DEFAULT_LOCK_TIMEOUT)
    }

    /// 阻塞式加锁（自定义等待上限）
    pub fn lock_with_timeout(
        &self,
        provider_id: &str,
        timeout: Duration,
    ) -> std::io::Result<StoreLock> {
        let path = self.lock_path(provider_id);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(guard) = self.try_lock(provider_id)? {
                return Ok(guard);
            }
            if std::time::Instant::now() >= deadline {
                return Err(lock_timeout_error(&path));
            }
            std::thread::sleep(LOCK_POLL_INTERVAL);
        }
    }

    /// 异步加锁；等待期间让出执行器，不阻塞 runtime 线程
    pub async fn lock_async(&self, provider_id: &str) -> std::io::Result<StoreLock> {
        self.lock_async_with_timeout(provider_id, DEFAULT_LOCK_TIMEOUT)
            .await
    }

    /// 异步加锁（自定义等待上限）
    pub async fn lock_async_with_timeout(
        &self,
        provider_id: &str,
        timeout: Duration,
    ) -> std::io::Result<StoreLock> {
        let path = self.lock_path(provider_id);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(guard) = self.try_lock(provider_id)? {
                return Ok(guard);
            }
            if std::time::Instant::now() >= deadline {
                return Err(lock_timeout_error(&path));
            }
            tokio::time::sleep(LOCK_POLL_INTERVAL).await;
        }
    }

    /// 读取某 provider 的已保存令牌；不存在或解析失败返回 `None`
    pub fn load(&self, provider_id: &str) -> Option<OAuthToken> {
        let path = self.token_path(provider_id);
        let raw = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// 保存某 provider 的令牌（持有跨进程锁，自动创建目录）
    pub fn save(&self, provider_id: &str, token: &OAuthToken) -> std::io::Result<()> {
        let _lock = self.lock(provider_id)?;
        self.save_unlocked(provider_id, token)
    }

    /// 无锁保存：仅供已持有 [`StoreLock`] 的调用方使用（如刷新流程）
    pub fn save_unlocked(&self, provider_id: &str, token: &OAuthToken) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let raw = serde_json::to_string(token)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let path = self.token_path(provider_id);
        // 先写临时文件再改名，避免进程中断留下半截 JSON
        let tmp = self.dir.join(format!(
            "{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("auth.json")
        ));
        std::fs::write(&tmp, raw)?;
        restrict_permissions(&tmp)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// 删除某 provider 的已保存令牌（登出，持有跨进程锁）
    pub fn remove(&self, provider_id: &str) -> std::io::Result<()> {
        let _lock = self.lock(provider_id)?;
        self.remove_unlocked(provider_id)
    }

    /// 无锁删除：仅供已持有 [`StoreLock`] 的调用方使用
    pub fn remove_unlocked(&self, provider_id: &str) -> std::io::Result<()> {
        let path = self.token_path(provider_id);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// 令牌文件权限收紧（Unix 0600）；Windows 由 ACL/目录加固流程负责
fn restrict_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// OAuth 刷新端点配置（RFC 6749 §6 refresh_token 授权）
#[derive(Debug, Clone)]
pub struct OAuthRefreshConfig {
    /// 令牌端点（POST，`application/x-www-form-urlencoded`）
    pub token_url: String,
    /// OAuth client_id
    pub client_id: String,
    /// OAuth client_secret（公共客户端可省略）
    pub client_secret: Option<String>,
    /// 可选 scope（部分服务端要求刷新时带上）
    pub scope: Option<String>,
    /// 剩余寿命低于该秒数即触发刷新
    pub min_validity_secs: i64,
    /// 刷新请求超时（秒）
    pub timeout_secs: u64,
}

impl OAuthRefreshConfig {
    /// 创建配置（默认提前 5 分钟刷新、15 秒超时）
    pub fn new(token_url: impl Into<String>, client_id: impl Into<String>) -> Self {
        Self {
            token_url: token_url.into(),
            client_id: client_id.into(),
            client_secret: None,
            scope: None,
            min_validity_secs: DEFAULT_REFRESH_SKEW_SECS,
            timeout_secs: DEFAULT_REFRESH_TIMEOUT_SECS,
        }
    }

    /// 设置 client_secret
    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        self.client_secret = Some(secret.into());
        self
    }

    /// 设置 scope
    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// 设置提前续期窗口
    pub fn with_min_validity_secs(mut self, secs: i64) -> Self {
        self.min_validity_secs = secs;
        self
    }
}

/// OAuth 令牌管理器：读取缓存 → 必要时在跨进程锁内刷新并落盘
///
/// 并发/多进程语义（对齐 Pi 的双检锁）：
/// 1. 锁外先读缓存，未进入续期窗口直接返回，完全不碰锁与网络；
/// 2. 需要刷新时获取 `<provider>.lock`，**锁内重读**缓存——若其它进程已刷新则直接复用；
/// 3. 刷新成功后在同一把锁内落盘（含轮换后的 refresh_token），保证不丢新凭据。
#[derive(Debug, Clone)]
pub struct OAuthTokenManager {
    store: AuthTokenStore,
    http: reqwest::Client,
}

impl OAuthTokenManager {
    /// 用默认 HTTP 客户端创建
    pub fn new(store: AuthTokenStore) -> Self {
        Self {
            store,
            http: reqwest::Client::new(),
        }
    }

    /// 用外部 HTTP 客户端创建（便于复用连接池/代理配置）
    pub fn with_client(store: AuthTokenStore, http: reqwest::Client) -> Self {
        Self { store, http }
    }

    /// 底层存储（只读用途）
    pub fn store(&self) -> &AuthTokenStore {
        &self.store
    }

    /// 返回可用的 access_token；必要时自动刷新
    pub async fn ensure_valid(
        &self,
        provider_id: &str,
        config: &OAuthRefreshConfig,
    ) -> Result<OAuthToken, AuthError> {
        let cached = self
            .store
            .load(provider_id)
            .ok_or_else(|| AuthError::NotAuthenticated(provider_id.to_string()))?;
        if cached.is_valid(now_secs(), config.min_validity_secs) {
            return Ok(cached);
        }

        // 需要续期：锁内双检 + 用当前令牌的 refresh_token 换新
        self.acquire_under_lock(
            provider_id,
            config.min_validity_secs,
            |current| async move {
                let current =
                    current.ok_or_else(|| AuthError::NotAuthenticated(provider_id.to_string()))?;
                let refresh_token = current
                    .refresh_token
                    .clone()
                    .ok_or_else(|| AuthError::ReauthRequired(provider_id.to_string()))?;
                self.refresh_token(provider_id, config, &refresh_token, &current)
                    .await
            },
        )
        .await
    }

    /// 取可用令牌：本地缓存有效直接返回；否则在跨进程锁内双检，
    /// 必要时由 `acquire` 重新向服务端换取并落盘。
    ///
    /// 与 [`Self::ensure_valid`] 的差别只有两点：不要求本地已有令牌（首次登录场景），
    /// 且不限定续期方式——`acquire` 可以是 refresh_token 续期，也可以是
    /// client_credentials 重新换取（文心一言走后者）。
    ///
    /// 之所以要有这条路径：令牌管理器此前只有 `ensure_valid` 一个出口，
    /// 而仓内唯一在用的 OAuth 令牌（文心）走的是 client_credentials，
    /// 拿不到 refresh_token，于是整套「跨进程锁 + 双检 + 轮转落盘」机制
    /// 在生产路径上一行也没跑到——各自裸 `load`/`save`，多进程会各换一份令牌。
    pub async fn ensure_valid_with<F, Fut>(
        &self,
        provider_id: &str,
        min_validity_secs: i64,
        acquire: F,
    ) -> Result<OAuthToken, AuthError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<OAuthToken, AuthError>>,
    {
        if let Some(cached) = self.store.load(provider_id) {
            if cached.is_valid(now_secs(), min_validity_secs) {
                return Ok(cached);
            }
        }
        self.acquire_under_lock(provider_id, min_validity_secs, |_| acquire())
            .await
    }

    /// 锁内双检 + 重新获取 + 落盘（两条公共路径共用的骨架）
    ///
    /// 锁内必须重读缓存：别的进程可能刚刚刷新过（双检锁的「检」）。
    /// 落盘走 `save_unlocked`——此时已持锁，再走 `save` 会二次加同一把锁而死等。
    async fn acquire_under_lock<F, Fut>(
        &self,
        provider_id: &str,
        min_validity_secs: i64,
        acquire: F,
    ) -> Result<OAuthToken, AuthError>
    where
        F: FnOnce(Option<OAuthToken>) -> Fut,
        Fut: Future<Output = Result<OAuthToken, AuthError>>,
    {
        let _lock = self.store.lock_async(provider_id).await?;
        let current = self.store.load(provider_id);
        if let Some(ref token) = current {
            if token.is_valid(now_secs(), min_validity_secs) {
                return Ok(token.clone());
            }
        }
        let fresh = acquire(current).await?;
        self.store.save_unlocked(provider_id, &fresh)?;
        Ok(fresh)
    }

    /// 调用令牌端点换取新令牌；服务端轮换 refresh_token 时采用新值
    async fn refresh_token(
        &self,
        provider_id: &str,
        config: &OAuthRefreshConfig,
        refresh_token: &str,
        previous: &OAuthToken,
    ) -> Result<OAuthToken, AuthError> {
        let mut form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh_token.to_string()),
            ("client_id", config.client_id.clone()),
        ];
        if let Some(secret) = &config.client_secret {
            form.push(("client_secret", secret.clone()));
        }
        if let Some(scope) = &config.scope {
            form.push(("scope", scope.clone()));
        }

        let response = self
            .http
            .post(&config.token_url)
            .timeout(Duration::from_secs(config.timeout_secs.max(1)))
            .form(&form)
            .send()
            .await
            .map_err(|e| AuthError::RefreshFailed {
                provider: provider_id.to_string(),
                message: format!("请求令牌端点失败: {e}"),
            })?;

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(AuthError::RefreshFailed {
                provider: provider_id.to_string(),
                message: format!("HTTP {}: {}", status.as_u16(), truncate_body(&body)),
            });
        }

        let value: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| AuthError::RefreshFailed {
                provider: provider_id.to_string(),
                message: format!("令牌响应不是合法 JSON: {e}"),
            })?;
        let access_token = value
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AuthError::RefreshFailed {
                provider: provider_id.to_string(),
                message: "令牌响应缺少 access_token".to_string(),
            })?
            .to_string();
        let new_refresh = value
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| previous.refresh_token.clone());
        // 服务端未给 expires_in 时沿用旧值，避免把令牌永久判为过期
        let expires_in = value
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .filter(|ttl| *ttl > 0)
            .or(previous.expires_in);

        Ok(OAuthToken::new(
            access_token,
            new_refresh,
            now_secs(),
            expires_in,
        ))
    }
}

/// 截断响应片段，避免把整页错误写进日志
fn truncate_body(body: &str) -> String {
    const MAX: usize = 300;
    let trimmed = body.trim();
    match trimmed.char_indices().nth(MAX) {
        Some((idx, _)) => format!("{}…", &trimmed[..idx]),
        None => trimmed.to_string(),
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

    /// 启动一个最小的令牌端点，返回 (url, 请求数 + 最后一条请求)。空闲 `idle_ms` 后自行退出。
    async fn spawn_token_server(
        status: u16,
        body: &'static str,
        idle_ms: u64,
    ) -> (String, tokio::task::JoinHandle<(usize, Option<String>)>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定测试端口");
        let addr = listener.local_addr().expect("读取测试端口");
        let handle = tokio::spawn(async move {
            let mut count = 0;
            let mut last = None;
            loop {
                let accepted =
                    tokio::time::timeout(Duration::from_millis(idle_ms), listener.accept()).await;
                let (mut socket, _) = match accepted {
                    Ok(Ok(pair)) => pair,
                    _ => break,
                };
                count += 1;
                // 读到完整请求（头 + Content-Length 指定的体）
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|line| {
                                let lower = line.to_ascii_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let reason = if status == 200 { "OK" } else { "Error" };
                let response = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    reason,
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                last = Some(String::from_utf8_lossy(&buf).to_string());
            }
            (count, last)
        });
        (format!("http://{}/token", addr), handle)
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

    #[test]
    fn test_lock_is_exclusive_and_released() {
        let (store, _dir) = tmp_store();
        let guard = store.lock("p").expect("首次加锁应成功");
        assert!(
            store.try_lock("p").expect("尝试加锁不应报错").is_none(),
            "锁被持有时不应再次获取"
        );
        drop(guard);
        assert!(
            store.try_lock("p").expect("释放后尝试加锁").is_some(),
            "释放后应可重新获取"
        );
    }

    #[test]
    fn test_stale_lock_is_reclaimed() {
        let (store, _dir) = tmp_store();
        let stale = store.lock_path("p");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        let old = now_secs() - (LOCK_STALE_AFTER.as_secs() as i64 + 5);
        std::fs::write(&stale, format!("{} crashed-holder\n", old)).unwrap();
        let guard = store
            .try_lock("p")
            .expect("回收过期锁不应报错")
            .expect("过期锁应被回收");
        drop(guard);
        assert!(!stale.exists(), "释放后锁文件应被删除");
    }

    #[test]
    fn test_fresh_lock_is_not_stolen() {
        let (store, _dir) = tmp_store();
        let path = store.lock_path("p");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{} active-holder\n", now_secs())).unwrap();
        assert!(
            store.try_lock("p").expect("尝试加锁不应报错").is_none(),
            "未过期的锁不应被抢占"
        );
        // 空内容且刚创建（写入中的窗口）同样不应被抢占
        std::fs::write(&path, "").unwrap();
        assert!(
            store.try_lock("p").expect("尝试加锁不应报错").is_none(),
            "刚创建尚未写入内容的锁不应被抢占"
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_concurrent_saves_leave_valid_json() {
        let (store, _dir) = tmp_store();
        store
            .save("race", &OAuthToken::new("init", None, 0, Some(1)))
            .unwrap();
        let dir = store.dir().to_path_buf();
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let store = AuthTokenStore::new(dir.clone());
                std::thread::spawn(move || {
                    let token = OAuthToken::new(format!("tok-{i}"), None, i as i64, Some(3600));
                    store.save("race", &token).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().expect("写线程不应 panic");
        }
        let loaded = store.load("race").expect("并发写后仍应可解析");
        assert!(loaded.access_token.starts_with("tok-"));
        assert!(
            !dir.join("race.lock").exists(),
            "所有写线程结束后不应残留锁文件"
        );
    }

    #[tokio::test]
    async fn test_ensure_valid_returns_cached_without_network() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("cached", None, now_secs(), Some(3600)),
            )
            .unwrap();
        let manager = OAuthTokenManager::new(store);
        // 指向必然拒绝连接的地址：若走了网络会直接失败
        let cfg = OAuthRefreshConfig::new("http://127.0.0.1:1/token", "cid");
        let token = manager.ensure_valid("p", &cfg).await.expect("应复用缓存");
        assert_eq!(token.access_token, "cached");
    }

    #[tokio::test]
    async fn test_ensure_valid_requires_stored_token() {
        let (store, _dir) = tmp_store();
        let manager = OAuthTokenManager::new(store);
        let cfg = OAuthRefreshConfig::new("http://127.0.0.1:1/token", "cid");
        match manager.ensure_valid("missing", &cfg).await {
            Err(AuthError::NotAuthenticated(id)) => assert_eq!(id, "missing"),
            other => panic!("应返回 NotAuthenticated，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_ensure_valid_without_refresh_token_requires_reauth() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("expired", None, now_secs() - 7200, Some(60)),
            )
            .unwrap();
        let manager = OAuthTokenManager::new(store);
        let cfg = OAuthRefreshConfig::new("http://127.0.0.1:1/token", "cid");
        match manager.ensure_valid("p", &cfg).await {
            Err(AuthError::ReauthRequired(id)) => assert_eq!(id, "p"),
            other => panic!("应返回 ReauthRequired，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_ensure_valid_refreshes_rotates_and_persists() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new(
                    "old-access",
                    Some("old-refresh".into()),
                    now_secs() - 7200,
                    Some(60),
                ),
            )
            .unwrap();
        let (url, server) = spawn_token_server(
            200,
            r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#,
            400,
        )
        .await;
        let manager = OAuthTokenManager::new(store.clone());
        let cfg = OAuthRefreshConfig::new(url, "client-1").with_client_secret("secret-1");
        let token = manager.ensure_valid("p", &cfg).await.expect("刷新应成功");
        assert_eq!(token.access_token, "new-access");
        assert_eq!(token.refresh_token.as_deref(), Some("new-refresh"));
        assert!(token.is_valid(now_secs(), 0));

        let persisted = store.load("p").expect("刷新后应落盘");
        assert_eq!(persisted.access_token, "new-access");
        assert_eq!(persisted.refresh_token.as_deref(), Some("new-refresh"));
        assert!(
            !store.dir().join("p.lock").exists(),
            "刷新完成后不应残留锁文件"
        );

        let (requests, raw) = server.await.expect("测试服务器不应 panic");
        assert_eq!(requests, 1, "一次刷新应只发一个请求");
        let raw = raw.expect("应记录到刷新请求");
        assert!(raw.starts_with("POST /token "), "应为 POST: {raw}");
        assert!(raw.contains("grant_type=refresh_token"), "请求体: {raw}");
        assert!(raw.contains("refresh_token=old-refresh"), "请求体: {raw}");
        assert!(raw.contains("client_id=client-1"), "请求体: {raw}");
        assert!(raw.contains("client_secret=secret-1"), "请求体: {raw}");
    }

    #[tokio::test]
    async fn test_ensure_valid_surfaces_http_error() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("old", Some("r".into()), now_secs() - 7200, Some(60)),
            )
            .unwrap();
        let (url, _server) = spawn_token_server(400, r#"{"error":"invalid_grant"}"#, 300).await;
        let manager = OAuthTokenManager::new(store.clone());
        let cfg = OAuthRefreshConfig::new(url, "cid");
        match manager.ensure_valid("p", &cfg).await {
            Err(AuthError::RefreshFailed { provider, message }) => {
                assert_eq!(provider, "p");
                assert!(message.contains("400"), "应包含状态码: {message}");
                assert!(
                    message.contains("invalid_grant"),
                    "应包含响应片段: {message}"
                );
            }
            other => panic!("应返回 RefreshFailed，实际: {other:?}"),
        }
        assert_eq!(
            store.load("p").expect("原令牌应保留").access_token,
            "old",
            "刷新失败不应覆盖旧令牌"
        );
    }

    #[tokio::test]
    async fn test_concurrent_refresh_happens_once() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("old", Some("r".into()), now_secs() - 7200, Some(60)),
            )
            .unwrap();
        let (url, server) =
            spawn_token_server(200, r#"{"access_token":"fresh","expires_in":3600}"#, 600).await;
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let manager = OAuthTokenManager::new(store.clone());
            let cfg = OAuthRefreshConfig::new(url.clone(), "cid");
            tasks.push(tokio::spawn(async move {
                manager.ensure_valid("p", &cfg).await
            }));
        }
        for task in tasks {
            let token = task.await.expect("任务不应 panic").expect("应拿到令牌");
            assert_eq!(token.access_token, "fresh");
            // 服务端未轮换 refresh_token 时应沿用旧值
            assert_eq!(token.refresh_token.as_deref(), Some("r"));
        }
        let requests = server.await.expect("测试服务器不应 panic").0;
        assert_eq!(requests, 1, "锁内双检应把并发刷新收敛为一次");
    }

    // ── ensure_valid_with：首次获取 / client_credentials 型换取 ──────────────

    #[tokio::test]
    async fn test_ensure_valid_with_reuses_cached_token() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("cached", None, now_secs(), Some(3600)),
            )
            .unwrap();
        let manager = OAuthTokenManager::new(store);
        let token = manager
            .ensure_valid_with("p", 60, || async {
                panic!("缓存有效时不应触发获取")
            })
            .await
            .expect("应复用缓存");
        assert_eq!(token.access_token, "cached");
    }

    #[tokio::test]
    async fn test_ensure_valid_with_acquires_when_missing_and_persists() {
        let (store, _dir) = tmp_store();
        let manager = OAuthTokenManager::new(store.clone());
        let token = manager
            .ensure_valid_with("p", 60, || async {
                Ok(OAuthToken::new("fresh", None, now_secs(), Some(3600)))
            })
            .await
            .expect("应获取新令牌");
        assert_eq!(token.access_token, "fresh");
        assert_eq!(
            store.load("p").expect("新令牌应落盘").access_token,
            "fresh",
            "获取到的令牌必须落盘，跨进程才能复用"
        );
    }

    #[tokio::test]
    async fn test_ensure_valid_with_replaces_expired_token() {
        let (store, _dir) = tmp_store();
        store
            .save(
                "p",
                &OAuthToken::new("stale", None, now_secs() - 7200, Some(60)),
            )
            .unwrap();
        let manager = OAuthTokenManager::new(store.clone());
        let token = manager
            .ensure_valid_with("p", 60, || async {
                Ok(OAuthToken::new("renewed", None, now_secs(), Some(3600)))
            })
            .await
            .expect("过期令牌应被重新获取");
        assert_eq!(token.access_token, "renewed");
        assert_eq!(store.load("p").expect("令牌应落盘").access_token, "renewed");
    }

    #[tokio::test]
    async fn test_ensure_valid_with_concurrent_acquire_happens_once() {
        let (store, _dir) = tmp_store();
        let manager = OAuthTokenManager::new(store.clone());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mgr = manager.clone();
        let counter = calls.clone();
        let first = tokio::spawn(async move {
            mgr.ensure_valid_with("p", 60, || async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(120)).await;
                Ok(OAuthToken::new("once", None, now_secs(), Some(3600)))
            })
            .await
        });
        // 让第一个任务先拿到锁
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mgr = manager.clone();
        let counter = calls.clone();
        let second = tokio::spawn(async move {
            mgr.ensure_valid_with("p", 60, || async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(OAuthToken::new("twice", None, now_secs(), Some(3600)))
            })
            .await
        });

        let a = first.await.expect("任务不应 panic").expect("应拿到令牌");
        let b = second.await.expect("任务不应 panic").expect("应拿到令牌");
        assert_eq!(a.access_token, "once");
        assert_eq!(
            b.access_token, "once",
            "后到的调用应复用先到者换取并落盘的令牌"
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "锁内双检应把并发获取收敛为一次"
        );
    }
}
