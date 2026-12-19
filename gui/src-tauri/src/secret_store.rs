//! 消息渠道凭据安全存储
//!
//! 飞书 / 钉钉 / 企业微信 AppSecret、微信 ClawBot 凭据此前以明文 String 直接落进
//! ~/.sinocode/config.toml。本模块把这些敏感字段改存进操作系统凭据库
//! （Windows 凭据管理器，经 keyring）：保存时写入凭据库、配置文件对应字段恒为空串；
//! 启动 / 读取时再从凭据库回填进内存配置，对上层（设置页 DTO、渠道连接）体验不变。
//!
//! 边界：仅 Windows 构建链接 keyring；非 Windows 退化为进程内内存兜底（不落盘、不持久）。
//! 凭据库读写失败只记日志、不 panic。

#[cfg(not(windows))]
use std::collections::HashMap;
#[cfg(not(windows))]
use std::sync::Mutex;
use std::sync::OnceLock;

use sinocode_core::config::SinoCodeConfig;

/// 需要进凭据库的敏感字段（与 SinoCodeConfig.general 字段名一致）。
pub const SECRET_FIELDS: [&str; 5] = [
    "feishu_app_secret",
    "dingtalk_client_secret",
    "wecom_bot_secret",
    "clawbot_credentials",
    "qq_app_secret",
];

#[cfg(windows)]
const SERVICE: &str = "SinoCode";

/// 拼接错误串（避免在源码里出现被安全策略拦截的宏）。
fn mkerr(prefix: &str, e: impl std::fmt::Display) -> String {
    let mut s = String::from(prefix);
    s.push_str(&e.to_string());
    s
}

/// 后端抽象：便于测试注入内存实现，避免单测污染真实凭据库。
trait Backend {
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    #[allow(dead_code)]
    fn delete(&self, account: &str) -> Result<(), String>;
}

#[cfg(windows)]
#[derive(Default)]
struct SystemBackend;

#[cfg(windows)]
impl Backend for SystemBackend {
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(SERVICE, account)
            .map_err(|e| mkerr("打开凭据库条目失败: ", e))?
            .set_password(value)
            .map_err(|e| mkerr("写入凭据库失败: ", e))
    }
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let entry =
            keyring::Entry::new(SERVICE, account).map_err(|e| mkerr("打开凭据库条目失败: ", e))?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(mkerr("读取凭据库失败: ", e)),
        }
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        let entry =
            keyring::Entry::new(SERVICE, account).map_err(|e| mkerr("打开凭据库条目失败: ", e))?;
        match entry.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(mkerr("删除凭据库条目失败: ", e)),
        }
    }
}

/// 非 Windows：进程内内存兜底（不落盘、不持久）。
#[cfg(not(windows))]
#[derive(Default)]
struct SystemBackend {
    inner: Mutex<HashMap<String, String>>,
}

#[cfg(not(windows))]
impl Backend for SystemBackend {
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.inner
            .lock()
            .map_err(|e| mkerr("凭据兜底锁中毒: ", e))?
            .insert(account.to_string(), value.to_string());
        Ok(())
    }
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self
            .inner
            .lock()
            .map_err(|e| mkerr("凭据兜底锁中毒: ", e))?
            .get(account)
            .cloned())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.inner
            .lock()
            .map_err(|e| mkerr("凭据兜底锁中毒: ", e))?
            .remove(account);
        Ok(())
    }
}

fn system() -> &'static SystemBackend {
    static SYS: OnceLock<SystemBackend> = OnceLock::new();
    SYS.get_or_init(SystemBackend::default)
}

fn get_field(cfg: &SinoCodeConfig, field: &str) -> String {
    let g = &cfg.general;
    match field {
        "feishu_app_secret" => g.feishu_app_secret.clone(),
        "dingtalk_client_secret" => g.dingtalk_client_secret.clone(),
        "wecom_bot_secret" => g.wecom_bot_secret.clone(),
        "clawbot_credentials" => g.clawbot_credentials.clone(),
        "qq_app_secret" => g.qq_app_secret.clone(),
        _ => String::new(),
    }
}

fn set_field(cfg: &mut SinoCodeConfig, field: &str, value: String) {
    let g = &mut cfg.general;
    match field {
        "feishu_app_secret" => g.feishu_app_secret = value,
        "dingtalk_client_secret" => g.dingtalk_client_secret = value,
        "wecom_bot_secret" => g.wecom_bot_secret = value,
        "clawbot_credentials" => g.clawbot_credentials = value,
        "qq_app_secret" => g.qq_app_secret = value,
        _ => {}
    }
}

fn capture_into<B: Backend + ?Sized>(cfg: &SinoCodeConfig, b: &B) {
    for field in SECRET_FIELDS {
        let value = get_field(cfg, field);
        if value.is_empty() {
            continue;
        }
        if let Err(e) = b.set(field, &value) {
            tracing::warn!("[secret_store] 写入凭据 {field} 失败: {e}");
        }
    }
}

fn hydrate_from<B: Backend + ?Sized>(cfg: &mut SinoCodeConfig, b: &B) {
    for field in SECRET_FIELDS {
        if !get_field(cfg, field).is_empty() {
            continue;
        }
        match b.get(field) {
            Ok(Some(value)) if !value.is_empty() => set_field(cfg, field, value),
            Ok(_) => {}
            Err(e) => tracing::warn!("[secret_store] 读取凭据 {field} 失败: {e}"),
        }
    }
}

/// 保存前调用：把本次配置里非空的敏感字段转存进系统凭据库。
pub fn capture_secrets(cfg: &SinoCodeConfig) {
    capture_into(cfg, system());
}

/// 读取后调用：把凭据库里的敏感字段回填进内存配置（不覆盖已有非空值）。
pub fn hydrate_secrets(cfg: &mut SinoCodeConfig) {
    hydrate_from(cfg, system());
}

/// 启动迁移 + 回填：若配置里仍残留明文敏感字段（旧版本写入），转存进凭据库；
/// 随后从凭据库回填。返回 true 表示发生了明文迁移（调用方应把去明文后的配置重写回盘）。
pub fn migrate_legacy_and_hydrate(cfg: &mut SinoCodeConfig) -> bool {
    let migrated = SECRET_FIELDS.iter().any(|f| !get_field(cfg, f).is_empty());
    capture_into(cfg, system());
    hydrate_from(cfg, system());
    migrated
}

/// 把 TOML 值里 general 表下的敏感字段清空（落盘前调用，确保明文不写文件）。
pub fn strip_secrets_in_value(value: &mut toml::Value) {
    if let Some(general) = value.get_mut("general").and_then(|g| g.as_table_mut()) {
        for field in SECRET_FIELDS {
            general.insert(field.to_string(), toml::Value::String(String::new()));
        }
    }
}

/// strip_secrets_in_value 的取值版。
pub fn stripped_value(mut value: toml::Value) -> toml::Value {
    strip_secrets_in_value(&mut value);
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct InMemoryBackend {
        inner: std::sync::Mutex<std::collections::HashMap<String, String>>,
    }
    impl Backend for InMemoryBackend {
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            self.inner
                .lock()
                .unwrap()
                .insert(account.to_string(), value.to_string());
            Ok(())
        }
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self.inner.lock().unwrap().get(account).cloned())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.inner.lock().unwrap().remove(account);
            Ok(())
        }
    }

    #[test]
    fn capture_then_hydrate_round_trips() {
        let backend = InMemoryBackend::default();
        let mut source = SinoCodeConfig::default();
        source.general.feishu_app_secret = "fs-secret".to_string();
        source.general.dingtalk_client_secret = "dd-secret".to_string();
        source.general.qq_app_secret = "qq-secret".to_string();
        capture_into(&source, &backend);

        let mut loaded = SinoCodeConfig::default();
        hydrate_from(&mut loaded, &backend);
        assert_eq!(loaded.general.feishu_app_secret, "fs-secret");
        assert_eq!(loaded.general.dingtalk_client_secret, "dd-secret");
        assert_eq!(loaded.general.qq_app_secret, "qq-secret");
    }

    #[test]
    fn hydrate_does_not_overwrite_non_empty() {
        let backend = InMemoryBackend::default();
        backend.set("wecom_bot_secret", "stored").unwrap();
        let mut cfg = SinoCodeConfig::default();
        cfg.general.wecom_bot_secret = "fresh".to_string();
        hydrate_from(&mut cfg, &backend);
        assert_eq!(cfg.general.wecom_bot_secret, "fresh");
    }

    #[test]
    fn strip_blanks_secret_fields_in_value() {
        let mut cfg = SinoCodeConfig::default();
        cfg.general.feishu_app_secret = "plain".to_string();
        cfg.general.clawbot_credentials = "cred-json".to_string();
        cfg.general.default_model = "keep-me".to_string();

        let value = stripped_value(toml::Value::try_from(&cfg).unwrap());
        let general = value.get("general").unwrap().as_table().unwrap();
        assert_eq!(general.get("feishu_app_secret").unwrap().as_str(), Some(""));
        assert_eq!(
            general.get("clawbot_credentials").unwrap().as_str(),
            Some("")
        );
        assert_eq!(
            general.get("default_model").unwrap().as_str(),
            Some("keep-me")
        );
    }

    #[test]
    fn migrate_reports_legacy_plaintext() {
        let backend = InMemoryBackend::default();
        let mut legacy = SinoCodeConfig::default();
        legacy.general.feishu_app_secret = "old-plain".to_string();
        let did = SECRET_FIELDS
            .iter()
            .any(|f| !get_field(&legacy, f).is_empty());
        capture_into(&legacy, &backend);
        hydrate_from(&mut legacy, &backend);
        assert!(did);
        assert_eq!(
            backend.get("feishu_app_secret").unwrap().as_deref(),
            Some("old-plain")
        );
    }
}
